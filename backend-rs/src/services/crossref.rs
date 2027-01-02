//! Crossref 元数据获取服务。

use serde_json::{json, Value};

pub struct CrossrefClient {
    base_url: String,
    mailto: String,
    http: reqwest::Client,
}

impl CrossrefClient {
    pub fn new(base_url: Option<&str>, mailto: Option<&str>) -> Self {
        Self {
            base_url: base_url.unwrap_or("https://api.crossref.org/works").to_string(),
            mailto: mailto.unwrap_or("okb-assist@example.com").to_string(),
            http: reqwest::Client::new(),
        }
    }

    fn user_agent(&self) -> String {
        format!("okb-assist/1.0 (mailto:{})", self.mailto)
    }

    /// 按 DOI 查询
    pub async fn lookup_by_doi(&self, doi: &str) -> Option<Value> {
        let normalized = normalize_doi(doi)?;
        let url = format!("{}/{}", self.base_url, normalized);
        let resp = self.http.get(&url)
            .query(&[("mailto", &self.mailto)])
            .header("User-Agent", self.user_agent())
            .send().await
            .ok()?;

        if resp.status() == 404 {
            return None;
        }
        if !resp.status().is_success() {
            return None;
        }

        let data: Value = resp.json().await.ok()?;
        let parsed = parse_crossref_item(&data["message"])?;
        Some(serde_json::json!({
            "raw": data,
            "parsed": parsed,
        }))
    }

    /// 按题名查询
    pub async fn lookup_by_title(&self, title: &str) -> Option<Value> {
        let resp = self.http.get(&self.base_url)
            .query(&[
                ("query.bibliographic", title),
                ("rows", "1"),
                ("mailto", &self.mailto),
            ])
            .header("User-Agent", self.user_agent())
            .send().await
            .ok()?;

        if !resp.status().is_success() {
            return None;
        }

        let data: Value = resp.json().await.ok()?;
        let items = data["message"]["items"].as_array()?;
        let item = items.first()?;
        let parsed = parse_crossref_item(item)?;
        Some(serde_json::json!({
            "raw": data,
            "parsed": parsed,
        }))
    }
}

/// 规范化 DOI
pub fn normalize_doi(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut s = s.to_string();
    for prefix in &[
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
    ] {
        if s.to_lowercase().starts_with(prefix) {
            s = s[prefix.len()..].trim().to_string();
            break;
        }
    }
    s = s.trim_end_matches(|c: char| c == '.' || c == ',' || c == ';' || c == ')').to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 去除 HTML 标记
pub(crate) fn strip_markup(text: &str) -> String {
    use regex::Regex;
    if !text.contains(['<', '&']) {
        return text.trim().to_string();
    }
    let t = Regex::new(r"<tex-math[^>]*>(.*?)</tex-math>")
        .unwrap().replace_all(text, " $1 ");
    let t = Regex::new(r"<mml:math[^>]*>(.*?)</mml:math>")
        .unwrap().replace_all(&t, " $1 ");
    let t = Regex::new(r"<[^>]+>").unwrap().replace_all(&t, "");
    let t = t.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
    t.replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ")
        .trim().to_string()
}

/// 从 Crossref item 解析作者
fn crossref_authors(item: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(authors) = item["author"].as_array() {
        for a in authors {
            if let Some(name) = a["name"].as_str() {
                out.push(name.to_string());
            } else {
                let given = a["given"].as_str().unwrap_or("").trim();
                let family = a["family"].as_str().unwrap_or("").trim();
                if !given.is_empty() && !family.is_empty() {
                    out.push(format!("{} {}", given, family));
                } else if !family.is_empty() {
                    out.push(family.to_string());
                } else if !given.is_empty() {
                    out.push(given.to_string());
                }
            }
        }
    }
    out
}

/// 从 Crossref 日期中保留原始精度，不把仅有年份的出版日期补成 1 月 1 日。
fn date_text(value: &Value) -> Option<String> {
    let parts = value.get("date-parts")?.get(0)?.as_array()?;
    let year = parts.first()?.as_i64().filter(|y| (1000..=2200).contains(y))?;
    let mut result = year.to_string();
    for (v, max) in parts.iter().skip(1).zip([12, 31]) {
        let Some(n) = v.as_i64().filter(|n| (1..=max).contains(n)) else { break };
        result.push_str(&format!("-{n:02}"));
    }
    Some(result)
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn creators(value: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for person in value.as_array().into_iter().flatten() {
        let mut creator = json!({});
        for key in ["family", "given", "name"] {
            if let Some(s) = text(&person[key]) {
                creator[key] = json!(s);
            }
        }
        if creator == json!({}) {
            continue;
        }
        if let Some(id) = text(&person["ORCID"]) {
            creator["orcid"] = json!(id.trim_start_matches("https://orcid.org/")
                .trim_start_matches("http://orcid.org/"));
        }
        let affiliations: Vec<_> = person["affiliation"].as_array().into_iter().flatten()
            .filter_map(|a| text(&a["name"])).collect();
        if !affiliations.is_empty() {
            creator["affiliations"] = json!(affiliations);
        }
        out.push(creator);
    }
    out
}

/// 提取网络记录中的标准扩展字段。题名检索的 message 是结果页，取与 parsed 相同的第一条。
/// 不返回空值，避免补充信息时清掉已有的本地数据。
pub fn metadata_extra(message: &Value) -> Value {
    let m = message.pointer("/items/0").unwrap_or(message);
    let mut extra = json!({});
    for (key, field) in [
        ("publisher", "publisher"), ("publisher_place", "publisher-location"),
        ("volume", "volume"), ("issue", "issue"), ("pages", "page"),
        ("article_number", "article-number"), ("edition", "edition-number"),
        ("arxiv_id", "arxiv_id"),
    ] {
        if let Some(s) = text(&m[field]) {
            extra[key] = json!(s);
        } else if m[field].is_number() {
            extra[key] = json!(m[field].to_string());
        }
    }
    if extra.get("arxiv_id").is_some() {
        extra["repository"] = json!("arXiv");
        // arXiv Atom 的版本字段是完整的 entry URL，例如 …/abs/2501.12345v3。
        if let Some((_, version)) = text(&m["arxiv_version"]).and_then(|s| s.rsplit_once('v')) {
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) {
                extra["version"] = json!(format!("v{version}"));
            }
        }
        let categories: Vec<_> = m["subject"].as_array().into_iter().flatten().filter_map(text).collect();
        if !categories.is_empty() {
            extra["categories"] = json!(categories);
        }
    }
    if let Some(issued) = ["issued", "published", "published-print", "published-online"]
        .iter().find_map(|key| date_text(&m[*key])) {
        extra["published"] = json!(issued);
    }
    for (key, field) in [("authors", "author"), ("editors", "editor")] {
        let people = creators(&m[field]);
        if !people.is_empty() {
            extra[key] = Value::Array(people);
        }
    }
    for (key, field) in [("issn", "ISSN"), ("isbn", "ISBN")] {
        let values: Vec<_> = m[field].as_array().into_iter().flatten().filter_map(text)
            .chain(text(&m[field])).collect();
        if !values.is_empty() {
            extra[key] = json!(values);
        }
    }
    for field in ["name", "acronym", "location"] {
        if let Some(s) = text(&m["event"][field]) {
            extra["event"][field] = json!(s);
        }
    }
    for (key, field) in [("start_date", "start"), ("end_date", "end")] {
        if let Some(date) = date_text(&m["event"][field]) {
            extra["event"][key] = json!(date);
        }
    }
    extra
}

/// 映射 Crossref 类型到文档类型
///
/// **返回值必须是 `services::doc_type::normalize` 认的标准名**：这里以前返回
/// `journal` / `conference` / `dataset` / `other`，直接落库后又成了 `type_counts` 里的碎片
/// （`journal` 80 条、`conference` 269 条都是这么来的）。现在统一过一遍归一化。
fn doc_type_map(crossref_type: &str) -> String {
    crate::services::doc_type::normalize(crossref_type)
}

/// 解析 Crossref 条目（供 Crossref 记录展示与引用生成复用）
pub(crate) fn parse_crossref_item(message: &Value) -> Option<Value> {
    let raw_title = message.get("title");
    let title = if let Some(arr) = raw_title.and_then(|v| v.as_array()) {
        strip_markup(arr.first().and_then(|v| v.as_str()).unwrap_or(""))
    } else {
        strip_markup(raw_title.and_then(|v| v.as_str()).unwrap_or(""))
    };

    let authors = crossref_authors(message);
    let doi = normalize_doi(message["DOI"].as_str().unwrap_or(""));

    let year = message["issued"]["date-parts"].as_array()
        .and_then(|parts| parts.first())
        .and_then(|first_part| first_part.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_i64());

    let source = text(&message["publisher"]).unwrap_or_default();

    let journal = match message.get("container-title") {
        Some(v) if v.is_array() => v.as_array().unwrap()
            .first().and_then(|v| v.as_str()).unwrap_or("").to_string(),
        Some(v) => v.as_str().unwrap_or("").to_string(),
        None => String::new(),
    };

    let keywords = message.get("subject").and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>());

    let abstract_text = strip_markup(message["abstract"].as_str().unwrap_or(""));
    let doc_type = doc_type_map(message["type"].as_str().unwrap_or(""));
    let language = message["language"].as_str().map(String::from);

    // URL：Crossref 的 `URL`（通常是 doi.org）、`resource.primary.URL`（出版商页面）
    // 以及 `link[].URL`（全文/TDM 链接）都收集，去重后每行一个存入 `documents.url`
    let mut urls: Vec<String> = Vec::new();
    let mut push_url = |raw: Option<&str>| {
        if let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            if !urls.iter().any(|u| u == value) {
                urls.push(value.to_string());
            }
        }
    };
    push_url(message.get("URL").and_then(|v| v.as_str()));
    push_url(message.pointer("/resource/primary/URL").and_then(|v| v.as_str()));
    if let Some(links) = message.get("link").and_then(|v| v.as_array()) {
        for link in links {
            push_url(link.get("URL").and_then(|v| v.as_str()));
        }
    }
    let url = crate::services::urls::to_db(&urls);

    Some(serde_json::json!({
        "title": title,
        "authors": authors,
        "doi": doi,
        "url": url,
        "year": year,
        "source": source,
        "journal": journal,
        "keywords": keywords,
        "abstract": abstract_text,
        "doc_type": doc_type,
        "language": language,
        "title_en": if !title.is_empty() { Some(title) } else { None },
        "authors_en": if !authors.is_empty() { Some(authors) } else { None },
        "journal_en": if !journal.is_empty() { Some(journal) } else { None },
        "keywords_en": keywords,
        "abstract_en": if !abstract_text.is_empty() { Some(abstract_text) } else { None },
    }))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_search_result_to_structured_publication() {
        let item = json!({
            "author": [{"given":"Jane", "family":"Doe", "ORCID":"https://orcid.org/1234",
                        "affiliation":[{"name":"Lab A"}]}, {"name":"IEEE"}],
            "event": {"name":"Event", "start":{"date-parts":[[2024,3,1]]}},
            "issued": {"date-parts":[[2024,5]]}, "volume":7, "issue":"S2", "page":"1-5",
            "ISSN":["1234-5678"], "publisher":"P"
        });
        let extra = metadata_extra(&json!({"items":[item]}));
        assert_eq!(extra["publisher"], "P");
        assert_eq!(extra["authors"][0]["orcid"], "1234");
        assert_eq!(extra["authors"][0]["affiliations"], json!(["Lab A"]));
        assert_eq!(extra["authors"][1]["name"], "IEEE");
        assert_eq!(extra["event"]["start_date"], "2024-03-01");
        assert_eq!(extra["published"], "2024-05");
        assert_eq!(extra["volume"], "7");
        assert_eq!(extra["issue"], "S2");
        assert_eq!(extra["pages"], "1-5");
        assert_eq!(extra["issn"], json!(["1234-5678"]));
        assert_eq!(metadata_extra(&json!({})), json!({}));
        assert_eq!(parse_crossref_item(&json!({})).unwrap()["source"], "");
    }

    #[test]
    fn arxiv_identifiers_stay_distinct_from_the_publisher() {
        let extra = metadata_extra(&json!({
            "arxiv_id":"2501.12345", "arxiv_version":"https://arxiv.org/abs/2501.12345v3",
            "subject":["math.OC", "eess.SY"]
        }));
        assert_eq!(extra["repository"], "arXiv");
        assert_eq!(extra["version"], "v3");
        assert_eq!(extra["categories"][1], "eess.SY");
        assert!(extra.get("publisher").is_none());
    }

    #[test]
    fn parse_collects_deduped_urls() {
        let message = serde_json::json!({
            "title": ["T"],
            "URL": "https://doi.org/10.1/x",
            "resource": { "primary": { "URL": "https://example.com/article" } },
            "link": [
                { "URL": "https://doi.org/10.1/x" },
                { "URL": "https://example.com/fulltext.pdf" }
            ]
        });
        let parsed = parse_crossref_item(&message).expect("parsed");
        assert_eq!(
            parsed["url"].as_str(),
            Some("https://doi.org/10.1/x\nhttps://example.com/article\nhttps://example.com/fulltext.pdf")
        );
    }
}
