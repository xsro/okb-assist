//! IEEE Xplore CSV 导出解析：把 IEEE CSV 转成与 BibTeX 导入同形的 [`BibRecord`]。
//!
//! IEEE Xplore 的「Export to CSV」会导出固定表头（`Document Title` / `Authors` /
//! `Publication Title` / `Publication Year` / `DOI` / `Abstract` / `Author Keywords` /
//! `IEEE Terms` / `Publisher` / `Document Identifier` 等），字段用逗号分隔、按 RFC 4180
//! 用双引号包裹（内部的 `"` 写成 `""`）。这里手写一个小的 CSV 解析器，
//! 不引入额外依赖，兼容 BOM、CRLF 与引号内的换行。
//!
//! 与 BibTeX 导入的衔接：转出的 [`BibRecord`] 由 `routers::documents::import_bibtex`
//! 统一走「已有文档比对（DOI 优先，其次归一化标题）→ 只新建缺失条目」的流程，
//! 因此不需要第二套去重/落库逻辑。

use std::collections::HashSet;

use super::bibtex::BibRecord;
use super::crossref::{normalize_doi, strip_markup};

/// 解析出的一条 CSV 记录（`record = None` 表示缺少标题和 DOI，应记为无效条目）
#[derive(Debug, Clone)]
pub struct IeeeCsvEntry {
    /// 由「第一作者姓 + 年份 + 标题首词」推导出的键（与 citation_key 的风格一致）
    pub key: String,
    pub record: Option<BibRecord>,
}

/// IEEE CSV 解析结果
#[derive(Debug, Default, Clone)]
pub struct IeeeCsvParseResult {
    pub entries: Vec<IeeeCsvEntry>,
    /// 解析过程中的问题（带行号），前端原样展示
    pub warnings: Vec<String>,
}

/// 判断一段文本是否看起来像 IEEE Xplore 导出的 CSV（用于与 BibTeX 自动区分）。
pub fn looks_like_ieee_csv(input: &str) -> bool {
    let trimmed = input.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('@') {
        return false;
    }
    let first_line = trimmed.lines().next().unwrap_or("").to_lowercase();
    first_line.contains("document title")
        && (first_line.contains("doi")
            || first_line.contains("authors")
            || first_line.contains("publication title"))
}

/// 解析整个 IEEE CSV 文本
pub fn parse_ieee_csv(input: &str) -> IeeeCsvParseResult {
    let input = input.trim_start_matches('\u{feff}');
    let (rows, mut warnings) = parse_csv(input);

    // 跳过开头的空行，第一条非空行视为表头
    let header_idx = rows
        .iter()
        .position(|row| !row.fields.iter().all(|f| f.trim().is_empty()));
    let Some(header_idx) = header_idx else {
        warnings.push("CSV 内容为空".to_string());
        return IeeeCsvParseResult { entries: Vec::new(), warnings };
    };
    let headers = &rows[header_idx].fields;

    let title_idx = header_index(headers, &["Document Title", "Article Title", "Title"]);
    let authors_idx = header_index(headers, &["Authors", "Author"]);
    let journal_idx = header_index(headers, &["Publication Title", "Journal", "Source"]);
    let year_idx = header_index(headers, &["Publication Year", "Year"]);
    let doi_idx = header_index(headers, &["DOI"]);
    let abstract_idx = header_index(headers, &["Abstract"]);
    let author_kw_idx = header_index(headers, &["Author Keywords"]);
    let ieee_terms_idx = header_index(headers, &["IEEE Terms"]);
    let publisher_idx = header_index(headers, &["Publisher"]);
    let identifier_idx = header_index(headers, &["Document Identifier", "Document Type"]);
    let pdf_link_idx = header_index(headers, &["PDF Link", "PDF URL", "URL"]);

    if title_idx.is_none() && doi_idx.is_none() {
        warnings.push("CSV 缺少 Document Title / DOI 列，无法导入".to_string());
        return IeeeCsvParseResult { entries: Vec::new(), warnings };
    }

    let mut entries = Vec::new();
    for row in rows.iter().skip(header_idx + 1) {
        if row.fields.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let cell = |idx: Option<usize>| -> String {
            idx.and_then(|i| row.fields.get(i))
                .map(|v| clean_text(v))
                .unwrap_or_default()
        };

        let title = cell(title_idx);
        let journal = cell(journal_idx);
        let year = parse_year(&cell(year_idx));
        let doi = normalize_doi(&cell(doi_idx)).unwrap_or_default();
        let abstract_text = cell(abstract_idx);
        let publisher = cell(publisher_idx);
        let mut extra = serde_json::json!({});
        for (key, header) in [("volume", "Volume"), ("issue", "Issue")] {
            let value = cell(header_index(headers, &[header]));
            if !value.is_empty() {
                extra[key] = value.into();
            }
        }
        let pages = ["Start Page", "End Page"].map(|key| cell(header_index(headers, &[key])))
            .into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
        if !pages.is_empty() {
            extra["pages"] = pages.into();
        }
        let identifier = cell(identifier_idx);
        let doc_type = doc_type_from_identifier(&identifier, &journal);
        let url = cell(pdf_link_idx);

        let authors = split_list(&cell(authors_idx), ';');
        let keywords = merge_keywords(&cell(author_kw_idx), &cell(ieee_terms_idx));

        let key = derive_key(&authors, year, &title, &doi);
        let record = if title.is_empty() && doi.is_empty() {
            None
        } else {
            Some(BibRecord {
                extra,
                key: key.clone(),
                title,
                authors,
                year,
                doi,
                url,
                journal,
                publisher,
                keywords,
                abstract_text,
                doc_type,
                // IEEE Xplore 导出的文献以英文为主
                language: "en".to_string(),
            })
        };
        entries.push(IeeeCsvEntry { key, record });
    }

    IeeeCsvParseResult { entries, warnings }
}

/// 一行 CSV 记录及起始行号
struct CsvRow {
    fields: Vec<String>,
    #[allow(dead_code)]
    line: usize,
}

/// RFC 4180 风格 CSV 解析：支持 BOM（调用方已去）、CRLF/LF、双引号字段、`""` 转义与字段内换行。
fn parse_csv(input: &str) -> (Vec<CsvRow>, Vec<String>) {
    let chars: Vec<char> = input.chars().collect();
    let mut rows = Vec::new();
    let mut warnings = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut line = 1usize;
    let mut row_line = 1usize;
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if in_quotes {
            match c {
                '"' => {
                    if chars.get(i + 1) == Some(&'"') {
                        field.push('"');
                        i += 2;
                    } else {
                        in_quotes = false;
                        i += 1;
                    }
                }
                '\r' => {
                    // 引号内换行统一成 `\n`（CRLF 只算一次换行）
                    if chars.get(i + 1) == Some(&'\n') {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    line += 1;
                    field.push('\n');
                }
                '\n' => {
                    line += 1;
                    field.push('\n');
                    i += 1;
                }
                _ => {
                    field.push(c);
                    i += 1;
                }
            }
            continue;
        }

        match c {
            '"' if field.is_empty() => {
                in_quotes = true;
                i += 1;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                i += 1;
            }
            '\r' => {
                if chars.get(i + 1) == Some(&'\n') {
                    i += 2;
                } else {
                    i += 1;
                }
                row.push(std::mem::take(&mut field));
                rows.push(CsvRow { fields: std::mem::take(&mut row), line: row_line });
                line += 1;
                row_line = line;
            }
            '\n' => {
                i += 1;
                row.push(std::mem::take(&mut field));
                rows.push(CsvRow { fields: std::mem::take(&mut row), line: row_line });
                line += 1;
                row_line = line;
            }
            _ => {
                field.push(c);
                i += 1;
            }
        }
    }

    if in_quotes {
        warnings.push(format!("第 {} 行：引号未闭合，末尾内容可能不完整", row_line));
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(CsvRow { fields: row, line: row_line });
    }
    (rows, warnings)
}

fn header_index(headers: &[String], names: &[&str]) -> Option<usize> {
    headers.iter().position(|h| {
        let h = h.trim();
        names.iter().any(|name| h.eq_ignore_ascii_case(name))
    })
}

/// 去掉 HTML 标记（IEEE 偶尔会带 `<sub>` / 实体）并合并连续空白/换行
fn clean_text(raw: &str) -> String {
    // `strip_markup` 每次都会编译正则：绝大多数单元格没有标记，先做廉价判断
    if raw.contains('<') || raw.contains('&') {
        collapse_ws(&strip_markup(raw))
    } else {
        collapse_ws(raw)
    }
}

fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// 按分隔符切分列表并去空、去重（保留首次出现顺序，大小写不敏感）
fn split_list(raw: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split(sep) {
        let value = collapse_ws(part);
        if value.is_empty() {
            continue;
        }
        let key = value.to_lowercase();
        if seen.insert(key) {
            out.push(value);
        }
    }
    out
}

/// 合并 `Author Keywords` 与 `IEEE Terms`（作者关键词优先，保留顺序并去重）
fn merge_keywords(author_keywords: &str, ieee_terms: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in [author_keywords, ieee_terms] {
        for part in raw.split([';', '\n', '；']) {
            let value = collapse_ws(part);
            if value.is_empty() {
                continue;
            }
            let key = value.to_lowercase();
            if seen.insert(key) {
                out.push(value);
            }
        }
    }
    out
}

fn parse_year(raw: &str) -> Option<i64> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).take(4).collect();
    digits.parse::<i64>().ok().filter(|y| (1000..=2200).contains(y))
}

/// IEEE `Document Identifier` → Zotero 标准类型名
fn doc_type_from_identifier(identifier: &str, journal: &str) -> String {
    let lower = identifier.to_lowercase();
    let mapped = if lower.contains("early access") {
        "journalArticle"
    } else if lower.contains("book chapter") || lower.contains("book section") {
        "bookSection"
    } else if lower.contains("book") {
        "book"
    } else if lower.contains("conference") || lower.contains("proceedings") {
        "conferencePaper"
    } else if lower.contains("standard") || lower.contains("report") || lower.contains("technical") {
        "report"
    } else if lower.contains("patent") {
        "patent"
    } else if lower.contains("thesis") || lower.contains("dissertation") {
        "thesis"
    } else if lower.contains("preprint") {
        "preprint"
    } else if lower.contains("review") {
        "review"
    } else if lower.contains("journal") || lower.contains("magazine") || lower.contains("periodical") {
        "journalArticle"
    } else if lower.contains("web") {
        "webpage"
    } else if !journal.is_empty() {
        "journalArticle"
    } else {
        "document"
    };
    let normalized = crate::services::doc_type::normalize(mapped);
    if normalized.is_empty() {
        crate::services::doc_type::FALLBACK.to_string()
    } else {
        normalized
    }
}

/// 生成引用键（`作者姓+年份+标题首词`，如 `meng2025cooperative`）
fn derive_key(authors: &[String], year: Option<i64>, title: &str, doi: &str) -> String {
    let mut key = String::new();
    if let Some(first) = authors.first() {
        // `D. Meng` / `Meng, D.` 都取姓氏部分
        let family = first
            .split(',')
            .next()
            .unwrap_or(first)
            .split_whitespace()
            .last()
            .unwrap_or(first);
        key.push_str(&slug(family));
    }
    if key.is_empty() {
        key.push_str("ieee");
    }
    if let Some(year) = year {
        key.push_str(&year.to_string());
    }
    if let Some(word) = title
        .split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .find(|w| !is_stop_word(w))
    {
        key.push_str(&slug(word));
    }
    if key.is_empty() {
        if let Some(d) = doi.split('/').last() {
            return slug(d);
        }
        return "reference".to_string();
    }
    key
}

fn is_stop_word(word: &str) -> bool {
    matches!(
        word.to_lowercase().trim_matches(|c: char| !c.is_alphanumeric()),
        "a" | "an" | "the" | "on" | "of" | "in" | "for" | "and" | "to" | "with" | "from"
    )
}

fn slug(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_ieee_csv_header() {
        let csv = "\u{feff}\"Document Title\",Authors,\"Publication Title\",\"DOI\"\n\"T\"";
        assert!(looks_like_ieee_csv(csv));
        assert!(!looks_like_ieee_csv("@article{x, title={y}}"));
        assert!(!looks_like_ieee_csv("foo,bar\n1,2"));
    }

    #[test]
    fn parses_ieee_export_fields_and_quotes() {
        let csv = "\u{feff}\"Document Title\",Authors,\"Publication Title\",\"Publication Year\",\"DOI\",\"Abstract\",\"Author Keywords\",\"IEEE Terms\",\"Publisher\",\"Document Identifier\"\r\n\
\"Cooperative Trajectory Tracking, with \"\"Quotes\"\"\",\"D. Meng; J. Zhang\",\"IEEE Transactions on Automatic Control\",\"2025\",\"10.1109/TAC.2025.3542420\",\"An abstract\",\"tracking;learning\",\"Distance learning;tracking\",\"IEEE\",\"IEEE Journals\"\r\n\
\"Early Access Paper\",\"A. S. Akbar\",\"IEEE Transactions on Automatic Control\",\"2026\",\"https://doi.org/10.1109/TAC.2026.1\",\"\",\"\",\"Games\",\"\",\"IEEE Early Access Articles\"\r\n";

        let parsed = parse_ieee_csv(csv);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.entries.len(), 2);

        let rec = parsed.entries[0].record.as_ref().expect("record");
        assert_eq!(rec.title, "Cooperative Trajectory Tracking, with \"Quotes\"");
        assert_eq!(rec.authors, vec!["D. Meng", "J. Zhang"]);
        assert_eq!(rec.journal, "IEEE Transactions on Automatic Control");
        assert_eq!(rec.year, Some(2025));
        assert_eq!(rec.doi, "10.1109/TAC.2025.3542420");
        assert_eq!(rec.abstract_text, "An abstract");
        assert_eq!(rec.keywords, vec!["tracking", "learning", "Distance learning"]);
        assert_eq!(rec.publisher, "IEEE");
        assert_eq!(rec.doc_type, "journalArticle");
        assert_eq!(rec.language, "en");
        assert_eq!(rec.key, "meng2025cooperative");

        let rec2 = parsed.entries[1].record.as_ref().expect("record");
        assert_eq!(rec2.doi, "10.1109/TAC.2026.1");
        assert_eq!(rec2.doc_type, "journalArticle");
        assert!(rec2.publisher.is_empty());
    }

    #[test]
    fn parses_multiline_quoted_abstract() {
        let csv = "\"Document Title\",\"DOI\",\"Abstract\"\n\"Title\",\"10.1/x\",\"line1\nline2\"\n";
        let parsed = parse_ieee_csv(csv);
        let rec = parsed.entries[0].record.as_ref().expect("record");
        assert_eq!(rec.abstract_text, "line1 line2");
    }

    #[test]
    fn marks_row_without_title_and_doi_invalid() {
        let csv = "\"Document Title\",\"DOI\",\"Authors\"\n\"\",\"\",\"\"\n\"\",\"\",\"D. Meng\"\n\"Only Title\",\"\",\"\"\n";
        let parsed = parse_ieee_csv(csv);
        // 全空行直接忽略；缺标题/DOI 的行保留为无效条目
        assert_eq!(parsed.entries.len(), 2);
        assert!(parsed.entries[0].record.is_none());
        assert!(parsed.entries[1].record.is_some());
    }

    #[test]
    fn parses_pdf_link_into_url() {
        let csv = "\"Document Title\",\"DOI\",\"PDF Link\"\n\"T\",\"10.1/x\",\"https://ieeexplore.ieee.org/stamp/stamp.jsp?arnumber=1\"\n";
        let parsed = parse_ieee_csv(csv);
        let rec = parsed.entries[0].record.as_ref().expect("record");
        assert_eq!(rec.url, "https://ieeexplore.ieee.org/stamp/stamp.jsp?arnumber=1");
    }

    #[test]
    fn maps_more_ieee_document_types() {
        assert_eq!(doc_type_from_identifier("IEEE Conferences", ""), "conferencePaper");
        assert_eq!(doc_type_from_identifier("Books", ""), "book");
        assert_eq!(doc_type_from_identifier("Book Chapters", ""), "bookSection");
        assert_eq!(doc_type_from_identifier("IEEE Standards", ""), "report");
        assert_eq!(doc_type_from_identifier("Dissertations", ""), "thesis");
        assert_eq!(doc_type_from_identifier("", "Some Journal"), "journalArticle");
        assert_eq!(doc_type_from_identifier("", ""), "document");
    }
}
