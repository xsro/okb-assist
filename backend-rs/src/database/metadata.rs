//! 标准书目存储与一次性迁移。升级时原位改表，避免 DROP TABLE 触发外键级联删除。
use super::Database;
use crate::{models::Document, services::metadata::from_legacy};
use sqlx::{SqliteConnection, SqlitePool};

const META: &str = r#"meta TEXT NOT NULL DEFAULT '{"schema_version":1}'
    CHECK (json_valid(meta) AND json_type(meta) = 'object')"#;
const REVISION: &str = "meta_revision INTEGER NOT NULL DEFAULT 0";

// 兼容旧 SQL 的只读投影；数组的检索文本由标准书目写入口统一生成。
const PROJECTIONS: &[(&str, &str)] = &[
    ("title", "json_extract(meta, '$.title')"),
    ("authors", "json_extract(meta, '$._search.authors')"),
    ("year", "CAST(json_extract(meta, '$.year') AS INTEGER)"),
    ("doi", "json_extract(meta, '$.doi')"),
    ("url", "json_extract(meta, '$.url')"),
    ("source", "COALESCE(json_extract(meta, '$.publisher'), json_extract(meta, '$.university'), \
                         json_extract(meta, '$.institution'), json_extract(meta, '$.legacy.source'))"),
    ("journal", "json_extract(meta, '$.container_title')"),
    ("keywords", "json_extract(meta, '$._search.keywords')"),
    ("abstract", "json_extract(meta, '$.abstract')"),
    ("category", "json_extract(meta, '$.category')"),
    ("doc_type", "json_extract(meta, '$.type')"),
    ("language", "json_extract(meta, '$.language')"),
    ("i18n", "json_extract(meta, '$.i18n')"),
    ("container_title", "json_extract(meta, '$.container_title')"),
];

pub(super) async fn init(pool: &SqlitePool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    // SQLx 的 Drop 只会排队回滚，必须等 SQLite 释放 schema 锁再向调用者返回失败。
    let legacy = match prepare(&mut tx).await {
        Ok(legacy) => legacy,
        Err(error) => {
            tx.rollback().await?;
            return Err(error);
        }
    };
    tx.commit().await?;
    if legacy {
        tracing::info!("数据库迁移：文献元数据已合入 meta，原表已备份到 documents_meta_legacy");
    }
    Ok(())
}

async fn prepare(conn: &mut SqliteConnection) -> anyhow::Result<bool> {
    let generated: Vec<_> = PROJECTIONS
        .iter()
        .map(|&(name, expr)| {
            let ty = if name == "year" { "INTEGER" } else { "TEXT" };
            format!("{name} {ty} GENERATED ALWAYS AS ({expr}) VIRTUAL")
        })
        .collect();
    sqlx::query(&format!(
        "CREATE TABLE IF NOT EXISTS documents (
            id INTEGER PRIMARY KEY,
            filename TEXT NOT NULL,
            file_hash TEXT,
            {META}, {REVISION}, {},
            mineru_task_id TEXT,
            fs_synced_at TEXT,
            qdrant_collection TEXT,
            vector_db_id TEXT,
            pdf_size INTEGER,
            md_size INTEGER,
            zip_size INTEGER,
            pdf_health TEXT,
            pdf_health_message TEXT,
            uploaded_by TEXT,
            created_at TEXT DEFAULT (datetime('now')),
            updated_at TEXT DEFAULT (datetime('now'))
        )",
        generated.join(", ")
    ))
    .execute(&mut *conn)
    .await?;
    let legacy = !Database::has_column(conn, "documents", "meta").await?;
    if legacy {
        // 在修正旧年份、类型、双语列之前备份。备份重名则停止，绝不覆盖旧快照。
        sqlx::query("CREATE TABLE documents_meta_legacy AS SELECT * FROM documents")
            .execute(&mut *conn)
            .await?;
        Database::prepare_legacy_documents(conn).await?;
        migrate(conn, &generated).await?;
    }
    // 不能把碰巧已有同名 meta 的手工改造库当作已升级，否则写入后检索仍读旧列。
    let virtual_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_xinfo('documents') WHERE hidden = 2")
            .fetch_all(&mut *conn)
            .await?;
    anyhow::ensure!(
        Database::has_column(conn, "documents", "meta_revision").await?
            && PROJECTIONS
                .iter()
                .all(|(name, _)| virtual_columns.iter().any(|col| col == name)),
        "documents 已存在 meta，但缺少书目版本或生成列，请检查数据库结构"
    );
    Ok(legacy)
}

async fn migrate(conn: &mut SqliteConnection, generated: &[String]) -> anyhow::Result<()> {
    // DROP COLUMN 要求先卸下引用旧列的索引。保留用户自建的复合、表达式和部分索引。
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, sql FROM sqlite_schema WHERE type='index' AND tbl_name='documents' AND sql IS NOT NULL",
    ).fetch_all(&mut *conn).await?;
    for (name, _) in &indexes {
        sqlx::query(&format!("DROP INDEX \"{}\"", name.replace('"', "\"\"")))
            .execute(&mut *conn)
            .await?;
    }
    for ddl in [META, REVISION] {
        sqlx::query(&format!("ALTER TABLE documents ADD COLUMN {ddl}"))
            .execute(&mut *conn)
            .await?;
    }

    // 只读取旧列，按主键分批处理，避免整库摘要同时进入内存；不能按记录数假设 ID 连续。
    let mut first_id = i64::MIN;
    loop {
        let docs = sqlx::query_as::<_, Document>(
            "SELECT id, filename, file_hash, title, authors, CAST(NULLIF(TRIM(year), '') AS INTEGER) AS year, \
                    doi, url, source, journal, keywords, abstract, category, doc_type, language, i18n, \
                    mineru_task_id, fs_synced_at, qdrant_collection, vector_db_id, pdf_size, md_size, zip_size, \
                    pdf_health, pdf_health_message, uploaded_by, created_at, updated_at \
             FROM documents WHERE id >= ? ORDER BY id LIMIT 128",
        ).bind(first_id).fetch_all(&mut *conn).await?;
        for doc in &docs {
            let result = sqlx::query("UPDATE documents SET meta = ? WHERE id = ?")
                .bind(sqlx::types::Json(from_legacy(doc)))
                .bind(doc.id)
                .execute(&mut *conn)
                .await?;
            anyhow::ensure!(
                result.rows_affected() == 1,
                "文献 #{} 元数据迁移失败",
                doc.id
            );
        }
        let Some(next) = docs.last().and_then(|doc| doc.id.checked_add(1)) else {
            break;
        };
        first_id = next;
    }
    for &(name, _) in PROJECTIONS {
        if name != "container_title" {
            sqlx::query(&format!("ALTER TABLE documents DROP COLUMN {name}"))
                .execute(&mut *conn)
                .await?;
        }
    }
    for ddl in generated {
        sqlx::query(&format!("ALTER TABLE documents ADD COLUMN {ddl}"))
            .execute(&mut *conn)
            .await?;
    }
    for (_, sql) in indexes {
        sqlx::query(&sql).execute(&mut *conn).await?;
    }
    Ok(())
}
