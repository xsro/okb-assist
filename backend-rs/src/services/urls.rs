//! 文献 URL 列表的唯一处理入口。
//!
//! `documents.url` 用纯文本存多个 URL，**每行一个**（`\n` 分隔），读写都走这里：
//! - 拆行、去首尾空白、去空行、去重（保留首次出现顺序）；
//! - 与已有 URL 合并时保留原顺序，只追加尚未存在的 URL。
//!
//! 不用 `;` / `,` 作为分隔符：URL 自身可能包含这些字符，换行最安全；前端编辑框也是
//! 每行一个 URL 的 textarea。

/// 拆出 URL 列表并规整（去空白、去空行、去重）
pub fn parse_list(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.split(['\n', '\r']) {
        let value = line.trim();
        if value.is_empty() {
            continue;
        }
        if !out.iter().any(|existing| existing == value) {
            out.push(value.to_string());
        }
    }
    out
}

/// 列表 → 数据库文本（每行一个）；空列表返回 `None`
pub fn to_db(list: &[String]) -> Option<String> {
    let normalized = parse_list(&list.join("\n"));
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.join("\n"))
    }
}

/// 规整用户输入 / 导入文本为数据库格式；空输入返回 `None`（清空）
pub fn normalize_db(raw: &str) -> Option<String> {
    to_db(&parse_list(raw))
}

/// 把新 URL 合并进已有 URL 列表（保留原顺序并去重）；`incoming` 为空时保留原值
pub fn merge_into(existing: Option<&str>, incoming: &[String]) -> Option<String> {
    let mut list = parse_list(existing.unwrap_or(""));
    for item in incoming {
        let value = item.trim();
        if value.is_empty() {
            continue;
        }
        if !list.iter().any(|u| u == value) {
            list.push(value.to_string());
        }
    }
    to_db(&list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines_dedupes_and_normalizes() {
        let raw = " https://a.example/1 \r\n\nhttps://b.example/2?x=1,2;3\nhttps://a.example/1\n";
        assert_eq!(
            parse_list(raw),
            vec![
                "https://a.example/1".to_string(),
                "https://b.example/2?x=1,2;3".to_string()
            ]
        );
        assert_eq!(normalize_db("  \n "), None);
    }

    #[test]
    fn merges_without_overwriting_existing() {
        let merged = merge_into(
            Some("https://a.example/1"),
            &[
                "https://b.example/2".to_string(),
                "https://a.example/1".to_string(),
            ],
        );
        assert_eq!(
            merged.as_deref(),
            Some("https://a.example/1\nhttps://b.example/2")
        );
        assert_eq![merge_into(None, &[]), None];
    }
}
