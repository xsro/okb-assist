//! arXiv 元数据服务：arXiv id 归一化 / DOI 生成 / Atom 接口抓取。
//!
//! arXiv 自 2022 年起给每篇论文注册 **DataCite DOI**（`10.48550/arXiv.<id>`），
//! 但这些 DOI **不在 Crossref 注册**，`api.crossref.org/works/10.48550/arXiv.…` 一律 404。
//! 所以「从网络获取元数据」必须按 DOI 前缀分流：
//!
//! | DOI | 数据源 |
//! |---|---|
//! | `10.48550/arXiv.*` | arXiv Atom 接口（本模块） |
//! | 其它 | Crossref（`services/crossref.rs`） |
//!
//! `run_network_override`（`routers/pipeline.rs`）负责这条分流，arXiv 抓取失败时回退 Crossref。
//!
//! 注意 arXiv 接口有自己的礼貌规则：**同一 IP 不要并发猛拉**（官方建议间隔 3 秒），
//! 我们只在「上传一份 arXiv PDF」「手点一次按钮」时各发一次请求，不需要额外的限速器。

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};

use crate::services::pdf_meta::{collapse_spaces, normalize_doi};

/// arXiv DOI 前缀（官方写法是大小写混排的 `arXiv`，比对时忽略大小写）
const ARXIV_DOI_PREFIX: &str = "10.48550/arXiv.";

/// 默认 Atom 查询接口
const DEFAULT_API: &str = "https://export.arxiv.org/api/query";

/// 编译一次、复用多次的正则（⚠ 同一个 `OnceLock` 只能配一个 pattern）
fn re<'a>(cell: &'a OnceLock<regex::Regex>, pattern: &str) -> &'a regex::Regex {
    cell.get_or_init(|| regex::Regex::new(pattern).expect("内置 arXiv 正则应可编译"))
}

static RE_ID_URL: OnceLock<regex::Regex> = OnceLock::new();
static RE_ID_LINE: OnceLock<regex::Regex> = OnceLock::new();
static RE_NEW_ID: OnceLock<regex::Regex> = OnceLock::new();
static RE_OLD_ID: OnceLock<regex::Regex> = OnceLock::new();
static RE_VERSION: OnceLock<regex::Regex> = OnceLock::new();
static RE_FEED_ENTRY: OnceLock<regex::Regex> = OnceLock::new();
static RE_FEED_AUTHORS: OnceLock<regex::Regex> = OnceLock::new();
static RE_FEED_CATEGORY: OnceLock<regex::Regex> = OnceLock::new();
static RE_FEED_PRIMARY: OnceLock<regex::Regex> = OnceLock::new();

// ── id / DOI 互转 ────────────────────────────────────────

/// 去掉版本号后缀（`2612.07609v3` → `2612.07609`）：DOI 里不带版本号
fn strip_version(id: &str) -> String {
    re(&RE_VERSION, r"(?i)v\d+$").replace(id, "").to_string()
}

/// 归一化 arXiv id。
///
/// 接受这些写法（arXiv 自己的 stamp、Info 字典、文件名、用户手填都能直接过）：
/// `2612.07609`、`2612.07609v1`、`arXiv:2612.07609`、`https://arxiv.org/abs/2612.07609v2`、
/// `arxiv.org/pdf/2612.07609.pdf`、老格式 `hep-th/9901001v1` / `math.OC/0601001`。
pub fn normalize_id(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // URL / 前缀（用 `get(..n)` 而不是直接切片：非 ASCII 开头时不能按字节硬切）
    for prefix in [
        "https://arxiv.org/abs/",
        "http://arxiv.org/abs/",
        "https://arxiv.org/pdf/",
        "http://arxiv.org/pdf/",
        "https://www.arxiv.org/abs/",
        "arxiv.org/abs/",
        "arxiv.org/pdf/",
        "www.arxiv.org/abs/",
        "abs/",
        "pdf/",
    ] {
        if s.get(..prefix.len()).map(|p| p.eq_ignore_ascii_case(prefix)).unwrap_or(false) {
            s = &s[prefix.len()..];
            break;
        }
    }
    // `arXiv:` / `arXiv_` / `arXiv-` 这类标记（文件名里很常见）
    if s.get(..5).map(|p| p.eq_ignore_ascii_case("arxiv")).unwrap_or(false) {
        s = &s[5..];
    }
    // 标记后面跟的分隔符（`: _ - 空格`）
    let s = s.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    let s = s.trim();
    // 去掉 `.pdf` 后缀与结尾标点
    let s = s
        .trim_end_matches(|c: char| c == '.' || c == ',' || c == ';' || c == ')')
        .trim();
    let s = s.strip_suffix(".pdf").unwrap_or(s);
    let s = strip_version(s.trim());
    if s.is_empty() {
        return None;
    }
    // 新格式 YYMM.NNNNN（YYMM 的月份必须是 01–12：arXiv 的真实 id 都是这样，
    // 顺便拦掉 `2024.12345` 这类「形似但不是 id」的数字）
    if re(&RE_NEW_ID, r"^\d{2}(?:0[1-9]|1[0-2])\.\d{4,5}$").is_match(&s) {
        return Some(s);
    }
    // 老格式 archive.SC/YYMMNNN（如 math.OC/0601001、hep-th/9901001）
    if re(&RE_OLD_ID, r"(?i)^[a-z][a-z\-]*(\.[a-z][a-z\-]*)?/\d{7}$").is_match(&s) {
        return Some(s);
    }
    None
}

/// 从任意文本里找 arXiv id。
///
/// 只认两种**强信号**，避免把参考文献里提到的别人论文当成本篇：
/// 1. arXiv URL（`arxiv.org/abs/…` / `arxiv.org/pdf/…`）—— Info 字典、注释里的链接；
/// 2. **行首**的 `arXiv:<id>` —— arXiv 生成 PDF 左上角的 stamp（`arXiv:2612.07609v1 [math.OC] …`）。
///
/// 正文里被引用的 `arXiv:xxxx.xxxxx` 一般不在行首，因此不会被误认。
pub fn id_from_text(text: &str) -> Option<String> {
    if let Some(caps) = re(&RE_ID_URL, r"(?i)arxiv\.org/(?:abs|pdf)/([^\s)>\])]+)").captures(text) {
        if let Some(id) = caps.get(1).and_then(|m| normalize_id(m.as_str())) {
            return Some(id);
        }
    }
    for caps in re(&RE_ID_LINE, r"(?im)^\s*arxiv\s*[:/]\s*([A-Za-z0-9.\-/]+)").captures_iter(text) {
        if let Some(id) = caps.get(1).and_then(|m| normalize_id(m.as_str())) {
            return Some(id);
        }
    }
    None
}

/// 从文件名推 arXiv id。
///
/// 只认两种**强信号**：
/// 1. 文件名就是 arXiv 的下载名（`2612.07609v1.pdf` → 精确匹配，不含别的字符）；
/// 2. 文件名里带 `arxiv`（`arXiv-2612.07609.pdf`、`arXiv_2612.07609v2.pdf`）。
///
/// 别的 `2024.12345.pdf` 这种「看起来像」的名字不猜 —— 猜错就会挂上别人的 DOI。
pub fn id_from_filename(name: &str) -> Option<String> {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let stem = base
        .strip_suffix(".pdf")
        .or_else(|| base.strip_suffix(".PDF"))
        .unwrap_or(base);
    if let Some(id) = normalize_id(stem) {
        // `2612.07609v1` / `math.OC/0601001` 这类「整串就是 id」
        if re(&RE_NEW_ID, r"^\d{2}(?:0[1-9]|1[0-2])\.\d{4,5}$").is_match(&id)
            || re(&RE_OLD_ID, r"(?i)^[a-z][a-z\-]*(\.[a-z][a-z\-]*)?/\d{7}$").is_match(&id)
        {
            return Some(id);
        }
    }
    if stem.to_lowercase().contains("arxiv") {
        let cleaned = stem
            .replace("arXiv", " ")
            .replace("arxiv", " ")
            .replace("ARXIV", " ");
        for token in cleaned.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '/' || c == '-')) {
            if let Some(id) = normalize_id(token) {
                return Some(id);
            }
        }
    }
    None
}

/// arXiv id → DOI（`10.48550/arXiv.2612.07609`），版本号会被丢掉
pub fn doi_of(id: &str) -> Option<String> {
    normalize_id(id).map(|id| format!("{}{}", ARXIV_DOI_PREFIX, id))
}

/// DOI → arXiv id；只认 `10.48550/arXiv.*`（大小写不敏感）
pub fn id_from_doi(doi: &str) -> Option<String> {
    let normalized = normalize_doi(doi)?;
    let prefix_len = ARXIV_DOI_PREFIX.len();
    if !normalized.get(..prefix_len)?.eq_ignore_ascii_case(ARXIV_DOI_PREFIX) {
        return None;
    }
    normalize_id(&normalized[prefix_len..])
}

/// 源码下载保留显式版本；书目 DOI 与去重仍沿用无版本 ID。
pub fn source_id(raw: &str) -> Option<String> {
    let raw = raw.trim().split(['?', '#']).next()?.trim_end_matches('/');
    let mut id = normalize_id(raw).or_else(|| id_from_doi(raw))?;
    let stem = raw.strip_suffix(".pdf").unwrap_or(raw);
    if let Some(m) = re(&RE_VERSION, r"(?i)v\d+$").find(stem) {
        let version = m.as_str()[1..].parse::<u32>().ok()?;
        if version == 0 { return None; }
        id.push_str(&format!("v{version}"));
    }
    id.is_ascii().then_some(id)
}

/// 这个 DOI 是否由 arXiv 注册（`10.48550/arXiv.*`）
pub fn is_arxiv_doi(doi: &str) -> bool {
    id_from_doi(doi).is_some()
}

// ── Atom 接口 ───────────────────────────────────────────

pub struct ArxivClient {
    api: String,
    http: reqwest::Client,
}

impl ArxivClient {
    pub fn new(api: Option<&str>) -> Self {
        Self {
            api: api.unwrap_or(DEFAULT_API).to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
        }
    }

    /// 按 arXiv id 抓取一条记录。返回 `{"raw": <要落盘的记录>, "parsed": <扁平元数据>}`，
    /// 形状与 `CrossrefClient::lookup_by_doi` 一致，调用方无需区分数据源。
    ///
    /// arXiv 对「短时间连续请求」会回 429（官方建议间隔 3 秒），所以**遇到 429/5xx 等 3 秒重试一次**；
    /// 仍失败就返回 None，由调用方回退 Crossref。
    pub async fn lookup_by_id(&self, id: &str) -> Option<Value> {
        let id = normalize_id(id)?;
        let mut xml = None;
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let resp = match self
                .http
                .get(&self.api)
                .query(&[("id_list", id.as_str()), ("max_results", "1")])
                .header("User-Agent", "okb-assist/1.0")
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("arXiv 接口请求失败（{}）: {}", id, e);
                    continue;
                }
            };
            let status = resp.status();
            if status.is_success() {
                xml = resp.text().await.ok();
                break;
            }
            tracing::warn!("arXiv 接口返回 {}（{}）", status, id);
            if !(status.as_u16() == 429 || status.is_server_error()) {
                return None;
            }
        }
        parse_feed(&xml?, &id)
    }
}

/// 解析 Atom feed，取第一条 entry。
///
/// 落盘的 `raw.message` 是**按 Crossref `message` 形状拼的**（title/author/DOI/issued/…）：
/// 这样 `parse_crossref_item`、引用条目生成（`CitationRecord::from_crossref`）、详情页的
/// 卷/期/页展示全都不用改；arXiv 独有的字段（journal_ref / comment / categories）挂在
/// `raw.atom` 与 `message` 的 `arxiv_*` 键上，原始值不会丢。
pub fn parse_feed(xml: &str, requested_id: &str) -> Option<Value> {
    let entry = re(&RE_FEED_ENTRY, r"(?s)<entry>(.*?)</entry>").captures(xml)?;
    let entry = entry.get(1)?.as_str();

    let title = feed_tag(entry, "title")?;
    let summary = feed_tag(entry, "summary").unwrap_or_default();
    let published = feed_tag(entry, "published").unwrap_or_default();
    let updated = feed_tag(entry, "updated").unwrap_or_default();
    let journal_ref = feed_tag(entry, "arxiv:journal_ref");
    let published_doi = feed_tag(entry, "arxiv:doi");
    let comment = feed_tag(entry, "arxiv:comment");
    let primary = re(&RE_FEED_PRIMARY, r#"<arxiv:primary_category[^>]*term="([^"]+)""#)
        .captures(entry)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let categories: Vec<String> = re(&RE_FEED_CATEGORY, r#"<category[^>]*term="([^"]+)""#)
        .captures_iter(entry)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();

    let names: Vec<String> = re(&RE_FEED_AUTHORS, r"(?s)<author>\s*<name>(.*?)</name>")
        .captures_iter(entry)
        .filter_map(|c| c.get(1).map(|m| xml_unescape(&collapse_spaces(m.as_str()))))
        .filter(|n| !n.is_empty())
        .collect();

    // entry 自己的 id（带版本号），缺失时退回请求的那个
    let entry_id = feed_tag(entry, "id");
    let id = entry_id
        .as_deref()
        .and_then(normalize_id)
        .or_else(|| normalize_id(requested_id))?;
    let doi = doi_of(&id)?;

    let (year, month) = split_date(&published);
    let authors: Vec<Value> = names.iter().map(|n| author_json(n)).collect();

    let mut message = json!({
        "title": [title.clone()],
        "author": authors,
        "DOI": doi,
        // Crossref 的「预印本」类型；`doc_type::normalize` 会归一到 `preprint`
        "type": "posted-content",
        "publisher": "arXiv",
        "container-title": ["arXiv"],
        "issued": {"date-parts": [if month > 0 { json!([year, month]) } else { json!([year]) }]},
        "abstract": summary,
        "subject": categories,
        "language": "en",
        "URL": format!("https://arxiv.org/abs/{}", id),
        "arxiv_id": id,
        "arxiv_version": entry_id.clone(),
        "arxiv_published_doi": published_doi,
        "arxiv_journal_ref": journal_ref,
        "arxiv_comment": comment,
        "arxiv_primary_category": primary,
        "arxiv_updated": updated,
    });
    if let Value::Object(ref mut map) = message {
        // 空值不留在 message 里，避免下游把 null 当「有值但为空」
        map.retain(|_, v| !v.is_null());
    }

    let parsed = crate::services::crossref::parse_crossref_item(&message)?;
    Some(json!({
        "raw": {
            "source": "arxiv",
            "arxiv_id": id,
            "message": message,
        },
        "parsed": parsed,
    }))
}

/// 取 `<tag>` 的文本（先摊平空白再去 XML 实体），空串返回 None。
///
/// 手写扫描而不是正则：标签名是动态的，重复用同一个 `OnceLock` 会被第一个标签占死。
fn feed_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{}", tag);
    let close = format!("</{}>", tag);
    let start = block.find(&open)?;
    let gt = block[start..].find('>')? + start;
    let body_start = gt + 1;
    let end = block[body_start..].find(&close)? + body_start;
    let text = xml_unescape(&collapse_spaces(&block[body_start..end]));
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// XML 实体还原（arXiv 的标题/摘要里 `&amp;` 很常见）
fn xml_unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// `2026-12-04T15:01:57Z` → `(2026, 12)`
fn split_date(iso: &str) -> (i64, i64) {
    use chrono::Datelike;
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(dt) => (dt.year() as i64, dt.month() as i64),
        Err(_) => {
            let year = iso.get(0..4).and_then(|s| s.parse::<i64>().ok());
            let month = iso.get(5..7).and_then(|s| s.parse::<i64>().ok());
            (year.unwrap_or(0), month.unwrap_or(0))
        }
    }
}

/// `Sonja Wogrin` → `{"given": "Sonja", "family": "Wogrin"}`（Crossref 形状）
fn author_json(name: &str) -> Value {
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() <= 1 {
        json!({ "name": name })
    } else {
        let family = parts[parts.len() - 1];
        let given = parts[..parts.len() - 1].join(" ");
        json!({ "given": given, "family": family })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_id_accepts_common_forms() {
        for raw in [
            "2612.07609",
            "2612.07609v1",
            "arXiv:2612.07609v3",
            "https://arxiv.org/abs/2612.07609v2",
            "http://arxiv.org/pdf/2612.07609.pdf",
            "arxiv.org/abs/2612.07609",
            "hep-th/9901001v1",
            "math.OC/0601001",
        ] {
            assert_eq!(normalize_id(raw).as_deref().is_some(), true, "{} 应能识别", raw);
        }
        assert_eq!(normalize_id("2612.07609v1").as_deref(), Some("2612.07609"));
        assert_eq!(normalize_id("https://arxiv.org/abs/2612.07609v2").as_deref(), Some("2612.07609"));
        assert_eq!(normalize_id("hep-th/9901001v1").as_deref(), Some("hep-th/9901001"));
        // 无关文本不能被当 id
        assert_eq!(normalize_id("10.1016/j.automatica.2016.11.006"), None);
        assert_eq!(normalize_id("2024"), None);
    }

    #[test]
    fn id_from_filename_only_trusts_arxiv_names() {
        assert_eq!(id_from_filename("2612.07609v1.pdf").as_deref(), Some("2612.07609"));
        assert_eq!(id_from_filename("arXiv-2612.07609.pdf").as_deref(), Some("2612.07609"));
        assert_eq!(id_from_filename("arXiv_2612.07609v2.pdf").as_deref(), Some("2612.07609"));
        // `YYMM.NNNNN` 整串就是 arXiv 下载名（月份合法）时可信
        assert_eq!(id_from_filename("2401.12345.pdf").as_deref(), Some("2401.12345"));
        // 月份非法 / 普通论文文件名不能猜成 arXiv
        assert_eq!(id_from_filename("2024.12345.pdf"), None);
        assert_eq!(id_from_filename("my_paper_2024.pdf"), None);
    }

    #[test]
    fn id_from_text_ignores_reference_mentions() {
        // Info 字典 dump / 页面里的 arXiv 链接
        let info = "DOI https://doi.org/10.48550/arXiv.2612.07609\narXivID https://arxiv.org/abs/2612.07609v1\n";
        assert_eq!(id_from_text(info).as_deref(), Some("2612.07609"));
        // 左上角 stamp（行首）
        let stamp = "arXiv:2612.07609v1 [math.OC] 4 Dec 2026\nNecessary and Sufficient Conditions\n";
        assert_eq!(id_from_text(stamp).as_deref(), Some("2612.07609"));
        // 正文/参考文献里提到的别人的 arXiv id（不在行首）不算
        let body = "As shown in [12] J. Smith, arXiv:2312.07609v2, the bound holds.\n";
        assert_eq!(id_from_text(body), None);
    }

    #[test]
    fn doi_round_trip() {
        let doi = doi_of("2612.07609").unwrap();
        assert_eq!(doi, "10.48550/arXiv.2612.07609");
        assert_eq!(id_from_doi(&doi).as_deref(), Some("2612.07609"));
        assert_eq!(id_from_doi("https://doi.org/10.48550/arXiv.2612.07609v2").as_deref(), Some("2612.07609"));
        assert!(is_arxiv_doi("10.48550/arXiv.2612.07609"));
        assert!(!is_arxiv_doi("10.1016/j.automatica.2016.11.006"));
    }

    const FEED: &str = r#"<?xml version='1.0' encoding='UTF-8'?>
<feed xmlns:arxiv="http://arxiv.org/schemas/atom" xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/2612.07609v1</id>
    <title>Necessary &amp; Sufficient Conditions
      for Exact Time Series Aggregation</title>
    <updated>2026-12-04T15:01:57Z</updated>
    <summary>A fundamental challenge of time series aggregation is
      reducing computational complexity.</summary>
    <category term="math.OC" scheme="http://arxiv.org/schemas/atom"/>
    <category term="eess.SY" scheme="http://arxiv.org/schemas/atom"/>
    <published>2026-12-04T15:01:57Z</published>
    <arxiv:comment>3 pages, 2 figures</arxiv:comment>
    <arxiv:primary_category term="math.OC"/>
    <author><name>Sonja Wogrin</name></author>
    <author><name>Luca Santosuosso</name></author>
  </entry>
</feed>"#;

    #[test]
    fn parse_feed_builds_crossref_shaped_record() {
        let result = parse_feed(FEED, "2612.07609").expect("应能解析");
        let parsed = &result["parsed"];
        assert_eq!(
            parsed["title"].as_str(),
            Some("Necessary & Sufficient Conditions for Exact Time Series Aggregation")
        );
        assert_eq!(parsed["doi"].as_str(), Some("10.48550/arXiv.2612.07609"));
        assert_eq!(parsed["doc_type"].as_str(), Some("preprint"));
        assert_eq!(parsed["source"].as_str(), Some("arXiv"));
        assert_eq!(parsed["journal"].as_str(), Some("arXiv"));
        assert_eq!(parsed["year"].as_i64(), Some(2026));
        assert_eq!(parsed["language"].as_str(), Some("en"));
        let authors: Vec<&str> = parsed["authors"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(authors, vec!["Sonja Wogrin", "Luca Santosuosso"]);
        assert!(parsed["abstract"].as_str().unwrap().starts_with("A fundamental challenge"));

        // 落盘记录：Crossref 形状的 message + arXiv 独有字段
        assert_eq!(result["raw"]["source"].as_str(), Some("arxiv"));
        assert_eq!(result["raw"]["message"]["type"].as_str(), Some("posted-content"));
        assert_eq!(result["raw"]["message"]["arxiv_id"].as_str(), Some("2612.07609"));
        assert_eq!(result["raw"]["message"]["arxiv_comment"].as_str(), Some("3 pages, 2 figures"));
        assert_eq!(
            result["raw"]["message"]["issued"]["date-parts"][0][1].as_i64(),
            Some(12)
        );
    }

    #[test]
    fn arxiv_record_renders_citation() {
        // arXiv 记录按 Crossref 形状拼 `message`，引用条目生成不用改代码就能用
        let result = parse_feed(FEED, "2612.07609").unwrap();
        let message = &result["raw"]["message"];
        let record = crate::services::citation::CitationRecord::from_crossref(message, "arxiv");
        assert_eq!(record.doi, "10.48550/arXiv.2612.07609");
        assert_eq!(record.year, Some(2026));
        assert_eq!(record.authors.len(), 2);
        let bibtex = crate::services::citation::render(&record, "bibtex");
        assert!(bibtex.contains("10.48550/arXiv.2612.07609"), "{}", bibtex);
        assert!(bibtex.contains("Necessary"), "{}", bibtex);
        let gbt = crate::services::citation::render(&record, "gbt7714");
        assert!(gbt.contains("arXiv"), "{}", gbt);
    }

    #[test]
    fn parse_feed_returns_none_without_entry() {
        // arXiv 对不存在的 id 回 200 + 空集合
        let empty = r#"<?xml version='1.0'?><feed xmlns="http://www.w3.org/2005/Atom"></feed>"#;
        assert!(parse_feed(empty, "2612.99999").is_none());
        // 完全不是 XML
        assert!(parse_feed("<html>502</html>", "2612.07609").is_none());
    }

}
