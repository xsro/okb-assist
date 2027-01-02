//! 文档管理路由。

use std::sync::Arc;
use std::sync::RwLock;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, head, post};
use tokio_stream::wrappers::ReceiverStream;
use serde::{de, Deserialize, Serialize};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::Row;

use crate::config::Settings;
use crate::database::Database;
use crate::models::Document;
use crate::paths;
use crate::services::pdf_meta::{
    extract_pdf_metadata_from_path_async, extract_pdf_report_from_path_async, normalize_doi,
};
use crate::services::image_cache;
use crate::services::bibtex;
use crate::services::ieee_csv;
use crate::services::urls;
use crate::services::dup_scan;
use crate::services::file_state;
use crate::services::citation::{self, CitationRecord};
use crate::auth;
use crate::routers::pipeline::run_crossref_or_heuristic;
use crate::services::i18n::{self, list_to_db};

use axum::http::{HeaderMap, HeaderValue};
use tokio::io::{AsyncSeekExt, AsyncReadExt};
use crate::utils::{calculate_file_hash_async, now_datetime, now_iso, sha256_hex_async};

/// 单个文档上传（PDF / Markdown / 资源包）的大小上限，与 router 上的 `DefaultBodyLimit` 一致。
/// 上传过程是流式的：这里只是一个提前中止的保险，不再靠把整份文件读进内存来判大小。
const MAX_DOC_UPLOAD_BYTES: u64 = 200 * 1024 * 1024;

/// 全局文件别名表（内存，重启即丢失）
/// 存储格式：alias -> (doc_id, expires_at_unix_timestamp)
/// 有效期由 config.json 的 alias_expiration_hours 控制，默认 1 小时。
static FILE_ALIASES: std::sync::OnceLock<RwLock<std::collections::HashMap<String, (i64, u64)>>> =
    std::sync::OnceLock::new();

fn aliases() -> &'static RwLock<std::collections::HashMap<String, (i64, u64)>> {
    FILE_ALIASES.get_or_init(|| RwLock::new(std::collections::HashMap::new()))
}

/// 通过别名查找文档 ID（自动过滤已过期的别名）
pub fn get_doc_by_alias(alias: &str) -> Option<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    aliases().read().unwrap().get(alias).and_then(|&(doc_id, expires_at)| {
        if now < expires_at {
            Some(doc_id)
        } else {
            None
        }
    })
}

/// 为文档生成/获取别名链接。
/// 返回 (alias, expires_at_iso_string)。
/// 如果已有未过期的别名则直接返回，否则生成新别名。
pub fn get_or_create_alias(doc_id: i64, year: Option<i64>, title: Option<&str>, expiration_hours: i64) -> (String, String) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let expires_at = now + (expiration_hours as u64) * 3600;

    // 先查找已有别名
    if let Some(existing) = aliases().read().unwrap().iter().find(|(_, &(id, exp))| id == doc_id && now < exp) {
        let alias = existing.0.clone();
        let expires_iso = DateTime::from_timestamp(expires_at as i64, 0)
            .unwrap_or_else(|| Utc::now())
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        return (alias, expires_iso);
    }

    // 生成新别名
    let y = year.map(|v| v.to_string()).unwrap_or_else(|| "unknown".to_string());
    let t = sanitize_alias_title(title);
    let rand_str: String = {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        (0..6).map(|_| rng.gen_range(b'a'..=b'z') as char).collect()
    };
    let alias = format!("{}_{}_{}{}.pdf", y, t, rand_str, doc_id);
    aliases().write().unwrap().insert(alias.clone(), (doc_id, expires_at));

    let expires_iso = DateTime::from_timestamp(expires_at as i64, 0)
        .unwrap_or_else(|| Utc::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    (alias, expires_iso)
}

/// 把标题变成可嵌进 URL 路径段的别名片段：取前 60 字符，空格与路径/URL 特殊字符换成 `_`
///
/// 不处理的话，标题里带 `/`（如「无人机/无人艇…」）的别名 `/assist/file/2025_无人机/无人艇…_abc123.pdf`
/// 会被拆成多段路径，`/assist/file/:filename` 的单段路由匹配不上 → 详情页「查看 PDF」得到 404。
fn sanitize_alias_title(title: Option<&str>) -> String {
    title
        .map(|t| {
            t.chars()
                .take(60)
                .map(|c| match c {
                    '/' | '\\' | '?' | '#' | '%' | '&' | '+' | ' ' => '_',
                    c if c.is_control() => '_',
                    c => c,
                })
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "untitled".to_string())
}

/// 从别名文件名中提取文档 ID。
///
/// 别名格式: `{year}_{short_title}_{6 位随机字母}{doc_id}.pdf`
/// 当别名已过期、内存中已不存在时，可借此从文件名恢复 doc_id。
pub fn extract_doc_id_from_alias(alias: &str) -> Option<i64> {
    let stem = alias.strip_suffix(".pdf")?;
    let last_part = stem.rsplit('_').next()?;
    // last_part = {6 位随机字母}{doc_id}
    if last_part.len() <= 6 {
        return None;
    }
    last_part[6..].parse::<i64>().ok()
}

// ── 流式上传工具 ────────────────────────────────────────

/// 临时上传文件的守卫：未被 `take()` 消费时，`Drop` 会删掉文件。
pub(crate) struct TempUpload {
    path: Option<std::path::PathBuf>,
}

impl TempUpload {
    fn path(&self) -> &std::path::Path {
        self.path.as_deref().expect("临时文件已被取走")
    }

    fn take(&mut self) -> std::path::PathBuf {
        self.path.take().expect("临时文件已被取走")
    }
}

impl Drop for TempUpload {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 上传临时目录：取 `pdf_path` 模板的上两级目录（`data/pdfs/{id}/{id}.pdf` → `data/pdfs`），
/// 保证与最终位置同一文件系统，后面可以 rename 而不是跨设备复制。
pub(crate) fn upload_temp_dir(settings: &Settings) -> std::path::PathBuf {
    let sample = paths::get_pdf_path(settings, 0);
    std::path::Path::new(&sample)
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("data/pdfs"))
}

/// 生成上传临时文件路径（文件名只用来辨识临时文件，只用安全字符并截断）。
fn temp_upload_path(temp_dir: &std::path::Path, filename_hint: &str) -> std::path::PathBuf {
    let safe_hint: String = filename_hint
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    temp_dir.join(format!(
        ".upload-{}-{}-{}.part",
        std::process::id(),
        chrono::Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or_default(),
        safe_hint
    ))
}

/// 把 multipart 的文件字段流式写进临时文件，边写边算 sha256。
///
/// 返回 `(临时文件守卫, 字节数, sha256 hex)`；超过 `max_bytes` 立即中止
/// 并删除临时文件。
async fn stream_field_to_temp_file(
    field: &mut axum::extract::multipart::Field<'_>,
    temp_dir: &std::path::Path,
    filename_hint: &str,
    max_bytes: u64,
) -> Result<(TempUpload, u64, String), String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    if let Err(e) = tokio::fs::create_dir_all(temp_dir).await {
        return Err(format!("创建上传临时目录失败: {e}"));
    }

    let tmp_path = temp_upload_path(temp_dir, filename_hint);

    let guard = TempUpload {
        path: Some(tmp_path.clone()),
    };
    let mut file = match tokio::fs::File::create(&tmp_path).await {
        Ok(f) => f,
        Err(e) => return Err(format!("无法创建临时文件: {e}")),
    };

    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let result: Result<(), String> = loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                written += chunk.len() as u64;
                if written > max_bytes {
                    break Err(format!(
                        "文件过大（上限 {} MB）",
                        max_bytes / 1024 / 1024
                    ));
                }
                hasher.update(&chunk);
                if let Err(e) = file.write_all(&chunk).await {
                    break Err(format!("写入临时文件失败: {e}"));
                }
            }
            Ok(None) => break Ok(()),
            Err(e) => break Err(format!("读取上传数据失败: {e}")),
        }
    };
    let flushed = file.flush().await;
    drop(file);
    result?;
    flushed.map_err(|e| format!("刷新临时文件失败: {e}"))?;

    Ok((guard, written, hex::encode(hasher.finalize())))
}

/// 把临时文件搬到最终位置：优先 `rename`（同一文件系统，零拷贝），失败再退化为复制。
async fn persist_temp_file(mut temp: TempUpload, target: &str) -> std::io::Result<()> {
    let src = temp.take();
    if let Some(parent) = std::path::Path::new(target).parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    match tokio::fs::rename(&src, target).await {
        Ok(()) => Ok(()),
        Err(_) => {
            let copied = tokio::fs::copy(&src, target).await.map(|_| ());
            let _ = tokio::fs::remove_file(&src).await;
            copied
        }
    }
}

/// 访客（未登录）可读的公开端点前缀（`system.json` 的 `public_detail_enabled` 控制是否放行）：
/// `public/:id` 给书目信息，`public/by-doi/*doi` 只给 DOI 对应的文档 ID。
pub const PUBLIC_DETAIL_PREFIX: &str = "/assist/api/documents/public/";

pub fn router() -> axum::Router<()> {
    axum::Router::new()
        // 访客公开详情：**必须**注册在 `/assist/api/documents/:id` 之前（静态段优先）
        .route("/assist/api/documents/public/:id/", get(get_public_document))
        .route("/assist/api/documents/public/:id", get(get_public_document))
        // DOI → 文档 ID（`/assist/doi/{doi}` 短链用）：DOI 必然带 `/`，所以用通配符收整段余量，
        // 同时兼容前端 `encodeURIComponent` 后的 `%2F`（axum 的 Path 会自动解码）。
        .route("/assist/api/documents/public/by-doi/*doi", get(resolve_public_doc_id_by_doi))
        .route("/assist/api/stats/facets/", get(stats_facets))
        .route("/assist/api/stats/facets", get(stats_facets))
        .route("/assist/api/markdown/batch/", get(markdown_batch_get).post(markdown_batch_post))
        .route("/assist/api/markdown/batch", get(markdown_batch_get).post(markdown_batch_post))
        .route("/assist/api/markdown/export/", get(markdown_export))
        .route("/assist/api/markdown/export", get(markdown_export))
        .route("/assist/api/documents/", get(list_documents).post(upload_document))
        .route("/assist/api/documents", get(list_documents).post(upload_document))
        .route("/assist/api/documents/upload/", post(upload_document))
        .route("/assist/api/documents/upload", post(upload_document))
        .route("/assist/api/documents/register/", post(register_document_by_path))
        .route("/assist/api/documents/register", post(register_document_by_path))
        .route("/assist/api/documents/import-bibtex/", post(import_bibtex))
        .route("/assist/api/documents/import-bibtex", post(import_bibtex))
        .route("/assist/api/documents/similar-titles/", get(find_similar_titles))
        .route("/assist/api/documents/similar-titles", get(find_similar_titles))
        .route("/assist/api/documents/similar-dois/", get(find_similar_dois))
        .route("/assist/api/documents/similar-dois", get(find_similar_dois))
        // 去重检测记录（写在 system.json 的 tmp_folder_path 下）：GET 读上次结果，POST 重新比较
        .route("/assist/api/documents/duplicate-scan/", get(duplicate_scan_get).post(duplicate_scan_run))
        .route("/assist/api/documents/duplicate-scan", get(duplicate_scan_get).post(duplicate_scan_run))
        .route("/assist/api/documents/merge/", post(merge_documents))
        .route("/assist/api/documents/merge", post(merge_documents))
        .route("/assist/api/documents/vector-dbs/", get(list_vector_dbs))
        .route("/assist/api/documents/vector-dbs", get(list_vector_dbs))
        .route("/assist/api/documents/doc-types/", get(list_doc_types))
        .route("/assist/api/documents/doc-types", get(list_doc_types))
        .route("/assist/api/documents/search/", get(semantic_search))
        .route("/assist/api/documents/search", get(semantic_search))
        .route("/assist/api/documents/search-info/", get(search_info))
        .route("/assist/api/documents/search-info", get(search_info))
        .route("/assist/api/documents/grep-search/", get(grep_search))
        .route("/assist/api/documents/grep-search", get(grep_search))
        .route("/assist/api/documents/by-hash/:hash/", get(by_hash))
        .route("/assist/api/documents/by-hash/:hash", get(by_hash))
        .route("/assist/api/documents/by-doi/:doi/", get(by_doi))
        .route("/assist/api/documents/by-doi/:doi", get(by_doi))
        .route("/assist/api/documents/diff-dois/", post(diff_dois))
        .route("/assist/api/documents/diff-dois", post(diff_dois))
        .route("/assist/api/documents/diff-hashes/", post(diff_hashes))
        .route("/assist/api/documents/diff-hashes", post(diff_hashes))
        .route("/assist/api/documents/doi-hash-index/", get(doi_hash_index))
        .route("/assist/api/documents/doi-hash-index", get(doi_hash_index))
        .route("/assist/api/documents/:id/", get(get_document).put(update_document).delete(delete_document))
        .route("/assist/api/documents/:id", get(get_document).put(update_document).delete(delete_document))
        .route("/assist/api/documents/:id/info/", get(get_document_info).post(save_document_info))
        .route("/assist/api/documents/:id/info", get(get_document_info).post(save_document_info))
        .route("/assist/api/documents/:id/image/:filename/", get(get_image_from_zip))
        .route("/assist/api/documents/:id/image/:filename", get(get_image_from_zip))
        .route("/assist/api/documents/:id/markdown/", get(get_markdown).put(update_markdown))
        .route("/assist/api/documents/:id/markdown", get(get_markdown).put(update_markdown))
        .route("/assist/api/documents/:id/markdown/lines/", axum::routing::put(update_markdown_lines))
        .route("/assist/api/documents/:id/markdown/lines", axum::routing::put(update_markdown_lines))
        .route("/assist/api/documents/:id/toc/", get(get_toc))
        .route("/assist/api/documents/:id/toc", get(get_toc))
        .route("/assist/api/documents/:id/parse-result/", post(upload_parse_result))
        .route("/assist/api/documents/:id/parse-result", post(upload_parse_result))
        .route("/assist/api/documents/:id/pdf/", get(get_pdf).post(replace_pdf).head(check_pdf_exists))
        .route("/assist/api/documents/:id/pdf", get(get_pdf).post(replace_pdf).head(check_pdf_exists))
        .route("/assist/api/documents/:id/file-alias/", get(file_alias))
        .route("/assist/api/documents/:id/file-alias", get(file_alias))
        .route("/assist/api/documents/:id/rehash/", post(rehash_document))
        .route("/assist/api/documents/:id/rehash", post(rehash_document))
        .route("/assist/api/documents/:id/replace-markdown/", post(replace_markdown))
        .route("/assist/api/documents/:id/replace-markdown", post(replace_markdown))
        .route("/assist/api/documents/:id/replace-asset/", post(replace_asset))
        .route("/assist/api/documents/:id/replace-asset", post(replace_asset))
        .route("/assist/api/documents/:id/chunks/", get(get_markdown_chunks))
        .route("/assist/api/documents/:id/chunks", get(get_markdown_chunks))
        .route("/assist/api/documents/:id/pdf-info/", get(get_pdf_info))
        .route("/assist/api/documents/:id/pdf-info", get(get_pdf_info))
        .route("/assist/api/documents/:id/crossref/", get(get_crossref_record))
        .route("/assist/api/documents/:id/tex", get(super::tex::info).post(super::tex::prepare))
        .route("/assist/api/documents/:id/tex/read", get(super::tex::read))
        .route("/assist/api/documents/:id/crossref", get(get_crossref_record))
        .route("/assist/api/documents/:id/citation/", get(get_citation))
        .route("/assist/api/documents/:id/citation", get(get_citation))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_DOC_UPLOAD_BYTES as usize))
}

/// 列表查询参数
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    pub q: Option<String>,
    pub doc_type_filter: Option<String>,
    pub search_fields: Option<String>,
    pub sort_by: Option<String>,
    pub sort_order: Option<String>,
    // 扩展筛选参数（除分页/关键词/排序外的精确条件）
    pub category: Option<String>,
    pub year: Option<i64>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
    /// 按文档 ID 精确筛选（对应 id:1）
    pub id: Option<i64>,
    /// 按文档 ID 范围筛选（对应 id:1-30 / id:>10）
    pub id_min: Option<i64>,
    pub id_max: Option<i64>,
    pub journal: Option<String>,
    /// 单一作者精确筛选（用于 author:xxx 语法）
    pub authors: Option<String>,

    // ── 文件事实筛选（取代原 `status_filter`）──
    /// PDF 三态：`present` / `absent` / `unknown`（逗号多选 = OR）
    pub pdf_state: Option<String>,
    /// Markdown 三态
    pub md_state: Option<String>,
    /// 图片资源包三态
    pub zip_state: Option<String>,
    /// 文件事实是否已同步过：`1` / `0`（与三态正交）
    pub synced: Option<String>,
    /// 便捷布尔：`has_pdf=1/0`（0 含未同步）
    pub has_pdf: Option<String>,
    pub has_md: Option<String>,
    pub has_zip: Option<String>,
    pub pdf_size_min: Option<i64>,
    pub pdf_size_max: Option<i64>,
    pub md_size_min: Option<i64>,
    pub md_size_max: Option<i64>,
    pub zip_size_min: Option<i64>,
    pub zip_size_max: Option<i64>,
    /// PDF 健康状态：`ok` / `warning` / `error` / `missing` / `unchecked`（逗号多选）
    pub pdf_health: Option<String>,
}

/// 文档输出格式
#[derive(Debug, Serialize)]
pub struct DocumentOut {
    pub id: i64,
    pub is_arxiv_doi: bool,
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    /// 多个 URL（每行一个）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(rename = "abstract", skip_serializing_if = "Option::is_none")]
    pub abstract_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// 翻译元数据（JSON 对象：语言码 → 字段）。基础列存 PDF 主要语言，本字段只存翻译；
    /// 无翻译时恒定为 `{}`（不跳过，方便前端直接用）。
    pub i18n: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mineru_task_id: Option<String>,
    /// 文件事实是否已同步过（false = 状态未知）
    pub synced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_synced_at: Option<String>,
    pub has_pdf: bool,
    pub has_md: bool,
    pub has_zip: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indexed_dbs: Option<Vec<String>>,
    pub pdf_size: Option<i64>,
    pub md_size: Option<i64>,
    pub zip_size: Option<i64>,
    /// PDF 健康检查结果：`ok` / `warning` / `error` / `missing`（`null` = 未检查）。
    /// 恒定下发（不跳过 `null`），便于调用方区分「未检查」与「字段缺失」。
    pub pdf_health: Option<String>,
    /// 健康检查原因
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_health_message: Option<String>,
    /// 已写入的 Qdrant collection（数据库列，索引成功后回填）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qdrant_collection: Option<String>,
    /// 上次索引使用的向量库 ID（数据库列）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_db_id: Option<String>,
    /// 进程内的活动任务（**不是**数据库记录；前端用它自行推导「解析中/进度」）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_task: Option<RuntimeTaskOut>,
    /// 进程内记录的最近一次失败原因（**不是**数据库记录；前端用它自行推导 `error`）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 上传者 / 创建者用户 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// 活动任务的输出结构（供前端自行推导「解析中」与进度）
#[derive(Debug, Serialize)]
pub struct RuntimeTaskOut {
    /// `parse` / `extract` / `index` / `hash` / `pdf-health` …
    pub task_type: String,
    pub message: String,
    /// 0-100
    pub progress: f64,
}

const DOC_COLUMNS: &str = "id, filename, file_hash, title, authors, CAST(NULLIF(year, '') AS INTEGER) AS year, doi, url, source, journal, \
    keywords, abstract, category, doc_type, language, i18n, mineru_task_id, fs_synced_at, \
    qdrant_collection, vector_db_id, created_at, updated_at, \
    pdf_size, md_size, zip_size, pdf_health, pdf_health_message, uploaded_by";

/// 查询文档已索引的向量数据库列表（仅 indexed 状态）
async fn indexed_dbs(db: &Database, doc_id: i64) -> Option<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT vector_db_id FROM document_vector_index \
         WHERE document_id = ? AND status = 'indexed' ORDER BY vector_db_id",
    )
    .bind(doc_id)
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    if rows.is_empty() {
        None
    } else {
        Some(rows.into_iter().map(|(v,)| v).collect())
    }
}

fn file_size(path: &str) -> Option<i64> {
    std::fs::metadata(path).ok().map(|m| m.len() as i64)
}

/// 同步文档的文件大小信息到数据库（写时同步用）。
/// 对 pdf、md、zip 三个文件执行 stat 并更新数据库列（`fs_synced_at` 一并刷新）。
///
/// 这三列是「文件事实」的唯一来源：文献状态、列表筛选、批量选文档全靠它们，
/// **新增任何会动 PDF/MD/ZIP 的写路径都必须调用本函数**。
pub async fn sync_doc_file_sizes(db: &Database, settings: &Settings, doc_id: i64) {
    let pdf_size = file_size(&paths::get_pdf_path(settings, doc_id));
    let md_size = file_size(&paths::get_markdown_path(settings, doc_id));
    let zip_size = file_size(&paths::get_asset_path(settings, doc_id));
    let _ = sqlx::query(
        "UPDATE documents SET pdf_size = ?, md_size = ?, zip_size = ?, fs_synced_at = ?, updated_at = ? WHERE id = ?"
    )
    .bind(pdf_size)
    .bind(md_size)
    .bind(zip_size)
    .bind(now_iso())
    .bind(now_iso())
    .bind(doc_id)
    .execute(db.pool())
    .await;
}

async fn doc_to_out(doc: &Document, settings: &Settings, db: &Database) -> DocumentOut {
    // 只输出「数据库记录 + 运行时事实」，**不再**在这里推导 status / status_message：
    // 展示用的状态由前端（`utils/docStatus.ts`）根据这些原始字段自行组合，便于给出更细的文案。
    // 列表零 stat：所有文件大小都来自写时同步的列。
    let runtime_task = crate::routers::pipeline::runtime_task(doc.id).map(|t| RuntimeTaskOut {
        task_type: t.task_type,
        message: t.message,
        progress: t.progress,
    });
    let last_error = file_state::last_error(doc.id);

    DocumentOut {
        id: doc.id,
        is_arxiv_doi: doc.doi.as_deref().is_some_and(crate::services::arxiv::is_arxiv_doi),
        filename: doc.filename.clone(),
        file_path: Some(paths::get_pdf_path(settings, doc.id)),
        markdown_path: Some(paths::get_markdown_path(settings, doc.id)),
        file_hash: doc.file_hash.clone(),
        title: doc.title.clone(),
        authors: doc.authors.clone(),
        year: doc.year,
        doi: doc.doi.clone(),
        url: doc.url.clone(),
        source: doc.source.clone(),
        journal: doc.journal.clone(),
        keywords: doc.keywords.clone(),
        abstract_text: doc.abstract_text.clone(),
        category: doc.category.clone(),
        doc_type: doc.doc_type.clone(),
        language: doc.language.clone(),
        i18n: i18n::value_from_db(doc.i18n.as_deref()),
        mineru_task_id: doc.mineru_task_id.clone(),
        synced: doc
            .fs_synced_at
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        fs_synced_at: doc.fs_synced_at.clone(),
        has_pdf: doc.has_pdf(),
        has_md: doc.has_md(),
        has_zip: doc.has_zip(),
        indexed_dbs: indexed_dbs(db, doc.id).await,
        pdf_size: doc.pdf_size,
        md_size: doc.md_size,
        zip_size: doc.zip_size,
        pdf_health: doc.pdf_health.clone(),
        pdf_health_message: doc.pdf_health_message.clone(),
        qdrant_collection: doc.qdrant_collection.clone(),
        vector_db_id: doc.vector_db_id.clone(),
        runtime_task,
        last_error,
        uploaded_by: doc.uploaded_by.clone(),
        created_at: doc.created_at.clone(),
        updated_at: doc.updated_at.clone(),
    }
}

pub(crate) async fn fetch_doc(db: &Database, id: i64) -> Result<Option<Document>, String> {
    sqlx::query_as::<_, Document>(&format!("SELECT {} FROM documents WHERE id = ?", DOC_COLUMNS))
        .bind(id)
        .fetch_optional(db.pool())
        .await
        .map_err(|e| e.to_string())
}

/// 查找下一个可用（最小的未被占用的）ID
/// 「最小空号」SQL 表达式：用于 `INSERT ... SELECT` 的 `id` 列。
///
/// - `id = 1` 空缺 → `1`；
/// - 否则取最小的 `id + 1` 缺口；
/// - 全连续（没有空号）→ `NULL`，SQLite 对 `INTEGER PRIMARY KEY` 会自动分配 `max(id) + 1`。
///
/// 空号计算与插入在**同一条语句**里完成（SQLite 的写锁会把并发写串行化），
/// 所以两个并发请求不会拿到同一个号；这一点比「先 SELECT 再 INSERT」可靠。
const NEXT_GAP_ID_SQL: &str = "CASE \
    WHEN NOT EXISTS (SELECT 1 FROM documents WHERE id = 1) THEN 1 \
    ELSE (SELECT MIN(t.id + 1) FROM documents t \
          WHERE NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = t.id + 1)) \
    END";

/// 执行「带空号计算」的 INSERT，并对 `documents.id` 唯一约束冲突重试几次。
///
/// 同一进程/多个进程的并发写本来就会被 SQLite 写锁串行化（`INSERT ... SELECT` 是单条语句），
/// 这里的重试只兜底极端情况（例如外部脚本手写了 id、或有旧版本代码同时插入了同一个号）。
async fn insert_with_gap_retry<F, Fut>(mut run: F) -> Result<i64, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<sqlx::sqlite::SqliteQueryResult, sqlx::Error>>,
{
    const ATTEMPTS: usize = 3;
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        match run().await {
            Ok(result) => return Ok(result.last_insert_rowid()),
            Err(e) => {
                let msg = e.to_string();
                let conflict = msg.contains("UNIQUE constraint failed: documents.id");
                if conflict && attempt + 1 < ATTEMPTS {
                    // 让出一次调度，然后重新算空号（下一条语句会看到新的行）
                    last = msg;
                    tokio::task::yield_now().await;
                    continue;
                }
                return Err(msg);
            }
        }
    }
    Err(last)
}

/// 可搜索字段名 → SQL 列名映射
const SEARCHABLE_COLUMNS: &[(&str, &str)] = &[
    ("title", "title"),
    ("authors", "authors"),
    ("keywords", "keywords"),
    ("abstract", "abstract"),
    ("journal", "journal"),
    ("doi", "doi"),
    ("source", "source"),
    ("filename", "filename"),
    ("category", "category"),
    ("doc_type", "doc_type"),
    ("language", "language"),
];

/// 可排序字段名 → SQL 列名映射
///
/// 注意：`status` 已不再可排序（它不再是数据库列）。
const SORTABLE_COLUMNS: &[(&str, &str)] = &[
    ("id", "id"),
    ("title", "title"),
    ("authors", "authors"),
    ("year", "year"),
    ("doc_type", "doc_type"),
    ("journal", "journal"),
    ("language", "language"),
    ("doi", "doi"),
    ("category", "category"),
    ("created_at", "created_at"),
    ("updated_at", "updated_at"),
    ("pdf_size", "pdf_size"),
    ("md_size", "md_size"),
    ("zip_size", "zip_size"),
    ("fs_synced_at", "fs_synced_at"),
];

fn column_for(field: &str, table: &[(&str, &str)]) -> Option<String> {
    table
        .iter()
        .find(|(k, _)| *k == field)
        .map(|(_, col)| col.to_string())
}

async fn list_documents(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Query(params): Query<ListQuery>,
) -> Response {
    let page = params.page.unwrap_or(1).max(1);
    let page_size = params.page_size.unwrap_or(50).clamp(1, 500);
    let offset = (page - 1) * page_size;

    let mut conditions: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();

    if let Some(q) = &params.q {
        if !q.trim().is_empty() {
            // 解析搜索字段；为空时使用默认字段（title/authors/filename）
            let mut cols: Vec<String> = Vec::new();
            if let Some(sf) = &params.search_fields {
                for f in sf.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    if let Some(c) = column_for(f, SEARCHABLE_COLUMNS) {
                        cols.push(c);
                    }
                }
            }
            if cols.is_empty() {
                cols = vec!["title".to_string(), "authors".to_string(), "filename".to_string()];
            }
            let like = format!("%{}%", q.trim());
            let ors = cols
                .iter()
                .map(|c| format!("{} LIKE ?", c))
                .collect::<Vec<_>>()
                .join(" OR ");
            conditions.push(format!("({})", ors));
            for _ in 0..cols.len() {
                binds.push(like.clone());
            }
        }
    }
    // ── 文件事实筛选（取代原 `status_filter`）──
    for (kind, raw) in [
        (file_state::FileKind::Pdf, params.pdf_state.as_deref()),
        (file_state::FileKind::Md, params.md_state.as_deref()),
        (file_state::FileKind::Zip, params.zip_state.as_deref()),
    ] {
        match state_condition(kind, raw) {
            Ok(Some(cond)) => conditions.push(cond),
            Ok(None) => {}
            Err(detail) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail })))
                    .into_response()
            }
        }
    }

    if let Some(raw) = params.synced.as_deref().filter(|s| !s.trim().is_empty()) {
        match parse_bool_param(raw) {
            Some(true) => conditions.push("fs_synced_at IS NOT NULL".to_string()),
            Some(false) => conditions.push("fs_synced_at IS NULL".to_string()),
            None => {
                return (StatusCode::BAD_REQUEST, Json(json!({"detail": "synced 只接受 1/0"})))
                    .into_response()
            }
        }
    }

    for (kind, raw) in [
        (file_state::FileKind::Pdf, params.has_pdf.as_deref()),
        (file_state::FileKind::Md, params.has_md.as_deref()),
        (file_state::FileKind::Zip, params.has_zip.as_deref()),
    ] {
        let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else { continue };
        match parse_bool_param(raw) {
            Some(want) => conditions.push(file_state::has_condition(kind, want)),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"detail": format!("has_{} 只接受 1/0", kind.key())})),
                )
                    .into_response();
            }
        }
    }

    for (column, min, max) in [
        ("pdf_size", params.pdf_size_min, params.pdf_size_max),
        ("md_size", params.md_size_min, params.md_size_max),
        ("zip_size", params.zip_size_min, params.zip_size_max),
    ] {
        if let Some(v) = min {
            conditions.push(format!("COALESCE({}, 0) >= CAST(? AS INTEGER)", column));
            binds.push(v.to_string());
        }
        if let Some(v) = max {
            conditions.push(format!("COALESCE({}, 0) <= CAST(? AS INTEGER)", column));
            binds.push(v.to_string());
        }
    }

    if let Some(raw) = params.pdf_health.as_deref().filter(|s| !s.trim().is_empty()) {
        let mut values: Vec<String> = Vec::new();
        let mut include_unchecked = false;
        for item in raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            match item.to_ascii_lowercase().as_str() {
                "ok" | "warning" | "error" | "missing" => values.push(item.to_ascii_lowercase()),
                "unchecked" | "none" | "null" => include_unchecked = true,
                _ => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "detail": format!(
                                "pdf_health 取值非法：{}（仅支持 ok / warning / error / missing / unchecked）",
                                item
                            )
                        })),
                    )
                        .into_response();
                }
            }
        }
        if !values.is_empty() {
            let placeholders = values.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let cond = format!("pdf_health IN ({})", placeholders);
            conditions.push(if include_unchecked {
                format!("({} OR pdf_health IS NULL)", cond)
            } else {
                format!("({})", cond)
            });
            binds.extend(values);
        } else if include_unchecked {
            conditions.push("pdf_health IS NULL".to_string());
        }
    }
    if let Some(dt) = &params.doc_type_filter {
        // 归一化后再比对：前端/API 传 `article`、`journal`、`book_section` 这类历史同义词
        // 也能命中库里统一后的标准值（否则一改词表，旧筛选条件就全空）。
        let types = crate::services::doc_type::normalize_many(dt);
        if !types.is_empty() {
            let placeholders = types.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            conditions.push(format!("doc_type IN ({})", placeholders));
            binds.extend(types);
        }
    }
    if let Some(year) = params.year {
        conditions.push("year = ?".to_string());
        binds.push(year.to_string());
    }
    if let Some(year_min) = params.year_min {
        conditions.push("year >= ?".to_string());
        binds.push(year_min.to_string());
    }
    if let Some(year_max) = params.year_max {
        conditions.push("year <= ?".to_string());
        binds.push(year_max.to_string());
    }
    if let Some(id) = params.id {
        conditions.push("id = ?".to_string());
        binds.push(id.to_string());
    }
    if let Some(id_min) = params.id_min {
        conditions.push("id >= ?".to_string());
        binds.push(id_min.to_string());
    }
    if let Some(id_max) = params.id_max {
        conditions.push("id <= ?".to_string());
        binds.push(id_max.to_string());
    }
    if let Some(journal) = &params.journal {
        if !journal.trim().is_empty() {
            conditions.push("journal LIKE ?".to_string());
            binds.push(format!("%{}%", journal.trim()));
        }
    }
    if let Some(authors) = &params.authors {
        if !authors.trim().is_empty() {
            conditions.push("authors LIKE ?".to_string());
            binds.push(format!("%{}%", authors.trim()));
        }
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };

    let count_sql = format!("SELECT COUNT(*) FROM documents{}", where_clause);
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql);
    for b in &binds {
        count_query = count_query.bind(b);
    }
    let total: i64 = count_query.fetch_one(db.pool()).await.unwrap_or(0);

    // 排序：sort_by + sort_order（默认 created_at desc）
    let sort_col = params
        .sort_by
        .as_deref()
        .and_then(|f| column_for(f, SORTABLE_COLUMNS))
        .unwrap_or_else(|| "created_at".to_string());
    let order_dir = if params.sort_order.as_deref() == Some("asc") { "ASC" } else { "DESC" };
    let order = format!("ORDER BY {} {}", sort_col, order_dir);

    let sql = format!(
        "SELECT {} FROM documents{} {} LIMIT ? OFFSET ?",
        DOC_COLUMNS, where_clause, order
    );

    let mut query = sqlx::query_as::<_, Document>(&sql);
    for b in &binds {
        query = query.bind(b);
    }
    let docs: Vec<Document> = query
        .bind(page_size)
        .bind(offset)
        .fetch_all(db.pool())
        .await
        .unwrap_or_default();

    let mut items: Vec<DocumentOut> = Vec::with_capacity(docs.len());
    for d in &docs {
        items.push(doc_to_out(d, &settings, &db).await);
    }
    let total_pages = (total as f64 / page_size as f64).ceil() as i64;

    Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "total_pages": total_pages,
    }))
    .into_response()
}

/// 解析 `1/0`、`true/false`、`yes/no` 形式的布尔参数
fn parse_bool_param(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

async fn get_document(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    // 单篇详情：实时 stat 一次并回写（列表用同步列，详情页保持与磁盘一致）
    if matches!(fetch_doc(&db, id).await, Ok(Some(_))) {
        sync_doc_file_sizes(&db, &settings, id).await;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

/// 访客可见的文献公开信息（`GET /assist/api/documents/public/:id`）。
///
/// 字段刻意收窄：只含书目元数据与摘要（含翻译），**不含**文件名、文件哈希、
/// 文件大小、PDF 健康、已索引库、运行时任务/错误与时间戳。
#[derive(Debug, Serialize)]
pub struct PublicDocumentOut {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(rename = "abstract", skip_serializing_if = "Option::is_none")]
    pub abstract_text: Option<String>,
    /// 翻译（与 `DocumentOut.i18n` 同结构）
    pub i18n: Value,
}

impl PublicDocumentOut {
    /// 从数据库记录里只取出可公开的字段（其余一律不下发）
    pub fn from_doc(doc: &Document) -> Self {
        Self {
            id: doc.id,
            title: doc.title.clone(),
            authors: doc.authors.clone(),
            journal: doc.journal.clone(),
            year: doc.year,
            doc_type: doc.doc_type.clone(),
            doi: doc.doi.clone(),
            source: doc.source.clone(),
            category: doc.category.clone(),
            language: doc.language.clone(),
            keywords: doc.keywords.clone(),
            abstract_text: doc.abstract_text.clone(),
            i18n: i18n::value_from_db(doc.i18n.as_deref()),
        }
    }
}

/// 访客公开详情（匿名可读，仅在 `system.json` 的 `public_detail_enabled = true` 时由
/// `token_middleware` 放行）。不做实时 stat、不查向量索引，避免任何副作用与信息泄露。
async fn get_public_document(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Path(id): Path<i64>,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => {
            (StatusCode::OK, Json(json!(PublicDocumentOut::from_doc(&doc)))).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

/// 元数据更新请求体。
///
/// 语义（与旧的 `COALESCE` 实现不同，现在可以真正清空字段）：
/// - **键缺省** = 不修改该字段；
/// - **空串 / 纯空白** = 清空为 `NULL`；
/// - 其他值 = 写入（自动去首尾空白，DOI / `doc_type` 额外归一化）。
#[derive(Debug, Deserialize)]
pub struct UpdateDocumentBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub authors: Option<String>,
    /// 年份：键缺省 = 不修改；`null` / 空串 = 清空；数字（或数字字符串）= 写入。
    /// 用 `Option<Option<i64>>` 才能把「没说」和「显式清空」区分开，
    /// 也因此能把前端 `<input type="number">` 清空后拿到的 `""` 当成清空而不是 422。
    #[serde(default, deserialize_with = "de_optional_year")]
    pub year: Option<Option<i64>>,
    #[serde(default)]
    pub doi: Option<String>,
    /// 多个 URL：键缺省 = 不修改；空串 = 清空；多行文本每行一个 URL（自动去重）
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub journal: Option<String>,
    #[serde(default)]
    pub keywords: Option<String>,
    /// 摘要：`DocumentOut` 下发的键是 `abstract`，这里两种写法都接受
    /// （历史上前端只发 `abstract`，结构体却只认 `abstract_text`，导致摘要永远存不进去）。
    #[serde(default, alias = "abstract")]
    pub abstract_text: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub doc_type: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    /// 翻译元数据：`{"en":{"title":…,"authors":…,"journal":…,"keywords":…,"abstract":…}}`。
    /// 键缺省 = 不修改；`null` = 清空；对象 = 整体替换（服务端会校验并规整）。
    /// 用 `Option<Option<Value>>` 才能区分「没说」与「显式清空」；
    /// `Option` 的默认反序列化会把 `null` 也当成 `None`，所以这里用自定义函数。
    #[serde(default, deserialize_with = "de_optional_i18n")]
    pub i18n: Option<Option<Value>>,
}

/// 空串 / 纯空白 → `NULL`（元数据里 `""` 与 `NULL` 语义相同，统一成 `NULL` 便于比较与展示）
fn blank_to_none(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `i18n` 的宽松反序列化：键缺省 → `None`（不修改）；`null` → `Some(None)`（清空）；
/// 其他 JSON 值 → `Some(Some(value))`（由 `i18n::from_value` 校验）。
fn de_optional_i18n<'de, D>(deserializer: D) -> Result<Option<Option<Value>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(match raw {
        Value::Null => Some(None),
        other => Some(Some(other)),
    })
}

/// `year` 的宽松反序列化：`null` / `""` / 纯空白 → 清空；数字或数字字符串 → 写入。
/// 键缺省时由 `#[serde(default)]` 得到 `None`（= 不修改），不会走到这里。
fn de_optional_year<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(match raw {
        Value::Null => Some(None),
        Value::Number(n) => match n.as_i64() {
            Some(y) => Some(Some(y)),
            None => return Err(de::Error::custom("year 需为整数或 null")),
        },
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Some(None)
            } else {
                match t.parse::<i64>() {
                    Ok(y) => Some(Some(y)),
                    Err(_) => return Err(de::Error::custom(format!("year 不是整数：{s}"))),
                }
            }
        }
        _ => return Err(de::Error::custom("year 需为整数或 null")),
    })
}

async fn update_document(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateDocumentBody>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }

    // 先读当前记录，再在内存里按「键缺省 = 不改、空串 = 清空」合并，最后整行写回：
    // 这样既能清空字段，也不需要对 12 个元数据字段拼动态 SQL。
    let mut doc = match fetch_doc(&db, id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response()
        }
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response()
        }
    };

    macro_rules! merge_text {
        ($field:ident) => {
            if let Some(raw) = body.$field {
                doc.$field = blank_to_none(raw);
            }
        };
    }

    merge_text!(title);
    merge_text!(authors);
    merge_text!(source);
    merge_text!(journal);
    merge_text!(keywords);
    merge_text!(abstract_text);
    merge_text!(category);
    if let Some(raw) = body.url {
        doc.url = urls::normalize_db(&raw);
    }
    if let Some(raw) = body.language {
        doc.language = match blank_to_none(raw) {
            None => None,
            Some(raw) => match i18n::normalize_lang_key(&raw) {
                Some(code) => Some(code),
                None => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "detail": format!(
                                "language 仅支持 2–3 位 ISO 语言码（如 en / zh）：{}",
                                raw
                            )
                        })),
                    )
                        .into_response();
                }
            },
        };
    }

    // 翻译：键缺省 = 不修改；`null` = 清空；对象 = 校验后整体替换
    if let Some(raw) = body.i18n {
        match raw {
            None => doc.i18n = None,
            Some(value) => match i18n::from_value(&value) {
                Ok(map) => doc.i18n = i18n::to_db(&map),
                Err(detail) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"detail": detail})))
                        .into_response()
                }
            },
        }
    }

    // 年份：`Some(None)` = 显式清空，`Some(Some(y))` = 写入，`None` = 不修改
    if let Some(year) = body.year {
        doc.year = year;
    }

    // DOI 写入前统一归一化（去 `https://doi.org/` 等前缀、去尾部标点），
    // 这样按 DOI 比对时才不会被 Zotero/Crossref 的写法差异影响；空串表示「清空」。
    if let Some(raw) = body.doi.as_deref() {
        doc.doi = normalize_doi(raw).and_then(|d| blank_to_none(d));
    }

    // 类型与抽取路径走同一套 Zotero 标准映射，避免手工填的值和模型填的值互不相认
    if let Some(raw) = body.doc_type {
        doc.doc_type = match blank_to_none(raw) {
            None => None,
            Some(raw) => {
                let normalized = crate::routers::pipeline::normalize_doc_type(&raw);
                // 用户/客户端填了同义词（`article`、`book_section` …）时告诉他落到了哪个标准值
                if normalized != raw.trim() {
                    tracing::info!(
                        "文档 {} 的 doc_type `{}` 归一下为 `{}`（{}）",
                        id,
                        raw.trim(),
                        normalized,
                        crate::services::doc_type::label(&normalized)
                    );
                }
                Some(normalized)
            }
        };
    }

    // 统一规整：基础语言为 en 时不留 en 镜像；与基础列完全相同的翻译值也丢掉
    let mut translations = i18n::parse(doc.i18n.as_deref());
    i18n::drop_translations_equal_to_base(&mut translations, &doc);
    doc.i18n = i18n::to_db(&translations);

    let result = sqlx::query(
        "UPDATE documents SET title = ?, authors = ?, year = ?, doi = ?, url = ?, source = ?, \
         journal = ?, keywords = ?, abstract = ?, category = ?, doc_type = ?, language = ?, \
         i18n = ?, updated_at = datetime('now') WHERE id = ?",
    )
    .bind(&doc.title)
    .bind(&doc.authors)
    .bind(doc.year)
    .bind(&doc.doi)
    .bind(&doc.url)
    .bind(&doc.source)
    .bind(&doc.journal)
    .bind(&doc.keywords)
    .bind(&doc.abstract_text)
    .bind(&doc.category)
    .bind(&doc.doc_type)
    .bind(&doc.language)
    .bind(&doc.i18n)
    .bind(id)
    .execute(db.pool())
    .await;

    match result {
        // 回传更新后的完整文档：前端此前把 `{status:"ok"}` 当成 Document 赋回，导致保存后页面字段全空
        Ok(r) if r.rows_affected() > 0 => {
            (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response()
        }
        Ok(_) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    }
}

async fn delete_document(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => {
            let _tex_guard = match super::tex::remove(&settings, id).await {
                Ok(guard) => guard,
                Err(resp) => return resp,
            };
            // 删除本地文件
            let _ = std::fs::remove_file(paths::get_pdf_path(&settings, id));
            let _ = std::fs::remove_file(paths::get_markdown_path(&settings, id));
            // 图片缓存同步失效，避免已删文档的 zip 继续占着内存
            image_cache::invalidate(id);
            let _ = doc;

            let result = sqlx::query("DELETE FROM documents WHERE id = ?")
                .bind(id)
                .execute(db.pool())
                .await;

            match result {
                Ok(r) if r.rows_affected() > 0 => (StatusCode::OK, Json(json!({"status": "ok", "deleted": id}))).into_response(),
                Ok(_) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response(),
                Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
            }
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Document not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

/// 合并请求体：将 source_ids 中的所有文档合并进 target_id。
#[derive(Debug, Deserialize)]
pub struct MergeDocumentsBody {
    pub target_id: i64,
    pub source_ids: Vec<i64>,
}

/// 将 source 的非空元数据填充到 target 的空字段中（去重合并时用）。
fn merge_metadata_into(target: &mut Document, source: &Document) {
    let fill = |t: &mut Option<String>, s: &Option<String>| {
        if t.as_deref().map_or(true, |v| v.trim().is_empty()) {
            *t = s.clone();
        }
    };
    fill(&mut target.title, &source.title);
    fill(&mut target.authors, &source.authors);
    if target.year.is_none() {
        target.year = source.year;
    }
    fill(&mut target.doi, &source.doi);
    let source_urls = urls::parse_list(source.url.as_deref().unwrap_or(""));
    target.url = urls::merge_into(target.url.as_deref(), &source_urls);
    fill(&mut target.source, &source.source);
    fill(&mut target.journal, &source.journal);
    fill(&mut target.keywords, &source.keywords);
    fill(&mut target.abstract_text, &source.abstract_text);
    fill(&mut target.category, &source.category);
    fill(&mut target.doc_type, &source.doc_type);
    fill(&mut target.language, &source.language);
    // 翻译：按语言、按字段只补空
    let source_i18n = i18n::parse(source.i18n.as_deref());
    if !source_i18n.is_empty() {
        let mut target_i18n = i18n::parse(target.i18n.as_deref());
        i18n::merge_missing(&mut target_i18n, &source_i18n);
        target.i18n = i18n::to_db(&target_i18n);
    }
}

/// 将重复文献合并进目标文献：填充目标空字段，删除源文献（文件 + 向量 + 记录）。
async fn merge_documents(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Json(body): Json<MergeDocumentsBody>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    // 去重并排除目标自身
    let mut source_ids: Vec<i64> = body
        .source_ids
        .into_iter()
        .filter(|id| *id != body.target_id)
        .collect();
    source_ids.sort_unstable();
    source_ids.dedup();

    let mut target = match fetch_doc(&db, body.target_id).await {
        Ok(Some(doc)) => doc,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": "目标文档不存在"}))).into_response();
        }
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response();
        }
    };

    // 逐个拉取源文档并合并元数据
    let mut merged_sources: Vec<i64> = Vec::new();
    for sid in &source_ids {
        if let Ok(Some(src)) = fetch_doc(&db, *sid).await {
            merge_metadata_into(&mut target, &src);
            merged_sources.push(*sid);
        }
    }

    if merged_sources.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "没有可合并的源文档"}))).into_response();
    }

    // 写回合并后的目标元数据
    let update = sqlx::query(
        "UPDATE documents SET title = ?, authors = ?, year = ?, doi = ?, url = ?, source = ?, \
         journal = ?, keywords = ?, abstract = ?, category = ?, doc_type = ?, language = ?, \
         i18n = ?, updated_at = datetime('now') WHERE id = ?",
    )
    .bind(&target.title)
    .bind(&target.authors)
    .bind(target.year)
    .bind(&target.doi)
    .bind(&target.url)
    .bind(&target.source)
    .bind(&target.journal)
    .bind(&target.keywords)
    .bind(&target.abstract_text)
    .bind(&target.category)
    .bind(&target.doc_type)
    .bind(&target.language)
    .bind(&target.i18n)
    .bind(target.id)
    .execute(db.pool())
    .await;

    if let Err(e) = update {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }

    // 删除源文档：向量点 + 本地文件 + 索引记录 + 数据库记录
    let mut deleted: Vec<i64> = Vec::new();
    for sid in &merged_sources {
        let _tex_guard = match super::tex::remove(&settings, *sid).await {
            Ok(guard) => guard,
            Err(resp) => return resp,
        };
        // 删除向量点（异步，失败不影响主流程）
        if let Ok(adapter) = crate::services::vector_db::get_vector_db(None) {
            let _ = adapter.delete_document(0, *sid).await;
        }
        // 删除本地文件（PDF、Markdown、元信息、资产包、Crossref 缓存）
        let _ = std::fs::remove_file(paths::get_pdf_path(&settings, *sid));
        let _ = std::fs::remove_file(paths::get_markdown_path(&settings, *sid));
        let _ = std::fs::remove_file(paths::get_info_path(&settings, *sid));
        let _ = std::fs::remove_file(paths::get_asset_path(&settings, *sid));
        let _ = std::fs::remove_file(paths::get_crossref_path(&settings, *sid));
        // 源文档的图片缓存同步失效
        image_cache::invalidate(*sid);
        // 删除向量索引记录
        let _ = sqlx::query("DELETE FROM document_vector_index WHERE document_id = ?")
            .bind(sid)
            .execute(db.pool())
            .await;
        // 删除数据库记录
        if let Ok(r) = sqlx::query("DELETE FROM documents WHERE id = ?")
            .bind(sid)
            .execute(db.pool())
            .await
        {
            if r.rows_affected() > 0 {
                deleted.push(*sid);
            }
        }
    }

    (StatusCode::OK, Json(json!({
        "status": "ok",
        "target_id": target.id,
        "merged_ids": deleted,
        "detail": format!("已合并 {} 篇文献到文档 {}", deleted.len(), target.id),
    }))).into_response()
}

/// 从 PDF 元数据填充文档空字段
/// 从 PDF 启发式元数据里取归一化后的 DOI（没有就是 `None`）
fn meta_doi(meta: &Value) -> Option<String> {
    meta.get("doi").and_then(|v| v.as_str()).and_then(normalize_doi)
}

/// 该记录当前是否真的有 PDF：数据库文件事实（`pdf_size > 0`）**或**磁盘上确实有非空文件。
///
/// 上传去重时用它决定「DOI 相同但缺 PDF → 自动补入」还是「已有 PDF → 要求用户确认覆盖」。
/// 只看 `pdf_size` 会被历史数据（列为空但文件在盘上）骗到，所以两个都查。
fn doc_has_pdf_file(settings: &Settings, doc: &Document) -> bool {
    if doc.pdf_size.unwrap_or(0) > 0 {
        return true;
    }
    let path = paths::get_pdf_path(settings, doc.id);
    std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false)
}

fn fill_meta_fields(doc: &mut Document, meta: &Value) {
    // 基础列只补空；`*_en` 等翻译按「基础列语言」路由进 `i18n`（统一在 services::i18n）
    i18n::fill_doc_missing(doc, meta);
}

/// 插入新文档记录
async fn insert_document(db: &Database, doc: &Document) -> Result<i64, String> {
    let now = now_datetime();
    let sql = format!(
        "INSERT INTO documents (id, filename, file_hash, title, authors, year, doi, url, source, journal, \
         keywords, abstract, category, doc_type, language, i18n, uploaded_by, created_at, updated_at) \
         SELECT {}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?",
        NEXT_GAP_ID_SQL
    );
    insert_with_gap_retry(|| {
        sqlx::query(&sql)
            .bind(&doc.filename)
            .bind(&doc.file_hash)
            .bind(&doc.title)
            .bind(&doc.authors)
            .bind(doc.year)
            .bind(&doc.doi)
            .bind(&doc.url)
            .bind(&doc.source)
            .bind(&doc.journal)
            .bind(&doc.keywords)
            .bind(&doc.abstract_text)
            .bind(&doc.category)
            .bind(&doc.doc_type)
            .bind(&doc.language)
            .bind(&doc.i18n)
            .bind(&doc.uploaded_by)
            .bind(&now)
            .bind(&now)
            .execute(db.pool())
    })
    .await
}

/// 上传时的元数据抽取模式（表单字段 `extract_meta`）
///
/// - `full`（默认）：先读 PDF **Info 字典 + XMP 元数据** 拿 DOI → Crossref 回填；
///   两处都没有 DOI 时退化为启发式抽取（`services::pdf_meta`，题名/作者/年份/刊名/摘要/关键词 + 从正文里捞 DOI）。
/// - `light`：只读 PDF **Info 字典 + XMP 元数据** 拿 DOI → Crossref 回填，不抽正文。
/// - `false`：完全跳过抽取（记录只有文件名 / 哈希 / 调用方显式传入的 DOI）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtractMode {
    Full,
    Light,
    Off,
}

impl ExtractMode {
    fn as_str(self) -> &'static str {
        match self {
            ExtractMode::Full => "full",
            ExtractMode::Light => "light",
            ExtractMode::Off => "false",
        }
    }
}

/// 把 MCP / 本地来源的 PDF 流式复制到上传临时目录，边写边算 sha256。
///
/// 与 HTTP multipart 上传走同一套临时目录与守卫：任何失败都由 `TempUpload::drop` 清理。
pub(crate) async fn stage_pdf_from_path(
    settings: &Settings,
    src_path: &std::path::Path,
    filename_hint: &str,
) -> Result<(TempUpload, u64, String), String> {
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let meta = tokio::fs::metadata(src_path)
        .await
        .map_err(|e| format!("无法读取文件信息: {e}"))?;
    if !meta.is_file() {
        return Err("路径不是文件".to_string());
    }
    if meta.len() > MAX_DOC_UPLOAD_BYTES {
        return Err(format!(
            "文件过大（上限 {} MB）",
            MAX_DOC_UPLOAD_BYTES / 1024 / 1024
        ));
    }

    let temp_dir = upload_temp_dir(settings);
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .map_err(|e| format!("创建上传临时目录失败: {e}"))?;
    let tmp_path = temp_upload_path(&temp_dir, filename_hint);
    let guard = TempUpload { path: Some(tmp_path.clone()) };

    let mut src = tokio::fs::File::open(src_path)
        .await
        .map_err(|e| format!("打开源文件失败: {e}"))?;
    let mut dst = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| format!("无法创建临时文件: {e}"))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = src
            .read(&mut buf)
            .await
            .map_err(|e| format!("读取源文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > MAX_DOC_UPLOAD_BYTES {
            return Err(format!(
                "文件过大（上限 {} MB）",
                MAX_DOC_UPLOAD_BYTES / 1024 / 1024
            ));
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])
            .await
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
    }
    dst.flush().await.map_err(|e| format!("刷新临时文件失败: {e}"))?;
    Ok((guard, written, hex::encode(hasher.finalize())))
}

/// 把内存中的 PDF 字节（MCP base64 来源）写入上传临时目录并计算 sha256。
pub(crate) async fn stage_pdf_from_bytes(
    settings: &Settings,
    filename_hint: &str,
    bytes: &[u8],
) -> Result<(TempUpload, u64, String), String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    if bytes.len() as u64 > MAX_DOC_UPLOAD_BYTES {
        return Err(format!(
            "文件过大（上限 {} MB）",
            MAX_DOC_UPLOAD_BYTES / 1024 / 1024
        ));
    }
    let temp_dir = upload_temp_dir(settings);
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .map_err(|e| format!("创建上传临时目录失败: {e}"))?;
    let tmp_path = temp_upload_path(&temp_dir, filename_hint);
    let guard = TempUpload { path: Some(tmp_path.clone()) };

    let mut file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| format!("无法创建临时文件: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    file.write_all(bytes)
        .await
        .map_err(|e| format!("写入临时文件失败: {e}"))?;
    file.flush().await.map_err(|e| format!("刷新临时文件失败: {e}"))?;
    Ok((guard, bytes.len() as u64, hex::encode(hasher.finalize())))
}

/// 解析 `extract_meta` 表单值；`None` = 非法值（调用方返回 400）
pub(crate) fn parse_extract_mode(raw: &str) -> Option<ExtractMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        // 空值 / 旧版布尔写法一律当作 full，保持既有上传行为不变
        "" | "full" | "true" => Some(ExtractMode::Full),
        "light" => Some(ExtractMode::Light),
        "false" => Some(ExtractMode::Off),
        _ => None,
    }
}

/// 上传者身份（用户 ID；免鉴权本地来源为 `local`）
#[derive(Clone, Debug)]
pub(crate) struct Uploader {
    pub id: String,
}

impl Uploader {
    pub(crate) fn from_principal(principal: &auth::Principal) -> Self {
        Self {
            id: principal.user_id.clone(),
        }
    }

    pub(crate) fn local() -> Self {
        Self {
            id: "local".to_string(),
        }
    }
}

/// 上传核心选项（HTTP 上传与 MCP `upload_pdf` 共用）。
pub(crate) struct UploadPdfOptions {
    pub filename: String,
    pub force: bool,
    pub extract_meta: ExtractMode,
    pub doi: Option<String>,
    pub on_duplicate: String,
    pub uploader: Uploader,
}

/// 上传核心结果。
pub(crate) enum UploadPdfOutcome {
    Created { id: i64 },
    Attached { id: i64, reason: &'static str, same_file: bool },
    Skipped { id: i64, reason: &'static str, same_file: bool },
    Replaced { id: i64, reason: &'static str },
    Duplicate {
        existing: Document,
        kind: &'static str,
        same_file: bool,
        file_hash: String,
        existing_has_pdf: bool,
    },
}

/// 上传核心失败（HTTP 状态码 + detail；由调用方按协议包装）。
pub(crate) struct UploadPdfError {
    pub status: StatusCode,
    pub detail: String,
}

impl UploadPdfError {
    fn bad_request(detail: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, detail: detail.into() }
    }
    fn internal(detail: impl Into<String>) -> Self {
        Self { status: StatusCode::INTERNAL_SERVER_ERROR, detail: detail.into() }
    }
}

/// PDF 上传核心：DOI 解析 / 去重（哈希 + DOI）/ 建记录或补入已有条目 / 落盘 / 后台网络元数据回填。
///
/// HTTP `POST /documents/upload` 与 MCP `upload_pdf` 共用这一份实现，避免两套去重与
/// 元数据语义漂移。`temp_upload` 所有权交进来：未消费的分支由 Drop 自动删除临时文件。
pub(crate) async fn ingest_pdf_upload(
    db: &Arc<Database>,
    settings: &Arc<Settings>,
    temp_upload: TempUpload,
    upload_size: u64,
    file_hash: String,
    opts: UploadPdfOptions,
) -> Result<UploadPdfOutcome, UploadPdfError> {
    let UploadPdfOptions { filename, force, extract_meta, doi, on_duplicate, uploader } = opts;
    if !filename.to_lowercase().ends_with(".pdf") {
        return Err(UploadPdfError::bad_request("只支持 PDF 文件"));
    }
    if upload_size == 0 {
        return Err(UploadPdfError::bad_request("文件为空"));
    }

    // ── DOI 解析（显式字段优先，其次 PDF 的 Info 字典与 XMP 元数据）──
    // 两处都只需结构读取（`mutool show trailer.Info` / `trailer/Root/Metadata`，
    // mupdf 对应 `/Info` 与 XMP 包），不抽正文；现代出版商常只写 XMP、不写 `/Info`。
    // light / full 两种模式都先走这一步；`extract_meta=false` 完全不读 PDF。
    let mut doi_field = doi.and_then(|d| normalize_doi(&d));
    if doi_field.is_none() && extract_meta != ExtractMode::Off {
        if let Some(doi) = crate::services::pdf_meta::doi_from_pdf_metadata_async(
            temp_upload.path().to_string_lossy().to_string(),
        )
        .await
        {
            tracing::info!("从 PDF Info 字典 / XMP 元数据取到 DOI: {}", doi);
            doi_field = Some(doi);
        }
    }
    // arXiv 的 PDF 未必写 `/DOI`（旧版只有 `/arXivID`，再老一点连 PDF 元数据都没有），
    // 但 arXiv 的下载名就是 id（`2612.07609v1.pdf`）—— 用文件名兜出 DataCite DOI。
    if doi_field.is_none() && extract_meta != ExtractMode::Off {
        if let Some(doi) = crate::services::arxiv::id_from_filename(&filename)
            .and_then(|id| crate::services::arxiv::doi_of(&id))
        {
            tracing::info!("按文件名认出 arXiv id，推出 DOI: {}", doi);
            doi_field = Some(doi);
        }
    }

    // ── 去重 ────────────────────────────────────────────────────────────
    // 1. 哈希去重：只查 `file_hash` 索引，完全不碰 PDF 内容；
    // 2. DOI 去重：用显式字段或 Info 字典 / XMP 里的 DOI；`full` 模式且两者都没有 DOI 时
    //    退化为启发式抽取（顺带从正文里搜出 DOI）再比对。
    // 命中重复时临时文件由 `TempUpload` 的 Drop 自动删除。
    let mut dup: Option<(Document, &'static str)> = None;
    // 去重阶段可能已经把元数据抽出来了，后面建记录时直接复用，不重复起 mutool 子进程
    let mut meta_cache: Option<Value> = None;
    if !force {
        if let Some(existing) = find_doc_by_hash(db, &file_hash).await {
            dup = Some((existing, "hash"));
        } else {
            // Info 字典 / XMP 都没有 DOI + full 模式：启发式抽取（题名/作者/年份/DOI…）
            if doi_field.is_none() && extract_meta == ExtractMode::Full {
                let meta = extract_pdf_metadata_from_path_async(
                    temp_upload.path().to_string_lossy().to_string(),
                    Some(filename.clone()),
                    None,
                )
                .await;
                doi_field = meta_doi(&meta);
                meta_cache = Some(meta);
            }
            if let Some(doi) = doi_field.clone() {
                if let Some(existing) = find_doc_by_doi(db, &doi).await {
                    dup = Some((existing, "doi"));
                }
            }
        }
    }

    if let Some((existing, kind)) = dup {
        let existing_id = existing.id;
        let same_file = existing.file_hash.as_deref() == Some(file_hash.as_str());
        let existing_has_pdf = doc_has_pdf_file(settings, &existing);

        // DOI 命中且已有条目**正好缺 PDF**：把这次上传的文件补进那个条目，不新建记录。
        if kind == "doi" && !existing_has_pdf && !same_file {
            tracing::info!(
                "上传命中 DOI 重复（{} → 文档 {}），该条目没有 PDF，直接把本次文件补进去",
                doi_field.clone().unwrap_or_default(),
                existing_id
            );
            if let Err(e) = persist_pdf_for_doc(
                db,
                settings,
                existing_id,
                temp_upload,
                &file_hash,
                doi_field.clone(),
            )
            .await
            {
                return Err(UploadPdfError::internal(e));
            }
            return Ok(UploadPdfOutcome::Attached { id: existing_id, reason: kind, same_file: false });
        }

        match on_duplicate.as_str() {
            // 跳过：直接把已存在文档返回给调用方（不新建）
            "skip" => {
                return Ok(UploadPdfOutcome::Skipped { id: existing_id, reason: kind, same_file });
            }
            // 覆盖：用本次上传的 PDF 替掉已存在文档的文件（文件完全相同则等价于跳过）
            "replace" => {
                if same_file {
                    return Ok(UploadPdfOutcome::Skipped { id: existing_id, reason: kind, same_file: true });
                }
                if let Err(e) = persist_pdf_for_doc(
                    db,
                    settings,
                    existing_id,
                    temp_upload,
                    &file_hash,
                    doi_field.clone(),
                )
                .await
                {
                    return Err(UploadPdfError::internal(e));
                }
                return Ok(UploadPdfOutcome::Replaced { id: existing_id, reason: kind });
            }
            // 默认：返回冲突信息，把命中的原因与已有文档的关键信息都带回去
            _ => {
                return Ok(UploadPdfOutcome::Duplicate {
                    existing,
                    kind,
                    same_file,
                    file_hash,
                    existing_has_pdf,
                });
            }
        }
    }

    // PDF 元数据（后台线程读临时文件，不占用请求内存）：
    // - 已经从前端 / Info 字典 / XMP 拿到 DOI（`doi_field` 非空）时不在同步阶段抽正文，
    //   直接交给后台 Crossref 补全（失败时 `run_crossref_or_heuristic` 会自动回退启发式）；
    // - Info/XMP 都没有 DOI 的 `full` 模式才在这里启发式抽取（去重阶段若已抽过就直接复用）；
    // - `light` 只读 Info 字典 / XMP（DOI 已在上一步拿到）、`false` 完全跳过。
    // `heuristic_ran` 决定上传完成后 Crossref 查不到时还要不要回退到启发式抽取（已经抽过就不重复）。
    let heuristic_ran = meta_cache.is_some();
    let meta = match meta_cache {
        Some(m) => m,
        None if extract_meta == ExtractMode::Full && doi_field.is_none() => {
            extract_pdf_metadata_from_path_async(
                temp_upload.path().to_string_lossy().to_string(),
                Some(filename.clone()),
                None,
            )
            .await
        }
        None => serde_json::Value::Object(serde_json::Map::new()),
    };

    let mut doc = Document {
        id: 0,
        filename: filename.clone(),
        file_hash: Some(file_hash),
        title: None,
        authors: None,
        year: None,
        doi: doi_field.clone(),
        url: None,
        source: None,
        journal: None,
        keywords: None,
        abstract_text: None,
        category: None,
        doc_type: None,
        language: None,
        i18n: None,
        mineru_task_id: None,
        fs_synced_at: None,
        qdrant_collection: None,
        vector_db_id: None,
        created_at: None,
        updated_at: None,
        pdf_size: None,
        md_size: None,
        zip_size: None,
        pdf_health: None,
        pdf_health_message: None,
        uploaded_by: Some(uploader.id.clone()),
    };
    fill_meta_fields(&mut doc, &meta);

    // 复用最小可用 ID：空号在 INSERT 语句内计算（见 `NEXT_GAP_ID_SQL`），并发安全
    let doc_id = match insert_document(db, &doc).await {
        Ok(id) => id,
        Err(e) => return Err(UploadPdfError::internal(e)),
    };

    // 保存 PDF 文件：临时文件已被流式写好，这里只是搬位置（同盘 rename，零拷贝）
    let pdf_path = paths::get_pdf_path(settings, doc_id);
    if let Err(e) = persist_temp_file(temp_upload, &pdf_path).await {
        return Err(UploadPdfError::internal(format!("保存文件失败: {}", e)));
    }

    // 写时同步：更新文件大小到数据库
    sync_doc_file_sizes(db, settings, doc_id).await;

    // 有 DOI（显式字段 / Info 字典或 XMP / full 模式从正文搜到的）就后台跑 Crossref 回填权威元数据；
    // `full` 模式下 Crossref 查不到时回退为 PDF 启发式抽取（`light` 不回退）。
    // `extract_meta=false` 完全不做抽取，也就没有回填。
    if extract_meta != ExtractMode::Off && doc.doi.is_some() {
        let fallback_heuristic = extract_meta == ExtractMode::Full && !heuristic_ran;
        tracing::info!(
            "文档 {} 上传完成（extract_meta={}），后台按 DOI 获取 Crossref 元数据（回退启发式抽取：{}）",
            doc_id,
            extract_meta.as_str(),
            fallback_heuristic
        );
        let db = db.clone();
        let settings = settings.clone();
        tokio::spawn(run_crossref_or_heuristic(
            db,
            settings,
            doc_id,
            fallback_heuristic,
        ));
    }

    Ok(UploadPdfOutcome::Created { id: doc_id })
}

async fn upload_document(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(principal): axum::Extension<auth::Principal>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-upload"]) {
        return resp;
    }
    let mut filename: Option<String> = None;
    // 流式落盘：整个上传过程不再把 PDF 读进内存，哈希在写入时顺带算好
    let mut uploaded: Option<(TempUpload, u64, String)> = None;
    let mut force = false;
    // 元数据抽取模式（缺省 full，保持 Web 上传的既有行为）
    let mut extract_meta = ExtractMode::Full;
    // 调用方可以显式声明 DOI（客户端从 Zotero 已知），这样服务端不用抽 PDF 元数据就能做 DOI 去重。
    let mut doi_field: Option<String> = None;
    // 命中重复时的行为：error（默认，409）| skip（200 + 已存在文档）| replace（用本次上传覆盖已有 PDF）
    let mut on_duplicate = "error".to_string();
    let temp_dir = upload_temp_dir(&settings);

    while let Ok(Some(mut field)) = multipart.next_field().await {
        let Some(name) = field.name().map(|s| s.to_string()) else {
            continue;
        };
        match name.as_str() {
            "file" => {
                let hint = field.file_name().unwrap_or("upload.pdf").to_string();
                filename = Some(hint.clone());
                // 只保留最后一个文件字段（旧守卫在这里被 drop，临时文件随之删除）
                let _ = uploaded.take();
                match stream_field_to_temp_file(
                    &mut field,
                    &temp_dir,
                    &hint,
                    MAX_DOC_UPLOAD_BYTES,
                )
                .await
                {
                    Ok(v) => uploaded = Some(v),
                    Err(e) => {
                        return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response()
                    }
                }
            }
            "force" => {
                let val = field.bytes().await.unwrap_or_default();
                force = std::str::from_utf8(&val).unwrap_or("false") == "true";
            }
            "extract_meta" => {
                let val = field.bytes().await.unwrap_or_default();
                let raw = String::from_utf8_lossy(&val).trim().to_lowercase();
                match parse_extract_mode(&raw) {
                    Some(mode) => extract_meta = mode,
                    None => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "detail": format!(
                                    "extract_meta 只支持 full / light / false，收到: {}",
                                    raw
                                )
                            })),
                        )
                            .into_response()
                    }
                }
            }
            "doi" => {
                let val = field.bytes().await.unwrap_or_default();
                doi_field = normalize_doi(&String::from_utf8_lossy(&val));
            }
            "on_duplicate" => {
                let val = field.bytes().await.unwrap_or_default();
                let v = String::from_utf8_lossy(&val).trim().to_lowercase();
                on_duplicate = match v.as_str() {
                    "" | "error" => "error".to_string(),
                    "skip" => "skip".to_string(),
                    "replace" => "replace".to_string(),
                    other => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "detail": format!("on_duplicate 只支持 error / skip / replace，收到: {}", other)
                            })),
                        )
                            .into_response()
                    }
                };
            }
            _ => {
                // 未知字段：读完丢弃，保持流位置正确
                let _ = field.bytes().await;
            }
        }
    }

    let filename = match filename {
        Some(f) => f,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };

    if !filename.to_lowercase().ends_with(".pdf") {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "只支持 PDF 文件"}))).into_response();
    }

    let (temp_upload, upload_size, file_hash) = match uploaded {
        Some(v) => v,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if upload_size == 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "文件为空"}))).into_response();
    }

    let opts = UploadPdfOptions {
        filename,
        force,
        extract_meta,
        doi: doi_field,
        on_duplicate,
        uploader: Uploader::from_principal(&principal),
    };
    let outcome = match ingest_pdf_upload(
        &db,
        &settings,
        temp_upload,
        upload_size,
        file_hash,
        opts,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return (e.status, Json(json!({"detail": e.detail}))).into_response(),
    };

    match outcome {
        UploadPdfOutcome::Created { id } => match fetch_doc(&db, id).await {
            Ok(Some(doc)) => {
                (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response()
            }
            _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "文档创建失败"}))).into_response(),
        },
        UploadPdfOutcome::Attached { id, reason, same_file } => match fetch_doc(&db, id).await {
            Ok(Some(doc)) => (
                StatusCode::OK,
                Json(json!({
                    "status": "attached",
                    "attached": true,
                    "reason": reason,
                    "existing_id": id,
                    "same_file": same_file,
                    "id": id,
                    "doc": doc_to_out(&doc, &settings, &db).await,
                })),
            )
                .into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": "文档更新失败"})),
            )
                .into_response(),
        },
        UploadPdfOutcome::Skipped { id, reason, same_file } => match fetch_doc(&db, id).await {
            Ok(Some(doc)) => (
                StatusCode::OK,
                Json(json!({
                    "status": "skipped",
                    "skipped": true,
                    "reason": reason,
                    "existing_id": id,
                    "same_file": same_file,
                    "id": id,
                    "doc": doc_to_out(&doc, &settings, &db).await,
                })),
            )
                .into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": "文档更新失败"})),
            )
                .into_response(),
        },
        UploadPdfOutcome::Replaced { id, reason } => match fetch_doc(&db, id).await {
            Ok(Some(doc)) => (
                StatusCode::OK,
                Json(json!({
                    "status": "replaced",
                    "replaced": true,
                    "reason": reason,
                    "existing_id": id,
                    "id": id,
                    "doc": doc_to_out(&doc, &settings, &db).await,
                })),
            )
                .into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": "文档更新失败"})),
            )
                .into_response(),
        },
        UploadPdfOutcome::Duplicate {
            existing,
            kind,
            same_file,
            file_hash,
            existing_has_pdf,
        } => {
            let existing_id = existing.id;
            let message = if kind == "hash" {
                format!(
                    "文件已存在 (hash: {}...)",
                    &file_hash[..16.min(file_hash.len())]
                )
            } else {
                format!(
                    "DOI 已存在: {}（文档 {}）",
                    existing.doi.clone().unwrap_or_default(),
                    existing_id
                )
            };
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "duplicate",
                    "kind": kind,
                    "message": message,
                    "existing_id": existing_id,
                    "same_file": same_file,
                    "file_hash": file_hash,
                    "has_pdf": existing_has_pdf,
                    "existing": {
                        "id": existing_id,
                        "filename": existing.filename,
                        "doi": existing.doi,
                        "file_hash": existing.file_hash,
                        "has_pdf": existing_has_pdf,
                        "pdf_health": existing.pdf_health,
                        "pdf_health_message": existing.pdf_health_message,
                    },
                })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RegisterByPath {
    pub file_path: String,
    #[serde(default)]
    pub force: bool,
}

async fn register_document_by_path(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(principal): axum::Extension<auth::Principal>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Json(data): Json<RegisterByPath>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-upload"]) {
        return resp;
    }
    if !std::path::Path::new(&data.file_path).exists() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": format!("文件不存在: {}", data.file_path)}))).into_response();
    }
    if !data.file_path.to_lowercase().ends_with(".pdf") {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "只支持 PDF 文件"}))).into_response();
    }

    // 直接从磁盘路径算哈希、抽元数据（流式读，不把整份 PDF 读进内存）
    let file_hash = match calculate_file_hash_async(data.file_path.clone()).await {
        Ok(h) => h,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };
    let meta = extract_pdf_metadata_from_path_async(data.file_path.clone(), None, None).await;

    // 检查重复
    if !data.force {
        let duplicate: Option<(i64,)> = sqlx::query_as("SELECT id FROM documents WHERE file_hash = ? LIMIT 1")
            .bind(&file_hash)
            .fetch_optional(db.pool())
            .await
            .unwrap_or(None);
        if let Some((existing_id,)) = duplicate {
            return (StatusCode::CONFLICT, Json(json!({
                "error": "duplicate",
                "message": format!("文件已存在 (hash: {}...)", &file_hash[..16.min(file_hash.len())]),
                "existing_id": existing_id,
            }))).into_response();
        }
    }

    let filename = std::path::Path::new(&data.file_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "document.pdf".to_string());

    let uploader = Uploader::from_principal(&principal);
    let mut doc = Document {
        id: 0,
        filename,
        file_hash: Some(file_hash),
        title: None,
        authors: None,
        year: None,
        doi: None,
        url: None,
        source: None,
        journal: None,
        keywords: None,
        abstract_text: None,
        category: None,
        doc_type: None,
        language: None,
        i18n: None,
        mineru_task_id: None,
        fs_synced_at: None,
        qdrant_collection: None,
        vector_db_id: None,
        created_at: None,
        updated_at: None,
        pdf_size: None,
        md_size: None,
        zip_size: None,
        pdf_health: None,
        pdf_health_message: None,
        uploaded_by: Some(uploader.id),
    };
    fill_meta_fields(&mut doc, &meta);

    let doc_id = match insert_document(&db, &doc).await {
        Ok(id) => id,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };

    // 复制文件（tokio::fs::copy 走内核复制，不在用户态缓冲整份文件）
    let pdf_path = paths::get_pdf_path(&settings, doc_id);
    if let Some(parent) = std::path::Path::new(&pdf_path).parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    if let Err(e) = tokio::fs::copy(&data.file_path, &pdf_path).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": format!("复制文件失败: {}", e)}))).into_response();
    }

    // 写时同步：更新文件大小到数据库
    sync_doc_file_sizes(&db, &settings, doc_id).await;

    match fetch_doc(&db, doc_id).await {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "文档创建失败"}))).into_response(),
    }
}


// ── BibTeX / IEEE CSV 批量新建条目 ───────────────────────

/// 导入文本内容上限（纯文本，8 MB 足够放下几万条）
const MAX_BIBTEX_BYTES: usize = 8 * 1024 * 1024;
/// 单次导入处理的条目上限（防止一个巨型文件长时间占住请求）
const MAX_BIBTEX_ENTRIES: usize = 2000;
/// 返回给前端的逐条结果上限（超出只给统计，避免响应过大）
const MAX_BIBTEX_ITEMS: usize = 500;

/// 批量导入请求体（BibTeX `.bib` 或 IEEE Xplore 导出的 `.csv`，按内容自动识别）
#[derive(Debug, Deserialize)]
pub struct ImportBibtexRequest {
    /// `.bib` / `.csv` 文件的原始内容
    pub content: String,
    /// `true` = 只预览（不写库）
    #[serde(default)]
    pub dry_run: bool,
}

/// 批量导入的源格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportFormat {
    Bibtex,
    IeeeCsv,
}

impl ImportFormat {
    fn file_ext(self) -> &'static str {
        match self {
            ImportFormat::Bibtex => "bib",
            ImportFormat::IeeeCsv => "csv",
        }
    }

    fn origin_label(self) -> &'static str {
        match self {
            ImportFormat::Bibtex => "BibTeX",
            ImportFormat::IeeeCsv => "IEEE CSV",
        }
    }
}

/// 统一后的待处理条目（BibTeX 与 IEEE CSV 共用后续去重/落库逻辑）
struct ImportEntry {
    key: String,
    record: Option<bibtex::BibRecord>,
}

struct ParsedImport {
    format: ImportFormat,
    entries: Vec<ImportEntry>,
    warnings: Vec<String>,
    skipped: usize,
}

/// 按内容自动区分 IEEE CSV 与 BibTeX（CSV 表头里一定有 Document Title + DOI/Authors/Publication Title）
fn parse_import_content(content: &str) -> ParsedImport {
    if ieee_csv::looks_like_ieee_csv(content) {
        let parsed = ieee_csv::parse_ieee_csv(content);
        ParsedImport {
            format: ImportFormat::IeeeCsv,
            entries: parsed
                .entries
                .into_iter()
                .map(|entry| ImportEntry { key: entry.key, record: entry.record })
                .collect(),
            warnings: parsed.warnings,
            skipped: 0,
        }
    } else {
        let parsed = bibtex::parse_bibtex(content);
        ParsedImport {
            format: ImportFormat::Bibtex,
            entries: parsed
                .entries
                .iter()
                .map(|entry| ImportEntry {
                    key: entry.key.clone(),
                    record: entry.to_record(),
                })
                .collect(),
            warnings: parsed.warnings,
            skipped: parsed.skipped,
        }
    }
}

/// 批量新建「库里缺失」的条目（来自 BibTeX 或 IEEE CSV）。
///
/// 只做新建，不改已有文档：命中已有文档（DOI 优先，其次归一化标题）时跳过并回传
/// `existing_id`。新建出来的文档**没有 PDF**，`pdf_health` 直接标 `missing`、
/// 状态保持 `uploaded`（上传 PDF 后即可走解析流水线）。
async fn import_bibtex(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(principal): axum::Extension<auth::Principal>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Json(data): Json<ImportBibtexRequest>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-upload"]) {
        return resp;
    }
    let uploader = Uploader::from_principal(&principal);
    if data.content.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "导入内容为空"}))).into_response();
    }
    if data.content.len() > MAX_BIBTEX_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "detail": format!(
                    "导入文件过大（{} 字节），上限 {} 字节",
                    data.content.len(),
                    MAX_BIBTEX_BYTES
                )
            })),
        )
            .into_response();
    }

    let parsed = parse_import_content(&data.content);

    // 现有库索引：一次读出 id/标题/DOI/年份，之后全在内存里比对
    // （DOI 统一走 `doi_key` 归一化，兼容历史数据里的 `https://doi.org/` 前缀与大小写差异）
    //
    // ⚠ `year` 必须 CAST：老库里存在写成 `''`（TEXT 类型）的年份，sqlx 按 `Option<i64>`
    // 解码 TEXT 会直接报 `mismatched types`，整条 `fetch_all` 失败。以前这里用
    // `unwrap_or_default()` 把错误吞掉 → 索引变成空表 → 所有条目都被判成「库里缺失」
    // （看起来就是「检测不出重复」）。读取失败必须显式报错，不能静默当成空库。
    let rows: Vec<(i64, Option<String>, Option<String>, Option<i64>)> = match sqlx::query_as(
        "SELECT id, title, doi, CAST(NULLIF(TRIM(year), '') AS INTEGER) AS year FROM documents",
    )
    .fetch_all(db.pool())
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("BibTeX 导入：读取库内文献索引失败: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("读取文献库索引失败：{}", e)})),
            )
                .into_response();
        }
    };
    let mut doi_index: HashMap<String, i64> = HashMap::new();
    let mut title_index: HashMap<String, Vec<(Option<i64>, i64)>> = HashMap::new();
    for (id, title, doi, year) in rows {
        if let Some(key) = doi.as_deref().and_then(doi_key) {
            doi_index.entry(key).or_insert(id);
        }
        if let Some(title) = title.as_deref() {
            let norm = normalize_title(title);
            if !norm.is_empty() {
                title_index.entry(norm).or_default().push((year, id));
            }
        }
    }

    let total = parsed.entries.len();
    let mut processed = 0usize;
    let mut missing_count = 0usize;
    let mut existing_count = 0usize;
    let mut duplicate_count = 0usize;
    let mut invalid_count = 0usize;
    let mut failed_count = 0usize;
    let mut created: Vec<Value> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    let mut items_truncated = false;
    // 文件内部去重：同一个文件里重复出现的条目不再新建
    let mut seen_doi: HashSet<String> = HashSet::new();
    let mut seen_title: HashSet<String> = HashSet::new();

    for entry in parsed.entries.iter().take(MAX_BIBTEX_ENTRIES) {
        processed += 1;
        let rec = match entry.record.as_ref() {
            Some(r) => r,
            None => {
                invalid_count += 1;
                push_bibtex_item(
                    &mut items,
                    &mut items_truncated,
                    bibtex_item("invalid", &entry.key, "", None, "", None, "no-title", None, "缺少标题与 DOI，已跳过"),
                );
                continue;
            }
        };

        let doi_k = doi_key(&rec.doi);
        let title_k = normalize_title(&rec.title);

        // 1) 文件内部重复（同 DOI 或同归一化标题）
        let dup_doi = doi_k.as_ref().map(|k| !seen_doi.insert(k.clone())).unwrap_or(false);
        let dup_title = !title_k.is_empty() && !seen_title.insert(title_k.clone());
        if dup_doi || dup_title {
            duplicate_count += 1;
            push_bibtex_item(
                &mut items,
                &mut items_truncated,
                bibtex_item(
                    "duplicate",
                    &rec.key,
                    &rec.title,
                    rec.year,
                    &rec.doi,
                    None,
                    if dup_doi { "in-file-doi" } else { "in-file-title" },
                    None,
                    "文件内重复条目",
                ),
            );
            continue;
        }

        // 2) 库里已存在：DOI 优先，其次归一化标题（两边都有年份时才要求年份一致）
        if let Some((existing_id, reason)) = match_existing_bibtex_doc(
            doi_k.as_deref(),
            &title_k,
            rec.year,
            &doi_index,
            &title_index,
        ) {
            existing_count += 1;
            push_bibtex_item(
                &mut items,
                &mut items_truncated,
                bibtex_item(
                    "exists",
                    &rec.key,
                    &rec.title,
                    rec.year,
                    &rec.doi,
                    Some(existing_id),
                    reason,
                    None,
                    "库中已存在",
                ),
            );
            continue;
        }

        // 3) 库里缺失：预览只统计，正式导入才写库
        missing_count += 1;
        if data.dry_run {
            push_bibtex_item(
                &mut items,
                &mut items_truncated,
                bibtex_item("create", &rec.key, &rec.title, rec.year, &rec.doi, None, "", None, "可新建"),
            );
            continue;
        }

        match insert_imported_document(&db, rec, parsed.format, &uploader).await {
            Ok(id) => {
                // 新记录立刻进索引：同文件后续条目（同一篇的另一种写法）也能命中
                if let Some(k) = doi_key(&rec.doi) {
                    doi_index.entry(k).or_insert(id);
                }
                if !title_k.is_empty() {
                    title_index.entry(title_k.clone()).or_default().push((rec.year, id));
                }
                created.push(json!({
                    "id": id,
                    "key": rec.key,
                    "title": rec.title,
                    "doi": rec.doi,
                    "year": rec.year,
                }));
                push_bibtex_item(
                    &mut items,
                    &mut items_truncated,
                    bibtex_item("created", &rec.key, &rec.title, rec.year, &rec.doi, None, "", Some(id), "已新建"),
                );
            }
            Err(e) => {
                failed_count += 1;
                push_bibtex_item(
                    &mut items,
                    &mut items_truncated,
                    bibtex_item("error", &rec.key, &rec.title, rec.year, &rec.doi, None, "", None, &e),
                );
            }
        }
    }

    let detail = if data.dry_run {
        format!(
            "解析到 {} 条，其中 {} 条库中缺失（可新建），{} 条已存在，{} 条文件内重复",
            total, missing_count, existing_count, duplicate_count
        )
    } else {
        format!(
            "解析到 {} 条，新建 {} 条，已存在 {} 条，文件内重复 {} 条，无效 {} 条，失败 {} 条",
            total,
            created.len(),
            existing_count,
            duplicate_count,
            invalid_count,
            failed_count
        )
    };

    (
        StatusCode::OK,
        Json(json!({
            "dry_run": data.dry_run,
            "total": total,
            "processed": processed,
            "truncated": total > processed,
            "entry_limit": MAX_BIBTEX_ENTRIES,
            "missing": missing_count,
            "created_count": created.len(),
            "existing_count": existing_count,
            "duplicate_count": duplicate_count,
            "invalid_count": invalid_count,
            "failed_count": failed_count,
            "created": created,
            "items": items,
            "items_truncated": items_truncated,
            "warnings": parsed.warnings,
            "skipped_entries": parsed.skipped,
            "detail": detail,
        })),
    )
        .into_response()
}

/// 组装一条逐条结果（前端导入结果表格展示）
#[allow(clippy::too_many_arguments)]
fn bibtex_item(
    action: &str,
    key: &str,
    title: &str,
    year: Option<i64>,
    doi: &str,
    existing_id: Option<i64>,
    reason: &str,
    new_id: Option<i64>,
    detail: &str,
) -> Value {
    let mut item = json!({
        "action": action,
        "key": key,
        "title": title,
        "year": year,
        "doi": doi,
    });
    if let Some(id) = existing_id {
        item["existing_id"] = json!(id);
    }
    if let Some(id) = new_id {
        item["id"] = json!(id);
    }
    if !reason.is_empty() {
        item["reason"] = json!(reason);
    }
    if !detail.is_empty() {
        item["detail"] = json!(detail);
    }
    item
}

/// 逐条结果封顶（超出只保留统计）
fn push_bibtex_item(items: &mut Vec<Value>, truncated: &mut bool, item: Value) {
    if items.len() < MAX_BIBTEX_ITEMS {
        items.push(item);
    } else {
        *truncated = true;
    }
}

/// 判断条目是否已存在于库中：返回（已有文档 ID，命中依据 `doi` / `title`）
fn match_existing_bibtex_doc(
    doi_key: Option<&str>,
    title_key: &str,
    year: Option<i64>,
    doi_index: &HashMap<String, i64>,
    title_index: &HashMap<String, Vec<(Option<i64>, i64)>>,
) -> Option<(i64, &'static str)> {
    if let Some(key) = doi_key {
        if let Some(id) = doi_index.get(key) {
            return Some((*id, "doi"));
        }
    }
    if !title_key.is_empty() {
        if let Some(candidates) = title_index.get(title_key) {
            let hit = candidates.iter().find(|(doc_year, _)| match (year, *doc_year) {
                (Some(a), Some(b)) => a == b,
                // 任一方没有年份：只按标题认定（避免漏掉历史数据里年份为空的记录）
                _ => true,
            });
            if let Some((_, id)) = hit {
                return Some((*id, "title"));
            }
        }
    }
    None
}

/// 插入「仅元数据」的文档（来自 BibTeX / IEEE CSV）：没有 PDF，`pdf_health` 直接标 `missing`。
async fn insert_imported_document(
    db: &Database,
    rec: &bibtex::BibRecord,
    format: ImportFormat,
    uploader: &Uploader,
) -> Result<i64, String> {
    let now = now_datetime();
    // `authors` / `keywords` 列统一存 `; ` 分隔纯文本（不用 JSON 数组字符串）
    let authors = if rec.authors.is_empty() {
        None
    } else {
        Some(list_to_db(&rec.authors))
    };
    let keywords = if rec.keywords.is_empty() {
        None
    } else {
        Some(list_to_db(&rec.keywords))
    };
    // `source` 列沿用 Crossref 的语义（出版社），没有出版社时标出来源
    let source = if rec.publisher.trim().is_empty() {
        "bibtex".to_string()
    } else {
        rec.publisher.trim().to_string()
    };
    let doi = normalize_doi(&rec.doi);
    let filename = import_filename(rec, format.file_ext());
    // `bibtex::doc_type_of` 已经产出标准名，这里再归一一次作为双保险（以后改了映射表也不会漏）
    let doc_type = {
        let norm = crate::services::doc_type::normalize(&rec.doc_type);
        if norm.is_empty() {
            crate::services::doc_type::FALLBACK.to_string()
        } else {
            norm
        }
    };

    // 复用最小可用 ID（与上传/登记路径一致）：空号在 INSERT 语句内计算，并发安全
    let url = urls::normalize_db(&rec.url);
    let sql = format!(
        "INSERT INTO documents (id, filename, title, authors, year, doi, url, source, journal, keywords, abstract, \
         doc_type, language, pdf_health, pdf_health_message, fs_synced_at, created_at, updated_at, uploaded_by) \
         SELECT {}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'missing', ?, ?, ?, ?, ?",
        NEXT_GAP_ID_SQL
    );
    insert_with_gap_retry(|| {
        sqlx::query(&sql)
            .bind(&filename)
            .bind(non_empty_str(&rec.title))
            .bind(&authors)
            .bind(rec.year)
            .bind(&doi)
            .bind(&url)
            .bind(&source)
            .bind(non_empty_str(&rec.journal))
            .bind(&keywords)
            .bind(non_empty_str(&rec.abstract_text))
            .bind(&doc_type)
            .bind(non_empty_str(&rec.language))
            .bind(format!("未上传 PDF（条目来自 {} 导入）", format.origin_label()))
            // 导入时就知道没有 PDF：直接记下同步时间，三个 size 保持 NULL = 全部 absent
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(&uploader.id)
            .execute(db.pool())
    })
    .await
}

/// 空串落库为 `NULL`（列表/筛选用不上空字符串）
fn non_empty_str(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// 没有 PDF 时用引用键占位（形如 `li2020control.bib` / `meng2025cooperative.csv`），并去掉路径分隔符等危险字符
fn import_filename(rec: &bibtex::BibRecord, ext: &str) -> String {
    let base = if !rec.key.trim().is_empty() {
        rec.key.trim().to_string()
    } else {
        rec.title.trim().chars().take(60).collect::<String>()
    };
    let safe: String = base
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .take(120)
        .collect();
    let safe = safe.trim().trim_matches('.').to_string();
    if safe.is_empty() {
        format!("entry.{}", ext)
    } else {
        format!("{}.{}", safe, ext)
    }
}

/// 归一化标题：转小写、非字母数字字符转为空格、合并连续空白、去首尾空白。
fn normalize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut prev_space = true;
    for c in title.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// 相似文献检测的算法与记录读写都在 [`crate::services::dup_scan`]，
/// 这里只负责取数据、渲染成员元数据、落盘与读盘。

/// 检测只需要这几列，拉整行 `Document` 没必要
#[derive(sqlx::FromRow)]
struct DupScanRow {
    id: i64,
    title: Option<String>,
    /// `i18n.en.title`：英文题名作为标题比较的别名
    en_title: Option<String>,
    doi: Option<String>,
}

/// 取出全库参与检测的文档（标题 / 英文题名 / DOI）
async fn load_dup_docs(db: &Database) -> Result<Vec<dup_scan::ScanDoc>, String> {
    let rows: Vec<DupScanRow> = sqlx::query_as(
        "SELECT id, title, json_extract(i18n, '$.en.title') AS en_title, doi \
         FROM documents ORDER BY id",
    )
    .fetch_all(db.pool())
    .await
    .map_err(|e| format!("读取文献库失败：{}", e))?;
    Ok(rows
        .into_iter()
        .map(|r| dup_scan::ScanDoc {
            id: r.id,
            title: r.title.unwrap_or_default(),
            title_alt: r.en_title.unwrap_or_default(),
            doi: r.doi.unwrap_or_default(),
        })
        .collect())
}

/// 当前库签名（`文档数|最新更新时间`）：与记录里的签名不一致就说明结果过期了。
///
/// `updated_at` 有两种历史写法（`2026-11-17T06:24:16Z` 与 SQLite `CURRENT_TIMESTAMP`
/// 的 `2026-11-17 06:29:31`），直接 `MAX()` 是按文本比序，而 `T` 排在空格前面，
/// 会把刚写入的空格格式当成「更早」从而漏掉变化，所以先归一成 ISO 再取最大值。
async fn dup_signature(db: &Database) -> Result<String, String> {
    let (count, max_updated_at): (i64, Option<String>) = sqlx::query_as(
        "SELECT COUNT(*), MAX(COALESCE(strftime('%Y-%m-%dT%H:%M:%SZ', updated_at), updated_at)) FROM documents",
    )
    .fetch_one(db.pool())
    .await
    .map_err(|e| format!("读取文献库签名失败：{}", e))?;
    Ok(dup_scan::signature(count, max_updated_at.as_deref().unwrap_or("")))
}

/// 按 ID 批量回查文档（分组记录里只存 ID，元数据永远取最新的）
async fn docs_by_ids(db: &Database, ids: &[i64]) -> Result<HashMap<i64, Document>, String> {
    let mut out: HashMap<i64, Document> = HashMap::new();
    // 分片绑定，避免一次塞太多占位符撞上 SQLite 的参数上限
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT {} FROM documents WHERE id IN ({})",
            DOC_COLUMNS,
            chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",")
        );
        let mut q = sqlx::query_as::<_, Document>(&sql);
        for id in chunk {
            q = q.bind(*id);
        }
        for doc in q.fetch_all(db.pool()).await.map_err(|e| e.to_string())? {
            out.insert(doc.id, doc);
        }
    }
    Ok(out)
}

/// 把检测记录渲染成接口返回的 `{generated_at, signature, scanned_docs, title, doi}`。
///
/// 成员按 ID 回查最新元数据；已被删除/合并掉、导致组内不足 2 篇的组不再输出。
async fn dup_render(
    record: &dup_scan::ScanRecord,
    db: &Arc<Database>,
    settings: &Arc<Settings>,
) -> Result<Value, String> {
    let mut ids: Vec<i64> = Vec::new();
    for g in &record.title {
        ids.extend(&g.doc_ids);
    }
    for g in &record.doi {
        ids.extend(&g.doc_ids);
    }
    let by_id = docs_by_ids(db, &ids).await?;

    let mut title_groups: Vec<Value> = Vec::new();
    for g in &record.title {
        let docs: Vec<&Document> = g.doc_ids.iter().filter_map(|id| by_id.get(id)).collect();
        if docs.len() < 2 {
            continue;
        }
        let mut out_docs: Vec<Value> = Vec::with_capacity(docs.len());
        for d in &docs {
            out_docs.push(json!(doc_to_out(d, settings, db).await));
        }
        title_groups.push(json!({
            "normalized_title": g.normalized_title,
            "score": g.score,
            "count": docs.len(),
            "same_doi": g.same_doi,
            "doi_conflict": g.doi_conflict,
            "cross_lang": g.cross_lang,
            "documents": out_docs,
        }));
    }

    let mut doi_groups: Vec<Value> = Vec::new();
    for g in &record.doi {
        let docs: Vec<&Document> = g.doc_ids.iter().filter_map(|id| by_id.get(id)).collect();
        if docs.len() < 2 {
            continue;
        }
        let mut out_docs: Vec<Value> = Vec::with_capacity(docs.len());
        for d in &docs {
            out_docs.push(json!(doc_to_out(d, settings, db).await));
        }
        doi_groups.push(json!({
            "doi_key": g.doi_key,
            "doi": g.doi,
            "count": docs.len(),
            "title_score": g.title_score,
            "title_conflict": g.title_conflict,
            "documents": out_docs,
        }));
    }

    let sum = |groups: &Vec<Value>| -> usize {
        groups
            .iter()
            .map(|g| g["documents"].as_array().map(|a| a.len()).unwrap_or(0))
            .sum()
    };

    Ok(json!({
        "generated_at": record.generated_at,
        "signature": record.signature,
        "scanned_docs": record.scanned_docs,
        "title": {
            "groups": title_groups,
            "total_groups": title_groups.len(),
            "total_documents": sum(&title_groups),
        },
        "doi": {
            "groups": doi_groups,
            "total_groups": doi_groups.len(),
            "total_documents": sum(&doi_groups),
        },
    }))
}

/// 全库检测（**不落盘**），供 `similar-titles` / `similar-dois` 这类只比较不记录的端点复用。
///
/// 比较次数已按文档数线性封顶，但仍是 CPU 密集，放阻塞线程池里跑。
async fn dup_scan_transient(
    db: &Arc<Database>,
    settings: &Arc<Settings>,
) -> Result<Value, String> {
    let docs = load_dup_docs(db).await?;
    let signature = dup_signature(db).await?;
    let record = tokio::task::spawn_blocking(move || dup_scan::scan(&docs, signature))
        .await
        .map_err(|e| format!("检测任务失败：{}", e))?;
    dup_render(&record, db, settings).await
}

/// GET /assist/api/documents/similar-dois —— 按归一化 DOI 分组的重复文献（只检测，不写记录）。
///
/// DOI 比较统一走 `pdf_meta::doi_key`（去前缀/尾部标点 + 转小写），组内额外回填标题一致性，
/// 供前端「手动去重」按 DOI 合并，也用来暴露「同 DOI 但标题完全不像」的疑似填错。
async fn find_similar_dois(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
) -> Response {
    match dup_scan_transient(&db, &settings).await {
        Ok(payload) => Json(payload["doi"].clone()).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e})),
        )
            .into_response(),
    }
}

/// GET /assist/api/documents/similar-titles —— 相似标题聚类（只检测，不写记录）。
///
/// 算法见 [`crate::services::dup_scan::title_groups`]：内容词分块生成候选 +
/// 编辑距离与重合度双证据 + 并查集聚类，`i18n.en.title` 作为别名参与比较。
async fn find_similar_titles(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
) -> Response {
    match dup_scan_transient(&db, &settings).await {
        Ok(payload) => Json(payload["title"].clone()).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e})),
        )
            .into_response(),
    }
}

/// GET /assist/api/documents/duplicate-scan —— 读取上次检测结果。
///
/// 记录来自 `system.json` 的 `tmp_folder_path`（默认 `data/tmp/duplicate-scan.json`），
/// 页面进入时自动调用：没有记录返回 `{found:false}`；`stale=true` 表示检测之后库里又有增删改，
/// 分组仍是上次的结果，需要点「重新检测」才刷新。
async fn duplicate_scan_get(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let record = match dup_scan::load(&settings) {
        Ok(Some(r)) => r,
        Ok(None) => return Json(json!({ "found": false })).into_response(),
        Err(e) => {
            // 记录坏了不能把页面卡住：按「还没有记录」处理，并把原因回给前端
            tracing::warn!("读取去重检测记录失败: {}", e);
            return Json(json!({
                "found": false,
                "detail": "上次的检测记录无法读取，请重新检测",
            }))
            .into_response();
        }
    };
    let payload = match dup_render(&record, &db, &settings).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response()
        }
    };
    let signature = match dup_signature(&db).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response()
        }
    };
    Json(json!({
        "found": true,
        "stale": record.signature != signature,
        "record_path": dup_scan::record_path(&settings).to_string_lossy(),
        "result": payload,
    }))
    .into_response()
}

/// POST /assist/api/documents/duplicate-scan —— 重新比较整库并覆盖写检测记录。
///
/// 一次跑完「标题相似 + DOI 重复」两种依据（同一份数据，成本主要在标题聚类），
/// 两个标签页因此同时刷新。返回体与 GET 同形。
async fn duplicate_scan_run(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let docs = match load_dup_docs(&db).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response()
        }
    };
    let signature = match dup_signature(&db).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };
    let record = match tokio::task::spawn_blocking(move || dup_scan::scan(&docs, signature)).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("检测任务失败：{}", e)})),
            )
                .into_response()
        }
    };
    // 写盘失败不影响本次结果，只是下次打开没有记录可加载
    let (saved, save_detail) = match dup_scan::save(&settings, &record) {
        Ok(_) => (true, String::new()),
        Err(e) => {
            tracing::warn!("保存去重检测记录失败: {}", e);
            (false, format!("检测记录写入失败：{}（结果仍已返回，但下次打开需要重新检测）", e))
        }
    };
    let payload = match dup_render(&record, &db, &settings).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response()
        }
    };
    let mut body = json!({
        "found": true,
        "stale": false,
        "saved": saved,
        "record_path": dup_scan::record_path(&settings).to_string_lossy(),
        "result": payload,
    });
    if !save_detail.is_empty() {
        body["detail"] = json!(save_detail);
    }
    Json(body).into_response()
}

async fn list_vector_dbs() -> Json<Value> {
    let cm = crate::config_manager::ConfigManager::new("system.json");
    let dbs = cm.list_vector_dbs();
    Json(json!({"vector_dbs": dbs}))
}

async fn list_doc_types(
    axum::Extension(db): axum::Extension<Arc<Database>>,
) -> Json<Value> {
    let types: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT doc_type FROM documents WHERE doc_type IS NOT NULL AND doc_type != '' ORDER BY doc_type"
    )
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    // `doc_types` = 库里实际用到的值（兼容旧调用方）；
    // `standard` = 唯一认可的候选词表（值 + 中文标签，顺序即前端下拉顺序），前端编辑/筛选都用它。
    let standard: Vec<Value> = crate::services::doc_type::STANDARD
        .iter()
        .map(|(value, label)| json!({"value": value, "label": label}))
        .collect();

    Json(json!({
        "doc_types": types.into_iter().map(|(t,)| t).collect::<Vec<_>>(),
        "standard": standard,
    }))
}

/// 元数据搜索（标题、作者、期刊、关键词、摘要、DOI）
#[derive(Debug, Deserialize)]
pub struct SearchInfoQuery {
    pub q: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    /// PDF 健康筛选：`ok` / `warning` / `error` / `missing` / `unchecked`（逗号多选）
    ///
    /// 与 `q` 的高级语法叠加（AND），供文献列表页从监控面板带入 `?pdf_health=warning,error,missing`。
    pub pdf_health: Option<String>,
    /// 文件事实筛选：`present` / `absent` / `unknown`（逗号多选）
    ///
    /// 供文献列表页从监控面板带入 `?pdf_state=present&md_state=absent`，与 `q` 叠加（AND）。
    pub pdf_state: Option<String>,
    pub md_state: Option<String>,
    pub zip_state: Option<String>,
}

/// 文件事实状态参数（`present` / `absent` / `unknown`，逗号多选）→ 一个 SQL 条件片段。
///
/// 不占绑定参数（`file_state::state_condition` 产出的是字面量 SQL）；
/// 返回 `Err(非法取值)` 时端点应回 400（与列表端点共用同一套校验）。
fn state_condition(
    kind: file_state::FileKind,
    raw: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let mut ors: Vec<String> = Vec::new();
    for st in raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        match file_state::state_condition(kind, st) {
            Some(cond) => ors.push(cond),
            None => {
                return Err(format!(
                    "{}_state 取值非法：{}（仅支持 present / absent / unknown）",
                    kind.key(),
                    st
                ))
            }
        }
    }
    Ok(match ors.len() {
        0 => None,
        1 => ors.pop(),
        _ => Some(format!("({})", ors.join(" OR "))),
    })
}

/// 解析 `pdf_health` 逗号多选参数，生成 SQL 条件与绑定值。
///
/// 单一定义在 `file_state::health_condition`（列表端点、检索式 `HEALTH=` 共用）；
/// 这里只把枚举形式折成 `(条件, 绑定值)`。
fn pdf_health_condition(raw: &str) -> Result<Option<(String, Vec<String>)>, String> {
    match file_state::health_condition(raw)? {
        None => Ok(None),
        Some(file_state::HealthCondition::Sql(literal)) => Ok(Some((literal, Vec::new()))),
        Some(file_state::HealthCondition::Values { values, include_null }) => {
            let placeholders = values.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let cond = format!("pdf_health IN ({})", placeholders);
            let cond = if include_null {
                format!("({} OR pdf_health IS NULL)", cond)
            } else {
                format!("({})", cond)
            };
            Ok(Some((cond, values)))
        }
    }
}

/// 高级搜索端点。
///
/// 接收前端发来的 WoS 风格检索式（如 `TS=(transformer OR attention) AND PY=>=2020`），
/// 由 `services::query_parser::compile` 编译成 WHERE 片段 + 绑定值（含布尔运算与括号）。
/// 语法错误回 400（`code: query_error`），带出错位置的字符下标。
async fn search_info(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Query(params): Query<SearchInfoQuery>,
) -> Response {
    let q = params.q.unwrap_or_default();
    let page = params.page.unwrap_or(1).max(1);
    let page_size = params.page_size.unwrap_or(20).clamp(1, 100);

    // 额外的 PDF 健康筛选（来自文献列表页的 `?pdf_health=` 参数）
    let health_cond = match params.pdf_health.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => match pdf_health_condition(raw) {
            Ok(c) => c,
            Err(detail) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail })))
                    .into_response()
            }
        },
        None => None,
    };

    // 文件事实筛选（与 `q` / `pdf_health` 叠加，三种状态都不占绑定参数）
    let mut state_conds: Vec<String> = Vec::new();
    for (kind, raw) in [
        (file_state::FileKind::Pdf, params.pdf_state.as_deref()),
        (file_state::FileKind::Md, params.md_state.as_deref()),
        (file_state::FileKind::Zip, params.zip_state.as_deref()),
    ] {
        match state_condition(kind, raw) {
            Ok(Some(cond)) => state_conds.push(cond),
            Ok(None) => {}
            Err(detail) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail })))
                    .into_response()
            }
        }
    }

    if q.trim().is_empty() && health_cond.is_none() && state_conds.is_empty() {
        return Json(json!({"items": [], "query": q, "total": 0, "page": page, "page_size": page_size, "total_pages": 0})).into_response();
    }

    // 解析检索式（WoS 风格，旧 `field:value` 语法同样支持）
    // `journal_aliases` 一并传入：`SO=TRO` / `SO=TAC` 这类缩写在编译期展开成期刊全名集合
    let compiled = match crate::services::query_parser::compile_with(&q, &settings.journal_aliases()) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "query_error",
                    "detail": e.message,
                    "position": e.position,
                })),
            )
                .into_response()
        }
    };

    // 生成 WHERE 子句和绑定值
    let mut where_clause = compiled.where_clause.clone();
    let mut binds = compiled.binds.clone();
    if let Some((cond, extra)) = health_cond {
        where_clause = format!("({}) AND {}", where_clause, cond);
        binds.extend(extra);
    }
    // 文件事实筛选（`?pdf_state=` / `?md_state=` / `?zip_state=`）同样叠加
    for cond in &state_conds {
        where_clause = format!("({}) AND {}", where_clause, cond);
    }

    // 计数（**不要** `unwrap_or(0)`：检索式语法通过了但 SQL 出错时，静默返回 0 条会让人误以为「没结果」）
    let count_sql = format!("SELECT COUNT(*) FROM documents WHERE {}", where_clause);
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql);
    for b in &binds {
        count_query = count_query.bind(b.clone());
    }
    let total: i64 = match count_query.fetch_one(db.pool()).await {
        Ok(n) => n,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("检索失败：{}", e)})),
            )
                .into_response()
        }
    };

    // 排序（`SORT=` / `ORDER=`，旧写法 `sort:` / `order:` 等价）
    let sort_col = match compiled.sort_by.as_deref() {
        Some("title") => "title",
        Some("authors") => "authors",
        Some("year") => "year",
        Some("id") => "id",
        Some("journal") => "journal",
        Some("doc_type") => "doc_type",
        Some("pdf_size") => "pdf_size",
        Some("md_size") => "md_size",
        Some("zip_size") => "zip_size",
        Some("updated_at") => "updated_at",
        Some("created_at") => "created_at",
        _ => "updated_at",
    };
    let sort_dir = match compiled.sort_order.as_deref() {
        Some("asc") => "ASC",
        _ => "DESC",
    };
    let offset = (page - 1) * page_size;
    let search_sql = format!(
        "SELECT {} FROM documents WHERE {} ORDER BY {} {} LIMIT ? OFFSET ?",
        DOC_COLUMNS, where_clause, sort_col, sort_dir
    );
    let mut doc_query = sqlx::query_as::<_, Document>(&search_sql);
    for b in &binds {
        doc_query = doc_query.bind(b.clone());
    }
    doc_query = doc_query.bind(page_size).bind(offset);

    let docs: Vec<Document> = match doc_query.fetch_all(db.pool()).await {
        Ok(d) => d,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("检索失败：{}", e)})),
            )
                .into_response()
        }
    };

    let mut items: Vec<DocumentOut> = Vec::with_capacity(docs.len());
    for d in &docs {
        items.push(doc_to_out(d, &settings, &db).await);
    }

    let total_pages = if total == 0 { 0 } else { (total + page_size - 1) / page_size };

    Json(json!({
        "items": items,
        "query": q,
        "total": total,
        "page": page,
        "page_size": page_size,
        "total_pages": total_pages
    }))
    .into_response()
}

/// 语义搜索
#[derive(Debug, Deserialize)]
pub struct SemanticSearchQuery {
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub vector_db_id: Option<String>,
}

async fn semantic_search(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Query(params): Query<SemanticSearchQuery>,
) -> Response {
    let q = params.q.unwrap_or_default();
    if q.trim().is_empty() {
        return Json(json!({"results": [], "query": q})).into_response();
    }

    let settings = crate::settings::get_settings();

    // 获取 embedding：使用目标向量库自己的 embedding 配置（独立于 LLM 配置）
    let manager = crate::config_manager::ConfigManager::new("system.json");
    let vdb_config = match params.vector_db_id.as_deref() {
        Some(id) => manager.get_vector_db_by_id(id),
        None => manager.get_active_vector_db(),
    };
    let embed_client = settings.embedding_config_for(vdb_config.as_ref()).client();
    let embedding = match embed_client.get_embedding(q.trim()).await {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": format!("Embedding 失败: {}", e)}))).into_response(),
    };

    // 搜索向量库
    let adapter = match crate::services::vector_db::get_vector_db(params.vector_db_id.as_deref()) {
        Ok(a) => a,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e.to_string()}))).into_response(),
    };

    let results = match adapter.search_similar(0, &embedding, params.limit.unwrap_or(5) as usize).await {
        Ok(r) => r,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": format!("搜索失败: {}", e)}))).into_response(),
    };

    // 补充文档元数据
    let mut enriched = Vec::new();
    for hit in &results {
        let doc_id = hit["document_id"].as_i64();
        let mut doc_info = json!({});
        if let Some(did) = doc_id {
            if let Ok(Some(doc)) = fetch_doc(&db, did).await {
                // 同样不再给 `status`：只给文件事实，状态由调用方（前端）自行推导
                doc_info = json!({
                    "filename": doc.filename,
                    "authors": doc.authors,
                    "year": doc.year,
                    "journal": doc.journal,
                    "has_md": doc.has_md(),
                    "has_pdf": doc.has_pdf(),
                    "synced": doc.fs_synced_at.is_some(),
                    "pdf_health": doc.pdf_health,
                });
            }
        }
        let mut item = hit.clone();
        if let (Some(obj), Some(info)) = (item.as_object_mut(), doc_info.as_object()) {
            for (k, v) in info {
                obj.insert(k.clone(), v.clone());
            }
        }
        enriched.push(item);
    }

    Json(json!({"results": enriched, "query": q})).into_response()
}

/// 解析 query 中的布尔值（宽松取值：1/0、true/false、yes/no、on/off 等）。
fn de_flexible_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let t = raw.trim().to_ascii_lowercase();
    Ok(match t.as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "f" | "no" | "n" | "off" | "" => Some(false),
        // 无法识别的值按未提供处理（宽松，避免 400）
        _ => None,
    })
}

/// 全文 grep 搜索
#[derive(Debug, Deserialize)]
pub struct GrepSearchQuery {
    /// 关键词/正则。REST 习惯用 `q`，同时接受 `query`（与 MCP 工具参数同名）
    #[serde(alias = "query")]
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub context: Option<i64>,
    pub doc_ids: Option<String>,
    pub algorithm: Option<String>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub regex: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub case_sensitive: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub whole_word: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub include_sentence: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub strip_references: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub count_only: Option<bool>,
    pub mode: Option<String>,
    pub max_matches_per_doc: Option<i64>,
    pub journal: Option<String>,
    pub year_start: Option<i64>,
    pub year_end: Option<i64>,
    pub start_after_id: Option<i64>,
}

async fn grep_search(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Query(params): Query<GrepSearchQuery>,
) -> Response {
    let q = params.q.unwrap_or_default();
    if q.trim().is_empty() {
        // 早先这里静默回空结果，客户端拿错参数名（query 而非 q）时极难发现，改为明确的 400
        return (StatusCode::BAD_REQUEST, Json(json!({
            "detail": "缺少查询参数 q（也接受 query）",
            "results": [],
            "query": q
        })))
            .into_response();
    }

    // 解析 doc_ids
    let id_list = match crate::services::grep_search::parse_doc_ids(params.doc_ids.as_deref().unwrap_or("")) {
        Ok(ids) => ids,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "doc_ids 格式无效，支持逗号与区间，如 1,2,5-100"}))).into_response(),
    };

    let settings = crate::settings::get_settings();
    let mut gq = crate::services::grep_search::GrepQuery::new(q.trim());
    gq.context = params.context.unwrap_or(2).max(0) as usize;
    gq.limit = params.limit.unwrap_or(10).clamp(1, 100) as usize;
    gq.max_matches_per_doc = params
        .max_matches_per_doc
        .map(|v| v.clamp(0, 200) as usize)
        .unwrap_or(5);
    gq.doc_ids = id_list;
    gq.algorithm = params.algorithm.unwrap_or_else(|| "full".to_string());
    gq.regex = params.regex.unwrap_or(true);
    gq.case_sensitive = params.case_sensitive.unwrap_or(false);
    gq.whole_word = params.whole_word.unwrap_or(false);
    gq.include_sentence = params.include_sentence.unwrap_or(true);
    gq.strip_references = params.strip_references.unwrap_or(false);
    gq.count_only = params.count_only.unwrap_or(false);
    gq.mode = crate::services::grep_search::MatchMode::parse(params.mode.as_deref().unwrap_or("doc"));
    gq.journal = params.journal.filter(|s| !s.trim().is_empty());
    gq.year_start = params.year_start.filter(|v| *v > 0);
    gq.year_end = params.year_end.filter(|v| *v > 0);
    gq.start_after_id = params.start_after_id.filter(|v| *v > 0);

    let results = match crate::services::grep_search::grep_search(&gq, db.pool(), &settings).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    };

    // 补充文档元数据（批量查询，避免 N+1）
    let mut enriched = Vec::new();
    let ids: Vec<i64> = results.iter().filter_map(|hit| hit["id"].as_i64()).collect();
    let mut doc_map: std::collections::HashMap<i64, serde_json::Value> = std::collections::HashMap::new();
    if !ids.is_empty() {
        let ids_str: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let sql = format!("SELECT {} FROM documents WHERE id IN ({})", DOC_COLUMNS, ids_str.join(","));
        if let Ok(rows) = sqlx::query_as::<_, Document>(&sql).fetch_all(db.pool()).await {
            for doc in rows {
                doc_map.insert(doc.id, json!({
                    "title": doc.title,
                    "filename": doc.filename,
                    "authors": doc.authors,
                    "year": doc.year,
                    "journal": doc.journal,
                    "has_md": doc.has_md(),
                    "has_pdf": doc.has_pdf(),
                    "synced": doc.fs_synced_at.is_some(),
                    "pdf_health": doc.pdf_health,
                }));
            }
        }
    }
    let mut total_matches = 0i64;
    for hit in &results {
        total_matches += hit["match_count"].as_i64().unwrap_or(0);
        let mut item = hit.clone();
        if let Some(did) = hit["id"].as_i64() {
            if let Some(info) = doc_map.get(&did) {
                if let (Some(obj), Some(info_obj)) = (item.as_object_mut(), info.as_object()) {
                    for (k, v) in info_obj {
                        obj.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        enriched.push(item);
    }

    let last_id = results.iter()
        .filter_map(|r| r["id"].as_i64())
        .max();

    Json(json!({
        "results": enriched,
        "query": q,
        "total_matches": total_matches,
        "last_id": last_id,
    })).into_response()
}

async fn by_hash(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(hash): Path<String>,
) -> Response {
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "哈希格式无效，需要 64 位 SHA256"}))).into_response();
    }
    let doc: Option<Document> = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE file_hash = ? LIMIT 1", DOC_COLUMNS
    ))
    .bind(&hash)
    .fetch_optional(db.pool())
    .await
    .unwrap_or(None);

    match doc {
        Some(d) => (StatusCode::OK, Json(json!(doc_to_out(&d, &settings, &db).await))).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"detail": "未找到匹配的文档"}))).into_response(),
    }
}

/// DOI 比对键：先归一化（去 `https://doi.org/` 等前缀、去尾部标点）再转小写。
///
/// DOI 本身大小写不敏感，而库里既有 `fill_meta_fields` / `pipeline` 归一化后的值，
/// 也有历史数据里原样保存的 Zotero 写法（可能带 `https://doi.org/` 前缀）。
/// 比对时统一压平成这个键。
fn doi_key(raw: &str) -> Option<String> {
    crate::services::pdf_meta::doi_key(raw)
}

/// 按 DOI 查找文档（宽松匹配）。
///
/// 1. 先原样精确匹配（走索引，命中已归一化的数据，绝大多数情况在这里返回）；
/// 2. 未命中则用 `LIKE` 粗筛（SQLite 的 LIKE 对 ASCII 大小写不敏感）+ `doi_key` 校验，
///    兼容历史数据里的前缀/大小写差异与尾部标点。
async fn find_doc_by_doi(db: &Database, raw: &str) -> Option<Document> {
    if let Ok(Some(doc)) = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE doi = ? LIMIT 1", DOC_COLUMNS
    ))
    .bind(raw)
    .fetch_optional(db.pool())
    .await
    {
        return Some(doc);
    }

    let target = doi_key(raw)?;
    // LIKE 的通配符需转义，否则 DOI 里的 `_` 会当成单字符通配
    let pattern = format!(
        "%{}%",
        target
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let rows: Vec<Document> = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE doi IS NOT NULL AND doi <> '' AND doi LIKE ? ESCAPE '\\' LIMIT 200",
        DOC_COLUMNS
    ))
    .bind(pattern)
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    rows.into_iter()
        .find(|d| d.doi.as_deref().and_then(doi_key).as_deref() == Some(target.as_str()))
}

/// 按文件哈希查找文档（上传去重使用）。
///
/// 这是「便宜」的那一路：只查 `file_hash` 索引，完全不碰 PDF 内容。
async fn find_doc_by_hash(db: &Database, hash: &str) -> Option<Document> {
    sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE file_hash = ? LIMIT 1", DOC_COLUMNS
    ))
    .bind(hash)
    .fetch_optional(db.pool())
    .await
    .unwrap_or(None)
}

/// 把已落盘的临时 PDF 应用到**已有**文档：搬文件 → 同步体积 → 更新哈希与健康状态。
///
/// 上传命中重复且 `on_duplicate=replace`、以及 `POST /{id}/pdf` 替换 PDF 都走这里。
/// `pdf_health` 一律置空（旧结果对新文件无效）。
///
/// **替换 PDF 不影响解析阶段**：状态由文件事实推导（有 Markdown 就是 `markdown_done`），
/// 不再有 `reset_status` 开关；需要重新解析请调 `POST /assist/api/pipeline/{id}/reset`
/// （「清空解析产物」）。
/// `doi` 为 `Some` 时只在该文档原本没有 DOI 时补写（已有 DOI 不覆盖）。
async fn persist_pdf_for_doc(
    db: &Database,
    settings: &Settings,
    doc_id: i64,
    temp_upload: TempUpload,
    file_hash: &str,
    doi: Option<String>,
) -> Result<(), String> {
    let pdf_path = paths::get_pdf_path(settings, doc_id);
    persist_temp_file(temp_upload, &pdf_path)
        .await
        .map_err(|e| e.to_string())?;

    // 写时同步：更新文件大小到数据库
    sync_doc_file_sizes(db, settings, doc_id).await;

    let sql = "UPDATE documents SET file_hash = ?, \
         pdf_health = NULL, pdf_health_message = NULL, \
         doi = COALESCE(NULLIF(doi, ''), ?), updated_at = ? WHERE id = ?";
    if let Err(e) = sqlx::query(sql)
    .bind(file_hash)
    .bind(doi)
    .bind(now_iso())
    .bind(doc_id)
    .execute(db.pool())
    .await
    {
        return Err(e.to_string());
    }
    Ok(())
}

async fn by_doi(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(doi): Path<String>,
) -> Response {
    if doi_key(&doi).is_none() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "DOI 不能为空"}))).into_response();
    }

    match find_doc_by_doi(&db, &doi).await {
        Some(d) => Json(json!({
            "found": true,
            "doc": doc_to_out(&d, &settings, &db).await,
        })).into_response(),
        None => Json(json!({
            "found": false,
            "doi": doi,
            "doi_key": doi_key(&doi),
        })).into_response(),
    }
}

/// 按 DOI 解析文档 ID（挂在 `PUBLIC_DETAIL_PREFIX` 下，因此未登录能否解析同样由
/// `system.json` 的 `public_detail_enabled` 决定）。
///
/// 只回 `id`，供前端 `/assist/doi/{doi}` 短链换页使用；书目信息仍走 `public/:id`
/// （由 `PublicDocumentOut` 统一收窄），这里不碰 `doc_to_out()`。
async fn resolve_public_doc_id_by_doi(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Path(doi): Path<String>,
) -> Response {
    let Some(key) = doi_key(&doi) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "DOI 不能为空"}))).into_response();
    };

    match find_doc_by_doi(&db, &doi).await {
        Some(d) => Json(json!({ "found": true, "id": d.id })).into_response(),
        None => Json(json!({ "found": false, "doi": doi, "doi_key": key })).into_response(),
    }
}

/// 从 Markdown 文本中提取目录（标题 + 行号）
fn extract_toc(content: &str) -> Vec<Value> {
    let mut toc = Vec::new();
    let re = regex::Regex::new(r"^(#{1,6})\s+(.+)$").unwrap();

    for (line_idx, line) in content.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            let level = caps.get(1).unwrap().as_str().len();
            let title = caps.get(2).unwrap().as_str().trim().to_string();
            if !title.is_empty() {
                toc.push(json!({
                    "level": level,
                    "title": title,
                    "line": line_idx,
                }));
            }
        }
    }
    toc
}

/// 重写 Markdown 中的图片路径
pub(crate) fn rewrite_image_paths(content: &str, doc_id: i64) -> String {
    let re = regex::Regex::new(r"\]\(([^)]+)\)").unwrap();
    re.replace_all(content, |caps: &regex::Captures| {
        let img_path = &caps[1];
        if img_path.starts_with("http://") || img_path.starts_with("https://") || img_path.starts_with("/assist/") {
            format!("]({})", img_path)
        } else {
            let filename = std::path::Path::new(img_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| img_path.to_string());
            format!("](/assist/api/documents/{}/image/{})", doc_id, filename)
        }
    })
    .to_string()
}

/// 反向还原图片路径
fn restore_image_paths(content: &str, doc_id: i64) -> String {
    let pattern = format!(r"\]\(/assist/api/documents/{}/image/([^)]+)\)", doc_id);
    let re = regex::Regex::new(&pattern).unwrap();
    re.replace_all(content, "](images/$1)").to_string()
}

#[derive(Debug, Deserialize)]
pub struct MarkdownQuery {
    pub line_start: Option<i64>,
    pub line_count: Option<i64>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub full: Option<bool>,
    /// 返回文件原始内容（不做图片路径重写）。源码编辑器用它保证「读-改-写」无损。
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub raw: Option<bool>,
}

/// GET /assist/api/documents/:id/markdown
///
/// 按行范围读取 Markdown 内容。
/// 参数：
///   - line_start: 起始行号（0-indexed，默认 0）
///   - line_count: 返回行数（默认 -1 即到末尾）
///   - full: 忽略其他参数，返回全部内容
// ── 元数据分面（/api/stats/facets）──

#[derive(Debug, Deserialize)]
pub struct FacetQuery {
    pub field: Option<String>,
    pub q: Option<String>,
    pub doc_type: Option<String>,
    pub journal: Option<String>,
    pub year_from: Option<i64>,
    pub year_to: Option<i64>,
    pub limit: Option<i64>,
}

/// 分面字段 → 允许的 SQL 表达式（白名单，防注入）。
fn facet_expr(field: &str) -> Option<&'static str> {
    match field.to_ascii_lowercase().as_str() {
        "journal" => Some("COALESCE(NULLIF(TRIM(journal), ''), '(unknown)')"),
        "year" => Some("CAST(NULLIF(TRIM(year), '') AS TEXT)"),
        "doc_type" => Some("COALESCE(NULLIF(TRIM(doc_type), ''), '(unknown)')"),
        "source" => Some("COALESCE(NULLIF(TRIM(source), ''), '(unknown)')"),
        "language" => Some("COALESCE(NULLIF(TRIM(language), ''), '(unknown)')"),
        "pdf_health" => Some("COALESCE(NULLIF(TRIM(pdf_health), ''), '(unchecked)')"),
        "category" => Some("COALESCE(NULLIF(TRIM(category), ''), '(unknown)')"),
        _ => None,
    }
}

/// GET /assist/api/stats/facets?field=journal&limit=100
async fn stats_facets(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Query(params): Query<FacetQuery>,
) -> Response {
    let field = params.field.unwrap_or_else(|| "journal".to_string());
    let Some(expr) = facet_expr(&field) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "field 仅支持 journal / year / doc_type / source / language / pdf_health / category"})),
        )
            .into_response();
    };
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);

    let mut qb = sqlx::QueryBuilder::new(format!(
        "SELECT {} AS bucket, COUNT(*) AS count FROM documents WHERE 1=1",
        expr
    ));
    if let Some(q) = params.q.as_deref().filter(|q| !q.trim().is_empty()) {
        let like = format!("%{}%", q.trim());
        qb.push(" AND (title LIKE ")
            .push_bind(like.clone())
            .push(" OR authors LIKE ")
            .push_bind(like.clone())
            .push(" OR filename LIKE ")
            .push_bind(like)
            .push(")");
    }
    let types = crate::services::doc_type::normalize_many(params.doc_type.as_deref().unwrap_or(""));
    if !types.is_empty() {
        qb.push(" AND doc_type IN (");
        for (i, t) in types.iter().enumerate() {
            if i > 0 {
                qb.push(", ");
            }
            qb.push_bind(t.clone());
        }
        qb.push(")");
    }
    if let Some(j) = params.journal.as_deref().filter(|j| !j.trim().is_empty()) {
        qb.push(" AND journal LIKE ")
            .push_bind(format!("%{}%", j.trim()));
    }
    if let Some(y) = params.year_from.filter(|v| *v > 0) {
        qb.push(" AND CAST(NULLIF(TRIM(year), '') AS INTEGER) >= ")
            .push_bind(y);
    }
    if let Some(y) = params.year_to.filter(|v| *v > 0) {
        qb.push(" AND CAST(NULLIF(TRIM(year), '') AS INTEGER) <= ")
            .push_bind(y);
    }
    qb.push(" GROUP BY bucket ORDER BY count DESC, bucket ASC LIMIT ")
        .push_bind(limit);

    let rows = match qb.build().fetch_all(db.pool()).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e.to_string()})),
            )
                .into_response()
        }
    };
    let buckets: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "value": r.get::<Option<String>, _>("bucket"),
                "count": r.get::<i64, _>("count"),
            })
        })
        .collect();
    let total: i64 = buckets.iter().filter_map(|b| b["count"].as_i64()).sum();
    Json(json!({"field": field, "total": total, "buckets": buckets})).into_response()
}

// ── 批量 / 导出 Markdown ──

#[derive(Debug, Deserialize)]
pub struct MarkdownBatchQuery {
    pub ids: Option<String>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub full: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub raw: Option<bool>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub include_hash: Option<bool>,
    pub budget_chars: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct MarkdownBatchBody {
    pub ids: Vec<i64>,
    #[serde(default)]
    pub full: Option<bool>,
    #[serde(default)]
    pub raw: Option<bool>,
    #[serde(default)]
    pub include_hash: Option<bool>,
    pub budget_chars: Option<i64>,
}

/// GET /assist/api/markdown/batch?ids=1,2,3&full=1&raw=1
async fn markdown_batch_get(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Query(params): Query<MarkdownBatchQuery>,
) -> Response {
    let ids = match crate::services::grep_search::parse_doc_ids(params.ids.as_deref().unwrap_or("")) {
        Ok(Some(ids)) => ids,
        Ok(None) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "ids 不能为空"}))).into_response(),
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    };
    markdown_batch_impl(
        ids,
        params.full.unwrap_or(true),
        params.raw.unwrap_or(false),
        params.include_hash.unwrap_or(false),
        params.budget_chars.unwrap_or(1_000_000),
        &db,
        &settings,
    )
    .await
}

/// POST /assist/api/markdown/batch  {"ids":[1,2],"full":true,"raw":false}
async fn markdown_batch_post(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Json(body): Json<MarkdownBatchBody>,
) -> Response {
    if body.ids.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "ids 不能为空"}))).into_response();
    }
    markdown_batch_impl(
        body.ids,
        body.full.unwrap_or(true),
        body.raw.unwrap_or(false),
        body.include_hash.unwrap_or(false),
        body.budget_chars.unwrap_or(1_000_000),
        &db,
        &settings,
    )
    .await
}

async fn markdown_batch_impl(
    ids: Vec<i64>,
    full: bool,
    raw: bool,
    include_hash: bool,
    budget_chars: i64,
    db: &Arc<Database>,
    settings: &Arc<Settings>,
) -> Response {
    let budget = budget_chars.max(1) as usize;
    let mut items: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut used = 0usize;

    for id in ids {
        let exists: Option<(i64,)> = sqlx::query_as("SELECT id FROM documents WHERE id = ?")
            .bind(id)
            .fetch_optional(db.pool())
            .await
            .unwrap_or(None);
        if exists.is_none() {
            skipped.push(json!({"id": id, "reason": "not_found"}));
            continue;
        }
        let md_path = paths::get_markdown_path(settings, id);
        let content = match tokio::fs::read_to_string(&md_path).await {
            Ok(c) => c,
            Err(_) => {
                skipped.push(json!({"id": id, "reason": "markdown_not_generated"}));
                continue;
            }
        };
        let total_lines = content.lines().count();
        let hash = if include_hash {
            Some(sha256_hex_async(content.clone().into_bytes()).await)
        } else {
            None
        };
        let body = if raw {
            content
        } else {
            rewrite_image_paths(&content, id)
        };
        let body = if full {
            body
        } else {
            body.lines().take(5000).collect::<Vec<_>>().join("\n")
        };
        let left = budget.saturating_sub(used);
        let (out, truncated) = if body.chars().count() > left {
            (body.chars().take(left).collect::<String>(), true)
        } else {
            (body, false)
        };
        used += out.chars().count();
        let mut item = json!({
            "id": id,
            "total_lines": total_lines,
            "content": out,
            "truncated": truncated,
        });
        if let Some(h) = hash {
            item["hash"] = json!(h);
        }
        items.push(item);
        if used >= budget {
            break;
        }
    }

    Json(json!({
        "items": items,
        "skipped": skipped,
        "budget_chars": budget,
        "used_chars": used,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct MarkdownExportQuery {
    pub ids: Option<String>,
    pub journal: Option<String>,
    pub year_from: Option<i64>,
    pub year_to: Option<i64>,
    #[serde(default, deserialize_with = "de_flexible_bool")]
    pub raw: Option<bool>,
    pub limit: Option<i64>,
}

/// GET /assist/api/markdown/export?journal=...&year_from=...
///
/// 流式导出 NDJSON（每行一篇）：`{"id","title","year","journal","lines","content"}`。
async fn markdown_export(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Query(params): Query<MarkdownExportQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    let id_list = match crate::services::grep_search::parse_doc_ids(params.ids.as_deref().unwrap_or("")) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    };

    let mut qb = sqlx::QueryBuilder::new(
        "SELECT id, title, CAST(NULLIF(TRIM(year), '') AS INTEGER) AS year, journal \
         FROM documents WHERE COALESCE(md_size, 0) > 0",
    );
    if let Some(ids) = &id_list {
        if ids.is_empty() {
            return (StatusCode::BAD_REQUEST, Json(json!({"detail": "ids 不能为空"}))).into_response();
        }
        qb.push(" AND id IN (");
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                qb.push(", ");
            }
            qb.push_bind(*id);
        }
        qb.push(")");
    }
    if let Some(j) = params.journal.as_deref().filter(|j| !j.trim().is_empty()) {
        qb.push(" AND journal LIKE ")
            .push_bind(format!("%{}%", j.trim()));
    }
    if let Some(y) = params.year_from.filter(|v| *v > 0) {
        qb.push(" AND CAST(NULLIF(TRIM(year), '') AS INTEGER) >= ")
            .push_bind(y);
    }
    if let Some(y) = params.year_to.filter(|v| *v > 0) {
        qb.push(" AND CAST(NULLIF(TRIM(year), '') AS INTEGER) <= ")
            .push_bind(y);
    }
    qb.push(" ORDER BY id LIMIT ")
        .push_bind(params.limit.unwrap_or(5000).clamp(1, 50_000));

    let rows = match qb.build().fetch_all(db.pool()).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e.to_string()})),
            )
                .into_response()
        }
    };
    let docs: Vec<(i64, Option<String>, Option<i64>, Option<String>)> = rows
        .iter()
        .map(|r| {
            (
                r.get::<i64, _>("id"),
                r.get::<Option<String>, _>("title"),
                r.get::<Option<i64>, _>("year"),
                r.get::<Option<String>, _>("journal"),
            )
        })
        .collect();

    let raw = params.raw.unwrap_or(false);
    let settings = settings.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        for (id, title, year, journal) in docs {
            let md_path = paths::get_markdown_path(&settings, id);
            let Ok(content) = tokio::fs::read_to_string(&md_path).await else { continue };
            let content = if raw { content } else { rewrite_image_paths(&content, id) };
            let line = json!({
                "id": id,
                "title": title,
                "year": year,
                "journal": journal,
                "lines": content.lines().count(),
                "content": content,
            });
            let mut buf = serde_json::to_vec(&line).unwrap_or_default();
            buf.push(b'\n');
            if tx.send(Ok(Bytes::from(buf))).await.is_err() {
                break;
            }
        }
    });

    let mut resp = Response::new(Body::from_stream(ReceiverStream::new(rx)));
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"okb-markdown.ndjson\""),
    );
    resp
}

async fn get_markdown(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(params): Query<MarkdownQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if !std::path::Path::new(&md_path).exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "Markdown 文件尚未生成"}))).into_response();
    }

    let raw_content = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };

    // 文件版本（乐观并发控制）：基于文件真实字节计算，与 raw 与否无关
    let hash = sha256_hex_async(raw_content.clone().into_bytes()).await;

    // 默认把本地图片路径重写为可访问的 API URL；源码面板用 raw=1 拿原始路径
    let content = if params.raw.unwrap_or(false) {
        raw_content
    } else {
        rewrite_image_paths(&raw_content, id)
    };
    let total_length = content.len();
    let total_lines = content.lines().count();

    if params.full.unwrap_or(false) {
        return Json(json!({
            "content": content,
            "total_length": total_length,
            "total_lines": total_lines,
            "line_start": 0,
            "line_count": total_lines as i64,
            "lines_returned": total_lines as i64,
            "hash": hash,
        })).into_response();
    }

    let line_start = params.line_start.unwrap_or(0).max(0) as usize;
    let line_count = params.line_count.unwrap_or(-1);

    let lines: Vec<&str> = content.lines().collect();
    let actual_start = line_start.min(lines.len());
    let actual_end = if line_count < 0 {
        lines.len()
    } else {
        (actual_start + line_count as usize).min(lines.len())
    };
    let lines_returned = actual_end - actual_start;
    let slice = if lines_returned > 0 {
        lines[actual_start..actual_end].join("\n")
    } else {
        String::new()
    };

    Json(json!({
        "content": slice,
        "total_length": total_length,
        "total_lines": total_lines as i64,
        "line_start": actual_start,
        "line_count": line_count,
        "lines_returned": lines_returned as i64,
        "hash": hash,
    })).into_response()
}

/// 一个 Markdown 区块
#[derive(Debug, Serialize)]
struct ChunkItem {
    pub id: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
    pub heading: Option<String>,
}

/// GET /assist/api/documents/:id/chunks
///
/// 将 Markdown 文件按 heading 边界分为~200-500行的语义完整区块。
/// 每个 chunk 自然从 heading 开始，前端用于增量加载和渲染。
async fn get_markdown_chunks(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if !std::path::Path::new(&md_path).exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "Markdown 文件尚未生成"}))).into_response();
    }

    let content = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };
    let content = rewrite_image_paths(&content, id);
    let total_lines = content.lines().count();
    if total_lines == 0 {
        return Json(json!({"chunks": [], "total_lines": 0, "doc_id": id})).into_response();
    }

    // 找出所有 heading 行号（行以 # 开头）
    let lines: Vec<&str> = content.lines().collect();
    let heading_indices: Vec<usize> = lines.iter().enumerate()
        .filter(|(_, line)| line.starts_with('#'))
        .map(|(i, _)| i)
        .collect();

    const MIN_CHUNK: usize = 200;
    const MAX_CHUNK: usize = 500;

    let mut chunks: Vec<ChunkItem> = Vec::new();
    let mut start = 0usize;

    while start < total_lines {
        // 理想结束点：在 [start+MIN_CHUNK, start+MAX_CHUNK) 内找最近的 heading
        let search_lo = (start + MIN_CHUNK).min(total_lines);
        let search_hi = (start + MAX_CHUNK).min(total_lines);

        let mut end = search_hi - 1; // 默认在 MAX_CHUNK 处截断

        // 优先在 heading 处切分
        for &h in &heading_indices {
            if h >= search_lo && h < search_hi {
                end = h.saturating_sub(1); // heading 放到下一个 chunk
                break;
            }
        }

        // 边界保护：剩余行数不足 MIN_CHUNK 时合并到最后 chunk
        if total_lines - end <= MIN_CHUNK && !chunks.is_empty() {
            // 合并到最后 chunk
            let last = chunks.last_mut().unwrap();
            let old_end = last.end_line;
            let new_content = lines[old_end + 1..total_lines].join("\n");
            last.content.push_str("\n");
            last.content.push_str(&new_content);
            last.end_line = total_lines - 1;
            break;
        }

        let chunk_lines = &lines[start..=end];
        let first_line = chunk_lines.first().unwrap_or(&"");
        let heading = if first_line.starts_with('#') {
            Some(first_line.trim_start_matches('#').trim().to_string())
        } else {
            None
        };

        chunks.push(ChunkItem {
            id: chunks.len(),
            start_line: start,
            end_line: end,
            content: chunk_lines.join("\n"),
            heading,
        });

        start = end + 1;
    }

    Json(json!({
        "chunks": chunks,
        "total_lines": total_lines,
        "doc_id": id,
    })).into_response()
}

/// GET /assist/api/documents/:id/toc
///
/// 从完整 Markdown 文件中提取目录（标题 + 行号）。
async fn get_toc(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if !std::path::Path::new(&md_path).exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "Markdown 文件尚未生成"}))).into_response();
    }

    let content = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };

    let toc = extract_toc(&content);
    Json(json!({"toc": toc})).into_response()
}

#[derive(Debug, Deserialize)]
pub struct MarkdownUpdate {
    pub content: String,
    /// 乐观并发控制：客户端读取时的文件 hash；不传则不做校验
    #[serde(default)]
    pub base_hash: Option<String>,
}

/// 校验乐观并发控制：文件当前 hash 与客户端携带的 base_hash 不一致时返回 409。
fn check_base_hash(base_hash: &Option<String>, current: &str) -> Option<Response> {
    match base_hash {
        Some(expected) if !expected.is_empty() && expected != current => Some(
            (StatusCode::CONFLICT, Json(json!({
                "detail": "文件已被其它操作修改，请重新加载后再保存",
                "hash": current,
                "code": "conflict",
            })))
            .into_response(),
        ),
        _ => None,
    }
}

async fn update_markdown(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(data): Json<MarkdownUpdate>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if !std::path::Path::new(&md_path).exists() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "Markdown 文件尚未生成"}))).into_response();
    }

    // 并发校验：基于写之前的文件内容
    let current_hash = match std::fs::read(&md_path) {
        Ok(bytes) => sha256_hex_async(bytes).await,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };
    if let Some(resp) = check_base_hash(&data.base_hash, &current_hash) {
        return resp;
    }

    let content = restore_image_paths(&data.content, id);
    match write_atomic(&md_path, &content) {
        Ok(_) => {
            // 同步文件大小，避免列表页 md_size 过期
            sync_doc_file_sizes(&db, &settings, id).await;
            let hash = sha256_hex_async(content.into_bytes()).await;
            Json(json!({"detail": "Markdown 已更新", "hash": hash})).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct MarkdownLinesUpdate {
    /// 起始行号（0-indexed，含）
    pub line_start: i64,
    /// 要替换的行数（0 表示纯插入）
    pub line_count: i64,
    /// 替换后的文本；其行数 = `content.split('\n').count()`，与「按行切片再 join」互为逆运算。
    /// 空字符串表示 1 个空行（不表示删除）。
    #[serde(default)]
    pub content: String,
    /// 显式删除：true 时直接删除 [line_start, line_start + line_count) 这些行（忽略 content）。
    /// 因为空字符串固定等于 1 个空行，删行必须由本字段显式表达。
    #[serde(default)]
    pub delete: Option<bool>,
    /// 乐观并发控制：客户端加载该行范围时拿到的文件 hash；不传则跳过校验
    #[serde(default)]
    pub base_hash: Option<String>,
}

/// 原子写文件：先写同目录临时文件再 rename，避免崩溃/磁盘满导致截断。
pub(crate) fn write_atomic(path: &str, content: &str) -> std::io::Result<()> {
    let target = std::path::Path::new(path);
    let tmp = target.with_extension(format!(
        "{}.tmp",
        target.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default()
    ));
    std::fs::write(&tmp, content)?;
    match std::fs::rename(&tmp, target) {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// PUT /assist/api/documents/:id/markdown/lines
///
/// 按行范围替换 Markdown 源码（就地编辑用）。
/// 语义：
///   - line_start 为 0-indexed 且包含该行；
///   - 被替换的区间为 [line_start, line_start + line_count)；
///   - line_count = 0 时为纯插入；
///   - 新行数 = content.split('\n').count()，这与「读切片 join('\n')」严格互逆，
///     因此「读出来原样写回去」字节不变（含空行、末尾换行）；
///   - `delete: true` 时直接删掉整段行范围（忽略 content）——空字符串固定等于 1 个空行，
///     因此删行必须显式声明；
///   - 写入的是文件真实内容，不做图片路径重写/还原（与 raw=1 读取配对）；
///   - 携带 base_hash（GET 返回的 hash）时做乐观并发校验，不匹配返回 409。
async fn update_markdown_lines(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(data): Json<MarkdownLinesUpdate>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if !std::path::Path::new(&md_path).exists() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "Markdown 文件尚未生成"}))).into_response();
    }

    let raw = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
    };

    let ends_with_newline = raw.ends_with('\n');
    let lines: Vec<&str> = raw.lines().collect();

    // 乐观并发校验：基于本次读取到的文件内容
    let current_hash = sha256_hex_async(raw.clone().into_bytes()).await;
    if let Some(resp) = check_base_hash(&data.base_hash, &current_hash) {
        return resp;
    }

    if data.line_start < 0 || data.line_count < 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "line_start / line_count 不能为负数"}))).into_response();
    }

    let start = (data.line_start as usize).min(lines.len());
    let end = (start + data.line_count as usize).min(lines.len());

    // 严格互逆：line_count=1 取回的空行是 ''，写回时也应得到 1 个空行；
    // 删行由 delete=true 显式表达
    let new_lines: Vec<&str> = if data.delete.unwrap_or(false) {
        Vec::new()
    } else {
        data.content.split('\n').collect()
    };
    let lines_written = new_lines.len();

    let mut merged: Vec<&str> = Vec::with_capacity(lines.len() + lines_written);
    merged.extend_from_slice(&lines[..start]);
    merged.extend_from_slice(&new_lines);
    merged.extend_from_slice(&lines[end..]);

    let mut result = merged.join("\n");
    if ends_with_newline && !result.is_empty() {
        result.push('\n');
    }

    if let Err(e) = write_atomic(&md_path, &result) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }

    // 同步文件大小，避免列表页 md_size 过期
    sync_doc_file_sizes(&db, &settings, id).await;

    let total_lines = result.lines().count();
    let hash = sha256_hex_async(result.clone().into_bytes()).await;
    Json(json!({
        "detail": "Markdown 已更新",
        "line_start": start,
        "line_count": data.line_count,
        "lines_written": lines_written,
        "total_lines": total_lines,
        "md_size": file_size(&md_path),
        "hash": hash,
    }))
    .into_response()
}

/// 上传 MinerU 解析结果（Markdown 内容）到文档。
///
/// 与 pipeline 的 parse 阶段完成等价，但由外部脚本直接上传解析结果。
/// 状态不需要手写：写完 Markdown 并同步文件事实后，派生状态自然变为 `markdown_done`。
#[derive(Debug, Deserialize)]
pub struct ParseResultBody {
    pub content: String,
}

async fn upload_parse_result(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(data): Json<ParseResultBody>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    // 校验文档存在
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };

    // 写入 Markdown 文件（不存在则创建）
    let md_path = paths::get_markdown_path(&settings, id);
    if let Some(parent) = std::path::Path::new(&md_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&md_path, &data.content) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": format!("写入 Markdown 失败: {}", e)}))).into_response();
    }

    // 写时同步文件事实（md_size 更新后，派生状态即为 markdown_done）
    sync_doc_file_sizes(&db, &settings, id).await;
    crate::services::file_state::clear_error(&settings, id);

    Json(json!({
        "id": id,
        "status": "markdown_done",
        "markdown_path": md_path,
    }))
    .into_response()
}

/// 带 HTTP Range / ETag / If-None-Match 支持的 PDF 文件响应。
///
/// 浏览器原生 PDF 查看器依赖 Range 头实现分页渲染和滚动跳转。
/// ETag 基于文件修改时间+文件大小生成，支持条件请求（304 Not Modified）。
pub async fn serve_pdf_file(pdf_path: &str, headers: &HeaderMap) -> Response {
    let file = match tokio::fs::File::open(pdf_path).await {
        Ok(f) => f,
        Err(_) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": "PDF 文件不存在"}))).into_response();
        }
    };

    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(_) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": "PDF 文件不存在"}))).into_response();
        }
    };

    let file_size = meta.len();
    let etag = make_etag(&meta);

    // --- If-None-Match: 资源未变更时返回 304 ---
    if let Some(h) = headers.get(header::IF_NONE_MATCH) {
        if let Ok(val) = h.to_str() {
            if val == "*" || val == etag || val == format!("W/{}", etag) {
                let mut resp = Response::new(axum::body::Body::empty());
                *resp.status_mut() = StatusCode::NOT_MODIFIED;
                resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
                resp.headers_mut().insert(header::ETAG, etag.parse().unwrap());
                return resp;
            }
        }
    }

    // --- Range 请求: 返回 206 Partial Content ---
    let range_result = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_range(s, file_size));

    if let Some((start, end)) = range_result {
        let length = (end - start + 1) as usize;
        let mut buf = vec![0u8; length];
        let mut file = file;
        let ok = file.seek(std::io::SeekFrom::Start(start)).await.is_ok()
            && file.read_exact(&mut buf).await.is_ok();

        if ok {
            let body = axum::body::Body::from(buf);
            let mut resp = Response::new(body);
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"));
            resp.headers_mut().insert(header::CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, file_size).parse().unwrap());
            resp.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&length.to_string()).unwrap());
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
            resp.headers_mut().insert(header::ETAG, etag.parse().unwrap());
            resp.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            return resp;
        }
    }

    // --- 不支持 Range 或解析失败 → 返回完整文件 (200 OK) ---
    match tokio::fs::read(pdf_path).await {
        Ok(bytes) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"));
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
            resp.headers_mut().insert(header::ETAG, etag.parse().unwrap());
            resp.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            resp
        }
        Err(_) => (StatusCode::NOT_FOUND, Json(json!({"detail": "PDF 文件不存在"}))).into_response(),
    }
}

/// 基于文件修改时间和大小生成弱 ETag。
fn make_etag(meta: &std::fs::Metadata) -> String {
    let ts = meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("\"{:x}-{:x}\"", ts, meta.len())
}

/// 解析 HTTP Range 请求头，支持三种格式：
/// - `bytes=start-end` — 闭区间
/// - `bytes=start-` — 开区间（起始到末尾）
/// - `bytes=-suffix` — 末尾 N 字节
///
/// 仅处理首个 range（浏览器原生 PDF 查看器只发单 range）。
fn parse_range(range_str: &str, file_size: u64) -> Option<(u64, u64)> {
    let s = range_str.trim();
    if !s.starts_with("bytes=") {
        return None;
    }
    let spec = s[6..].split(',').next()?.trim();
    if spec.is_empty() {
        return None;
    }

    if let Some(rest) = spec.strip_prefix('-') {
        // bytes=-500: 最后 500 字节
        let count: u64 = rest.parse().ok()?;
        if count == 0 {
            return None;
        }
        let start = file_size.saturating_sub(count);
        return Some((start, file_size - 1));
    }

    if let Some((a, b)) = spec.split_once('-') {
        let start: u64 = a.parse().ok()?;
        if start >= file_size {
            return None;
        }
        if b.is_empty() {
            // bytes=1024-: 从 start 到末尾
            return Some((start, file_size - 1));
        }
        let end: u64 = b.parse().ok()?;
        if start > end {
            return None;
        }
        return Some((start, end.min(file_size - 1)));
    }

    None
}

async fn get_pdf(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let pdf_path = paths::get_pdf_path(&settings, id);
    serve_pdf_file(&pdf_path, &headers).await
}

/// 通过别名获取文档信息（用于 /assist/file/ 路由）
async fn file_alias(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => {
            let (alias, expires_iso) = get_or_create_alias(id, doc.year, doc.title.as_deref(), settings.alias_expiration_hours());
            Json(json!({
                "url": format!("/assist/file/{}", alias),
                "expires_at": expires_iso,
            })).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

/// GET /assist/api/documents/doi-hash-index/ —— 一次性导出库内全部文献的 DOI / 文件哈希 / PDF 健康状态
///
/// 客户端（`client-rs` 的 Zotero 导入）拉一次即可在本地完成整库比对，
/// 不必再按 DOI 逐条打 `by-doi`（几百条文献就是几百次往返）。
/// 只返回比对必需的最小字段，不带标题/摘要这类大文本。
async fn doi_hash_index(axum::Extension(db): axum::Extension<Arc<Database>>) -> Response {
    let rows: Vec<(i64, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id, doi, file_hash, pdf_health FROM documents ORDER BY id",
    )
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    let mut documents: Vec<Value> = Vec::with_capacity(rows.len());
    let mut with_doi = 0usize;
    let mut with_hash = 0usize;
    for (id, doi, file_hash, pdf_health) in rows {
        let doi = doi.filter(|d| !d.trim().is_empty());
        let key = doi.as_deref().and_then(doi_key);
        if key.is_some() {
            with_doi += 1;
        }
        let file_hash = file_hash.filter(|h| !h.trim().is_empty());
        if file_hash.is_some() {
            with_hash += 1;
        }
        documents.push(json!({
            "id": id,
            "doi": doi,
            "doi_key": key,
            "file_hash": file_hash,
            "pdf_health": pdf_health,
        }));
    }

    Json(json!({
        "count": documents.len(),
        "with_doi": with_doi,
        "with_hash": with_hash,
        "generated_at": now_iso(),
        "documents": documents,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct DiffDoisRequest {
    pub dois: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DiffHashesRequest {
    pub hashes: Vec<String>,
}

/// POST /assist/api/documents/diff-hashes/ —— 判断哪些文件哈希已在库中
async fn diff_hashes(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Json(payload): Json<DiffHashesRequest>,
) -> Response {
    let submitted = payload.hashes.iter().filter(|h| !h.trim().is_empty() && h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).map(|h| h.trim().to_string()).collect::<Vec<_>>();

    let mut present: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    for hash in &payload.hashes {
        let h = hash.trim();
        if h.is_empty() || h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            invalid.push(hash.clone());
            continue;
        }
        let exists: Option<(i64,)> = sqlx::query_as("SELECT id FROM documents WHERE file_hash = ? LIMIT 1")
            .bind(h)
            .fetch_optional(db.pool())
            .await
            .unwrap_or(None);
        if exists.is_some() {
            present.push(h.to_string());
        } else {
            missing.push(h.to_string());
        }
    }
    present.sort();

    Json(json!({
        "submitted": submitted,
        "present": present,
        "missing": missing,
        "invalid": invalid,
        "present_count": present.len(),
        "missing_count": missing.len(),
        "invalid_count": invalid.len(),
    })).into_response()
}

/// POST /assist/api/documents/diff-dois/ —— 判断哪些 DOI 已在库中
async fn diff_dois(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    Json(payload): Json<DiffDoisRequest>,
) -> Response {
    let submitted = payload.dois.iter().filter(|d| !d.trim().is_empty()).map(|d| d.trim().to_string()).collect::<Vec<_>>();

    // 一次性取回库中全部非空 DOI 建归一化键集合，避免逐条查询（也顺带统一了写法差异）
    let existing: HashSet<String> = sqlx::query_as::<_, (String,)>(
        "SELECT doi FROM documents WHERE doi IS NOT NULL AND doi <> ''",
    )
    .fetch_all(db.pool())
    .await
    .map(|rows| rows.into_iter().filter_map(|(d,)| doi_key(&d)).collect())
    .unwrap_or_default();

    let mut present: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for doi in &submitted {
        if doi_key(doi).is_some_and(|k| existing.contains(&k)) {
            present.push(doi.clone());
        } else {
            missing.push(doi.clone());
        }
    }
    present.sort();

    Json(json!({
        "submitted": submitted,
        "present": present,
        "missing": missing,
        "present_count": present.len(),
        "missing_count": missing.len(),
    })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct InfoPayload {
    #[serde(default)]
    pub info: serde_json::Map<String, serde_json::Value>,
}

/// POST /assist/api/documents/{id}/info —— 合并写入 markdowns/{id}.json
async fn save_document_info(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(payload): Json<InfoPayload>,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let info_path = std::path::PathBuf::from(paths::get_info_path(&settings, id));
    let info_path_read = info_path.clone();
    if let Some(parent) = info_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // 读取已有 info 文件（后台线程，不阻塞 async 运行时）
    let existing_raw = tokio::task::spawn_blocking(move || {
        if info_path_read.exists() {
            std::fs::read_to_string(&info_path_read).ok()
        } else {
            None
        }
    }).await.unwrap_or(None);

    let mut existing: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    if let Some(raw) = existing_raw {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(obj) = v.as_object() {
                existing = obj.clone();
            }
        }
    }

    for (k, v) in payload.info.iter() {
        let is_empty = match v {
            serde_json::Value::String(s) => s.trim().is_empty(),
            serde_json::Value::Null => true,
            _ => false,
        };
        if !is_empty {
            existing.insert(k.clone(), v.clone());
        }
    }

    let written = serde_json::to_string_pretty(&serde_json::Value::Object(existing.clone())).unwrap_or_default();
    let info_path_write = info_path.clone();
    if let Err(e) = tokio::task::spawn_blocking(move || std::fs::write(&info_path_write, written)).await.unwrap_or_else(|_| Err(std::io::Error::other("spawn_blocking panicked"))) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }

    Json(json!({"id": id, "info_path": info_path.to_string_lossy(), "keys": existing.len()})).into_response()
}

/// GET /assist/api/documents/{id}/info —— 读取 markdowns/{id}.json
async fn get_document_info(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let info_path = std::path::PathBuf::from(paths::get_info_path(&settings, id));
    if !info_path.exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "信息文件不存在"}))).into_response();
    }
    let info_path_clone = info_path.clone();
    match tokio::task::spawn_blocking(move || std::fs::read_to_string(&info_path_clone)).await {
        Ok(Ok(raw)) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) => Json(json!({"id": id, "info": v})).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response(),
        },
        _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "读取信息文件失败"}))).into_response(),
    }
}

/// GET /assist/api/documents/{id}/pdf-info —— PDF Info 字典 + 页数 + 启发式抽取结果
async fn get_pdf_info(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    let doc = match fetch_doc(&db, id).await {
        Ok(Some(d)) => d,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };

    let pdf_path = paths::get_pdf_path(&settings, id);
    if !std::path::Path::new(&pdf_path).exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "PDF 文件不存在"}))).into_response();
    }

    // 只传路径：mutool / mupdf 直接读原文件，不把整份 PDF 读进内存
    let report = extract_pdf_report_from_path_async(pdf_path, Some(doc.filename.clone()), Some(id)).await;
    Json(json!({
        "id": id,
        "filename": doc.filename,
        "pdf": report,
    }))
    .into_response()
}

/// 读取已保存的**网络元数据记录**：返回 `(Crossref 形状的 message, 数据源)`。
///
/// 文件里可能是 Crossref API 的完整应答（含 `message`），也可能是 arXiv 记录
/// （`{"source":"arxiv","arxiv_id":…,"message":<按 Crossref 形状拼的>}`），
/// 两者都带 `message`，所以引用条目/详情页的解析逻辑通用；数据源只用于文案（arXiv / Crossref）。
fn read_network_record(settings: &Settings, id: i64) -> Option<(Value, String)> {
    let path = paths::get_crossref_path(settings, id);
    let raw = std::fs::read_to_string(&path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let source = value
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("crossref")
        .to_string();
    // 文件内容为完整应答（含 message），也兼容仅保存 message 的情况
    if value.get("message").is_some() {
        Some((value["message"].clone(), source))
    } else if value.get("DOI").is_some() {
        Some((value, source))
    } else {
        None
    }
}

/// GET /assist/api/documents/{id}/crossref —— 读取已保存的 Crossref 记录
async fn get_crossref_record(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let crossref_path = paths::get_crossref_path(&settings, id);
    let path_buf = std::path::PathBuf::from(&crossref_path);
    if !path_buf.exists() {
        return Json(json!({
            "id": id,
            "exists": false,
            "path": crossref_path,
            "raw": Value::Null,
            "parsed": Value::Null,
            "source": Value::Null,
            "modified_at": Value::Null,
        }))
        .into_response();
    }

    // 文件修改时间（即抓取时间）
    let modified_at = std::fs::metadata(&path_buf)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| {
            let dt: DateTime<Utc> = t.into();
            dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });

    let path_clone = path_buf.clone();
    let raw_text = match tokio::task::spawn_blocking(move || std::fs::read_to_string(&path_clone)).await {
        Ok(Ok(t)) => t,
        _ => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "读取 Crossref 记录失败"})))
                .into_response()
        }
    };

    let raw: Value = match serde_json::from_str(&raw_text) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("Crossref 记录不是合法 JSON: {e}")})),
            )
                .into_response()
        }
    };

    // 解析后的摘要（字段与元数据补全保持一致）
    let source = raw
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("crossref")
        .to_string();
    let message = raw.get("message").cloned().unwrap_or_else(|| raw.clone());
    let parsed = crate::services::crossref::parse_crossref_item(&message).unwrap_or(Value::Null);

    Json(json!({
        "id": id,
        "exists": true,
        "path": crossref_path,
        "source": source,
        "raw": raw,
        "parsed": parsed,
        "modified_at": modified_at,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct CitationQuery {
    /// 输出格式：bibtex（默认）/ gbt7714
    pub format: Option<String>,
    /// 数据来源：auto（默认）/ crossref / document
    pub source: Option<String>,
}

/// GET /assist/api/documents/{id}/citation —— 由 Crossref 记录（或文档元数据）生成引用条目
async fn get_citation(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(query): Query<CitationQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    let doc = match fetch_doc(&db, id).await {
        Ok(Some(d)) => d,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };

    let format_arg = query.format.as_deref().unwrap_or("");
    let format = match citation::normalize_format(format_arg) {
        Some(f) => f,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "不支持的引用格式，可选 bibtex / gbt7714"})),
            )
                .into_response()
        }
    };

    let source_arg = query.source.as_deref().unwrap_or("auto").trim().to_lowercase();
    let network_record = if source_arg == "document" {
        None
    } else {
        read_network_record(&settings, id)
    };

    let record = match (source_arg.as_str(), network_record) {
        ("crossref", None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": "该文献暂无网络元数据记录"})),
            )
                .into_response()
        }
        (_, Some((message, source))) => CitationRecord::from_crossref(&message, &source),
        (_, None) => CitationRecord::from_document(&doc, "document"),
    };

    let content = citation::render(&record, format);
    Json(json!({
        "id": id,
        "format": format,
        "source": record.source,
        "key": citation::citation_key(&record),
        "content": content,
    }))
    .into_response()
}

fn image_mime(filename: &str) -> &'static str {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// GET /assist/api/documents/{id}/image/{filename} —— 从图片资源 zip 中读取图片
async fn get_image_from_zip(
    axum::Extension(role): axum::Extension<auth::Role>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path((id, filename)): Path<(i64, String)>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文档不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    // 只读中央目录 + 目标条目（命中缓存时零磁盘 I/O）；包是否存在由 `read_image` 自己 stat 判断
    let zip_path = paths::get_asset_path(&settings, id);
    match image_cache::read_image(id, &zip_path, &filename).await {
        image_cache::ImageLookup::Found(data) => {
            let mime = image_mime(&filename);
            // 零拷贝：缓存里的 Arc<[u8]> 直接变成响应体，不再复制图片字节
            let body = Body::from(Bytes::from_owner(data));
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=86400")],
                body,
            )
                .into_response()
        }
        image_cache::ImageLookup::Missing => {
            (StatusCode::NOT_FOUND, Json(json!({"detail": "图片不存在"}))).into_response()
        }
        image_cache::ImageLookup::NoPackage => {
            (StatusCode::NOT_FOUND, Json(json!({"detail": "图片包不存在"}))).into_response()
        }
        image_cache::ImageLookup::Corrupt(msg) => {
            tracing::warn!("图片包损坏 (doc_id={}, {}): {}", id, filename, msg);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": "图片包损坏或无法读取", "error": msg})),
            )
                .into_response()
        }
    }
}

/// POST /assist/api/documents/{id}/pdf/ —— 替换已有文档的 PDF
async fn replace_pdf(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文档不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let mut file_name: Option<String> = None;
    let mut uploaded: Option<(TempUpload, u64, String)> = None;
    let temp_dir = upload_temp_dir(&settings);
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let Some(name) = field.name().map(|s| s.to_string()) else {
            continue;
        };
        if name == "file" {
            let hint = field.file_name().unwrap_or("replace.pdf").to_string();
            file_name = Some(hint.clone());
            let _ = uploaded.take();
            match stream_field_to_temp_file(&mut field, &temp_dir, &hint, MAX_DOC_UPLOAD_BYTES).await {
                Ok(v) => uploaded = Some(v),
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response()
                }
            }
        } else {
            // `reset_status` 等旧字段已删除：忽略并提示（替换 PDF 不再影响解析阶段）
            if name == "reset_status" {
                tracing::warn!(
                    "文档 {} 收到已删除的 reset_status 字段，已忽略；需要重解析请调 /assist/api/pipeline/{}/reset",
                    id, id
                );
            }
            let _ = field.bytes().await;
        }
    }

    let file_name = match file_name {
        Some(f) => f,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };

    if !file_name.to_lowercase().ends_with(".pdf") {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "只支持 PDF 文件"}))).into_response();
    }

    let (temp_upload, upload_size, file_hash) = match uploaded {
        Some(v) => v,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if upload_size == 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "文件为空"}))).into_response();
    }

    if let Err(e) =
        persist_pdf_for_doc(&db, &settings, id, temp_upload, &file_hash, None).await
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response();
    }
    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "文档更新失败"}))).into_response(),
    }
}

/// HEAD /assist/api/documents/{id}/pdf —— 检查 PDF 是否存在
async fn check_pdf_exists(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    }
    let pdf_path = std::path::PathBuf::from(paths::get_pdf_path(&settings, id));
    if pdf_path.exists() {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

/// POST /assist/api/documents/{id}/replace-markdown/ —— 替换文档的 Markdown 文件
async fn replace_markdown(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文档不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let mut file_name: Option<String> = None;
    let mut uploaded: Option<(TempUpload, u64, String)> = None;
    let temp_dir = upload_temp_dir(&settings);
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let Some(name) = field.name().map(|s| s.to_string()) else {
            continue;
        };
        if name == "file" {
            let hint = field.file_name().unwrap_or("replace.md").to_string();
            file_name = Some(hint.clone());
            let _ = uploaded.take();
            match stream_field_to_temp_file(&mut field, &temp_dir, &hint, MAX_DOC_UPLOAD_BYTES).await {
                Ok(v) => uploaded = Some(v),
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response()
                }
            }
        } else {
            let _ = field.bytes().await;
        }
    }

    let file_name = match file_name {
        Some(f) => f,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if !file_name.to_lowercase().ends_with(".md") {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "只支持 Markdown (.md) 文件"}))).into_response();
    }

    let (temp_upload, upload_size, _hash) = match uploaded {
        Some(v) => v,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if upload_size == 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "文件为空"}))).into_response();
    }

    let md_path = paths::get_markdown_path(&settings, id);
    if let Err(e) = persist_temp_file(temp_upload, &md_path).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }

    // 写时同步：更新文件大小到数据库
    sync_doc_file_sizes(&db, &settings, id).await;

    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "文档更新失败"}))).into_response(),
    }
}

/// POST /assist/api/documents/{id}/replace-asset/ —— 替换文档的图片资源包 (ZIP)
async fn replace_asset(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    match fetch_doc(&db, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文档不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }

    let mut file_name: Option<String> = None;
    let mut uploaded: Option<(TempUpload, u64, String)> = None;
    let temp_dir = upload_temp_dir(&settings);
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let Some(name) = field.name().map(|s| s.to_string()) else {
            continue;
        };
        if name == "file" {
            let hint = field.file_name().unwrap_or("replace.zip").to_string();
            file_name = Some(hint.clone());
            let _ = uploaded.take();
            match stream_field_to_temp_file(&mut field, &temp_dir, &hint, MAX_DOC_UPLOAD_BYTES).await {
                Ok(v) => uploaded = Some(v),
                Err(e) => {
                    return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response()
                }
            }
        } else {
            let _ = field.bytes().await;
        }
    }

    let file_name = match file_name {
        Some(f) => f,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if !file_name.to_lowercase().ends_with(".zip") {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "只支持 ZIP 资源包文件"}))).into_response();
    }

    let (temp_upload, upload_size, _hash) = match uploaded {
        Some(v) => v,
        None => return (StatusCode::BAD_REQUEST, Json(json!({"detail": "缺少文件"}))).into_response(),
    };
    if upload_size == 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "文件为空"}))).into_response();
    }

    let asset_path = paths::get_asset_path(&settings, id);
    if let Err(e) = persist_temp_file(temp_upload, &asset_path).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }
    // 资源包已换：立即失效图片缓存（mtime 也可能因精度不足撞车）
    image_cache::invalidate(id);

    // 写时同步：更新文件大小到数据库
    sync_doc_file_sizes(&db, &settings, id).await;

    match fetch_doc(&db, id).await {
        Ok(Some(doc)) => (StatusCode::OK, Json(json!(doc_to_out(&doc, &settings, &db).await))).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": "文档更新失败"}))).into_response(),
    }
}

/// POST /assist/api/documents/{id}/rehash/ —— 重算文献 PDF 的哈希值并更新数据库
async fn rehash_document(
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    let doc = match fetch_doc(&db, id).await {
        Ok(Some(d)) => d,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文档不存在"}))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    };

    let pdf_path = std::path::PathBuf::from(paths::get_pdf_path(&settings, id));
    if !pdf_path.exists() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "PDF 文件不存在"}))).into_response();
    }

    let pdf_path_str = pdf_path.to_string_lossy().to_string();
    let file_hash = match calculate_file_hash_async(pdf_path_str).await {
        Ok(h) => h,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": format!("计算哈希失败: {}", e)}))).into_response(),
    };

    let now = now_iso();
    if let Err(e) = sqlx::query("UPDATE documents SET file_hash = ?, updated_at = ? WHERE id = ?")
        .bind(&file_hash)
        .bind(&now)
        .bind(id)
        .execute(db.pool())
        .await
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e.to_string()}))).into_response();
    }

    (StatusCode::OK, Json(json!({
        "id": id,
        "file_hash": file_hash,
        "old_file_hash": doc.file_hash,
        "updated_at": now,
    }))).into_response()
}

#[cfg(test)]
mod doi_tests {
    use super::*;

    #[test]
    fn doi_key_strips_prefix_and_punctuation() {
        for raw in [
            "10.1000/xyz123",
            "https://doi.org/10.1000/xyz123",
            "http://dx.doi.org/10.1000/xyz123",
            "doi:10.1000/xyz123",
            "  10.1000/xyz123. ",
            "10.1000/xyz123)",
        ] {
            assert_eq!(doi_key(raw).as_deref(), Some("10.1000/xyz123"), "raw={raw}");
        }
    }

    #[test]
    fn doi_key_ignores_case() {
        assert_eq!(doi_key("10.1000/ABC"), doi_key("10.1000/abc"));
        assert_eq!(doi_key("https://doi.org/10.1000/ABC"), doi_key("10.1000/abc"));
    }

    #[test]
    fn doi_key_rejects_empty() {
        assert_eq!(doi_key(""), None);
        assert_eq!(doi_key("   "), None);
        assert_eq!(doi_key("."), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `i18n` 的三种语义：键缺省 = 不修改；`null` = 清空；对象 = 整体替换。
    #[test]
    fn update_body_i18n_semantics() {
        let absent: UpdateDocumentBody = serde_json::from_value(json!({"title": "x"})).unwrap();
        assert!(absent.i18n.is_none());

        let cleared: UpdateDocumentBody = serde_json::from_value(json!({"i18n": null})).unwrap();
        assert_eq!(cleared.i18n, Some(None));

        let replaced: UpdateDocumentBody =
            serde_json::from_value(json!({"i18n": {"en": {"title": "T"}}})).unwrap();
        assert!(matches!(replaced.i18n, Some(Some(_))));
    }

    /// BibTeX 新建条目要复用前面的空号（与上传/登记路径一致），没有空号时才追加。
    #[tokio::test]
    async fn bibtex_insert_reuses_gap_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gap.db");
        let url = format!("sqlite:{}", path.to_string_lossy().replace('\\', "/"));
        let db = Database::new(&url).await.unwrap();
        db.init().await.unwrap();

        // 造出 1、2、4（3 是空洞）
        for id in [1i64, 2, 4] {
            sqlx::query("INSERT INTO documents (id, filename, fs_synced_at) VALUES (?, ?, 'x')")
                .bind(id)
                .bind(format!("{}.pdf", id))
                .execute(db.pool())
                .await
                .unwrap();
        }

        let rec = bibtex::BibRecord {
            key: "li2020".to_string(),
            title: "测试条目".to_string(),
            authors: vec!["张三".to_string()],
            year: Some(2020),
            doi: "10.1000/test".to_string(),
            url: String::new(),
            journal: "测试期刊".to_string(),
            publisher: String::new(),
            keywords: vec![],
            abstract_text: String::new(),
            doc_type: "journalArticle".to_string(),
            language: "zh".to_string(),
        };

        // 第一次补空洞 3
        assert_eq!(insert_imported_document(&db, &rec, ImportFormat::Bibtex, &Uploader::local()).await.unwrap(), 3);
        // 1–4 已满：下一条按 max(id)+1 追加
        assert_eq!(insert_imported_document(&db, &rec, ImportFormat::Bibtex, &Uploader::local()).await.unwrap(), 5);
    }

    fn test_doc(filename: &str) -> Document {
        Document {
            id: 0,
            filename: filename.to_string(),
            file_hash: None,
            title: Some("测试".to_string()),
            authors: None,
            year: None,
            doi: None,
            url: None,
            source: None,
            journal: None,
            keywords: None,
            abstract_text: None,
            category: None,
            doc_type: None,
            language: None,
            i18n: None,
            mineru_task_id: None,
            fs_synced_at: None,
            qdrant_collection: None,
            vector_db_id: None,
            created_at: None,
            updated_at: None,
            pdf_size: None,
            md_size: None,
            zip_size: None,
            pdf_health: None,
            pdf_health_message: None,
            uploaded_by: None,
        }
    }

    /// 上传/登记路径（`insert_document`）同样补空号。
    #[tokio::test]
    async fn upload_insert_reuses_gap_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upload_gap.db");
        let url = format!("sqlite:{}", path.to_string_lossy().replace('\\', "/"));
        let db = Database::new(&url).await.unwrap();
        db.init().await.unwrap();
        for id in [1i64, 2, 4] {
            sqlx::query("INSERT INTO documents (id, filename) VALUES (?, ?)")
                .bind(id)
                .bind(format!("{}.pdf", id))
                .execute(db.pool())
                .await
                .unwrap();
        }
        assert_eq!(insert_document(&db, &test_doc("a.pdf")).await.unwrap(), 3);
        assert_eq!(insert_document(&db, &test_doc("b.pdf")).await.unwrap(), 5);
    }

    /// 并发插入不会拿到同一个空号（空号计算与插入在同一条语句里）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_inserts_get_distinct_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("concurrent.db");
        let url = format!("sqlite:{}", path.to_string_lossy().replace('\\', "/"));
        let db = std::sync::Arc::new(Database::new(&url).await.unwrap());
        db.init().await.unwrap();

        let mut handles = Vec::new();
        for i in 0..12 {
            let db = db.clone();
            handles.push(tokio::spawn(async move {
                insert_document(&db, &test_doc(&format!("{}.pdf", i))).await
            }));
        }
        let mut ids = Vec::new();
        for handle in handles {
            ids.push(handle.await.expect("任务 panic").expect("插入失败"));
        }
        ids.sort_unstable();
        assert_eq!(ids, (1..=12).collect::<Vec<i64>>());
    }

    /// 标题里的 `/`（如「无人机/无人艇…」）不能原样进别名，否则 `/assist/file/<alias>`
    /// 会变成多段路径、路由 `/assist/file/:filename` 匹配不上（详情页「查看 PDF」404）
    #[test]
    fn alias_title_replaces_path_separators() {
        let t = sanitize_alias_title(Some("无人机/无人艇异构协同固定时间预设性能演化控制"));
        assert!(!t.contains('/'));
        assert_eq!(t, "无人机_无人艇异构协同固定时间预设性能演化控制");
        assert_eq!(sanitize_alias_title(Some("a?b#c%d&e+f g\\h")), "a_b_c_d_e_f_g_h");
        assert_eq!(sanitize_alias_title(None), "untitled");
        assert_eq!(sanitize_alias_title(Some("")), "untitled");
    }
}
