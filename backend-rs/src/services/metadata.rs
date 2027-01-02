//! 文献书目唯一写入入口。`_search` 是可重建的数组投影，不接受客户端写入。
use super::{doc_type, i18n, pdf_meta::normalize_doi, urls};
use crate::models::Document;
use serde_json::{json, Value};
use sqlx::SqlitePool;

pub fn public_meta(doc: &Document) -> Value {
    let mut meta = doc.meta.0.clone();
    if let Some(obj) = meta.as_object_mut() {
        obj.remove("_search");
    }
    meta
}

// 单值文本和数组字段在 API、导入适配器及旧写入兼容路径共用。
const TEXT_FIELDS: &[&str] = &[
    "title",
    "doi",
    "url",
    "container_title",
    "abstract",
    "category",
    "type",
    "language",
    "publisher",
    "university",
    "institution",
    "volume",
    "issue",
    "pages",
    "edition",
    "degree",
    "department",
    "repository",
    "arxiv_id",
    "patent_number",
];
const PEOPLE: &[&str] = &["authors", "editors", "advisors", "inventors", "translators"];
const LISTS: &[&str] = &["keywords", "issn", "isbn", "categories", "assignees"];

fn name(person: &Value) -> String {
    if let Some(s) = person["name"].as_str().filter(|s| !s.trim().is_empty()) {
        return s.trim().to_owned();
    }
    ["given", "family"]
        .iter()
        .filter_map(|k| person[*k].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 旧客户端编辑 source 时只改当前投影所指向的字段，不推断未知来源为出版社。
pub fn set_source(meta: &mut Value, raw: &str) {
    let key = ["publisher", "university", "institution"]
        .into_iter()
        .find(|k| meta[*k].is_string());
    let obj = match key {
        Some(_) => meta,
        None => {
            if !meta["legacy"].is_object() {
                meta["legacy"] = json!({});
            }
            &mut meta["legacy"]
        }
    };
    let key = key.unwrap_or("source");
    if raw.trim().is_empty() {
        obj.as_object_mut().unwrap().remove(key);
    } else {
        obj[key] = raw.trim().into();
    }
}

fn search_fields(meta: &Value) -> Value {
    let authors = meta["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(name)
        .collect::<Vec<_>>();
    let keywords = meta["keywords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut search = json!({});
    for (key, list) in [("authors", authors), ("keywords", keywords)] {
        let text = i18n::list_to_db(&list);
        if !text.is_empty() {
            search[key] = text.into();
        }
    }
    search
}

fn project(meta: &mut Value) {
    meta["_search"] = search_fields(meta);
    meta["schema_version"] = 1.into();
}

/// 原有管线使用扁平字段。未变动的作者/关键词绝不能从展示文本反向重建。
pub fn from_legacy(doc: &Document) -> Value {
    let mut meta = if doc.meta.is_object() {
        doc.meta.0.clone()
    } else {
        json!({})
    };
    for (key, value) in [
        ("title", &doc.title),
        ("doi", &doc.doi),
        ("url", &doc.url),
        ("container_title", &doc.journal),
        ("abstract", &doc.abstract_text),
        ("category", &doc.category),
        ("type", &doc.doc_type),
        ("language", &doc.language),
    ] {
        meta[key] = json!(value);
    }
    meta["year"] = json!(doc.year);
    meta["i18n"] = i18n::with_extensions(i18n::value_from_db(doc.i18n.as_deref()), &meta["i18n"]);
    // 旧数据没有作者角色或姓/名边界，按已有分号分组，不猜测逗号的含义。
    let current = search_fields(&meta);
    for (key, value) in [("authors", &doc.authors), ("keywords", &doc.keywords)] {
        if value.as_deref() == current[key].as_str()
            || value.as_deref() == meta["_search"][key].as_str()
        {
            continue;
        }
        let raw = value.as_deref().unwrap_or("");
        let parts = if raw.starts_with('[') {
            i18n::parse_str_list(Some(raw))
        } else {
            raw.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        meta[key] = Value::Array(
            parts
                .into_iter()
                .map(|s| {
                    if key == "authors" {
                        json!({"name":s})
                    } else {
                        json!(s)
                    }
                })
                .collect(),
        );
    }
    if !doc.meta.is_object() || doc.meta["schema_version"].is_null() {
        if let Some(raw) = &doc.source {
            meta["legacy"]["source"] = json!(raw);
        }
    }
    // 只清理本次写入的兼容字段，不丢弃扩展字段中的空集合或 null。
    let obj = meta.as_object_mut().unwrap();
    for key in [
        "title",
        "doi",
        "url",
        "container_title",
        "abstract",
        "category",
        "type",
        "language",
        "year",
        "i18n",
        "authors",
        "keywords",
    ] {
        if obj.get(key).is_some_and(|v| {
            v.is_null()
                || v.as_str() == Some("")
                || v.as_array().is_some_and(Vec::is_empty)
                || v.as_object().is_some_and(|o| o.is_empty())
        }) {
            obj.remove(key);
        }
    }
    project(&mut meta);
    meta
}

/// 完整替换。只接收规范键；未知扩展原样保留，已知字段不能注入错误的 SQLite 类型。
pub fn normalize(mut meta: Value, base: Option<&Document>) -> Result<Value, String> {
    let obj = meta.as_object_mut().ok_or("meta 必须是对象")?;
    if obj
        .get("schema_version")
        .is_some_and(|v| v.as_i64() != Some(1))
    {
        return Err("不支持的元数据版本".into());
    }
    for key in ["journal", "doc_type", "source", "abstract_text"] {
        if obj.contains_key(key) {
            return Err(format!("请使用规范字段而非 {key}"));
        }
    }
    for &key in TEXT_FIELDS {
        if let Some(v) = obj.get_mut(key).filter(|v| !v.is_null()) {
            *v = json!(v
                .as_str()
                .ok_or_else(|| format!("{key} 必须为文本"))?
                .trim());
        }
    }
    if let Some(event) = obj.get("event").filter(|v| !v.is_null()) {
        if !event.is_object()
            || ["name", "acronym", "location", "start_date", "end_date"]
                .iter()
                .any(|key| event.get(*key).is_some_and(|v| !v.is_string()))
        {
            return Err("event 需为对象，会议名称、简称、地点和日期应为文本".into());
        }
    }
    for &key in TEXT_FIELDS
        .iter()
        .chain(PEOPLE)
        .chain(LISTS)
        .chain(&["event", "year", "legacy"])
    {
        if obj
            .get(key)
            .is_some_and(|v| v.is_null() || v.as_str() == Some(""))
        {
            obj.remove(key);
        }
    }
    if let Some(v) = obj.get("year") {
        if !v.as_i64().is_some_and(|y| (1000..=2200).contains(&y)) {
            return Err("year 应是 1000–2200 的整数".into());
        }
    }
    if let Some(v) = obj.get("legacy") {
        if !v.is_object() || v.get("source").is_some_and(|s| !s.is_string()) {
            return Err("legacy.source 必须为文本".into());
        }
    }
    for &key in PEOPLE {
        if let Some(v) = obj.get(key) {
            for person in v.as_array().ok_or_else(|| format!("{key} 需要数组"))? {
                if !person.is_object()
                    || name(person).is_empty()
                    || ["name", "given", "family", "orcid"]
                        .iter()
                        .any(|key| person.get(*key).is_some_and(|v| !v.is_string()))
                    || person.get("affiliations").is_some_and(|v| {
                        !v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                    })
                {
                    return Err(format!("{key} 需要 name 或 given/family"));
                }
            }
        }
    }
    for &key in LISTS {
        if obj
            .get(key)
            .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
        {
            return Err(format!("{key} 需要文本数组"));
        }
    }
    if let Some(s) = meta["type"].as_str() {
        meta["type"] = doc_type::normalize(s).into();
    }
    if let Some(s) = meta["doi"].as_str() {
        meta["doi"] = json!(normalize_doi(s));
    }
    if let Some(s) = meta["url"].as_str() {
        meta["url"] = json!(urls::normalize_db(s));
    }
    if let Some(s) = meta["language"].as_str() {
        meta["language"] = i18n::normalize_lang_key(s).ok_or("非法语言码")?.into();
    }
    project(&mut meta);
    let mut translations = i18n::from_value(&meta["i18n"])?;
    if let Some(base) = base {
        let mut doc = base.clone();
        let text = |v: &Value| v.as_str().map(str::to_owned);
        doc.title = text(&meta["title"]);
        doc.language = text(&meta["language"]);
        doc.journal = text(&meta["container_title"]);
        doc.abstract_text = text(&meta["abstract"]);
        doc.authors = text(&meta["_search"]["authors"]);
        doc.keywords = text(&meta["_search"]["keywords"]);
        i18n::drop_translations_equal_to_base(&mut translations, &doc);
    }
    let translations = i18n::with_extensions(i18n::to_value(&translations), &meta["i18n"]);
    if translations.as_object().is_none_or(|m| m.is_empty()) {
        meta.as_object_mut().unwrap().remove("i18n");
    } else {
        meta["i18n"] = translations;
    }
    Ok(meta)
}

pub fn fill_missing(target: &mut Value, source: &Value) {
    if let (Some(t), Some(s)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in s {
            if key == "_search" {
                continue;
            }
            match t.get_mut(key) {
                Some(current)
                    if !current.is_null()
                        && current.as_str() != Some("")
                        && !current.as_array().is_some_and(Vec::is_empty) =>
                {
                    fill_missing(current, value)
                }
                _ => {
                    t.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

pub async fn replace(pool: &SqlitePool, doc: &Document, meta: Value) -> Result<(), sqlx::Error> {
    if !doc.meta.is_object() {
        return Err(sqlx::Error::Protocol(
            "禁止将仅含检索投影的记录写回元数据".into(),
        ));
    }
    let result = sqlx::query("UPDATE documents SET meta=?, meta_revision=meta_revision+1, updated_at=datetime('now') WHERE id=? AND meta_revision=?")
        .bind(sqlx::types::Json(meta)).bind(doc.id).bind(doc.meta_revision).execute(pool).await?;
    if result.rows_affected() == 0 {
        return Err(sqlx::Error::RowNotFound);
    }
    Ok(())
}

/// 只在旧库升级后执行一次。逐批读取缓存，DOI 不一致、解析失败或已被编辑的记录不补。
pub async fn backfill_cache(
    pool: &SqlitePool,
    settings: &crate::config::Settings,
) -> anyhow::Result<()> {
    let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='documents_meta_legacy') AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='documents_meta_cache_v1')").fetch_one(pool).await?;
    if !pending {
        return Ok(());
    }
    let mut last = 0i64;
    let mut count = 0;
    loop {
        let rows: Vec<(i64, String, sqlx::types::Json<Value>)> = sqlx::query_as("SELECT id,doi,meta FROM documents WHERE id>? AND doi IS NOT NULL AND meta_revision=0 ORDER BY id LIMIT 128").bind(last).fetch_all(pool).await?;
        if rows.is_empty() {
            break;
        }
        let mut batch = Vec::new();
        for (id, doi, sqlx::types::Json(mut meta)) in rows {
            last = id;
            let path = crate::paths::get_crossref_path(settings, id);
            let Ok(bytes) = tokio::fs::read(path).await else {
                continue;
            };
            let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let message = raw.get("message").unwrap_or(&raw);
            let item = message["items"].get(0).unwrap_or(message);
            let Some(key) = item["DOI"].as_str().and_then(super::pdf_meta::doi_key) else {
                continue;
            };
            if Some(key) != super::pdf_meta::doi_key(&doi) {
                continue;
            }
            let extra = super::crossref::metadata_extra(item);
            let before = meta.clone();
            fill_missing(&mut meta, &extra);
            // 仅在姓名和顺序完全匹配时补齐姓、名、ORCID 等，保留人工修订。
            if let (Some(old), Some(new)) =
                (before["authors"].as_array(), extra["authors"].as_array())
            {
                if old.iter().map(name).eq(new.iter().map(name)) {
                    meta["authors"] = extra["authors"].clone();
                }
            }
            if meta != before {
                project(&mut meta);
                batch.push((id, meta));
            }
        }
        let mut tx = pool.begin().await?;
        for (id, meta) in batch {
            count += sqlx::query(
                "UPDATE documents SET meta=?,meta_revision=1 WHERE id=? AND meta_revision=0",
            )
            .bind(sqlx::types::Json(meta))
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
    }
    sqlx::query("CREATE TABLE documents_meta_cache_v1 AS SELECT ? AS enriched_count, datetime('now') AS completed_at").bind(count as i64).execute(pool).await?;
    tracing::info!(count, "已从 DOI 匹配的本地记录补齐元数据");
    Ok(())
}

pub async fn save(pool: &SqlitePool, doc: &Document) -> Result<(), sqlx::Error> {
    replace(pool, doc, from_legacy(doc)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_validates_types_and_rebuilds_search() {
        let meta = normalize(
            json!({
                "type":"article","doi":"https://doi.org/10.1234/foo", "language":"zh-CN",
                "authors":[{"family":"Doe","given":"Jane"},{"name":"王五"}],
                "keywords":["a","b"],"i18n":{"en":{"university":"University"}},
                "_search":{"authors":"伪造投影"}, "custom":{"value":false}
            }),
            None,
        )
        .unwrap();
        assert_eq!(meta["type"], "journalArticle");
        assert_eq!(meta["doi"], "10.1234/foo");
        assert_eq!(meta["language"], "zh");
        assert_eq!(meta["i18n"]["en"]["university"], "University");
        assert_eq!(meta["_search"]["authors"], "Jane Doe; 王五");
        assert_eq!(meta["_search"]["keywords"], "a; b");
        assert_eq!(meta["custom"]["value"], false);
        for invalid in [
            json!([]),
            json!({"schema_version":2}),
            json!({"year":"2000"}),
            json!({"authors":[{}]}),
            json!({"authors":[{"name":"王五","affiliations":1}]}),
            json!({"event":"CDC"}),
            json!({"publisher":[]}),
            json!({"journal":"wrong"}),
        ] {
            assert!(normalize(invalid, None).is_err());
        }
    }

    #[tokio::test]
    async fn legacy_edits_preserve_authors_and_extensions() {
        let db = crate::database::Database {
            pool: sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap(),
        };
        db.init().await.unwrap();
        let meta = normalize(json!({"authors":[{"family":"Doe","given":"Jane","orcid":"123"}],
            "university":"A","custom":[],"keywords":[],"i18n":{"en":{"university":"A University"}}}),None).unwrap();
        sqlx::query("INSERT INTO documents (id,filename,meta) VALUES(1,'a',?)")
            .bind(sqlx::types::Json(&meta))
            .execute(db.pool())
            .await
            .unwrap();
        let mut doc = crate::routers::documents::fetch_doc(&db, 1)
            .await
            .unwrap()
            .unwrap();
        doc.keywords = Some("alpha; beta".into());
        set_source(&mut doc.meta.0, "B");
        save(db.pool(), &doc).await.unwrap();
        let updated = crate::routers::documents::fetch_doc(&db, 1)
            .await
            .unwrap()
            .unwrap();
        let out = public_meta(&updated);
        assert_eq!(out["authors"], meta["authors"]);
        assert_eq!(out["keywords"], json!(["alpha", "beta"]));
        assert_eq!(out["i18n"], meta["i18n"]);
        assert_eq!(out["custom"], json!([]));
        assert_eq!(out["university"], "B");
        assert!(out.get("_search").is_none());
        assert_eq!(updated.meta_revision, 1);
        assert!(matches!(
            save(db.pool(), &doc).await,
            Err(sqlx::Error::RowNotFound)
        ));
    }
}
