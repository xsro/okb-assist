//! 子命令 `dir`：扫描目录中的 PDF，先用 lopdf 从 Info 字典取 DOI 与服务端比对，
//! 打印待上传清单让用户确认，确认后才逐个上传

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::Parser;
use reqwest::Client;
use walkdir::WalkDir;

use crate::util::*;

// ==================== CLI 参数 ====================

/// 目录扫描参数
#[derive(Parser, Debug)]
pub(crate) struct DirArgs {
    /// 要扫描的目录路径（包含 PDF 文件）
    dir: String,

    /// OKB-Assist 服务地址（缺省取 `~/.okb/client.json` 的 `url`）
    #[arg(long)]
    base_url: Option<String>,

    /// 访问令牌（缺省取 `~/.okb/client.json` 的 `token`）
    #[arg(long)]
    token: Option<String>,

    /// 试运行：提取 DOI、与服务器比对并打印待上传清单，但不上传
    #[arg(long)]
    dry_run: bool,

    /// 递归搜索子目录
    #[arg(long, short)]
    recursive: bool,

    /// 上传后触发解析流水线（需要显式指定）
    #[arg(long)]
    process: bool,

    /// 提不到 DOI 的文件直接跳过（不按文件哈希比对、不上传、不移动）
    #[arg(long)]
    skip_no_doi: bool,

    /// 处理后（库中已有 / 上传成功）把文件移动到这个目录（同名自动加序号后缀）；
    /// 提不到 DOI / 比对失败 / 上传失败的文件留在原处。递归扫描时会跳过该目录本身
    #[arg(long, value_name = "DIR")]
    move_to: Option<PathBuf>,

    #[command(flatten)]
    interval: UploadIntervalArgs,
}

// ==================== 子命令: dir ====================

/// 扫描目录，收集 PDF 文件列表
///
/// `exclude`（`--move-to` 目标目录）在递归扫描时整棵跳过，避免归档后的文件被再次扫到。
fn scan_pdfs(dir: &Path, recursive: bool, exclude: Option<&Path>) -> Result<Vec<PathBuf>> {
    let mut pdfs = Vec::new();

    if !dir.is_dir() {
        bail!("目录不存在: {}", dir.display());
    }

    let exclude_canon = exclude.and_then(|p| std::fs::canonicalize(p).ok());
    let walker = if recursive {
        WalkDir::new(dir)
            .follow_links(true)
            .into_iter()
            .filter_entry(|e| {
                // 跳过归档目标目录
                if let Some(ex) = &exclude_canon {
                    if e.path().is_dir()
                        && std::fs::canonicalize(e.path()).ok().as_deref() == Some(ex.as_path())
                    {
                        return false;
                    }
                }
                // 跳过隐藏目录和常见非文献目录
                let name = e.file_name().to_string_lossy();
                if e.depth() > 0 && e.file_type().is_dir() {
                    return !name.starts_with('.')
                        && name != "__pycache__"
                        && name != "node_modules"
                        && name != ".git";
                }
                true
            })
            .collect::<Vec<_>>()
    } else {
        // 非递归: 只读 dir 下直接文件
        let entries = std::fs::read_dir(dir)
            .with_context(|| format!("无法读取目录: {}", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if ext == "pdf" {
                    pdfs.push(path);
                }
            }
        }
        pdfs.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
        return Ok(pdfs);
    };

    for entry in walker {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().to_path_buf();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if ext == "pdf" {
            pdfs.push(path);
        }
    }

    pdfs.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    Ok(pdfs)
}

pub(crate) async fn run_dir(args: &DirArgs) -> Result<()> {
    let cfg = load_config();
    let token = read_token(args.token.as_deref(), cfg.token.as_deref());
    let base_url = args
        .base_url
        .clone()
        .map(|u| normalize_base_url(&u))
        .unwrap_or_else(|| cfg.base_url());
    let process = args.process;
    // 上传进度开关（`--no-progress`）
    PROGRESS_ENABLED.store(!args.interval.no_progress, Ordering::Relaxed);
    // 本地已知的「DOI → 哈希」（清单里已经拿到 DOI，成功后记下来供 `zotero --reuse-hash` 复用）
    let mut hash_store = HashDoiStore::load();

    println!("扫描目录: {}", args.dir);
    println!("递归搜索: {}", if args.recursive { "是" } else { "否" });
    println!("上传间隔: {}", args.interval.describe());
    println!("PDF 元数据抽取: {}", args.interval.extract_meta.describe());
    println!("服务地址: {}", base_url);
    println!("Token: {}", if token.is_some() { "********" } else { "未设置" });
    println!();

    // 1. 扫描 PDF
    let all_pdfs = scan_pdfs(Path::new(&args.dir), args.recursive, args.move_to.as_deref())?;
    let total = all_pdfs.len();
    if total == 0 {
        println!("目录中没有找到 PDF 文件。");
        return Ok(());
    }
    println!("找到 {} 个 PDF 文件。", total);
    println!();

    // 2. 拉一次服务端全量 DOI / 哈希索引，比对全在本地完成（1 次请求；失败则逐文件回退单条查询）
    let client = http_client()?;
    println!("正在获取服务端索引（全部文献的 DOI / 文件哈希）...");
    let server_index = api_fetch_server_index(&client, &base_url, &token).await;
    match &server_index {
        Some(idx) => println!(
            "  服务端索引：{} 篇文献，{} 个可比对 DOI，{} 个可比对哈希（1 次请求）",
            idx.count,
            idx.by_doi.len(),
            idx.hashes.len()
        ),
        None => println!("  ⚠ 无法获取服务端索引，回退为逐个文件单条比对（较慢）"),
    }
    println!();

    // 3. 比对阶段：逐个「lopdf 读 Info 字典取 DOI → 与服务端比对」，这一步不写服务器任何东西
    println!("第一步：提取 DOI 并与服务器比对（共 {} 个）", total);
    println!("  DOI 取自 PDF 的 Info 字典（不解析正文）；提不到 DOI 的文件才计算 sha256 按哈希比对。");
    println!();
    let analyze_started = Instant::now();
    let mut plans: Vec<FilePlan> = Vec::with_capacity(total);
    for (i, path) in all_pdfs.iter().enumerate() {
        let plan = analyze_file(
            &client,
            &base_url,
            &token,
            &server_index,
            path,
            args.skip_no_doi,
        )
        .await;
        println!("  [{}/{}] {}", i + 1, total, plan.summary());
        plans.push(plan);
    }
    println!();
    println!("比对完成，用时 {}。", format_duration(analyze_started.elapsed()));
    println!();

    // 4. 打印待上传清单（编号即后面的上传顺序），等用户确认
    let candidates = print_plan(&plans);
    if args.dry_run {
        println!("试运行：以上清单不会上传。");
        return Ok(());
    }

    // 4.5 库中已有（Exists）的文件：按 `--move-to` 直接归档，不上传
    let mut moved = 0usize;
    let mut move_failed = 0usize;
    if let Some(dest) = args.move_to.as_deref() {
        for plan in plans.iter() {
            if matches!(&plan.action, Action::Exists(..)) {
                match move_into_dir(&plan.path, dest) {
                    Ok(target) => {
                        moved += 1;
                        println!("  已归档（库中已有）: {} -> {}", plan.path.display(), target.display());
                    }
                    Err(e) => {
                        move_failed += 1;
                        println!("  ⚠ 移动失败: {} —— {:#}", plan.path.display(), e);
                    }
                }
            }
        }
    }

    if candidates.is_empty() {
        println!("没有需要上传的文件。");
        if args.move_to.is_some() {
            println!("已移动 {} 个文件，移动失败 {} 个。", moved, move_failed);
        }
        return Ok(());
    }

    let selected = choose_uploads(&candidates, args.interval.yes);
    if selected.is_empty() {
        println!("已取消，未上传任何文件。");
        if args.move_to.is_some() {
            println!("已移动 {} 个文件，移动失败 {} 个。", moved, move_failed);
        }
        return Ok(());
    }

    // 5. 上传阶段
    println!();
    println!("开始上传 {} 个文件 ...", selected.len());
    let mut created = 0usize;
    let mut attached = 0usize;
    let mut duplicated = 0usize;
    let mut failed = 0usize;
    // 已执行的上传次数（用于按 `--upload-interval` 节流，首个不等待）
    let mut upload_seq = 0usize;
    let loop_started = Instant::now();

    for (i, plan) in selected.iter().enumerate() {
        args.interval.throttle(upload_seq).await;
        upload_seq += 1;
        // 行尾先换行，进度行独占一行（见 `UploadProgress`）
        println!(
            "  [{}/{}] {} · {}（{}）",
            i + 1,
            selected.len(),
            plan.upload_label(),
            plan.path.display(),
            format_bytes(plan.size)
        );
        match api_upload(
            &base_url,
            &plan.path,
            plan.doi.as_deref(),
            &token,
            args.interval.timeout_override(),
            args.interval.extract_meta,
        )
        .await
        {
            UploadOutcome::Created(result) => {
                // 比对结论说「补入」但服务端另给了 id / 状态时以服务端为准
                let status = result.status.as_deref().unwrap_or("created");
                match plan.action {
                    Action::Attach(_) => attached += 1,
                    _ => created += 1,
                }
                println!("        成功 -> id={}（{}）", result.id, status);
                // 记下 DOI → 哈希：DOI 以本地 Info 字典提取值兜底，服务端补入时不回传 doi
                let doi = result
                    .doi
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(plan.doi.as_deref());
                if let Some(doi) = doi {
                    let h = result
                        .file_hash
                        .as_deref()
                        .or(plan.hash.as_deref())
                        .unwrap_or_default();
                    hash_store.record(doi, h);
                    hash_store.flush();
                }
                // 触发解析流水线
                if process && api_trigger_pipeline(&client, &base_url, result.id, &token).await {
                    println!("        -> 已触发流水线");
                }
                // 归档：上传成功（新建 / 补入 / 服务端已有同内容）才移动
                if let Some(dest) = args.move_to.as_deref() {
                    match move_into_dir(&plan.path, dest) {
                        Ok(target) => {
                            moved += 1;
                            println!("        -> 已移动: {}", target.display());
                        }
                        Err(e) => {
                            move_failed += 1;
                            println!("        ⚠ 移动失败: {:#}", e);
                        }
                    }
                }
            }
            UploadOutcome::Duplicate {
                kind,
                existing_id,
                existing_doi,
                existing_filename,
                same_file,
                message,
            } => {
                // 清单里判定「条目缺 PDF」才上传，服务端却说它已有文件 → 索引/健康状态过期，按已存在处理
                let stale_attach = matches!(plan.action, Action::Attach(_)) && kind == "doi";
                if stale_attach {
                    println!(
                        "        -> 服务端已有该 DOI 记录 id={} 且带 PDF（本地索引已过期），未上传",
                        existing_id
                    );
                    duplicated += 1;
                    // 库里确实已有该 DOI 且带 PDF → 与 Exists 同样归档
                    if let Some(dest) = args.move_to.as_deref() {
                        match move_into_dir(&plan.path, dest) {
                            Ok(target) => {
                                moved += 1;
                                println!("        -> 已移动: {}", target.display());
                            }
                            Err(e) => {
                                move_failed += 1;
                                println!("        ⚠ 移动失败: {:#}", e);
                            }
                        }
                    }
                    continue;
                }
                println!("        被服务端去重拦下");
                println!(
                    "        已有文档: id={} | DOI={} | 文件名={}",
                    existing_id,
                    existing_doi.as_deref().unwrap_or("（空）"),
                    existing_filename.as_deref().unwrap_or("（未知）")
                );
                if kind == "hash" {
                    println!(
                        "        原因: 这份 PDF 的内容（sha256）已在库中{}，与本次要登记的新文献是两条不同记录",
                        if same_file { "" } else { "（另一条记录）" }
                    );
                    println!(
                        "        处理: 多为库里那条记录的 PDF 装错（或你本地这份文件本来就是另一篇）——先确认 id={} 的真实内容再决定重传 PDF 或删掉它",
                        existing_id
                    );
                } else {
                    println!("        原因: {}", if message.is_empty() { "DOI 已存在" } else { message.as_str() });
                    println!("        处理: 用 zotero 子命令的 --dup-doi-action hash 可改走「比对哈希、不同则覆盖已有 PDF」的路子");
                }
                duplicated += 1;
                // 按 DOI 去重命中的（包括本次运行里前面刚传上去的同 DOI 重复文件）：
                // 该 DOI 已在库里，与 Exists 同样归档；按哈希命中的留在原处供人工核对
                if kind == "doi" {
                    if let Some(dest) = args.move_to.as_deref() {
                        match move_into_dir(&plan.path, dest) {
                            Ok(target) => {
                                moved += 1;
                                println!("        -> 该 DOI 已在库中，已移动: {}", target.display());
                            }
                            Err(e) => {
                                move_failed += 1;
                                println!("        ⚠ 移动失败: {:#}", e);
                            }
                        }
                    }
                }
            }
            UploadOutcome::Failed => {
                println!("        失败");
                failed += 1;
            }
        }
    }

    // 6. 最终统计
    let blocked = plans
        .iter()
        .filter(|p| matches!(&p.action, Action::Blocked(_)))
        .count();
    println!();
    println!("==================================================");
    println!("本地 PDF:     {}", total);
    println!("新建记录:     {}", created);
    println!("补入已有条目: {}", attached);
    println!("服务器已存在: {}", plans.iter().filter(|p| matches!(&p.action, Action::Exists(..))).count());
    println!("服务端去重:   {}", duplicated);
    if blocked > 0 {
        println!("未能比对:   {}", blocked);
    }
    println!("失败:         {}", failed);
    if args.move_to.is_some() {
        println!("已移动:       {}", moved);
        if move_failed > 0 {
            println!("移动失败:     {}", move_failed);
        }
    }
    println!("用时:         {}", format_duration(loop_started.elapsed()));
    println!("==================================================");

    Ok(())
}

/// 把 `src` 移动到 `dest_dir`（自动建目录；同名已存在时加 ` (n)` 后缀）。
/// 跨盘（rename 报错）退化为先复制再删除。返回最终落盘路径。
fn move_into_dir(src: &Path, dest_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dest_dir)
        .with_context(|| format!("无法创建目录: {}", dest_dir.display()))?;
    let file_name = src
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("路径没有文件名: {}", src.display()))?;
    let name = file_name.to_string_lossy().to_string();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    let mut target = dest_dir.join(&name);
    if target == src {
        return Ok(target);
    }
    let mut n = 1usize;
    while target.exists() {
        target = dest_dir.join(format!("{} ({}){}", stem, n, ext));
        n += 1;
    }
    match std::fs::rename(src, &target) {
        Ok(()) => Ok(target),
        Err(_) => {
            // 跨盘移动：复制到目标后再删源文件
            std::fs::copy(src, &target)
                .with_context(|| format!("复制失败: {} -> {}", src.display(), target.display()))?;
            if let Err(e) = std::fs::remove_file(src) {
                let _ = std::fs::remove_file(&target);
                return Err(e).with_context(|| format!("删除源文件失败: {}", src.display()));
            }
            Ok(target)
        }
    }
}

// ==================== 比对计划 ====================

/// 比对阶段对单个 PDF 的结论
struct FilePlan {
    path: PathBuf,
    size: u64,
    /// 从 PDF Info 字典提取并归一化后的 DOI
    doi: Option<String>,
    /// 提不到 DOI 时才计算，用来与服务端比文件内容
    hash: Option<String>,
    action: Action,
    /// 附注（如 Info 字典读不出来），只在比对阶段那一行尾部显示
    note: Option<String>,
}

/// 单个 PDF 的处置结论
enum Action {
    /// 库里没有这个 DOI（没有 DOI 时 = 没有这份文件）→ 新建记录
    Create,
    /// 库里有同 DOI 的条目但没有 PDF → 把这份文件补进该条目
    Attach(u64),
    /// 库里已经有了，不上传：`(归类, 详情)`
    Exists(&'static str, String),
    /// 比对没做成（文件读不了 / 请求失败），本次不动它
    Blocked(String),
    /// 提不到 DOI 且指定了 `--skip-no-doi`：不比对、不上传、不移动
    SkipNoDoi,
}

/// 清单分组（决定编号顺序）
#[derive(PartialEq, Clone, Copy)]
enum Category {
    NewByDoi,
    Attach,
    NewByHash,
}

impl FilePlan {
    fn is_upload(&self) -> bool {
        matches!(self.action, Action::Create | Action::Attach(_))
    }

    fn category(&self) -> Category {
        match &self.action {
            Action::Attach(_) => Category::Attach,
            _ if self.doi.is_some() => Category::NewByDoi,
            _ => Category::NewByHash,
        }
    }

    /// 比对阶段的一行结论
    fn summary(&self) -> String {
        let line = match (&self.doi, &self.hash) {
            (Some(doi), _) => doi.clone(),
            (None, Some(hash)) => format!("无 DOI · sha256 {}", &hash[..12.min(hash.len())]),
            (None, None) => "无 DOI · 未取哈希".to_string(),
        };
        let verdict = match &self.action {
            Action::Create => "需上传（库中没有）".to_string(),
            Action::Attach(id) => format!("需上传（补入条目 id={}）", id),
            Action::Exists(kind, detail) if detail.is_empty() => {
                format!("跳过（{}）", kind)
            }
            Action::Exists(kind, detail) => format!("跳过（{}：{}）", kind, detail),
            Action::Blocked(why) => format!("未比对：{}", why),
            Action::SkipNoDoi => "提不到 DOI · 跳过".to_string(),
        };
        match &self.note {
            Some(note) => format!("{} → {} · {}", line, verdict, note),
            None => format!("{} → {}", line, verdict),
        }
    }

    /// 清单里的一行
    fn plan_line(&self) -> String {
        let head = match (&self.doi, &self.hash) {
            (Some(doi), _) => doi.clone(),
            (None, Some(hash)) => format!("sha256 {}…", &hash[..16.min(hash.len())]),
            (None, None) => "（无 DOI / 无哈希）".to_string(),
        };
        let target = match &self.action {
            Action::Attach(id) => format!("  → 补入 id={}", id),
            _ => String::new(),
        };
        format!(
            "{} · {} · {}{}",
            head,
            format_bytes(self.size),
            self.path.display(),
            target
        )
    }

    fn upload_label(&self) -> String {
        match &self.action {
            Action::Attach(id) => format!("补入条目 id={}", id),
            _ if self.doi.is_some() => "新建（库中无此 DOI）".to_string(),
            _ => "新建（库中无此哈希）".to_string(),
        }
    }
}

/// 单个文件的「取 DOI → 比对」：只读本地文件与查服务端，不写服务器
async fn analyze_file(
    client: &Client,
    base_url: &str,
    token: &Option<String>,
    index: &Option<ServerIndex>,
    path: &Path,
    skip_no_doi: bool,
) -> FilePlan {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let (doi, note) = match extract_doi_async(path.to_path_buf()).await {
        Ok(Some(doi)) => (Some(doi), None),
        Ok(None) => (None, None),
        Err(e) => (
            None,
            Some(format!("Info 字典读不出（按哈希比对）: {:#}", e)),
        ),
    };
    if doi.is_none() && skip_no_doi {
        return FilePlan {
            path: path.to_path_buf(),
            size,
            doi: None,
            hash: None,
            action: Action::SkipNoDoi,
            note,
        };
    }

    // 有 DOI 就以 DOI 为准：库里没有该 DOI，或有该 DOI 但条目没有 PDF，才需要传
    if let Some(doi) = doi.as_ref() {
        let action = match lookup_server_entry(client, base_url, token, index, doi).await {
            // 请求本身失败：绝不能说成「库里没有」，否则用户会当成真重复去上传
            Err(why) => Action::Blocked(format!("DOI 比对请求失败: {}", why)),
            Ok(None) => Action::Create,
            Ok(Some(entry)) => {
                // 「没有文件」= 服务端没算出 file_hash，或健康检查已判定 missing
                if entry.hash().is_empty() || entry.health() == "missing" {
                    Action::Attach(entry.id)
                } else {
                    let h = entry.hash();
                    Action::Exists(
                        "同 DOI 条目已有 PDF",
                        format!("id={} · 服务端哈希 {}", entry.id, &h[..12.min(h.len())]),
                    )
                }
            }
        };
        return FilePlan {
            path: path.to_path_buf(),
            size,
            doi: Some(doi.clone()),
            hash: None,
            action,
            note,
        };
    }

    // 提不到 DOI：只能比文件内容
    let hash = match sha256_file_async(path.to_path_buf()).await {
        Ok(h) => h,
        Err(e) => {
            return FilePlan {
                path: path.to_path_buf(),
                size,
                doi: None,
                hash: None,
                action: Action::Blocked(format!("计算哈希失败: {:#}", e)),
                note,
            }
        }
    };
    let action = match server_has_hash(client, base_url, token, index, &hash).await {
        Some(true) => Action::Exists("哈希已在库中", String::new()),
        Some(false) => Action::Create,
        None => Action::Blocked("哈希比对请求失败（可重试）".to_string()),
    };
    FilePlan {
        path: path.to_path_buf(),
        size,
        doi: None,
        hash: Some(hash),
        action,
        note,
    }
}

/// 按 DOI 取服务端记录：`Ok(None)` = 库里没有这个 DOI，`Err` = 请求失败。
///
/// 全量索引可用时在本地查（不会失败）；不可用时回退 `by-doi` 单条查询。
async fn lookup_server_entry(
    client: &Client,
    base_url: &str,
    token: &Option<String>,
    index: &Option<ServerIndex>,
    doi: &str,
) -> Result<Option<ServerEntry>, String> {
    match index {
        Some(idx) => Ok(idx.lookup(doi).cloned()),
        None => api_lookup_by_doi(client, base_url, doi, token)
            .await
            .map(|doc| doc.map(|d| ServerEntry::from_doc_json(&d))),
    }
}

/// 与服务器比对单个文件哈希：`Some(true)` 已存在 / `Some(false)` 缺失 / `None` 比对失败。
///
/// 优先用一次性拉到的全量索引在本地比对；索引不可用时回退为单条 `diff-hashes` 请求。
async fn server_has_hash(
    client: &Client,
    base_url: &str,
    token: &Option<String>,
    server_index: &Option<ServerIndex>,
    hash: &str,
) -> Option<bool> {
    match server_index {
        Some(idx) => Some(idx.has_hash(hash)),
        None => {
            let diff = api_diff_hashes(client, base_url, &[hash.to_string()], token).await?;
            Some(!diff.missing.iter().any(|h| h.eq_ignore_ascii_case(hash)))
        }
    }
}

// ==================== 清单确认 ====================

/// 打印待上传清单（按处置方式分组）与不上传的部分，返回带编号的候选项
fn print_plan(plans: &[FilePlan]) -> Vec<&FilePlan> {
    /// 每组最多列出的条数（未列出的仍然会被上传）
    const LIST_LIMIT: usize = 200;

    let upload: Vec<&FilePlan> = plans.iter().filter(|p| p.is_upload()).collect();
    let exists: Vec<(&'static str, usize)> = {
        let mut buckets: Vec<(&'static str, usize)> = Vec::new();
        for p in plans.iter().filter_map(|p| match &p.action {
            Action::Exists(kind, _) => Some(*kind),
            _ => None,
        }) {
            match buckets.iter_mut().find(|(k, _)| *k == p) {
                Some((_, n)) => *n += 1,
                None => buckets.push((p, 1)),
            }
        }
        buckets
    };
    let blocked: Vec<&FilePlan> = plans
        .iter()
        .filter(|p| matches!(&p.action, Action::Blocked(_)))
        .collect();
    let no_doi = plans.iter().filter(|p| p.doi.is_none()).count();
    let skipped_no_doi = plans
        .iter()
        .filter(|p| matches!(p.action, Action::SkipNoDoi))
        .count();

    println!("==================================================");
    if skipped_no_doi > 0 {
        println!(
            "比对结果：{} 个文件，{} 个需要上传（{} 个提取不到 DOI 已跳过）",
            plans.len(),
            upload.len(),
            skipped_no_doi
        );
    } else {
        println!(
            "比对结果：{} 个文件，{} 个需要上传（{} 个提取不到 DOI，改按文件哈希比对）",
            plans.len(),
            upload.len(),
            no_doi
        );
    }
    println!();

    let groups = [
        (Category::NewByDoi, "新建 —— 库中没有这个 DOI"),
        (Category::Attach, "补入 —— 同 DOI 的条目已存在但缺 PDF"),
        (Category::NewByHash, "新建 —— 提取不到 DOI，按文件哈希比对"),
    ];
    let mut candidates: Vec<&FilePlan> = Vec::new();
    for (category, title) in groups {
        let items: Vec<&FilePlan> = upload
            .iter()
            .copied()
            .filter(|p| p.category() == category)
            .collect();
        if items.is_empty() {
            continue;
        }
        let bytes: u64 = items.iter().map(|p| p.size).sum();
        println!("── {}（{} 个 · {}）", title, items.len(), format_bytes(bytes));
        for (i, item) in items.iter().enumerate() {
            if i < LIST_LIMIT {
                println!("  [{:>3}] {}", candidates.len() + 1, item.plan_line());
            }
            candidates.push(item);
        }
        if items.len() > LIST_LIMIT {
            println!(
                "  …（其余 {} 个未列出，确认后同样会上传）",
                items.len() - LIST_LIMIT
            );
        }
        println!();
    }

    if !exists.is_empty() {
        let detail: Vec<String> = exists
            .iter()
            .map(|(kind, n)| format!("{} {} 个", kind, n))
            .collect();
        println!(
            "不需要上传（{}）：{}",
            exists.iter().map(|(_, n)| n).sum::<usize>(),
            detail.join(" / ")
        );
    }
    if !blocked.is_empty() {
        println!("未能比对（{}，本次不会上传）：", blocked.len());
        for p in blocked.iter().take(20) {
            if let Action::Blocked(why) = &p.action {
                println!("  · {} —— {}", p.path.display(), why);
            }
        }
        if blocked.len() > 20 {
            println!("  …（其余 {} 个未列出）", blocked.len() - 20);
        }
    }
    println!();
    candidates
}

/// 让用户确认清单：`y` 全部上传、`s` 逐个挑选、其他 = 取消；带 `-y` 时不询问，直接全部上传
fn choose_uploads<'a>(candidates: &[&'a FilePlan], assume_yes: bool) -> Vec<&'a FilePlan> {
    if assume_yes {
        println!("已用 -y 自动确认：{} 个文件全部上传。", candidates.len());
        return candidates.to_vec();
    }
    // 提示末尾带换行：半截行在部分终端（重定向 / ConPTY）里会一直留在缓冲里，看不出程序其实在等输入
    println!(
        "确认上传这 {} 个文件？[y] 全部上传  [s] 逐个挑选  [n] 取消: ",
        candidates.len()
    );
    if !io::stdin().is_terminal() {
        println!("标准输入不是终端（管道 / 重定向 / 后台执行），不会等待输入；要直接上传请加 -y。");
        return Vec::new();
    }
    io::stdout().flush().ok();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).ok();
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => candidates.to_vec(),
        "s" => {
            let mut selected: Vec<&FilePlan> = Vec::new();
            for plan in candidates {
                println!("  上传 {}？[y/N]: ", plan.path.display());
                io::stdout().flush().ok();
                let mut one = String::new();
                io::stdin().read_line(&mut one).ok();
                if one.trim().eq_ignore_ascii_case("y") {
                    selected.push(*plan);
                } else {
                    println!("    跳过。");
                }
            }
            selected
        }
        _ => Vec::new(),
    }
}

// ==================== PDF Info + XMP → DOI（lopdf） ====================

/// 用 lopdf 只读文件结构，先从 Info 字典取 DOI，提不到再回落 **XMP 元数据**
///
/// 与服务端 `pdf_meta::doi_from_pdf_metadata` 同源（`extract_meta=light` 的唯一信息源）：
/// - Info 字典：出版商会把 DOI 写进自定义 Info 键（`/doi`）或 `/Subject`、`/Keywords`，
///   整本字典的字符串值都扫一遍，排序规则见 `best_doi_from_entries`；
/// - XMP：Elsevier 等现代出版商经常**完全不写 Info 字典**，只把 `prism:doi` / `pdfx:doi` /
///   `crossmark:DOI` / `dc:identifier` / `dc:description` 放在 Catalog 的 `/Metadata`（XMP）流里。
///
/// `Err` = 连结构都没读出来（损坏 / 加密）且 XMP 里也没拿到 DOI；
/// `Ok(None)` = 读到了但两处都没有 DOI，两种情况都退化成按文件哈希比对。
fn doi_from_pdf_info(path: &Path) -> Result<Option<String>> {
    let mut info_err: Option<anyhow::Error> = None;
    match lopdf::Document::load_metadata(path) {
        Ok(meta) => {
            // 标准字段已在 PdfMetadata 上拍平成 String，自定义键（`/doi` 这类）还在 custom 里
            let mut entries: Vec<(String, String)> = Vec::new();
            for (key, value) in [
                ("Title", meta.title),
                ("Author", meta.author),
                ("Subject", meta.subject),
                ("Keywords", meta.keywords),
                ("Creator", meta.creator),
                ("Producer", meta.producer),
            ] {
                if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
                    entries.push((key.to_string(), value));
                }
            }
            for (key, value) in &meta.custom {
                if let Some(text) = info_value_text(value) {
                    if !text.trim().is_empty() {
                        entries.push((String::from_utf8_lossy(key).to_string(), text));
                    }
                }
            }
            if let Some(doi) = best_doi_from_entries(entries) {
                return Ok(Some(doi));
            }
        }
        Err(e) => {
            info_err = Some(anyhow::Error::new(e).context(format!("无法解析 PDF: {}", path.display())))
        }
    }

    // Info 字典里没有 DOI（或连 Info 都读不出）→ 回落 XMP
    if let Some(doi) = xmp_doi_from_pdf(path) {
        return Ok(Some(doi));
    }
    match info_err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// 从 PDF 的 XMP 里取 DOI（不抽正文）：两个来源都要试，**拿到 XMP 文本不等于拿到了文档元数据**——
/// 一个 PDF 里可能有好几个 XMP 包（内嵌图片的 exif XMP 也长一个样，原始字节扫描会先碰到它）：
/// 1) 原始字节里的未压缩 XMP 包（快，常见情况；可能只是图片的 XMP，拿不到 DOI 就继续）；
/// 2) Catalog 的 `/Metadata` 流（文档级 XMP，可 Flate 压缩；lopdf 解析整份结构，较慢）。
fn xmp_doi_from_pdf(path: &Path) -> Option<String> {
    if let Some(xmp) = raw_xmp_text(path) {
        if let Some(doi) = doi_from_xmp(&xmp) {
            return Some(doi);
        }
    }
    lopdf_xmp_text(path).and_then(|xmp| doi_from_xmp(&xmp))
}

/// 从原始字节流里分块找 XMP 包（`<x:xmpmeta` / `<rdf:RDF`），收集到闭合标签，上限 512KB。
/// 不整份读入内存（与服务端 `pdf_meta::raw_xmp_text` 同一套逻辑）。
fn raw_xmp_text(path: &Path) -> Option<String> {
    use std::io::Read;

    const CHUNK: usize = 64 * 1024;
    const MAX_XMP: usize = 512 * 1024;
    const OVERLAP: usize = 32;
    let starts: [&[u8]; 2] = [b"<x:xmpmeta", b"<rdf:RDF"];
    let ends: [&[u8]; 2] = [b"</x:xmpmeta>", b"</rdf:RDF>"];

    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut pending: Vec<u8> = Vec::new();
    let mut collecting = false;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let mut chunk = vec![0u8; CHUNK];
        let n = reader.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..n]);

        if collecting {
            out.extend_from_slice(&pending);
            pending.clear();
            if let Some(end_pos) = ends
                .iter()
                .filter_map(|e| find_bytes(&out, e).map(|p| p + e.len()))
                .min()
            {
                out.truncate(end_pos);
                return Some(String::from_utf8_lossy(&out).to_string());
            }
            if out.len() > MAX_XMP {
                return None;
            }
        } else if let Some((pos, _marker)) = starts
            .iter()
            .filter_map(|s| find_bytes(&pending, s).map(|p| (p, *s)))
            .min_by_key(|(p, _)| *p)
        {
            out.clear();
            out.extend_from_slice(&pending[pos..]);
            pending.clear();
            collecting = true;
            if let Some(end_pos) = ends
                .iter()
                .filter_map(|e| find_bytes(&out, e).map(|p| p + e.len()))
                .min()
            {
                out.truncate(end_pos);
                return Some(String::from_utf8_lossy(&out).to_string());
            }
        } else if pending.len() > OVERLAP {
            let keep_from = pending.len() - OVERLAP;
            pending.drain(..keep_from);
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 让 lopdf 解析 Catalog 的 `/Metadata`（XMP）流并解码（可处理 Flate 压缩的 XMP）。
fn lopdf_xmp_text(path: &Path) -> Option<String> {
    let doc = lopdf::Document::load(path).ok()?;
    let catalog = doc.catalog().ok()?;
    let obj = catalog.get_deref(b"Metadata", &doc).ok()?;
    let stream = match obj {
        lopdf::Object::Stream(s) => s,
        _ => return None,
    };
    let bytes = stream
        .decompressed_content_with_limit(512 * 1024)
        .or_else(|_| stream.decompressed_content())
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    if text.contains("xmpmeta") || text.contains("rdf:RDF") {
        Some(text)
    } else {
        None
    }
}

/// 从 XMP XML 里取 DOI：优先显式字段（任意命名空间的 `doi` / `identifier` /
/// `description` / `url`，元素与属性两种写法都认），最后才在整段 XMP 里兜底扫一遍。
fn doi_from_xmp(xmp: &str) -> Option<String> {
    for wanted in ["doi", "identifier", "description", "url"] {
        for value in xmp_values_for_local(xmp, wanted) {
            let value = unescape_xml(&value);
            if let Some(doi) = find_doi_in(&value) {
                return Some(doi);
            }
        }
    }
    find_doi_in(xmp)
}

/// 提取 XMP 里指定本地名的元素值与属性值（命名空间前缀任意，大小写不敏感）
fn xmp_values_for_local(xml: &str, local: &str) -> Vec<String> {
    fn is_name_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || "-_.:".contains(c)
    }
    let lower = xml.to_ascii_lowercase();
    let want = local.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = Vec::new();

    // 1) 元素形式：<prism:doi>10.…</prism:doi>（值里可嵌套 <rdf:li>）
    let mut i = 0usize;
    while let Some(rel) = lower[i..].find('<') {
        let start = i + rel;
        let after_lt = start + 1;
        if matches!(bytes.get(after_lt), Some(b'/') | Some(b'!') | Some(b'?') | None) {
            i = after_lt;
            continue;
        }
        let mut name_end = after_lt;
        while name_end < bytes.len() && is_name_char(bytes[name_end] as char) {
            name_end += 1;
        }
        let qname = &lower[after_lt..name_end];
        let lname = qname.rsplit(':').next().unwrap_or(qname);
        if lname != want {
            i = after_lt;
            continue;
        }
        let Some(gt_rel) = lower[name_end..].find('>') else {
            break;
        };
        let content_start = name_end + gt_rel + 1;
        // 找闭合标签 </…:local>
        let mut j = content_start;
        let mut close = None;
        while let Some(crel) = lower[j..].find("</") {
            let cstart = j + crel;
            let mut cn = cstart + 2;
            while cn < bytes.len() && is_name_char(bytes[cn] as char) {
                cn += 1;
            }
            let cname = &lower[cstart + 2..cn];
            let cl = cname.rsplit(':').next().unwrap_or(cname);
            let next = cn.max(cstart + 2);
            if cl == want {
                if let Some(gt) = lower[cn..].find('>') {
                    close = Some((cstart, cn + gt + 1));
                    break;
                }
            }
            j = next;
        }
        match close {
            Some((cstart, after_close)) => {
                out.push(xml[content_start..cstart].to_string());
                i = after_close;
            }
            None => break,
        }
    }

    // 2) 属性形式：prism:doi="10.…" / doi='10.…'（前一个字符必须是空白、`<` 或（带前缀时的）`:`）
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(&want) {
        let pos = from + rel;
        from = pos + want.len();
        let boundary_ok = if pos == 0 {
            true
        } else {
            let prev = bytes[pos - 1];
            if prev == b':' {
                let mut k = pos - 1;
                while k > 0 && is_name_char(bytes[k - 1] as char) {
                    k -= 1;
                }
                k < pos - 1 && (k == 0 || bytes[k - 1].is_ascii_whitespace() || bytes[k - 1] == b'<')
            } else {
                prev.is_ascii_whitespace() || prev == b'<'
            }
        };
        if !boundary_ok {
            continue;
        }
        let mut p = pos + want.len();
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if bytes.get(p) != Some(&b'=') {
            continue;
        }
        p += 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let quote = match bytes.get(p) {
            Some(&q) if q == b'"' || q == b'\'' => q,
            _ => continue,
        };
        let val_start = p + 1;
        if let Some(len) = bytes[val_start..].iter().position(|&c| c == quote) {
            out.push(xml[val_start..val_start + len].to_string());
            from = val_start + len + 1;
        }
    }
    out
}

/// 还原 XML 实体（`&amp;` `&#x2013;` 等）—— XMP 里的 DOI 常带转义
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let semi = match tail.find(';') {
            Some(p) if p <= 10 => p,
            _ => {
                out.push('&');
                rest = &tail[1..];
                continue;
            }
        };
        let entity = &tail[1..semi];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 按「键名可信度 → 键名」排序后逐个扫描，取第一个像 DOI 的值
///
/// `lopdf` 的 custom 是 HashMap，遍历顺序每次都不一样，直接扫会让同一个文件在两轮比对里
/// 报出不同的 DOI；排序后结果与遍历顺序无关。
fn best_doi_from_entries(entries: Vec<(String, String)>) -> Option<String> {
    let mut entries = entries;
    entries.sort_by(|a, b| {
        doi_key_rank(&a.0)
            .cmp(&doi_key_rank(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    entries.iter().find_map(|(_, value)| find_doi_in(value))
}

/// Info 键名的 DOI 可信度（越小越先扫）
///
/// WPS 导出的 PDF 会把刊级 DOI 和文章 DOI 并存：`/WPS-ARTICLEDOI` = `10.1049/cth2.12206`、
/// `/WPS-JOURNALDOI` = `10.1049/(ISSN)1751-8652`。后者标识的是**刊物**，拿它登记会把同刊文章
/// 并成同一条记录，所以带 `article` 的键排最前，其次才是单纯的 `/doi`。
fn doi_key_rank(key: &str) -> u8 {
    let k = key.to_ascii_lowercase();
    let plain: String = k.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if k.contains("doi") && k.contains("article") {
        0
    } else if plain == "doi" {
        1
    } else if k.contains("doi") {
        2
    } else {
        3
    }
}

/// `doi_from_pdf_info` 的异步版（读整个文件 + 解析结构都是阻塞操作，丢到后台线程）
async fn extract_doi_async(path: PathBuf) -> Result<Option<String>> {
    tokio::task::spawn_blocking(move || doi_from_pdf_info(&path))
        .await
        .map_err(|e| anyhow::anyhow!("DOI 提取任务崩溃: {}", e))?
}

/// Info 条目取可读文本：字符串按 PDF 编码（PDFDocEncoding / UTF-16BE）解码，名字直接按字节取
fn info_value_text(value: &lopdf::Object) -> Option<String> {
    match value {
        lopdf::Object::String(_, _) => lopdf::decode_text_string(value).ok(),
        lopdf::Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).to_string()),
        _ => None,
    }
}

/// DOI 允许的字符集（与服务端 `pdf_meta::is_doi_char` 对齐，额外包含旧式 Wiley SICI DOI
/// 里的 `<` `>`：`10.1002/(SICI)(1997)5:1<1::AID-NT1>3.0.CO;2-8`）
fn is_doi_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._;()/:<>".contains(c)
}

/// 是否停在 DOI 常见的「折断点」上（`.` `/` `-` `_`）
fn ends_at_doi_break(s: &str) -> bool {
    let t = s.trim_end();
    t.ends_with('.') || t.ends_with('/') || t.ends_with('-') || t.ends_with('_')
}

/// 拼回「同一串里被空格拆开的 DOI 续写」，判据与服务端 `extend_doi_over_space` 相同
///
/// 中文期刊的 `/doi` 值常见 `10.3969/j. issn.1007-130X.2024.12.001`，不接续就只能拿到
/// 半截 `10.3969/j`（与服务端存的 DOI 指纹对不上，还会把残值写进库里）。
/// 只在「已匹配到折断点」且「空格后的片段明显像 DOI 续写（≥2 个点，或含 `-` / `/`）」时接续，
/// 句末句号后面跟英文单词不会被粘进来。
fn extend_doi_over_space(matched: &str, rest: &str) -> String {
    let mut doi = matched.to_string();
    let mut rest = rest;
    while ends_at_doi_break(&doi) {
        let trimmed = rest.trim_start();
        if trimmed.len() == rest.len() {
            break; // 后面没有空白 ⇒ 已经到头
        }
        let token: String = trimmed.chars().take_while(|c| is_doi_char(*c)).collect();
        if token.is_empty() {
            break;
        }
        // 段末以折断点结尾（如 `issn.`）或整段是纯数字（`05.` 后面的 `013`）也算续写：
        // 中文期刊的 `/Subject` 常写成 `doi:10.3969/j. issn. 1009-086x. 2022. 05. 013`，
        // 只认「≥2 个点 / 含 - / 含 /」会把 `issn.` 判成正文而停在半截 `10.3969/j`。
        // 句末句号后的普通英文词（`In` / `Then`）两样都不满足，不会被粘进来。
        let doi_ish = token.matches('.').count() >= 2
            || token.contains('-')
            || token.contains('/')
            || token.ends_with('.')
            || token.chars().all(|c| c.is_ascii_digit());
        if !doi_ish {
            break;
        }
        doi.push_str(&token);
        rest = &trimmed[token.len()..];
    }
    doi
}

/// 在任意文本里找第一个 `10.NNNN/后缀` 形态的 DOI（对齐服务端 `scan_doi` 的 plain 分支）
///
/// 前缀（`doi:`、`https://doi.org/`）不用管：只认 `10.` 起始的核心，尾部标点交给 `normalize_doi`。
fn find_doi_in(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut from = 0usize;
    while let Some(offset) = text[from..].find("10.") {
        let start = from + offset;
        from = start + 3;
        // 前面贴着数字或点号的不是 DOI 起点（`110.1234/x` 是版本号/长号，不是注册机构号）；
        // `https://doi.org/10.x` 这种带前缀的写法很常见，分隔符一律放行
        if start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            continue;
        }
        // `10.` 后必须是 4~9 位注册机构号，再跟一个 `/`
        let mut idx = start + 3;
        let digits_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let digits = idx - digits_start;
        if !(4..=9).contains(&digits) || idx >= bytes.len() || bytes[idx] != b'/' {
            continue;
        }
        let suffix_start = idx + 1;
        let mut end = suffix_start;
        while end < bytes.len() && is_doi_char(bytes[end] as char) {
            // `<` 后紧跟 `/` 是标签闭合（XMP 里 `10.x/abc</prism:doi>`），
            // 不能当成旧式 SICI DOI 里的 `<1::AID…>`
            if bytes[end] == b'<' && bytes.get(end + 1).copied() == Some(b'/') {
                break;
            }
            end += 1;
        }
        if end == suffix_start {
            continue;
        }
        // 后缀字符集是 ASCII，切片两端必然落在字符边界上
        let matched = &text[start..end];
        let extended = extend_doi_over_space(matched, &text[end..]);
        // 刊级/书级标识不是这篇文献的 DOI（`10.1049/(ISSN)1751-8652`），继续找下一个候选
        let lower = extended[3..].to_ascii_lowercase();
        if lower.contains("(issn") || lower.contains("(isbn") {
            continue;
        }
        if let Some(doi) = normalize_doi(&extended) {
            return Some(doi);
        }
    }
    None
}

#[cfg(test)]
mod doi_tests {
    use super::*;

    #[test]
    fn finds_plain_doi() {
        assert_eq!(
            find_doi_in("10.1007/s11118-024-10109-8").as_deref(),
            Some("10.1007/s11118-024-10109-8")
        );
        assert_eq!(
            find_doi_in("doi: 10.1360/SST-2023-0410.").as_deref(),
            Some("10.1360/SST-2023-0410")
        );
        assert_eq!(
            find_doi_in("https://doi.org/10.1109/TWC.2024.1234567").as_deref(),
            Some("10.1109/TWC.2024.1234567")
        );
        // Info 字典里 `/doi` 常整条写成 URL
        assert_eq!(
            find_doi_in("http://dx.doi.org/10.1016/j.ins.2024.123456").as_deref(),
            Some("10.1016/j.ins.2024.123456")
        );
    }

    #[test]
    fn rejoins_space_split_doi() {
        // 中文期刊 /doi 值的常见写法
        assert_eq!(
            find_doi_in("10.3969/j. issn.1007-130X.2024.12.001").as_deref(),
            Some("10.3969/j.issn.1007-130X.2024.12.001")
        );
    }

    #[test]
    fn rejoins_fully_space_split_doi_with_period_tokens() {
        // 中文期刊 `/Subject`：`doi:10.3969/j. issn. 1009-086x. 2022. 05. 013`
        // 旧实现只认「≥2 个点 / 含 - / 含 /」，于是停在半截 `10.3969/j`
        assert_eq!(
            find_doi_in("doi:10.3969/j. issn. 1009-086x. 2022. 05. 013").as_deref(),
            Some("10.3969/j.issn.1009-086x.2022.05.013")
        );
    }

    #[test]
    fn keeps_angle_brackets_in_legacy_wiley_sici_doi() {
        // WPS 导出的旧式 Wiley DOI 带 `<` `>`，旧实现断在 `<` 前只剩 `10.1002/(SICI)(1997)5:1`
        assert_eq!(
            find_doi_in("10.1002/(SICI)(1997)5:1<1::AID-NT1>3.0.CO;2-8").as_deref(),
            Some("10.1002/(SICI)(1997)5:1<1::AID-NT1>3.0.CO;2-8")
        );
    }

    #[test]
    fn does_not_swallow_prose_after_the_doi() {
        assert_eq!(
            find_doi_in("see 10.1234/abc. In this paper we study").as_deref(),
            Some("10.1234/abc")
        );
    }

    #[test]
    fn rejects_numbers_that_are_not_doi_prefixes() {
        // 注册机构号不足 4 位 / 前面还贴着一串数字 ⇒ 不是 DOI
        assert_eq!(find_doi_in("version 10.1 fixed"), None);
        assert_eq!(find_doi_in("build 110.1234/abc"), None);
    }

    #[test]
    fn skips_journal_level_issn_doi() {
        assert_eq!(find_doi_in("10.1049/(ISSN)1751-8652"), None);
        // 同一串里先刊级后文章级：跳过前者
        assert_eq!(
            find_doi_in("10.1049/(ISSN)1751-8652; 10.1049/cth2.12206").as_deref(),
            Some("10.1049/cth2.12206")
        );
        // 中文期刊 `j.issn.` 的常规写法不受影响
        assert_eq!(
            find_doi_in("10.3969/j.issn.1007-130X.2024.12.001").as_deref(),
            Some("10.3969/j.issn.1007-130X.2024.12.001")
        );
    }

    #[test]
    fn prefers_article_doi_over_journal_doi() {
        // 实测样本：WPS 导出的 PDF 里 /WPS-ARTICLEDOI 与 /WPS-JOURNALDOI 并存
        let hit = best_doi_from_entries(vec![
            (
                "Subject".to_string(),
                "IET Control Theory & Appl 2022.16:79-93".to_string(),
            ),
            (
                "WPS-JOURNALDOI".to_string(),
                "10.1049/(ISSN)1751-8652".to_string(),
            ),
            ("Producer".to_string(), "Acrobat 10.0".to_string()),
            ("WPS-ARTICLEDOI".to_string(), "10.1049/cth2.12206".to_string()),
        ]);
        assert_eq!(hit.as_deref(), Some("10.1049/cth2.12206"));
    }

    #[test]
    fn entry_order_does_not_change_the_result() {
        // custom 是 HashMap，遍历顺序每次不同；排序后同一个文件必须每次给出同一个 DOI
        let entries = vec![
            ("doi".to_string(), "10.1000/real-doi".to_string()),
            ("Producer".to_string(), "Acrobat 10.0 /10.9999/typo".to_string()),
        ];
        assert_eq!(
            best_doi_from_entries(entries.clone()).as_deref(),
            Some("10.1000/real-doi")
        );
        assert_eq!(
            best_doi_from_entries(entries.into_iter().rev().collect()).as_deref(),
            Some("10.1000/real-doi")
        );
    }

    #[test]
    fn xmp_doi_prefers_doi_element() {
        // Elsevier 样本：Info 字典里没 DOI，XMP 的 prism:doi / dc:description 里有
        let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:prism="http://prismstandard.org/namespaces/basic/3.0/">
<rdf:Description rdf:about="">
<dc:description>Automatica, 75 (2017) 75-76. doi:10.1016/j.automatica.2016.09.036</dc:description>
<prism:doi>10.1016/j.automatica.2016.09.036</prism:doi>
<prism:url>https://doi.org/10.1016/j.automatica.2016.09.036</prism:url>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(
            doi_from_xmp(xmp).as_deref(),
            Some("10.1016/j.automatica.2016.09.036")
        );
    }

    #[test]
    fn xmp_doi_reads_attribute_form_and_rdf_li() {
        // 属性写法 + dc:identifier 里的 rdf:Bag/rdf:li（ACM / AIAA 常见）
        let xmp = r#"<rdf:RDF><rdf:Description pdfx:doi="10.2514/1.G009891">
<dc:identifier><rdf:Bag><rdf:li>doi:10.1145/3423211.3425680</rdf:li></rdf:Bag></dc:identifier>
</rdf:Description></rdf:RDF>"#;
        assert_eq!(doi_from_xmp(xmp).as_deref(), Some("10.2514/1.G009891"));
        let xmp2 = r#"<rdf:RDF><rdf:Description>
<dc:identifier><rdf:Bag><rdf:li>doi:10.1145/3423211.3425680</rdf:li></rdf:Bag></dc:identifier>
</rdf:Description></rdf:RDF>"#;
        assert_eq!(doi_from_xmp(xmp2).as_deref(), Some("10.1145/3423211.3425680"));
    }

    #[test]
    fn xmp_doi_unescapes_entities_and_falls_back_to_raw_scan() {
        let xmp = r#"<rdf:RDF><rdf:Description><dc:description>doi:&#x31;0.1000/abc&amp;x</dc:description></rdf:Description></rdf:RDF>"#;
        assert_eq!(doi_from_xmp(xmp).as_deref(), Some("10.1000/abc"));
        // 没有显式字段时整段兑底扫
        let xmp2 = r#"<rdf:RDF><rdf:Description><xap:Label>10.1000/raw-scan</xap:Label></rdf:Description></rdf:RDF>"#;
        assert_eq!(doi_from_xmp(xmp2).as_deref(), Some("10.1000/raw-scan"));
    }
}

