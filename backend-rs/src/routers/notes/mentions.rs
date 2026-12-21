//! 文献详情的反向查询：先按可见性与引用前缀粗筛，再按笔记简写规则核对正文。
use super::*;
use std::sync::OnceLock;
use tokio_stream::StreamExt;

// 与前端 okbRef.ts 保持一致，跳过围栏、行内代码、已有链接和标签。
fn mention_line<'a>(content: &'a str, id: &str) -> Option<&'a str> {
    static TOKEN: OnceLock<regex::Regex> = OnceLock::new();
    let token = TOKEN.get_or_init(|| regex::Regex::new(
        r"`+|!?\[(?:[^\[\]]|\[[^\]]*\])*\](?:\([^)]*\)|\[[^\]]*\])|<[/!?]?[A-Za-z][^>]*>|OKB ?#[0-9]+"
    ).unwrap());
    let mut fence = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() <= 3 && trimmed.starts_with(['`', '~']) {
            let marker = trimmed.as_bytes()[0];
            let len = trimmed.bytes().take_while(|&b| b == marker).count();
            if len >= 3 {
                match fence {
                    None => fence = Some((marker, len)),
                    Some((m, n)) if m == marker && len >= n && trimmed[len..].trim().is_empty() => {
                        fence = None
                    }
                    _ => (),
                }
                continue;
            }
        }
        if fence.is_some() || !line.contains("OKB") {
            continue;
        }
        let mut pos = 0;
        while let Some(m) = token.find_at(line, pos) {
            pos = m.end();
            if m.as_str().starts_with('`') {
                let mut cursor = pos;
                while let Some(offset) = line[cursor..].find('`') {
                    let start = cursor + offset;
                    cursor = line.len() - line[start..].trim_start_matches('`').len();
                    if cursor - start == m.len() {
                        pos = cursor;
                        break;
                    }
                }
                continue;
            }
            if !m.as_str().starts_with("OKB") || m.as_str().split_once('#')?.1 != id {
                continue;
            }
            let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            if line[..m.start()].bytes().next_back().is_some_and(word)
                || line[pos..].bytes().next().is_some_and(word)
            {
                continue;
            }
            let start = line[..m.start()]
                .char_indices()
                .rev()
                .nth(49)
                .map_or(0, |(i, _)| i);
            let end = line[pos..]
                .char_indices()
                .nth(100)
                .map_or(line.len(), |(i, _)| pos + i);
            return Some(line[start..end].trim());
        }
    }
    None
}

pub(super) async fn list(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Path(doc_id): Path<i64>,
) -> Response {
    if doc_id <= 0 {
        return bad_request("文献编号无效");
    }
    let sql = format!(
        "SELECT id, title, visibility, content FROM notes WHERE {VISIBLE}
        AND (instr(content, ?) > 0 OR instr(content, ?) > 0) ORDER BY updated_at DESC, id DESC"
    );
    let mut rows = sqlx::query_as::<_, (i64, String, String, String)>(&sql)
        .bind(&principal.user_id)
        .bind(format!("OKB#{doc_id}"))
        .bind(format!("OKB #{doc_id}"))
        .fetch(db.pool());
    let target = doc_id.to_string();
    let mut notes = Vec::new();
    while let Some(row) = rows.next().await {
        let (id, title, visibility, content) = match row {
            Ok(row) => row,
            Err(e) => return server_error(format!("读取关联笔记失败: {e}")),
        };
        if let Some(excerpt) = mention_line(&content, &target) {
            notes.push(json!({"id":id,"title":title,"visibility":visibility,"excerpt":excerpt}));
        }
    }
    Json(json!({"notes":notes})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_only_standalone_references() {
        for s in [
            "OKB#123",
            "xOKB#12",
            "OKB#12_a",
            "OKB  #12",
            "`OKB#12`",
            "[OKB#12](url)",
            "~~~md\nOKB#12\n~~~",
            "<a title='OKB#12'>",
        ] {
            assert_eq!(mention_line(s, "12"), None, "{s}");
        }
        assert_eq!(
            mention_line("```\nOKB#12\n```\n见OKB #12。", "12"),
            Some("见OKB #12。")
        );
        assert!(mention_line("先看 `OKB#123`，再看 OKB#12", "12").is_some());
    }
}
