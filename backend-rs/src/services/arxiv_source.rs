//! arXiv 源码快照：只做静态分析，不执行论文里的命令。清单最后发布，失败保留原快照。
use super::{fetch, tex_archive, tex_clean};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::sync::{Mutex, RwLock};

// 读者不会跨代读取；删除持写锁直到数据库删行，避免最小空号复用串文献。
static LOCKS: [RwLock<()>; 128] = [const { RwLock::const_new(()) }; 128];
pub fn lock(id: i64) -> &'static RwLock<()> {
    &LOCKS[id as usize % LOCKS.len()]
}
static NEXT_DOWNLOAD: Mutex<Option<tokio::time::Instant>> = Mutex::const_new(None);

#[derive(Deserialize, Serialize)]
pub struct Manifest {
    pub arxiv_id: String,
    pub main_file: String,
    pub files: Vec<String>,
    pub warnings: Vec<String>,
    generated_at: String,
    /// 下载包原始哈希，转换 ZIP 后仍保留以供溯源。
    source_sha256: String,
    /// 旧版清单没有该字段，仍从 files/ 读取，下次重建时迁移。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zip_sha256: Option<String>,
    generation: String,
}
impl Manifest {
    fn dir(&self, root: &Path) -> Result<PathBuf> {
        let id = uuid::Uuid::parse_str(&self.generation)?;
        Ok(root.join(format!("tex-{id}")))
    }
}

pub async fn manifest(root: &Path) -> Result<Option<Manifest>> {
    match tokio::fs::read(root.join("tex-manifest.json")).await {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        data => Ok(Some(serde_json::from_slice(&data?)?)),
    }
}

pub async fn remove(root: &Path) -> Result<()> {
    if let Some(m) = manifest(root).await? {
        match tokio::fs::remove_dir_all(m.dir(root)?).await {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        tokio::fs::remove_file(root.join("tex-manifest.json")).await?;
    }
    Ok(())
}

async fn download(id: &str, archive: &Path) -> Result<()> {
    let mut next = NEXT_DOWNLOAD.lock().await;
    if let Some(at) = *next {
        tokio::time::sleep_until(at).await;
    }
    *next = Some(tokio::time::Instant::now() + Duration::from_secs(3));
    let url = format!("https://arxiv.org/src/{id}");
    let policy = fetch::DownloadPolicy {
        max_bytes: Some(100 * 1024 * 1024),
        stall_timeout_secs: 60,
        attempts: 2,
        ..Default::default()
    };
    fetch::download_to_file(
        &fetch::stream_client(),
        &url,
        archive,
        &[(
            "User-Agent",
            format!(
                "OKB-Assist/{} (arXiv source reader)",
                env!("CARGO_PKG_VERSION")
            ),
        )],
        policy,
        "arXiv 源码",
    )
    .await?;
    Ok(())
}

pub async fn prepare(root: PathBuf, id: String, rebuild: bool) -> Result<Manifest> {
    let old = manifest(&root).await?;
    tokio::fs::create_dir_all(&root).await?;
    let stage = tempfile::Builder::new().prefix(".tex-").tempdir_in(&root)?;
    let local = if rebuild {
        let previous = old.as_ref().context("没有可重建的本地源码包")?;
        ensure!(previous.arxiv_id == id, "本地源码与请求的 arXiv ID 不一致");
        Some(previous)
    } else {
        None
    };
    let verified_zip = local.and_then(|m| m.zip_sha256.clone());
    let name = if verified_zip.is_some() {
        "source.zip"
    } else {
        "source.bin"
    };
    let archive = stage.path().join(name);
    if let Some(previous) = local {
        tokio::fs::copy(previous.dir(&root)?.join(name), &archive).await?;
    } else {
        download(&id, &archive).await?;
    }
    let hash =
        crate::utils::calculate_file_hash_async(archive.to_string_lossy().into_owned()).await?;
    let source_sha256 = if let Some(previous) = local {
        ensure!(
            verified_zip.as_ref().unwrap_or(&previous.source_sha256) == &hash,
            "本地源码包校验失败"
        );
        previous.source_sha256.clone()
    } else {
        hash
    };
    // 阻塞任务只写临时目录；即使请求被取消也不会在后台发布。
    let (stage, m, pointer) = tokio::task::spawn_blocking(move || -> Result<_> {
        let m = build(stage.path(), id, source_sha256, verified_zip)?;
        let mut pointer =
            tempfile::NamedTempFile::new_in(stage.path().parent().context("无效暂存路径")?)?;
        std::io::Write::write_all(&mut pointer, &serde_json::to_vec_pretty(&m)?)?;
        Ok((stage, m, pointer))
    })
    .await??;
    let dest = m.dir(&root)?;
    // 两次同盘重命名之间不让出执行权，避免请求取消后异步任务仍切换清单。
    fs::rename(stage.path(), &dest)?;
    if let Err(e) = pointer.persist(root.join("tex-manifest.json")) {
        let _ = tokio::fs::remove_dir_all(dest).await;
        return Err(e.into());
    }
    if let Some(previous) = old {
        if let Ok(path) = previous.dir(&root) {
            if let Err(e) = tokio::fs::remove_dir_all(path).await {
                tracing::warn!("清理旧 TeX 快照失败: {e}");
            }
        }
    }
    Ok(m)
}

fn build(
    dir: &Path,
    arxiv_id: String,
    source_sha256: String,
    verified_zip: Option<String>,
) -> Result<Manifest> {
    let zip = dir.join("source.zip");
    let (files, zip_sha256) = if let Some(hash) = verified_zip {
        (tex_archive::read_texts(&zip, false)?, hash)
    } else {
        let raw = dir.join("source.bin");
        let files = tex_archive::convert(&raw, &zip)?;
        let hash = crate::utils::calculate_file_hash(&zip.to_string_lossy())?;
        fs::remove_file(raw)?;
        (files, hash)
    };
    let output = tex_clean::clean(&files).map_err(anyhow::Error::msg)?;
    fs::write(dir.join("clean.tex"), output.text)?;
    fs::write(
        dir.join("macros.json"),
        serde_json::to_vec_pretty(&output.macros)?,
    )?;
    // 数组每项单独占一行，和 clean.tex 使用相同分页偏移，不把整份映射塞进 AI 上下文。
    use std::io::Write;
    let mut map = std::io::BufWriter::new(fs::File::create(dir.join("sourcemap.json"))?);
    map.write_all(b"[")?;
    for (i, row) in output
        .sourcemap
        .as_array()
        .context("行号映射格式异常")?
        .iter()
        .enumerate()
    {
        if i > 0 {
            map.write_all(b",\n")?;
        }
        serde_json::to_writer(&mut map, row)?;
    }
    map.write_all(b"]")?;
    map.flush()?;
    Ok(Manifest {
        arxiv_id,
        main_file: output.main_file,
        files: files.into_keys().collect(),
        warnings: output.warnings,
        generated_at: crate::utils::now_iso(),
        source_sha256,
        zip_sha256: Some(zip_sha256),
        generation: uuid::Uuid::new_v4().to_string(),
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ReadOptions {
    pub path: Option<String>,
    pub line_start: usize,
    pub line_count: Option<usize>,
    pub query: Option<String>,
    pub artifact: Option<String>,
}

/// 只允许清单里的文本文件及指定产物；搜索采用字面量，不执行正则。
pub fn read(root: &Path, m: &Manifest, opts: ReadOptions) -> Result<Value> {
    let dir = m.dir(root)?;
    let file = match opts.path.as_deref() {
        Some(name) => {
            ensure!(
                m.files.iter().any(|p| p == name)
                    && !name.contains('\\')
                    && Path::new(name)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_))),
                "源码路径不在清单中"
            );
            if m.zip_sha256.is_some() {
                dir.join("source.zip")
            } else {
                dir.join("files").join(name)
            }
        }
        None => match opts.artifact.as_deref().unwrap_or("clean") {
            "clean" => dir.join("clean.tex"),
            "macros" => dir.join("macros.json"),
            "sourcemap" => dir.join("sourcemap.json"),
            _ => anyhow::bail!("未知产物"),
        },
    };
    ensure!(
        file.canonicalize()?.starts_with(dir.canonicalize()?),
        "源码路径越界"
    );
    let file = fs::File::open(file)?;
    if let Some(name) = opts.path.as_deref().filter(|_| m.zip_sha256.is_some()) {
        return tex_archive::with_text(file, name, |stream| read_lines(stream, &opts));
    }
    read_lines(file, &opts)
}

fn read_lines(stream: impl std::io::Read, opts: &ReadOptions) -> Result<Value> {
    use std::io::BufRead;
    let count = opts.line_count.unwrap_or(200).clamp(1, 2000);
    if let Some(q) = &opts.query {
        ensure!(!q.is_empty() && q.len() <= 512, "搜索词长度须为 1–512 字节");
    }
    let mut reader = std::io::BufReader::new(stream);
    let mut buf = Vec::new();
    let mut total = 0;
    let mut matches = Vec::new();
    let mut content = String::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = total;
        total += 1;
        if line < opts.line_start {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let s = text.trim_end_matches(['\r', '\n']);
        if let Some(q) = &opts.query {
            if matches.len() < count.min(100) {
                if let Some(pos) = s.find(q) {
                    let start = s[..pos].char_indices().rev().nth(199).map_or(0, |(i, _)| i);
                    matches.push(json!({"line":line,"text":s[start..].chars().take(1000).collect::<String>()}));
                }
            }
        } else if line - opts.line_start < count {
            if line != opts.line_start {
                content.push('\n');
            }
            content.push_str(s);
        }
    }
    if opts.query.is_some() {
        Ok(json!({"matches":matches,"total_lines":total}))
    } else {
        Ok(json!({"content":content,"total_lines":total,"line_start":opts.line_start}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::arxiv::source_id;

    #[test]
    fn source_ids_preserve_explicit_version() {
        assert_eq!(
            source_id("https://arxiv.org/pdf/2301.12345v2.pdf?download=1").as_deref(),
            Some("2301.12345v2")
        );
        assert_eq!(
            source_id("10.48550/arXiv.2301.12345").as_deref(),
            Some("2301.12345")
        );
        assert_eq!(
            source_id("hep-th/9901001v3").as_deref(),
            Some("hep-th/9901001v3")
        );
        assert!(source_id("https://example.org/test").is_none());
        assert!(source_id("2301.12345v0").is_none());
    }

    #[tokio::test]
    async fn local_rebuild_read_and_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let id = "2301.12345v2".to_string();
        let stage = tempfile::tempdir_in(root)?;
        let archive = stage.path().join("source.bin");
        fs::write(&archive, "% comment\n\\section{Intro}\nProof\n")?;
        let hash =
            crate::utils::calculate_file_hash_async(archive.to_string_lossy().into_owned()).await?;
        fs::create_dir(stage.path().join("files"))?;
        fs::copy(&archive, stage.path().join("files/main.tex"))?;
        let old: Manifest = serde_json::from_value(json!({
            "arxiv_id":id, "source_sha256":hash, "generation":uuid::Uuid::new_v4().to_string(),
            "files":["main.tex"], "main_file":"main.tex", "warnings":[], "generated_at":""
        }))?;
        fs::rename(stage.path(), old.dir(root)?)?;
        fs::write(root.join("tex-manifest.json"), serde_json::to_vec(&old)?)?;
        let raw = json!({"path":"main.tex","query":"Proof"});
        let expected = read(root, &old, serde_json::from_value(raw.clone())?)?;
        let migrated = prepare(root.into(), id.clone(), true).await?;
        assert!(!old.dir(root)?.exists());
        let dir = migrated.dir(root)?;
        assert!(dir.join("source.zip").is_file());
        assert!(!dir.join("files").exists() && !dir.join("source.bin").exists());
        assert_eq!(
            read(root, &migrated, serde_json::from_value(raw)?)?,
            expected
        );
        let m = prepare(root.into(), id.clone(), true).await?;
        assert_eq!(m.source_sha256, hash);
        assert_eq!(m.zip_sha256, migrated.zip_sha256);
        assert!(m.zip_sha256.is_some());
        let page = |args| read(root, &m, serde_json::from_value(args).unwrap());
        assert_eq!(page(json!({"line_start":1}))?["content"], "Proof");
        assert_eq!(
            page(json!({"path":"main.tex","line_count":1}))?["content"],
            "% comment"
        );
        assert_eq!(page(json!({"query":"Proof"}))?["matches"][0]["line"], 1);
        assert_eq!(page(json!({"artifact":"sourcemap"}))?["total_lines"], 2);
        assert!(page(json!({"path":"../source.bin"})).is_err());
        fs::write(m.dir(root)?.join("source.zip"), "broken")?;
        assert!(prepare(root.into(), id, true).await.is_err());
        assert_eq!(manifest(root).await?.unwrap().generation, m.generation);
        remove(root).await?;
        assert!(manifest(root).await?.is_none());
        assert!(!m.dir(root)?.exists());
        Ok(())
    }
}
