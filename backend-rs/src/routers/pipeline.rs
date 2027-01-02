//! 流水线路由。
//!
//! 后台任务使用 `tokio::spawn` + 全局 `Semaphore` 控制并发，
//! 批量进度与暂停标志为进程内全局状态（重启即丢失）。

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use axum::extract::{Path, Query};
use tracing::{debug, error, info, warn};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Extension;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth;
use crate::config::Settings;
use crate::database::Database;
use crate::models::{Document, DocStatus, DocumentVectorIndex};
use crate::paths;
use crate::routers::documents::DOC_COLUMNS;
use crate::services::arxiv::{self, ArxivClient};
use crate::services::crossref::CrossrefClient;
use crate::services::i18n::{self, list_to_db, parse_str_list};
use crate::services::image_cache;
use crate::services::metadata;
use crate::services::mineru::{plan_chunks, plan_page_ranges, MinerUClient};
use crate::services::pdf_meta::{extract_pdf_metadata_from_path_async, looks_like_placeholder, normalize_doi};
use crate::services::vector_db::{chunk_text_by_markdown, get_vector_db};
use crate::utils::{absolute_path, now_iso};

/// 默认 Qdrant user id（无鉴权）
const QDRANT_USER_ID: i64 = 0;

/// Markdown 分块默认参数
const CHUNK_SIZE: usize = 1000;
const MIN_CHUNK_SIZE: usize = 100;

/// Zotero 标准类型归一化（保留旧名字，实现统一在 `services::doc_type`）。
///
/// **新增写入 `doc_type` 的地方一律调这个函数**（或直接 `services::doc_type::normalize`），
/// 不要在别处再造一套同义词表——历史上 `crossref` 回填写 `journal`/`conference`、
/// 旧实现写 `article`，导致同一份数据出现多套词表。
pub(crate) fn normalize_doc_type(raw: &str) -> String {
    crate::services::doc_type::normalize(raw)
}

// ── 全局状态（进程内，重启即丢失） ──

static TASK_SEMAPHORE: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static MINERU_SEMAPHORE: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static RUNNING_TASKS: AtomicUsize = AtomicUsize::new(0);
static BATCH_PAUSED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, serde::Serialize)]
struct ActiveTask {
    task_type: String,
    started_at: String,
    status_message: String,
    /// 百分比进度（0-100）；页数进度用 `extracted_pages`/`total_pages` 表达
    progress: Option<f64>,
    mineru_config_name: Option<String>,
    extracted_pages: Option<i32>,
    total_pages: Option<i32>,
}

static ACTIVE_TASKS: OnceLock<RwLock<HashMap<i64, ActiveTask>>> = OnceLock::new();
static BATCH_PROGRESS: OnceLock<RwLock<Value>> = OnceLock::new();

fn task_semaphore() -> Arc<tokio::sync::Semaphore> {
    TASK_SEMAPHORE
        .get_or_init(|| {
            let n = crate::settings::get_settings().max_concurrent_tasks().max(1);
            Arc::new(tokio::sync::Semaphore::new(n))
        })
        .clone()
}

/// MinerU 专用信号量，使用当前选中配置的 max_tasks 控制并发。
/// 与全局 task_semaphore() 独立，避免 MinerU 解析占用 extract/index 的槽位。
fn mineru_task_semaphore() -> Arc<tokio::sync::Semaphore> {
    MINERU_SEMAPHORE
        .get_or_init(|| {
            let n = crate::settings::get_settings()
                .active_mineru_config()
                .map(|c| c.max_tasks.max(1))
                .unwrap_or(3);
            Arc::new(tokio::sync::Semaphore::new(n))
        })
        .clone()
}

fn active_tasks_map() -> &'static RwLock<HashMap<i64, ActiveTask>> {
    ACTIVE_TASKS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn batch_progress_map() -> &'static RwLock<Value> {
    BATCH_PROGRESS.get_or_init(|| {
        RwLock::new(json!({
            "active": false,
            "stage": "",
            "vector_db_id": "",
            "total": 0,
            "processed": 0,
            "current_batch": 0,
            "total_batches": 0,
            "batch_size": 0,
            "pause_seconds": 0,
            "started_at": null,
            "errors": 0,
        }))
    })
}

fn max_concurrent_tasks() -> usize {
    crate::settings::get_settings().max_concurrent_tasks().max(1)
}

fn track_task_start(doc_id: i64, task_type: &str, mineru_config_name: Option<String>) {
    active_tasks_map().write().unwrap().insert(
        doc_id,
        ActiveTask {
            task_type: task_type.to_string(),
            started_at: now_iso(),
            status_message: "正在处理...".to_string(),
            progress: None,
            mineru_config_name,
            extracted_pages: None,
            total_pages: None,
        },
    );
}

/// 登记一个**维护类**后台任务（如重算哈希）：
/// - 不占用流水线信号量，也不改动 `documents` 的状态字段；
/// - 文案与进度（`processed` / `total`）只在进程内，「活跃任务」表格里可见；
/// - `processed` / `total` 供前端进度条使用（与 MinerU 解析的「页」含义不同，这里是「条」）。
pub(crate) fn track_maintenance_task(
    doc_id: i64,
    task_type: &str,
    message: &str,
    processed: i32,
    total: i32,
) {
    active_tasks_map().write().unwrap().insert(
        doc_id,
        ActiveTask {
            task_type: task_type.to_string(),
            started_at: now_iso(),
            status_message: message.to_string(),
            progress: None,
            mineru_config_name: None,
            extracted_pages: Some(processed),
            total_pages: Some(total),
        },
    );
}

fn track_task_update(doc_id: i64, status_message: &str) {
    if let Some(t) = active_tasks_map().write().unwrap().get_mut(&doc_id) {
        t.status_message = status_message.to_string();
    }
}

fn track_task_progress(doc_id: i64, extracted_pages: i32, total_pages: i32) {
    if let Some(t) = active_tasks_map().write().unwrap().get_mut(&doc_id) {
        t.extracted_pages = Some(extracted_pages);
        t.total_pages = Some(total_pages);
    }
}

fn track_task_set_mineru_config(doc_id: i64, config_name: &str) {
    if let Some(t) = active_tasks_map().write().unwrap().get_mut(&doc_id) {
        t.mineru_config_name = Some(config_name.to_string());
    }
}

/// 设置百分比进度（不改变页数进度）
fn track_task_set_progress(doc_id: i64, progress: f64) {
    if let Some(t) = active_tasks_map().write().unwrap().get_mut(&doc_id) {
        t.progress = Some(progress.clamp(0.0, 100.0));
    }
}

/// 清掉固定百分比进度：之后进度改按「页数比」算（见 [`runtime_task`]）。
/// 分片解析用它，否则进度条会一直卡在入口处设的百分比上。
fn track_task_clear_progress(doc_id: i64) {
    if let Some(t) = active_tasks_map().write().unwrap().get_mut(&doc_id) {
        t.progress = None;
    }
}

/// 取某篇文档的运行时任务快照（供 `services::file_state::derive_state` 使用）
pub(crate) fn runtime_task(doc_id: i64) -> Option<crate::services::file_state::RuntimeTask> {
    let map = active_tasks_map().read().unwrap();
    let t = map.get(&doc_id)?;
    let progress = t.progress.unwrap_or_else(|| match (t.extracted_pages, t.total_pages) {
        (Some(done), Some(total)) if total > 0 => {
            (done as f64 / total as f64 * 100.0).clamp(0.0, 99.0)
        }
        _ => 0.0,
    });
    Some(crate::services::file_state::RuntimeTask {
        task_type: t.task_type.clone(),
        message: t.status_message.clone(),
        progress,
    })
}

/// 当前进程内正在跑的任务数（用于「解析中」计数）
pub(crate) fn runtime_task_count() -> i64 {
    active_tasks_map().read().unwrap().len() as i64
}

pub(crate) fn track_task_end(doc_id: i64) {
    active_tasks_map().write().unwrap().remove(&doc_id);
}

// ── 数据库辅助函数 ──

async fn fetch_doc(db: &Database, doc_id: i64) -> Option<Document> {
    super::documents::fetch_doc(db, doc_id).await.ok().flatten()
}

/// 由「文件事实 + 运行时状态」推导 doc 的可见状态（零 IO）
fn doc_state(doc: &Document) -> crate::services::file_state::DocState {
    crate::services::file_state::derive_state(
        doc.fs_synced_at.as_deref(),
        doc.pdf_size,
        doc.md_size,
        runtime_task(doc.id).as_ref(),
        crate::services::file_state::last_error(doc.id).as_deref(),
        doc.mineru_task_id.as_deref(),
    )
}

/// 记录一次**运行时**状态变化（内存 + 可选 sidecar），不碰数据库。
///
/// 文献状态由文件事实推导（`services::file_state::derive_state`），这里只维护推导需要的
/// 两个瞬时输入：
/// - `Error` → 写入运行时错误表（+ sidecar）
/// - `Parsing` → 更新活动任务的文案 / 百分比
/// - `MarkdownDone` / `Uploaded` → 清除之前的错误记录
async fn set_runtime_state(
    _db: &Database,
    doc_id: i64,
    status: DocStatus,
    message: Option<&str>,
    progress: Option<f64>,
) {
    let settings = crate::settings::get_settings();
    match status {
        DocStatus::Error => {
            let msg = message.unwrap_or("解析失败");
            crate::services::file_state::set_error(&settings, doc_id, msg);
            track_task_update(doc_id, msg);
        }
        DocStatus::Parsing => {
            if let Some(m) = message {
                track_task_update(doc_id, m);
            }
            if let Some(p) = progress {
                track_task_set_progress(doc_id, p);
            }
        }
        DocStatus::MarkdownDone | DocStatus::Uploaded => {
            crate::services::file_state::clear_error(&settings, doc_id);
            if let Some(m) = message {
                track_task_update(doc_id, m);
            }
        }
    }
}

/// 阶段计数（全部基于文件事实列 + 运行时错误表，零 stat）
#[derive(Debug, Default)]
struct StageCounts {
    uploaded: i64,
    markdown_done: i64,
    unsynced: i64,
    parsing: i64,
    error: i64,
    timeout_error: i64,
    ready_to_promote: i64,
}

async fn stage_counts(db: &Database) -> StageCounts {
    let (uploaded, markdown_done, unsynced, ready_to_promote): (i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT \
               SUM(CASE WHEN COALESCE(md_size,0) = 0 THEN 1 ELSE 0 END), \
               SUM(CASE WHEN COALESCE(md_size,0) > 0 THEN 1 ELSE 0 END), \
               SUM(CASE WHEN fs_synced_at IS NULL THEN 1 ELSE 0 END), \
               SUM(CASE WHEN COALESCE(md_size,0) > 0 \
                         AND COALESCE(title,'') != '' AND COALESCE(authors,'') != '' \
                        THEN 1 ELSE 0 END) \
             FROM documents",
        )
        .fetch_one(db.pool())
        .await
        .unwrap_or((0, 0, 0, 0));

    let errors = crate::services::file_state::error_snapshot();
    let error = errors.len() as i64;
    let timeout_error = errors
        .values()
        .filter(|m| m.to_lowercase().contains("timed out"))
        .count() as i64;
    let parsing = active_tasks_map()
        .read()
        .unwrap()
        .values()
        .filter(|t| t.task_type == "parse")
        .count() as i64;

    StageCounts {
        uploaded,
        markdown_done,
        unsynced,
        parsing,
        error,
        timeout_error,
        ready_to_promote,
    }
}

/// 批量解析的目标集合：「有 PDF 但还没有 Markdown」的文档数。
///
/// 必须与 `process_stage_batch_parse()` 里的选取条件保持一致，
/// 否则提示里的条数会与实际处理的文档数不符。
async fn pending_parse_count(db: &Database) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM documents \
         WHERE COALESCE(md_size,0) = 0 AND COALESCE(pdf_size,0) > 0",
    )
    .fetch_one(db.pool())
    .await
    .unwrap_or(0)
}

async fn save_mineru_task_id(db: &Database, doc_id: i64, task_id: &str) {
    let _ = sqlx::query("UPDATE documents SET mineru_task_id = ? WHERE id = ?")
        .bind(task_id)
        .bind(doc_id)
        .execute(db.pool())
        .await;
}

async fn clear_mineru_task_id(db: &Database, doc_id: i64) {
    let _ = sqlx::query("UPDATE documents SET mineru_task_id = NULL WHERE id = ?")
        .bind(doc_id)
        .execute(db.pool())
        .await;
}

/// 递归删除目录（忽略错误）
fn remove_dir_all_ignore(path: &std::path::Path) {
    let _ = std::fs::remove_dir_all(path);
}

/// 手动轮询 MinerU 任务，每次检查后更新进度到 ActiveTask
async fn poll_task_with_progress(
    client: &MinerUClient,
    task_id: &str,
    doc_id: i64,
    timeout_secs: u64,
    poll_interval_secs: u64,
) -> anyhow::Result<Value> {
    let max_polls = if timeout_secs > 0 { timeout_secs / poll_interval_secs } else { u64::MAX };

    for i in 0..max_polls {
        let status_result = client.check_task_status(task_id).await;

        // 提取并更新进度
        if let Some(progress) = status_result.get("extract_progress") {
            if let (Some(extracted), Some(total)) = (
                progress["extracted_pages"].as_i64(),
                progress["total_pages"].as_i64(),
            ) {
                track_task_progress(doc_id, extracted as i32, total as i32);
            }
        }

        if let Some(done) = status_result.get("_done").and_then(|v| v.as_bool()) {
            if done {
                return Ok(status_result);
            }
        }

        let status = status_result["status"].as_str().unwrap_or("unknown");
        match status {
            "failed" => {
                let error = status_result["error"].as_str().unwrap_or("Unknown error");
                anyhow::bail!("MinerU task failed: {}", error);
            }
            "canceled" => {
                anyhow::bail!("MinerU task was canceled");
            }
            _ => {
                if i > 0 && i % 10 == 0 {
                    debug!("轮询 MinerU 任务 task_id={} [{}/{}], status={}",
                           task_id, i + 1, max_polls, status);
                }
                tokio::time::sleep(std::time::Duration::from_secs(poll_interval_secs)).await;
            }
        }
    }

    anyhow::bail!("MinerU task timed out: {}", task_id);
}

// ── 后台任务实现 ──

async fn do_parse_impl(db: Arc<Database>, settings: Arc<Settings>, doc_id: i64) {
    // 使用 active_mineru 选中的配置（按 name 匹配），未设置时使用第一个配置
    let active_config = settings.active_mineru_config();
    let active_config = match active_config {
        Some(c) => c,
        None => {
            error!("没有可用的 MinerU 配置 (doc_id={})", doc_id);
            set_runtime_state(&db, doc_id, DocStatus::Error, Some("没有可用的 MinerU 配置"), None).await;
            return;
        }
    };

    info!("开始解析文档 {}: 使用 MinerU 配置 '{}' ({})", doc_id, active_config.name, active_config.mineru_type);
    track_task_set_mineru_config(doc_id, &active_config.name);

    // 使用选中的配置创建客户端
    let primary_client = MinerUClient::new(&active_config);
    let uploads_folder = settings.uploads_folder();
    let pdf_path = paths::get_pdf_path(&settings, doc_id);
    // 没有 PDF 的文档（例如 BibTeX 批量新建的「仅条目」记录）直接跳过：
    // 否则 MinerU 会报错，把记录打成 `error`，元数据反而被埋掉。
    if !std::path::Path::new(&pdf_path).exists() {
        warn!("文档 {} 解析跳过：PDF 不存在（{}）", doc_id, pdf_path);
        set_runtime_state(&db, doc_id, DocStatus::Uploaded, Some("PDF 缺失，请先上传 PDF"), None).await;
        return;
    }
    let abs_file_path = absolute_path(&pdf_path);
    let output_dir = std::path::Path::new(&uploads_folder).join(doc_id.to_string());
    let _ = std::fs::create_dir_all(&output_dir);

    set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("正在解析 PDF..."), Some(10.0)).await;

    // 检查是否存在之前的 MinerU 任务
    let mut existing_task_id: Option<String> = fetch_doc(&db, doc_id)
        .await
        .and_then(|d| d.mineru_task_id)
        .filter(|t| !t.is_empty());

    if let Some(ref task_id) = existing_task_id {
        set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("正在检查之前的解析任务..."), Some(15.0)).await;
        let status_result = primary_client.check_task_status(task_id).await;
        let status = status_result["status"].as_str().unwrap_or("unknown").to_string();
        info!("文档 {} 存在之前的 MinerU 任务: id={}, status={}", doc_id, task_id, status);

        match status.as_str() {
            "completed" => {
                info!("文档 {} 之前的任务已完成, 正在获取结果", doc_id);
                set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("之前的任务已完成，正在获取结果..."), Some(50.0)).await;
                if let Ok(md_path) = primary_client.get_task_result(task_id, output_dir.to_str().unwrap_or(""), Some(doc_id)).await {
                    finish_parse_result(&db, &settings, doc_id, &md_path).await;
                } else {
                    error!("文档 {} 获取之前任务结果失败", doc_id);
                    set_runtime_state(&db, doc_id, DocStatus::Error, Some("解析失败: 获取之前任务结果失败"), None).await;
                }
                return;
            }
            "failed" => {
                warn!("文档 {} 之前的任务失败, 重新提交", doc_id);
                set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("之前的任务失败，重新提交..."), Some(10.0)).await;
                clear_mineru_task_id(&db, doc_id).await;
                existing_task_id = None;
            }
            "processing" | "pending" => {
                info!("文档 {} 之前的任务仍在处理中, 等待完成", doc_id);
                set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("正在等待之前的解析任务完成..."), Some(20.0)).await;
                let poll_interval = match active_config.mineru_type.as_str() {
                    "official" => 5u64,
                    "official-lightweight" => 3u64,
                    _ => 2u64,
                };
                match poll_task_with_progress(&primary_client, task_id, doc_id, settings.mineru_task_timeout(), poll_interval).await {
                    Ok(_) => {
                        info!("文档 {} 之前的任务轮询完成, 正在获取结果", doc_id);
                        if let Ok(md_path) = primary_client.get_task_result(task_id, output_dir.to_str().unwrap_or(""), Some(doc_id)).await {
                            finish_parse_result(&db, &settings, doc_id, &md_path).await;
                        } else {
                            error!("文档 {} 获取轮询结果失败", doc_id);
                            set_runtime_state(&db, doc_id, DocStatus::Error, Some("解析失败: 获取结果失败"), None).await;
                        }
                        return;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        warn!("文档 {} 之前的任务轮询失败: {}", doc_id, msg);
                        if msg.to_lowercase().contains("timed out") {
                            error!("文档 {} 之前的任务超时", doc_id);
                            set_runtime_state(&db, doc_id, DocStatus::Error, Some(&format!("解析失败: {}", msg)), None).await;
                            return;
                        }
                        clear_mineru_task_id(&db, doc_id).await;
                        existing_task_id = None;
                    }
                }
            }
            _ => {
                warn!("文档 {} 之前的任务状态未知 ({}), 清除并重新提交", doc_id, status);
                clear_mineru_task_id(&db, doc_id).await;
                existing_task_id = None;
            }
        }
    }

    // 使用选中的 MinerU 配置提交解析任务
    let client = MinerUClient::new(&active_config);

    // ── 分片解析：官方 API 单文件最多 200 页，超过 page_chunk 页时逐片提交再合并 ──
    // `page_chunk = 0` = 不分片。分片**优先用 mutool 在本地切页**（总上传量 = 原文件大小），
    // 切页不可用时退回「整份上传 + 页码范围」；轻量 API 两者都不支持，只能整份提交。
    if active_config.page_chunk > 0 {
        let page_step = active_config.page_chunk as i64;
        match crate::services::pdf_health::page_count(abs_file_path.clone()).await {
            Some(total_pages) if total_pages > page_step => {
                let ranges = plan_page_ranges(total_pages, page_step);
                let split_dir = output_dir.join("_split");
                let chunks = plan_chunks(
                    &abs_file_path,
                    &ranges,
                    &split_dir.to_string_lossy(),
                    client.supports_page_range(),
                )
                .await;

                if chunks.is_empty() {
                    warn!(
                        "文档 {} 需要分片（{} 页 > 每片 {} 页）但既切不了页也提交不了页码范围，退回整份提交",
                        doc_id, total_pages, page_step
                    );
                } else {
                    let local_split = chunks.iter().all(|c| c.temporary);
                    info!(
                        "文档 {} PDF 共 {} 页，超过每片 {} 页，改为分片解析（{} 片，{}）",
                        doc_id,
                        total_pages,
                        page_step,
                        chunks.len(),
                        if local_split { "本地 mutool 切页" } else { "按页码范围提交" }
                    );
                    // 分片解析一次提交多个任务，没有「单任务断点续传」可言，先清掉旧指针，
                    // 否则重启后规则 4 会让它看起来一直在解析。
                    clear_mineru_task_id(&db, doc_id).await;
                    set_runtime_state(
                        &db,
                        doc_id,
                        DocStatus::Parsing,
                        Some(&format!(
                            "分片解析中（共 {} 页，每片 {} 页，{} 片）",
                            total_pages,
                            page_step,
                            chunks.len()
                        )),
                        // 进度不写百分比：留空才会用下面按「页」上报的页数比（见 runtime_task）
                        None,
                    )
                    .await;
                    // 入口处 `parse` 已把百分比设成 10，这里清掉，让进度条改跟页数比
                    track_task_clear_progress(doc_id);

                    let progress = |done: i64, total: i64| {
                        track_task_progress(doc_id, done as i32, total as i32);
                        track_task_update(
                            doc_id,
                            &format!(
                                "分片解析中：已解析 {}/{} 页",
                                done.min(total).max(0),
                                total
                            ),
                        );
                    };
                    match client
                        .parse_pdf_chunks(
                            output_dir.to_str().unwrap_or(""),
                            Some(doc_id),
                            active_config.task_timeout,
                            total_pages,
                            &chunks,
                            &progress,
                        )
                        .await
                    {
                        Ok(md_path) => {
                            info!(
                                "文档 {} 分片解析完成，合并后 markdown={}",
                                doc_id, md_path
                            );
                            finish_parse_result(&db, &settings, doc_id, &md_path).await;
                            return;
                        }
                        Err(e) => {
                            error!("文档 {} 分片解析失败: {}", doc_id, e);
                            let err_msg = format!("分片解析失败: {}", e);
                            set_runtime_state(
                                &db,
                                doc_id,
                                DocStatus::Error,
                                Some(&err_msg),
                                None,
                            )
                            .await;
                            return;
                        }
                    }
                }
            }
            Some(total_pages) => {
                info!(
                    "文档 {} PDF 共 {} 页（≤ 每片 {} 页），整份提交",
                    doc_id, total_pages, page_step
                );
            }
            None => {
                warn!(
                    "文档 {} 无法读取 PDF 页数（mutool/内置 mupdf 不可用？），跳过页数分片，整份提交",
                    doc_id
                );
            }
        }
    }

    set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("正在提交解析任务..."), Some(15.0)).await;
    info!("文档 {} 提交解析任务: MinerU='{}', pdf={}", doc_id, active_config.name, abs_file_path);

    match client.submit_parse_task(&abs_file_path).await {
        Ok(task_id) => {
            info!("文档 {} 提交解析成功, task_id={}", doc_id, task_id);
            save_mineru_task_id(&db, doc_id, &task_id).await;
            set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("已提交任务，正在解析..."), Some(20.0)).await;

            info!("文档 {} 开始轮询解析任务 (timeout={}s)", doc_id, active_config.task_timeout);
            let poll_interval = match active_config.mineru_type.as_str() {
                "official" => 5u64,
                "official-lightweight" => 3u64,
                _ => 2u64,
            };
            match poll_task_with_progress(&client, &task_id, doc_id, active_config.task_timeout, poll_interval).await {
                Ok(_) => {
                    info!("文档 {} 解析任务完成, 获取结果中", doc_id);
                    set_runtime_state(&db, doc_id, DocStatus::Parsing, Some("正在获取解析结果..."), Some(80.0)).await;
                    match client.get_task_result(&task_id, output_dir.to_str().unwrap_or(""), Some(doc_id)).await {
                        Ok(md_path) => {
                            info!("文档 {} 解析结果获取成功, markdown_path={}", doc_id, md_path);
                            finish_parse_result(&db, &settings, doc_id, &md_path).await;
                            return;
                        }
                        Err(e) => {
                            error!("文档 {} 获取解析结果失败: {}", doc_id, e);
                            let err_msg = format!("获取结果失败: {}", e);
                            set_runtime_state(&db, doc_id, DocStatus::Error, Some(&err_msg), None).await;
                            return;
                        }
                    }
                }
                Err(e) => {
                    error!("文档 {} 解析失败: {}", doc_id, e);
                    let err_msg = format!("解析失败: {}", e);
                    set_runtime_state(&db, doc_id, DocStatus::Error, Some(&err_msg), None).await;
                    return;
                }
            }
        }
        Err(e) => {
            error!("文档 {} 提交解析任务失败: {}", doc_id, e);
            let err_msg = format!("提交解析任务失败: {}", e);
            set_runtime_state(&db, doc_id, DocStatus::Error, Some(&err_msg), None).await;
            return;
        }
    }
}

/// 完成解析：复制文件并更新状态（async 版本）
async fn finish_parse_result(db: &Database, settings: &Settings, doc_id: i64, md_path: &str) {
    let md_path_buf = std::path::PathBuf::from(md_path);
    let target_md = std::path::PathBuf::from(paths::get_markdown_path(settings, doc_id));
    let target_md_dir = target_md.parent().map(|p| p.to_path_buf());
    if let Some(parent) = &target_md_dir {
        let _ = std::fs::create_dir_all(parent);
    }
    let md_copied = std::fs::copy(&md_path_buf, &target_md).is_ok();

    // 图片不复制到目标目录，前端渲染时通过 /assist/api/documents/{id}/image/{filename}
    // 接口从 images.zip 中动态读取。

    let images_zip = md_path_buf.parent().map(|p| p.join("images.zip"));
    let mut zip_copied = true;
    if let Some(zip) = &images_zip {
        if zip.exists() {
            let target_zip = std::path::PathBuf::from(paths::get_asset_path(settings, doc_id));
            if let Some(parent) = target_zip.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            zip_copied = std::fs::copy(zip, &target_zip).is_ok();
        }
    }

    if md_copied && zip_copied {
        if let Some(staging_dir) = md_path_buf.parent() {
            remove_dir_all_ignore(staging_dir);
        }
    }

    // 状态不写库：只需要清掉外部任务指针（否则规则 4 会让它看起来一直在解析）。
    // `sync_doc_file_sizes` 更新 md_size/zip_size/fs_synced_at 后，
    // 派生状态自然变为 `markdown_done`（见 `services::file_state::derive_state`）。
    let _ = sqlx::query("UPDATE documents SET mineru_task_id = NULL, updated_at = ? WHERE id = ?")
        .bind(now_iso())
        .bind(doc_id)
        .execute(db.pool())
        .await;
    crate::services::file_state::clear_error(settings, doc_id);

    // 写时同步：更新 .md 和 .zip 文件大小到数据库
    crate::routers::documents::sync_doc_file_sizes(db, settings, doc_id).await;
}

/// 从 Value 中取字符串字段（非空）
fn value_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 从 Value 中取整数字段
fn value_i64(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// 从 Value 中取字符串数组字段（拆成去空白的字符串列表）
fn value_str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// 从 Value 中取字符串数组字段（转为 `; ` 分隔的文本，空数组 → `None`）
fn value_list_text(v: &Value, key: &str) -> Option<String> {
    let list = value_str_list(v, key);
    if list.is_empty() {
        None
    } else {
        Some(list_to_db(&list))
    }
}

// ── 元数据抽取：解析 / 合并 / 落库 ──

/// 抽取器只可修改已知书目字段，不得将任意模型输出直接合并到标准元数据。
const EXTRA_TEXT: &[&str] = &[
    "publisher", "volume", "issue", "pages", "article_number", "published",
    "university", "department", "discipline", "degree", "place", "institution",
    "publisher_place", "edition", "chapter", "repository", "arxiv_id", "version",
    "report_number", "patent_number", "application_number", "country", "filing_date",
    "publication_date",
];
const EVENT_FIELDS: &[&str] = &["name", "acronym", "location", "start_date", "end_date"];

/// 仅投影可校对的扩展字段，避免把内部索引或其他来源的未知字段发给模型。
fn extract_fields(meta: &Value) -> Value {
    let mut fields = json!({});
    for &key in EXTRA_TEXT.iter().chain(&["isbn", "issn", "event"]) {
        if let Some(v) = meta.get(key) {
            fields[key] = v.clone();
        }
    }
    fields
}

/// 仅接受字符串或数字，格式异常不等于清空；会议子字段独立补缺。
pub(super) fn merge_extract_fields(target: &mut Value, raw: &Value, overwrite: bool) -> Vec<String> {
    fn set(target: &mut Value, key: &str, value: Value, overwrite: bool, changes: &mut Vec<String>) {
        let old = &target[key];
        let missing = old.is_null() || old == "" || old.as_array().is_some_and(Vec::is_empty);
        if old == &value || (!overwrite && !missing) {
            return;
        }
        changes.push(format!("{key}: {old} → {value}"));
        if value.is_null() {
            if let Some(obj) = target.as_object_mut() {
                obj.remove(key);
            }
        } else {
            target[key] = value;
        }
    }

    let mut changes = Vec::new();
    let mut text = |target: &mut Value, raw: &Value, key: &str| {
        let value = match raw.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => json!(s.trim()),
            Some(Value::Number(n)) => json!(n.to_string()),
            Some(Value::Null | Value::String(_)) => Value::Null,
            _ => return,
        };
        set(target, key, value, overwrite, &mut changes);
    };
    for &key in EXTRA_TEXT {
        text(target, raw, key);
    }
    if raw["event"].is_object() && (target["event"].is_object() || target["event"].is_null()) {
        let mut event = target["event"].clone();
        for &key in EVENT_FIELDS {
            text(&mut event, &raw["event"], key);
        }
        if !event.is_null() {
            target["event"] = event;
        }
    }
    for key in ["isbn", "issn"] {
        if let Some(list) = meta_list(raw, key) {
            let value = if list.is_empty() { Value::Null } else { json!(list) };
            set(target, key, value, overwrite, &mut changes);
        }
    }
    changes
}

/// 与旧提示词兼容的扁平元数据快照。
///
/// 抽取前后都用它做快照：它既是送给模型的「已有元数据」，
/// 也是合并结果与日志对比的依据。
#[derive(Debug, Clone, Default, PartialEq)]
struct MetaRecord {
    title: String,
    title_en: String,
    authors: Vec<String>,
    authors_en: Vec<String>,
    year: Option<i64>,
    doi: String,
    source: String,
    journal: String,
    journal_en: String,
    keywords: Vec<String>,
    keywords_en: Vec<String>,
    abstract_text: String,
    abstract_en: String,
    category: String,
    doc_type: String,
    language: String,
    /// `i18n` 里除 `en` 之外的语言（目前不会产生，但手工编辑/未来语言不能被抽取覆盖）
    i18n_other: i18n::I18nMap,
    extra: Value,
}

impl MetaRecord {
    /// 从数据库记录构造快照
    ///
    /// 基础列是 PDF 主要语言，翻译在 `i18n`（英文文献没有翻译）。快照仍是扁平的
    /// `*_en` 形式：模型的输入/输出契约保持与提示词一致（自定义提示词不用改）。
    fn from_doc(doc: &Document) -> Self {
        let mut translations = i18n::parse(doc.i18n.as_deref());
        let en = translations.remove("en").unwrap_or_default();
        Self {
            title: trim_opt(&doc.title),
            title_en: en.title.unwrap_or_default(),
            authors: parse_str_list(doc.authors.as_deref()),
            authors_en: parse_str_list(en.authors.as_deref()),
            year: doc.year,
            doi: trim_opt(&doc.doi),
            source: trim_opt(&doc.source),
            journal: trim_opt(&doc.journal),
            journal_en: en.journal.unwrap_or_default(),
            keywords: parse_str_list(doc.keywords.as_deref()),
            keywords_en: parse_str_list(en.keywords.as_deref()),
            abstract_text: trim_opt(&doc.abstract_text),
            abstract_en: en.abstract_text.unwrap_or_default(),
            category: trim_opt(&doc.category),
            doc_type: trim_opt(&doc.doc_type),
            language: trim_opt(&doc.language),
            i18n_other: translations,
            extra: extract_fields(&doc.meta.0),
        }
    }

    /// 落库用：把快照里的 `*_en` 转成 `i18n` JSON。
    ///
    /// 基础语言为英文（译名即本体）或无法判定时返回 `None`；与基础列相同的值不存。
    fn i18n_db(&self) -> Option<String> {
        let base = i18n::base_language(Some(&self.language), Some(&self.title))?;
        if base == "en" {
            return None;
        }
        let fields = i18n::I18nFields {
            title: translation_value(&self.title_en, &self.title),
            authors: translation_value(&list_to_db(&self.authors_en), &self.authors.join("; ")),
            journal: translation_value(&self.journal_en, &self.journal),
            keywords: translation_value(&list_to_db(&self.keywords_en), &self.keywords.join("; ")),
            abstract_text: translation_value(&self.abstract_en, &self.abstract_text),
        };
        let mut map = self.i18n_other.clone();
        i18n::merge_missing(&mut map, &i18n::single_lang_map("en", fields));
        i18n::to_db(&map)
    }

    /// 转为 JSON（送模型作为「已有元数据」，同时用于日志）
    fn to_json(&self) -> Value {
        let mut fields = json!({
            "language": self.language,
            "type": self.doc_type,
            "title": self.title,
            "title_en": self.title_en,
            "year": self.year,
            "authors": self.authors,
            "authors_en": self.authors_en,
            "abstract": self.abstract_text,
            "abstract_en": self.abstract_en,
            "doi": self.doi,
            "source": self.source,
            "journal": self.journal,
            "journal_en": self.journal_en,
            "keywords": self.keywords,
            "keywords_en": self.keywords_en,
            "category": self.category,
        });
        if let Some(extra) = self.extra.as_object() {
            fields.as_object_mut().unwrap().extend(extra.clone());
            if let Some(event) = fields.get_mut("event").and_then(Value::as_object_mut) {
                event.retain(|key, _| EVENT_FIELDS.contains(&key.as_str()));
            }
        }
        fields
    }

    /// 仅写回实际变化的投影，不能因修改卷号而拆散含逗号的作者姓名或覆盖 ORCID。
    fn write_back(&self, old: &Self, doc: &mut Document) {
        macro_rules! changed_text {
            ($($field:ident),+) => {$(
                if self.$field != old.$field {
                    doc.$field = (!self.$field.is_empty()).then(|| self.$field.clone());
                }
            )+};
        }
        changed_text!(title, doi, journal, abstract_text, category, doc_type, language);
        doc.year = self.year;
        if self.authors != old.authors {
            doc.authors = Some(list_to_db(&self.authors));
        }
        if self.keywords != old.keywords {
            doc.keywords = Some(list_to_db(&self.keywords));
        }
        if self.i18n_db() != old.i18n_db() {
            doc.i18n = self.i18n_db();
        }
        if let (Some(meta), Some(extra)) = (doc.meta.0.as_object_mut(), self.extra.as_object()) {
            if let Some(prev) = old.extra.as_object() {
                for key in prev.keys().filter(|k| !extra.contains_key(*k)) {
                    meta.remove(key);
                }
            }
            meta.extend(extra.clone());
        }
        if self.source != old.source {
            metadata::set_source(&mut doc.meta.0, &self.source);
        }
    }

    /// 合并模型输出，返回发生变化的字段描述（`字段: 旧值 → 新值`）。
    ///
    /// - `overwrite = true`：模型给出了该字段就以模型为准（返回空值 = 清空该字段，
    ///   用于「原值明显不对且正文里也没有」的情况）；模型未返回的字段保持原值。
    /// - `overwrite = false`：只补空字段，已有值一律不动。
    ///
    /// 例外：文档语言为英文时，`*_en` 字段本身没有意义，模型按提示词把它们留空，
    /// 此时保留原值，不禁把已有的英文标题/摘要抹掉。
    fn apply(&mut self, new: &Value, overwrite: bool) -> Vec<String> {
        let mut changes: Vec<String> = Vec::new();

        // 合并后的语言（模型未返回时用原值）：用于判断 `*_en` 字段是否无意义
        let merged_language = meta_text(new, "language")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.language.clone());
        let en_moot = merged_language.eq_ignore_ascii_case("en");

        // `$moot`：该字段在本篇里是否无意义（为 true 时模型给空值 = 保留原值）
        macro_rules! text_field {
            ($field:ident, $key:expr) => {
                text_field!($field, $key, false)
            };
            ($field:ident, $key:expr, $moot:expr) => {{
                let old = self.$field.clone();
                if let Some(fresh) = meta_text(new, $key) {
                    let next = if overwrite || old.is_empty() {
                        if $moot && fresh.is_empty() {
                            old.clone()
                        } else {
                            fresh
                        }
                    } else {
                        old.clone()
                    };
                    if next != old {
                        changes.push(format!(
                            "{}: {} → {}",
                            $key,
                            display_text(&old),
                            display_text(&next)
                        ));
                    }
                    self.$field = next;
                }
            }};
        }

        macro_rules! list_field {
            ($field:ident, $key:expr) => {
                list_field!($field, $key, false)
            };
            ($field:ident, $key:expr, $moot:expr) => {{
                let old = self.$field.clone();
                if let Some(fresh) = meta_list(new, $key) {
                    let next = if overwrite || old.is_empty() {
                        if $moot && fresh.is_empty() {
                            old.clone()
                        } else {
                            fresh
                        }
                    } else {
                        old.clone()
                    };
                    if next != old {
                        changes.push(format!(
                            "{}: {} → {}",
                            $key,
                            display_list(&old),
                            display_list(&next)
                        ));
                    }
                    self.$field = next;
                }
            }};
        }

        text_field!(title, "title");
        text_field!(title_en, "title_en", en_moot);
        list_field!(authors, "authors");
        list_field!(authors_en, "authors_en", en_moot);
        text_field!(doi, "doi");
        // DOI 归一化：去掉 `https://doi.org/` 等前缀与尾部标点，保证库内写法可用于精确比对
        if let Some(norm) = normalize_doi(&self.doi) {
            if norm != self.doi {
                changes.push(format!(
                    "doi: {} → {}",
                    display_text(&self.doi),
                    display_text(&norm)
                ));
                self.doi = norm;
            }
        }
        // 旧模板仍可使用 source/journal；标准明确字段优先，不能把学位单位当出版社。
        if !["publisher", "university", "institution"].iter().any(|key| new.get(*key).is_some()) {
            text_field!(source, "source");
        }
        if new.get("container_title").is_some() {
            text_field!(journal, "container_title");
        } else {
            text_field!(journal, "journal");
        }
        text_field!(journal_en, "journal_en", en_moot);
        list_field!(keywords, "keywords");
        list_field!(keywords_en, "keywords_en", en_moot);
        text_field!(abstract_text, "abstract");
        text_field!(abstract_en, "abstract_en", en_moot);
        text_field!(category, "category");
        text_field!(language, "language");
        if !self.language.trim().is_empty() {
            if let Some(norm) = i18n::normalize_lang_key(&self.language) {
                if norm != self.language {
                    changes.push(format!(
                        "language: {} → {}",
                        display_text(&self.language),
                        display_text(&norm)
                    ));
                    self.language = norm;
                }
            }
        }

        // 年份单独处理：模型返回 null / 空串 / 非法值表示无法确定（清空）
        if let Some(fresh) = meta_year(new, "year") {
            let next = if overwrite || self.year.is_none() { fresh } else { self.year };
            if next != self.year {
                changes.push(format!(
                    "year: {} → {}",
                    display_year(self.year),
                    display_year(next)
                ));
            }
            self.year = next;
        }

        // 类型走 Zotero 标准映射（模型可能返回 `article` 之类）
        if let Some(fresh) = meta_text(new, "type") {
            let fresh = normalize_doc_type(&fresh);
            let next = if overwrite || self.doc_type.is_empty() { fresh } else { self.doc_type.clone() };
            if next != self.doc_type {
                changes.push(format!(
                    "type: {} → {}",
                    display_text(&self.doc_type),
                    display_text(&next)
                ));
            }
            self.doc_type = next;
        }

        changes.extend(merge_extract_fields(&mut self.extra, new, overwrite));
        changes
    }

    /// 标题与作者是否都为空（这样的记录基本无用）
    fn is_blank(&self) -> bool {
        self.title.is_empty() && self.authors.is_empty()
    }
}

/// 可空字符串列 → 去首尾空白的字符串
fn trim_opt(v: &Option<String>) -> String {
    v.as_deref().unwrap_or("").trim().to_string()
}

fn display_text(v: &str) -> String {
    if v.is_empty() {
        "（空）".to_string()
    } else {
        format!("\"{}\"", v)
    }
}

fn display_list(v: &[String]) -> String {
    if v.is_empty() {
        "（空）".to_string()
    } else {
        serde_json::to_string(v).unwrap_or_else(|_| "[]".to_string())
    }
}

fn display_year(v: Option<i64>) -> String {
    v.map(|y| y.to_string()).unwrap_or_else(|| "（空）".to_string())
}

/// 翻译值：空值、与基础列完全相同的值都不存（避免英文文献的镜像重复）。
fn translation_value(value: &str, base: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value == base.trim() {
        None
    } else {
        Some(value.to_string())
    }
}

/// 从模型输出取文本字段：字段缺失 → `None`（模型没表态）；
/// 返回空串表示「确认留空」（原值明显不对且正文里也没有正确取值）。
fn meta_text(v: &Value, key: &str) -> Option<String> {
    let raw = v.get(key)?;
    match raw {
        Value::Null => Some(String::new()),
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        // 模型把列表塞进字符串字段时保留可读形式
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; "),
        ),
        _ => None,
    }
}

/// 从模型输出取列表字段：字段缺失 → `None`；空数组 → `Some(vec![])` 表示清空
fn meta_list(v: &Value, key: &str) -> Option<Vec<String>> {
    let raw = v.get(key)?;
    match raw {
        Value::Null => Some(Vec::new()),
        Value::Array(items) if items.iter().all(|x| x.is_string() || x.is_number()) => Some(
            items
                .iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(s.trim().to_string()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Value::String(s) => Some(parse_str_list(Some(s))),
        _ => None,
    }
}

/// 从模型输出取年份：`None` = 字段缺失；`Some(None)` = 明确留空
fn meta_year(v: &Value, key: &str) -> Option<Option<i64>> {
    let raw = v.get(key)?;
    match raw {
        Value::Null => Some(None),
        Value::Number(n) => Some(n.as_i64().filter(|y| (1000..=2200).contains(y))),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Some(None);
            }
            let digits: String = s.chars().filter(|c| c.is_ascii_digit()).take(4).collect();
            Some(digits.parse::<i64>().ok().filter(|y| (1000..=2200).contains(y)))
        }
        _ => None,
    }
}

/// 模型输出是否完全没有可用内容（用于避免把已有元数据整体抹掉）
fn metadata_is_blank(v: &Value) -> bool {
    if v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        return true;
    }
    let texts = [
        "title", "title_en", "abstract", "abstract_en", "doi", "source", "journal",
        "journal_en", "category", "type", "language", "container_title",
    ];
    let has_text = texts
        .iter()
        .any(|k| meta_text(v, k).map(|s| !s.is_empty()).unwrap_or(false));
    let has_list = ["authors", "authors_en", "keywords", "keywords_en"]
        .iter()
        .any(|k| meta_list(v, k).map(|l| !l.is_empty()).unwrap_or(false));
    // 没有任何可用值 → 视为空
    !has_text && !has_list && merge_extract_fields(&mut json!({}), v, true).is_empty()
}

/// 信息补全（元数据抽取）主流程。
///
/// 把数据库里已有的元数据一并送给模型做校对，
/// 模型可以改正与正文矛盾的取值，也可以在「正文里也没有正确值」时把它们清空；
/// 同时把「原元数据 / 模型输出 / 字段变化 / 最终元数据」写入日志。
async fn do_extract_impl(
    db: Arc<Database>,
    settings: Arc<Settings>,
    doc_id: i64,
    method: ExtractMethod,
) {
    let doc = match fetch_doc(&db, doc_id).await {
        Some(d) => d,
        None => return,
    };

    let md_path = paths::get_markdown_path(&settings, doc_id);
    if !std::path::Path::new(&md_path).exists() {
        warn!("文档 {} 提取元数据跳过：Markdown 文件不存在 ({})", doc_id, md_path);
        return;
    }

    let markdown_content = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => {
            warn!("文档 {} 提取元数据跳过：读取 Markdown 失败: {}", doc_id, e);
            return;
        }
    };

    let overwrite = settings.extract_overwrite();
    let old = MetaRecord::from_doc(&doc);
    let metadata = match method {
        ExtractMethod::Llm => {
            info!(
                "文档 {} 开始提取元数据（大模型 model={}, overwrite={}）: 原元数据={}",
                doc_id,
                settings.llm_extract_config().model,
                overwrite,
                old.to_json()
            );
            let options = settings.extract_options(Some(old.to_json()));
            match settings
                .extract_client()
                .extract_metadata(&markdown_content, &options)
                .await
            {
                Ok(m) => m,
                Err(e) => {
                    warn!("文档 {} 元数据抽取失败: {}", doc_id, e);
                    return;
                }
            }
        }
        ExtractMethod::Heuristic => {
            info!(
                "文档 {} 开始启发式抽取元数据（仅引用格式/引用本文/DOI，overwrite={}）: 原元数据={}",
                doc_id,
                overwrite,
                old.to_json()
            );
            // 纯字符串处理：放到 blocking 线程里，别让大 Markdown 卡住运行时
            let content = markdown_content.clone();
            match tokio::task::spawn_blocking(move || {
                crate::services::md_meta::extract_metadata_from_markdown(&content)
            })
            .await
            {
                Ok(meta) => meta,
                Err(e) => {
                    warn!("文档 {} 启发式抽取任务失败: {}", doc_id, e);
                    return;
                }
            }
        }
    };
    info!(
        "文档 {} {}输出的元数据: {}",
        doc_id,
        method.label(),
        metadata
    );

    // 什么都没给出来（模型输出被截断 / Markdown 里既没有引用格式也没有 DOI）时保持原样
    if metadata_is_blank(&metadata) {
        warn!(
            "文档 {} 的元数据抽取结果为空（{}），保留原元数据",
            doc_id,
            match method {
                ExtractMethod::Llm => "模型未返回有效字段",
                ExtractMethod::Heuristic => "未找到引用格式/引用本文/DOI",
            }
        );
        return;
    }

    let mut merged = old.clone();
    let changes = merged.apply(&metadata, overwrite);

    if changes.is_empty() {
        info!("文档 {} 元数据无变化: {}", doc_id, merged.to_json());
        return;
    }

    // 标题与作者同时为空、且**原来是有的** → 说明这次抽取不可信（会把已有信息抹掉），放弃写入。
    // 原本就是空记录（比如刚上传、只有 DOI 线索）时允许写入 DOI，否则启发式对空记录永远存不进东西。
    if merged.is_blank() && !old.is_blank() {
        warn!(
            "文档 {} 抽取结果会同时清空标题与作者, 已放弃本次更新（{}输出={}）",
            doc_id,
            method.label(),
            metadata
        );
        return;
    }

    let mut doc = doc;
    merged.write_back(&old, &mut doc);
    if let Err(e) = metadata::save(db.pool(), &doc).await {
        warn!("文档 {} 抽取元数据保存失败: {}", doc_id, e);
        return;
    }

    info!("文档 {} 元数据字段更新: {}", doc_id, changes.join(" | "));
    info!("文档 {} 更新后的元数据: {}", doc_id, merged.to_json());
}

async fn do_index_impl(db: Arc<Database>, settings: Arc<Settings>, doc_id: i64, vector_db_id: String) {
    let vector_db_id = if vector_db_id.trim().is_empty() { "default".to_string() } else { vector_db_id };

    // 获取或创建索引状态记录
    let existing: Option<DocumentVectorIndex> = sqlx::query_as(
        "SELECT id, document_id, vector_db_id, collection_name, status, error_message, created_at, updated_at \
         FROM document_vector_index WHERE document_id = ? AND vector_db_id = ? LIMIT 1",
    )
    .bind(doc_id)
    .bind(&vector_db_id)
    .fetch_optional(db.pool())
    .await
    .unwrap_or(None);

    if existing.is_none() {
        let _ = sqlx::query(
            "INSERT INTO document_vector_index (document_id, vector_db_id, status, created_at, updated_at) \
             VALUES (?, ?, 'pending', ?, ?)",
        )
        .bind(doc_id)
        .bind(&vector_db_id)
        .bind(now_iso())
        .bind(now_iso())
        .execute(db.pool())
        .await;
    }

    let _ = sqlx::query(
        "UPDATE document_vector_index SET status = 'indexing', error_message = NULL, updated_at = ? \
         WHERE document_id = ? AND vector_db_id = ?",
    )
    .bind(now_iso())
    .bind(doc_id)
    .bind(&vector_db_id)
    .execute(db.pool())
    .await;

    let doc = match fetch_doc(&db, doc_id).await {
        Some(d) => d,
        None => {
            set_index_error(&db, doc_id, &vector_db_id, "文档不存在").await;
            return;
        }
    };

    let md_path = paths::get_markdown_path(&settings, doc_id);
    if !std::path::Path::new(&md_path).exists() {
        set_index_error(&db, doc_id, &vector_db_id, "Markdown 文件不存在").await;
        return;
    }

    // 获取向量数据库配置
    let manager = crate::config_manager::ConfigManager::new("system.json");
    let vdb_config = match manager.get_vector_db_by_id(&vector_db_id) {
        Some(c) => c,
        None => {
            let msg = format!("向量数据库 {} 配置不存在", vector_db_id);
            set_index_error(&db, doc_id, &vector_db_id, &msg).await;
            return;
        }
    };

    let markdown_content = match std::fs::read_to_string(&md_path) {
        Ok(c) => c,
        Err(e) => {
            set_index_error(&db, doc_id, &vector_db_id, &e.to_string()).await;
            return;
        }
    };

    let metadata = json!({
        "title": doc.title.clone().unwrap_or_default(),
        // 列里存的是 `; ` 分隔纯文本（历史数据可能是 JSON 数组字符串），
        // 向量库 payload 统一用数组：`parse_str_list` 两种格式都能拆
        "authors": parse_str_list(doc.authors.as_deref()),
        "year": doc.year,
        "type": doc.doc_type.clone().unwrap_or_default(),
        "keywords": parse_str_list(doc.keywords.as_deref()),
    });

    let chunks = chunk_text_by_markdown(&markdown_content, CHUNK_SIZE, MIN_CHUNK_SIZE);
    if chunks.is_empty() {
        set_index_error(&db, doc_id, &vector_db_id, "Markdown 内容为空，无法索引").await;
        return;
    }

    // embedding 配置来自 vdb_config 的 embedding 段（独立于 LLM 配置）
    let embed_client = settings.embedding_config_for(Some(&vdb_config)).client();

    let embeddings = match embed_client.get_embeddings_batch(&chunks).await {
        Ok(e) => e,
        Err(e) => {
            set_index_error(&db, doc_id, &vector_db_id, &e.to_string()).await;
            return;
        }
    };

    let adapter = match get_vector_db(Some(&vector_db_id)) {
        Ok(a) => a,
        Err(e) => {
            set_index_error(&db, doc_id, &vector_db_id, &e.to_string()).await;
            return;
        }
    };

    let collection_name = match adapter.index_document(doc_id, QDRANT_USER_ID, &chunks, &embeddings, &metadata).await {
        Ok(c) => c,
        Err(e) => {
            set_index_error(&db, doc_id, &vector_db_id, &e.to_string()).await;
            return;
        }
    };

    let _ = sqlx::query(
        "UPDATE document_vector_index SET collection_name = ?, status = 'indexed', updated_at = ? \
         WHERE document_id = ? AND vector_db_id = ?",
    )
    .bind(&collection_name)
    .bind(now_iso())
    .bind(doc_id)
    .bind(&vector_db_id)
    .execute(db.pool())
    .await;

    let _ = sqlx::query(
        "UPDATE documents SET qdrant_collection = ?, vector_db_id = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&collection_name)
    .bind(&vector_db_id)
    .bind(now_iso())
    .bind(doc_id)
    .execute(db.pool())
    .await;
}

async fn set_index_error(db: &Database, doc_id: i64, vector_db_id: &str, msg: &str) {
    let _ = sqlx::query(
        "UPDATE document_vector_index SET status = 'error', error_message = ?, updated_at = ? \
         WHERE document_id = ? AND vector_db_id = ?",
    )
    .bind(msg)
    .bind(now_iso())
    .bind(doc_id)
    .bind(vector_db_id)
    .execute(db.pool())
    .await;
}

/// Crossref 等「单语言权威源」的路由：返回 `(基础语言, 目标语言)`。
/// 目标语言为 `Some(lang)` 表示文本字段应写入 `i18n[lang]`（不碰基础列）。
fn crossref_route(parsed: &Value, doc: &Document) -> (Option<String>, Option<String>) {
    let base = i18n::base_language(doc.language.as_deref(), doc.title.as_deref());
    let source = i18n::source_language(parsed).unwrap_or_else(|| "en".to_string());
    let target = i18n::route_target_lang(base.as_deref(), &source);
    (base, target)
}

/// 保存网络元数据原始记录到 `crossref_path`。
///
/// arXiv 与 Crossref 共用同一个文件（`system.json` 的 `crossref_path` 模板），
/// 靠文件里的 `source` 字段区分（arXiv 的记录是 `{"source":"arxiv","arxiv_id":…,"message":…}`，
/// `message` 按 Crossref 形状拼，因此引用条目/详情页的解析逻辑完全不用改）。
async fn save_network_record(settings: &Settings, doc_id: i64, raw: &Value) {
    let path = paths::get_crossref_path(settings, doc_id);
    if let Some(parent) = std::path::Path::new(&path).parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    if let Ok(text) = serde_json::to_string_pretty(raw) {
        if let Err(e) = tokio::fs::write(&path, text).await {
            warn!("文档 {} 的网络元数据记录写入失败: {}", doc_id, e);
        }
    }
}

/// 文档对应的 arXiv id：DOI 是 arXiv 的 DOI 时以 DOI 为准；
/// **没有 DOI** 时才去认文件名（`2612.07609v1.pdf`）—— 有 DOI 还猜文件名，
/// 会把「按 arXiv 下载名保存的正式版论文」错挂回预印本的 DOI。
fn arxiv_id_of(doi: Option<&str>, filename: &str) -> Option<String> {
    if let Some(doi) = doi {
        return arxiv::id_from_doi(doi);
    }
    arxiv::id_from_filename(filename)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum NetworkSource {
    #[default]
    Auto,
    Crossref,
    Arxiv,
}

impl NetworkSource {
    fn arxiv_id(self, doi: Option<&str>, filename: &str) -> Option<String> {
        match self {
            Self::Auto => arxiv_id_of(doi, filename),
            Self::Crossref => None,
            // 手动补全只认已保存的 DOI，不能根据文件名猜测。
            Self::Arxiv => doi.and_then(arxiv::id_from_doi),
        }
    }
}

/// 网络元数据抓取（覆盖式回填）：arXiv DOI → arXiv Atom 接口，其余 → Crossref。
///
/// 按 DOI 分流是必须的：arXiv 给论文注册的是 **DataCite** DOI（`10.48550/arXiv.*`），
/// `api.crossref.org` 上查不到（404），所以 arXiv 的文献只能问 arXiv 自己的接口。
/// **arXiv 抓取失败（接口不可用 / 没有该 id）时回退 Crossref**；没有 DOI 时退到「按题名查 Crossref」。
/// 返回是否写入了元数据。
pub(crate) async fn run_network_override(
    db: Arc<Database>,
    settings: Arc<Settings>,
    doc_id: i64,
) -> bool {
    let doc = match fetch_doc(&db, doc_id).await {
        Some(d) => d,
        None => return false,
    };

    fetch_from_source(db, settings, doc, NetworkSource::Auto).await
}

async fn fetch_from_source(
    db: Arc<Database>,
    settings: Arc<Settings>,
    doc: Document,
    source: NetworkSource,
) -> bool {
    let doc_id = doc.id;
    if let Some(arxiv_id) = source.arxiv_id(doc.doi.as_deref(), &doc.filename) {
        match ArxivClient::new(None).lookup_by_id(&arxiv_id).await {
            Some(result) => {
                return apply_network_record(&db, &settings, doc, &result, "arXiv").await;
            }
            None if source == NetworkSource::Arxiv => {
                warn!("文档 {} 从 arXiv 获取 {} 失败", doc_id, arxiv_id);
                return false;
            }
            None => warn!(
                "文档 {} 从 arXiv 获取 {} 失败，改为从 Crossref 获取",
                doc_id, arxiv_id
            ),
        }
    } else if source == NetworkSource::Arxiv {
        return false;
    }

    // Crossref：DOI 最可靠，没有 DOI 时按题名查
    let client = CrossrefClient::new(None, None);
    let result = if let Some(doi) = doc.doi.as_deref().filter(|d| normalize_doi(d).is_some()) {
        client.lookup_by_doi(doi).await
    } else if let Some(title) = doc
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        client.lookup_by_title(title).await
    } else {
        None
    };
    let Some(result) = result else {
        warn!("文档 {} 从 Crossref 获取元数据失败", doc_id);
        return false;
    };
    apply_network_record(&db, &settings, doc, &result, "Crossref").await
}

/// 把网络元数据的 `parsed` 覆盖式写入数据库（非空值覆盖已有字段）。
///
/// 基础列存 PDF 主要语言，来源语言不同（典型：中文文献 + 英文网络数据）时
/// 文本字段整体写 `i18n[lang]`，不动中文基础列（路由逻辑见 `crossref_route`）。
async fn apply_network_record(
    db: &Database,
    settings: &Settings,
    mut doc: Document,
    result: &Value,
    label: &str,
) -> bool {
    merge_network_record(&mut doc, &result["parsed"], &result["raw"]);
    if let Err(e) = metadata::save(db.pool(), &doc).await {
        warn!("文档 {} 的 {} 元数据保存失败: {}", doc.id, label, e);
        return false;
    }
    // 并发冲突时也不能用过期请求覆盖原始记录。
    save_network_record(settings, doc.id, &result["raw"]).await;
    info!("文档 {} 的网络元数据来自 {}", doc.id, label);
    true
}

fn merge_network_record(doc: &mut Document, parsed: &Value, raw: &Value) {
    let (_, route) = crossref_route(parsed, doc);
    // URL 与语言无关：网络记录里的 URL 合并进已有列表（保留原 URL、去重追加）
    let incoming_urls = value_str(parsed, "url")
        .map(|raw| crate::services::urls::parse_list(&raw))
        .unwrap_or_default();
    doc.url = crate::services::urls::merge_into(doc.url.as_deref(), &incoming_urls);
    doc.year = value_i64(parsed, "year").or(doc.year);
    if let Some(doi) = value_str(parsed, "doi").and_then(|d| normalize_doi(&d)) {
        doc.doi = Some(doi);
    }
    if let Some(kind) = value_str(parsed, "doc_type") {
        doc.doc_type = Some(normalize_doc_type(&kind));
    }

    let extra = crate::services::crossref::metadata_extra(&raw["message"]);
    if let Some(fields) = extra.as_object() {
        for (key, value) in fields {
            if route.is_some() && matches!(key.as_str(), "authors" | "container_title") {
                continue;
            }
            if let (Some(current), Some(incoming)) = (doc.meta.0[key].as_object_mut(), value.as_object()) {
                current.extend(incoming.clone());
            } else {
                doc.meta.0[key] = value.clone();
            }
        }
    }

    // 语言不同：文本字段覆盖 i18n，基础列（中文）一律不动。
    // 这里不把推断出的基础语言写回 `language` 列：它可能只是从占位标题猜出来的
    // （旧实现会把 Zotero 文件名里的「等/和」固化成 zh）。
    if let Some(lang) = route {
        let mut map = i18n::parse(doc.i18n.as_deref());
        let incoming = i18n::single_lang_map(&lang, i18n::fields_from_flat(parsed));
        i18n::merge_prefer(&mut map, &incoming);
        doc.i18n = i18n::to_db(&map);
        return;
    }

    doc.title = value_str(parsed, "title").or(doc.title.take());
    if extra.get("authors").is_none() {
        doc.authors = value_list_text(parsed, "authors").or(doc.authors.take());
    }
    doc.journal = value_str(parsed, "journal").or(doc.journal.take());
    doc.keywords = value_list_text(parsed, "keywords").or(doc.keywords.take());
    doc.abstract_text = value_str(parsed, "abstract").or(doc.abstract_text.take());
    doc.language = i18n::source_language(parsed).or(doc.language.take());
}

/// 上传之后的元数据回填：先走网络（arXiv / Crossref），都查不到才退化为 PDF 启发式抽取。
///
/// `fallback_heuristic` 由调用方决定：上传时若已经跑过启发式抽取（Info 字典里没 DOI 的那条 path），
/// 就不必再跑一遍；`light` 模式也不回退（它只要 Crossref 的权威结果）。
pub(crate) async fn run_crossref_or_heuristic(
    db: Arc<Database>,
    settings: Arc<Settings>,
    doc_id: i64,
    fallback_heuristic: bool,
) {
    if run_network_override(db.clone(), settings.clone(), doc_id).await {
        return;
    }
    if !fallback_heuristic {
        return;
    }
    info!(
        "文档 {} 没有可用的网络元数据（arXiv/Crossref），回退为 PDF 启发式抽取元数据",
        doc_id
    );
    run_extract_pdf_meta(db, settings, doc_id).await;
}

async fn run_extract_pdf_meta(db: Arc<Database>, settings: Arc<Settings>, doc_id: i64) {
    let mut doc = match fetch_doc(&db, doc_id).await {
        Some(d) => d,
        None => return,
    };

    // 如果已有完整元数据（title + authors + year），跳过提取
    // 避免与 Ollama extract 阶段的重复劳动
    if doc.title.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
        && doc.authors.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
        && doc.year.is_some()
    {
        return;
    }

    // 如果当前标题是占位符（如 "Entire document"），先清空以便后续更新
    if doc.title.as_deref().map_or(false, |t| looks_like_placeholder(t)) {
        doc.title = None;
    }

    let pdf_path = paths::get_pdf_path(&settings, doc_id);
    if !std::path::Path::new(&pdf_path).exists() {
        return;
    }

    // 只传路径：mutool / mupdf 直接读原文件，不把整份 PDF 读进内存
    let meta = extract_pdf_metadata_from_path_async(pdf_path, Some(doc.filename.clone()), Some(doc_id)).await;

    // 调试：打印提取的元数据
    tracing::debug!("PDF 元数据提取结果 (doc_id={}): title={:?}, authors={:?}, year={:?}, journal={:?}, doi={:?}, volume={:?}, issue={:?}, pages={:?}",
        doc_id,
        value_str(&meta, "title"),
        meta.get("authors").and_then(|a| a.as_array()).map(|a| a.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>()),
        value_i64(&meta, "year"),
        value_str(&meta, "journal"),
        value_str(&meta, "doi"),
        value_str(&meta, "volume"),
        value_str(&meta, "issue"),
        value_str(&meta, "pages"),
    );

    // 基础列只补空；`*_en` 按基础语言路由进 `i18n`（统一在 services::i18n）
    i18n::fill_doc_missing(&mut doc, &meta);

    merge_extract_fields(&mut doc.meta.0, &meta, false);
    if let Err(e) = metadata::save(db.pool(), &doc).await {
        warn!("文档 {} PDF 元数据保存失败: {}", doc_id, e);
    }
}

// ── 并发/追踪包装 ──

async fn run_tracked<F>(doc_id: i64, task_type: &'static str, fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let sem = task_semaphore();
    let _permit = sem.acquire().await.expect("task semaphore closed");
    RUNNING_TASKS.fetch_add(1, Ordering::SeqCst);
    track_task_start(doc_id, task_type, None);
    fut.await;
    track_task_end(doc_id);
    RUNNING_TASKS.fetch_sub(1, Ordering::SeqCst);
}

/// 用于 PDF 元数据提取的跟踪包装器，与 run_tracked 共用 TASK_SEMAPHORE。
async fn run_pdf_meta_tracked<F>(doc_id: i64, fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let sem = task_semaphore();
    let _permit = sem.acquire().await.expect("task semaphore closed");
    RUNNING_TASKS.fetch_add(1, Ordering::SeqCst);
    track_task_start(doc_id, "extract_pdf_meta", None);
    fut.await;
    track_task_end(doc_id);
    RUNNING_TASKS.fetch_sub(1, Ordering::SeqCst);
}

/// 用于 MinerU parse 阶段的跟踪包装器，使用独立的 mineru 信号量。
async fn run_mineru_tracked<F>(doc_id: i64, task_type: &'static str, fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let sem = mineru_task_semaphore();
    let _permit = sem.acquire().await.expect("mineru semaphore closed");
    RUNNING_TASKS.fetch_add(1, Ordering::SeqCst);
    track_task_start(doc_id, task_type, None);
    fut.await;
    track_task_end(doc_id);
    RUNNING_TASKS.fetch_sub(1, Ordering::SeqCst);
}

// ── 批量处理 ──

/// 批量解析：只处理「有 PDF 但还没有 Markdown」的文档。
///
/// 没有 PDF 的记录（如 BibTeX 导入的条目）不参与批量解析，
/// 需要先上传 PDF（文档管理页「替换 PDF」）。
async fn process_stage_batch_parse(db: Arc<Database>, settings: Arc<Settings>) {
    let docs: Vec<Document> = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE COALESCE(md_size,0) = 0 AND COALESCE(pdf_size,0) > 0", DOC_COLUMNS
    ))
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    if docs.is_empty() {
        BATCH_PAUSED.store(false, Ordering::SeqCst);
        return;
    }

    let mut handles = Vec::new();
    for doc in docs {
        if BATCH_PAUSED.load(Ordering::SeqCst) {
            break;
        }
        let db = db.clone();
        let settings = settings.clone();
        handles.push(tokio::spawn(run_mineru_tracked(doc.id, "parse", do_parse_impl(db, settings, doc.id))));
    }
    for h in handles {
        let _ = h.await;
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
}

async fn process_stage_batch_extract(
    db: Arc<Database>,
    settings: Arc<Settings>,
    method: ExtractMethod,
) {
    let docs: Vec<Document> = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE COALESCE(md_size,0) > 0", DOC_COLUMNS
    ))
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    if docs.is_empty() {
        BATCH_PAUSED.store(false, Ordering::SeqCst);
        return;
    }

    let mut handles = Vec::new();
    for doc in docs {
        if BATCH_PAUSED.load(Ordering::SeqCst) {
            break;
        }
        let db = db.clone();
        let settings = settings.clone();
        handles.push(tokio::spawn(run_tracked(
            doc.id,
            method.task_type(),
            do_extract_impl(db, settings, doc.id, method),
        )));
    }
    for h in handles {
        let _ = h.await;
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
}

async fn process_index_batch(
    db: Arc<Database>,
    settings: Arc<Settings>,
    vector_db_id: String,
    limit: i64,
    batch_size: i64,
    pause_seconds: i64,
) {
    // 查询待索引文档（排除已索引到该库的）
    let rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT d.id FROM documents d \
         WHERE COALESCE(d.md_size,0) > 0 \
         AND d.id NOT IN (SELECT document_id FROM document_vector_index WHERE vector_db_id = ? AND status = 'indexed') \
         ORDER BY d.id",
    )
    .bind(&vector_db_id)
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    let mut doc_ids: Vec<i64> = rows.into_iter().map(|(id,)| id).collect();
    if limit > 0 {
        doc_ids.truncate(limit as usize);
    }

    if doc_ids.is_empty() {
        BATCH_PAUSED.store(false, Ordering::SeqCst);
        let mut p = batch_progress_map().write().unwrap();
        p["active"] = json!(false);
        return;
    }

    let total = doc_ids.len() as i64;
    let effective_batch_size = if batch_size > 0 { batch_size } else { total };
    let num_batches = (total + effective_batch_size - 1) / effective_batch_size;

    {
        let mut p = batch_progress_map().write().unwrap();
        *p = json!({
            "active": true,
            "stage": "index",
            "vector_db_id": vector_db_id,
            "total": total,
            "processed": 0,
            "current_batch": 0,
            "total_batches": num_batches,
            "batch_size": batch_size,
            "pause_seconds": pause_seconds,
            "started_at": now_iso(),
            "errors": 0,
        });
    }

    let mut processed = 0i64;

    if batch_size <= 0 || batch_size >= total {
        {
            let mut p = batch_progress_map().write().unwrap();
            p["current_batch"] = json!(1);
            p["total_batches"] = json!(1);
        }
        let mut handles = Vec::new();
        for id in &doc_ids {
            if BATCH_PAUSED.load(Ordering::SeqCst) {
                break;
            }
            let db = db.clone();
            let settings = settings.clone();
            let vdb = vector_db_id.clone();
            handles.push(tokio::spawn(run_tracked(*id, "index", do_index_impl(db, settings, *id, vdb))));
        }
        for h in handles {
            let _ = h.await;
        }
        processed = doc_ids.len() as i64;
        let mut p = batch_progress_map().write().unwrap();
        p["processed"] = json!(processed);
    } else {
        let batches: Vec<&[i64]> = doc_ids.chunks(batch_size as usize).collect();
        for (batch_idx, batch_ids) in batches.iter().enumerate() {
            if BATCH_PAUSED.load(Ordering::SeqCst) {
                break;
            }
            {
                let mut p = batch_progress_map().write().unwrap();
                p["current_batch"] = json!(batch_idx + 1);
            }
            let mut handles = Vec::new();
            for id in *batch_ids {
                if BATCH_PAUSED.load(Ordering::SeqCst) {
                    break;
                }
                let db = db.clone();
                let settings = settings.clone();
                let vdb = vector_db_id.clone();
                handles.push(tokio::spawn(run_tracked(*id, "index", do_index_impl(db, settings, *id, vdb))));
            }
            for h in handles {
                let _ = h.await;
            }
            processed += batch_ids.len() as i64;
            {
                let mut p = batch_progress_map().write().unwrap();
                p["processed"] = json!(processed);
            }
            if pause_seconds > 0 && batch_idx < batches.len() - 1 && !BATCH_PAUSED.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(pause_seconds as u64)).await;
            }
        }
    }

    BATCH_PAUSED.store(false, Ordering::SeqCst);
    let mut p = batch_progress_map().write().unwrap();
    p["active"] = json!(false);
}

// ── 路由 ──

pub fn router() -> axum::Router<()> {
    axum::Router::new()
        .route("/assist/api/pipeline/queue/status/", get(queue_status))
        .route("/assist/api/pipeline/queue/status", get(queue_status))
        .route("/assist/api/pipeline/tasks/active/", get(active_tasks))
        .route("/assist/api/pipeline/tasks/active", get(active_tasks))
        .route("/assist/api/pipeline/batch/status/", get(batch_status))
        .route("/assist/api/pipeline/batch/status", get(batch_status))
        .route("/assist/api/pipeline/batch/progress/", get(batch_progress))
        .route("/assist/api/pipeline/batch/progress", get(batch_progress))
        .route("/assist/api/pipeline/batch/start/", post(batch_start))
        .route("/assist/api/pipeline/batch/start", post(batch_start))
        .route("/assist/api/pipeline/batch/start-parse/", post(batch_start_parse))
        .route("/assist/api/pipeline/batch/start-parse", post(batch_start_parse))
        .route("/assist/api/pipeline/batch/start-extract/", post(batch_start_extract))
        .route("/assist/api/pipeline/batch/start-extract", post(batch_start_extract))
        .route("/assist/api/pipeline/batch/start-index/", post(batch_start_index))
        .route("/assist/api/pipeline/batch/start-index", post(batch_start_index))
        .route("/assist/api/pipeline/batch/pause/", post(batch_pause))
        .route("/assist/api/pipeline/batch/pause", post(batch_pause))
        .route("/assist/api/pipeline/batch/resume/", post(batch_resume))
        .route("/assist/api/pipeline/batch/resume", post(batch_resume))
        .route("/assist/api/pipeline/batch/reset-errors/", post(batch_reset_errors))
        .route("/assist/api/pipeline/batch/reset-errors", post(batch_reset_errors))
        .route("/assist/api/pipeline/batch/reset-timeout-errors/", post(batch_reset_timeout_errors))
        .route("/assist/api/pipeline/batch/reset-timeout-errors", post(batch_reset_timeout_errors))
        .route("/assist/api/pipeline/batch/promote-ready/", post(batch_promote_ready))
        .route("/assist/api/pipeline/batch/promote-ready", post(batch_promote_ready))
        .route("/assist/api/pipeline/parse/:id/", post(parse))
        .route("/assist/api/pipeline/parse/:id", post(parse))
        .route("/assist/api/pipeline/extract/:id/", post(extract))
        .route("/assist/api/pipeline/extract/:id", post(extract))
        // 「从网络获取元数据」：arXiv DOI 走 arXiv，其余走 Crossref。
        // `crossref` 是老路径，保留兼容（行为相同）。
        .route("/assist/api/pipeline/fetch-meta/:id/", post(fetch_network_meta))
        .route("/assist/api/pipeline/fetch-meta/:id", post(fetch_network_meta))
        .route("/assist/api/pipeline/crossref/:id/", post(fetch_network_meta))
        .route("/assist/api/pipeline/crossref/:id", post(fetch_network_meta))
        .route("/assist/api/pipeline/extract-pdf-meta/:id/", post(extract_pdf_meta))
        .route("/assist/api/pipeline/extract-pdf-meta/:id", post(extract_pdf_meta))
        .route("/assist/api/pipeline/index/:id/", post(index))
        .route("/assist/api/pipeline/index/:id", post(index))
        .route("/assist/api/pipeline/indexes/:id/", get(indexes))
        .route("/assist/api/pipeline/indexes/:id", get(indexes))
        .route("/assist/api/pipeline/status/:id/", get(doc_status))
        .route("/assist/api/pipeline/status/:id", get(doc_status))
        .route("/assist/api/pipeline/reset/:id/", post(reset))
        .route("/assist/api/pipeline/reset/:id", post(reset))
        .route("/assist/api/pipeline/full/:id/", post(full))
        .route("/assist/api/pipeline/full/:id", post(full))
        .route("/assist/api/pipeline/stop/:id/", post(stop))
        .route("/assist/api/pipeline/stop/:id", post(stop))
}

// ── 查询参数 ──

#[derive(Debug, Deserialize)]
pub struct IndexQuery {
    pub vector_db_id: Option<String>,
}

/// 元数据抽取方式（`POST /pipeline/extract/:id?method=heuristic`）
///
/// - `llm`（默认）：用 `llm_extract` 配置的模型读 Markdown 校对字段；
/// - `heuristic`：**不调用模型**，只从 Markdown 里的「引用格式 / 引用本文 / DOI」抽取，
///   快但不是每篇都有线索（没有就跳过并写日志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtractMethod {
    Llm,
    Heuristic,
}

impl ExtractMethod {
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(v) = raw.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) else {
            return Ok(ExtractMethod::Llm);
        };
        Ok(match v.as_str() {
            "llm" | "model" | "ai" | "ollama" | "openai" => ExtractMethod::Llm,
            "heuristic" | "fast" | "citation" | "doi" | "rule" => ExtractMethod::Heuristic,
            other => {
                return Err(format!(
                    "method 取值非法: {}（可用 llm / heuristic，缺省 llm）",
                    other
                ))
            }
        })
    }

    fn label(&self) -> &'static str {
        match self {
            ExtractMethod::Llm => "大模型",
            ExtractMethod::Heuristic => "启发式（引用格式/DOI）",
        }
    }

    /// 活跃任务类型（前端状态文案按这个映射）
    fn task_type(&self) -> &'static str {
        match self {
            ExtractMethod::Llm => "extract",
            ExtractMethod::Heuristic => "extract-heuristic",
        }
    }
}

/// `POST /pipeline/extract/:id?method=llm|heuristic`
#[derive(Debug, Deserialize, Default)]
pub struct ExtractQuery {
    pub method: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ResetQuery {
    pub target_status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StartIndexQuery {
    pub vector_db_id: Option<String>,
    pub limit: Option<i64>,
    pub batch_size: Option<i64>,
    pub pause_seconds: Option<i64>,
}

// ── 状态端点 ──

async fn queue_status(
    Extension(role): Extension<auth::Role>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    let running = RUNNING_TASKS.load(Ordering::SeqCst) as i64;
    let max = max_concurrent_tasks() as i64;
    Json(json!({
        "max_concurrent_tasks": max,
        "running_tasks": running,
        "available_slots": (max - running).max(0),
    }))
}

async fn active_tasks(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    let snapshot: Vec<(i64, ActiveTask)> = {
        let map = active_tasks_map().read().unwrap();
        map.iter().map(|(k, v)| (*k, v.clone())).collect()
    };

    let mut tasks = Vec::new();
    for (doc_id, info) in snapshot {
        if let Some(doc) = fetch_doc(&db, doc_id).await {
            tasks.push(json!({
                "doc_id": doc_id,
                "doc_title": doc.title.clone().unwrap_or_else(|| doc.filename.clone()),
                "task_type": info.task_type,
                "started_at": info.started_at,
                "status_message": info.status_message.clone(),
                "status": doc_state(&doc).status.as_str(),
                "mineru_config_name": info.mineru_config_name,
                "extracted_pages": info.extracted_pages,
                "total_pages": info.total_pages,
            }));
        }
    }
    Json(json!({"tasks": tasks, "count": tasks.len()}))
}

async fn batch_status(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    // 全部基于文件事实列 + 运行时错误表（零 stat）
    let counts = stage_counts(&db).await;
    let pending = counts.uploaded + counts.error;
    let processing = counts.parsing;
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM documents")
        .fetch_one(db.pool())
        .await
        .unwrap_or(0);
    let timeout_error = counts.timeout_error;
    let ready_to_promote = counts.ready_to_promote;
    let uploaded = counts.uploaded;
    let error = counts.error;
    let markdown_done = counts.markdown_done;

    let batch_progress = batch_progress_map().read().unwrap().clone();

    Json(json!({
        "paused": BATCH_PAUSED.load(Ordering::SeqCst),
        "pending": pending,
        "processing": processing,
        "completed": 0,
        "total": total,
        "running_tasks": RUNNING_TASKS.load(Ordering::SeqCst),
        "max_concurrent": max_concurrent_tasks(),
        "stage_counts": {
            "uploaded": uploaded,
            "error": error,
            "timeout_error": timeout_error,
            "markdown_done": markdown_done,
            "ready_to_promote": ready_to_promote,
            "unsynced": counts.unsynced,
        },
        "batch_progress": batch_progress,
    }))
}

async fn batch_progress(
    Extension(role): Extension<auth::Role>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    Json(batch_progress_map().read().unwrap().clone())
}

// ── 批量控制端点 ──

async fn batch_start(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let pending = pending_parse_count(&db).await;
    if pending == 0 {
        return Json(json!({
            "detail": "没有「有 PDF 但缺少 Markdown」的文档",
            "pending": 0
        }))
        .into_response();
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
    tokio::spawn(process_stage_batch_parse(db, settings));
    Json(json!({
        "detail": format!("批量解析已开始，共 {} 个「有 PDF、缺 Markdown」的文档待处理", pending),
        "pending": pending
    }))
    .into_response()
}

async fn batch_pause(
    Extension(role): Extension<auth::Role>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    BATCH_PAUSED.store(true, Ordering::SeqCst);
    Json(json!({"detail": "批量处理将在当前任务完成后暂停"}))
}

async fn batch_resume(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
    tokio::spawn(process_stage_batch_parse(db, settings));
    Json(json!({"detail": "批量解析已恢复"}))
}

async fn batch_start_parse(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let count = pending_parse_count(&db).await;
    if count == 0 {
        return Json(json!({
            "detail": "没有「有 PDF 但缺少 Markdown」的文档",
            "pending": 0
        }))
        .into_response();
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
    tokio::spawn(process_stage_batch_parse(db, settings));
    Json(json!({
        "detail": format!("批量解析已开始，共 {} 个「有 PDF、缺 Markdown」的文档", count),
        "pending": count
    }))
    .into_response()
}

async fn batch_start_extract(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Query(query): Query<ExtractQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let method = match ExtractMethod::parse(query.method.as_deref()) {
        Ok(m) => m,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    };
    let counts = stage_counts(&db).await;
    let count = counts.markdown_done;
    if count == 0 {
        return Json(json!({"detail": "没有待提取元数据的文档", "pending": 0})).into_response();
    }
    BATCH_PAUSED.store(false, Ordering::SeqCst);
    tokio::spawn(process_stage_batch_extract(db, settings, method));
    Json(json!({
        "detail": format!("批量提取已开始（{}），共 {} 个文档", method.label(), count),
        "pending": count,
        "method": method.label()
    }))
    .into_response()
}

async fn batch_start_index(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Query(query): Query<StartIndexQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let vector_db_id = query.vector_db_id.unwrap_or_else(|| "default".to_string());

    let manager = crate::config_manager::ConfigManager::new("system.json");
    if manager.get_vector_db_by_id(&vector_db_id).is_none() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": format!("向量数据库 {} 配置不存在", vector_db_id)}))).into_response();
    }

    let total_available: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM documents d \
         WHERE COALESCE(d.md_size,0) > 0 \
         AND d.id NOT IN (SELECT document_id FROM document_vector_index WHERE vector_db_id = ? AND status = 'indexed')",
    )
    .bind(&vector_db_id)
    .fetch_one(db.pool())
    .await
    .unwrap_or(0);

    if total_available == 0 {
        return Json(json!({"detail": "没有待索引的文档", "pending": 0})).into_response();
    }

    let limit = query.limit.unwrap_or(0);
    let batch_size = query.batch_size.unwrap_or(0);
    let pause_seconds = query.pause_seconds.unwrap_or(0);
    let actual_limit = if limit > 0 { limit.min(total_available) } else { total_available };

    BATCH_PAUSED.store(false, Ordering::SeqCst);
    tokio::spawn(process_index_batch(db, settings, vector_db_id.clone(), limit, batch_size, pause_seconds));

    let mut detail = format!("批量索引到 {} 已开始，共 {} 个文档", vector_db_id, actual_limit);
    if batch_size > 0 && batch_size < actual_limit {
        detail.push_str(&format!("，每批 {} 个", batch_size));
    }
    if pause_seconds > 0 {
        detail.push_str(&format!("，批间暂停 {}s", pause_seconds));
    }

    Json(json!({
        "detail": detail,
        "pending": actual_limit,
        "total_available": total_available,
    })).into_response()
}

// ── 批量错误重置端点 ──

async fn batch_reset_errors(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Query(query): Query<ResetQuery>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    // 错误状态只在运行时：清掉错误记录后，文档自然回到「待解析 / 解析完成」
    let reset_count = crate::services::file_state::clear_all_errors(&settings);
    let _ = (db, query);
    if reset_count == 0 {
        return Json(json!({"detail": "没有错误状态的文档", "reset_count": 0}));
    }

    Json(json!({"detail": format!("已清除 {} 个文档的错误记录", reset_count), "reset_count": reset_count as i64}))
}

async fn batch_reset_timeout_errors(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Query(query): Query<ResetQuery>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    let errors = crate::services::file_state::error_snapshot();
    let ids: Vec<i64> = errors
        .iter()
        .filter(|(_, msg)| msg.to_lowercase().contains("timed out"))
        .map(|(id, _)| *id)
        .collect();
    let _ = (db, query);
    if ids.is_empty() {
        return Json(json!({"detail": "没有超时失败的文档", "reset_count": 0}));
    }
    for id in &ids {
        crate::services::file_state::clear_error(&settings, *id);
    }
    Json(json!({"detail": format!("已清除 {} 个超时失败文档的错误记录", ids.len()), "reset_count": ids.len() as i64}))
}

async fn batch_promote_ready(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
) -> Json<Value> {
    if let Err(_resp) = auth::assert_role(&role, &["admin"]) {
        return Json(json!({"detail": "权限不足"}));
    }
    let docs: Vec<Document> = sqlx::query_as::<_, Document>(&format!(
        "SELECT {} FROM documents WHERE COALESCE(md_size,0) > 0 \
         AND title IS NOT NULL AND title != '' AND authors IS NOT NULL AND authors != ''", DOC_COLUMNS
    ))
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    if docs.is_empty() {
        return Json(json!({"detail": "没有符合条件的文档", "promote_count": 0}));
    }

    let promote_count = docs.len() as i64;

    Json(json!({"detail": format!("已找到 {} 个可提取元数据的文档", promote_count), "promote_count": promote_count}))
}

// ── 单文档端点 ──

async fn parse(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };

    // 门禁用**文件事实**（而不是派生状态）：已有 Markdown 就没什么可解析的；
    // 正在跑任务时也拒绝，避免同一篇重复提交。
    if doc.has_md() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "已有 Markdown，无需解析（如需重解析请先清空解析产物）"}))).into_response();
    }
    if runtime_task(id).is_some() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "该文档已有任务在运行"}))).into_response();
    }

    // 不再写数据库状态：只登记运行时文案（后台任务开始时也会覆盖）
    track_task_start(id, "parse", None);
    track_task_update(id, "任务已提交，等待处理...");

    tokio::spawn(run_mineru_tracked(id, "parse", do_parse_impl(db, settings, id)));

    Json(json!({"detail": "解析任务已提交", "status": "parsing"})).into_response()
}

async fn extract(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(query): Query<ExtractQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let method = match ExtractMethod::parse(query.method.as_deref()) {
        Ok(m) => m,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    };
    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };

    // 只看文件事实：有 Markdown 就能提取元数据（不受运行时错误记录影响）
    if !doc.has_md() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "当前没有 Markdown，不允许提取元数据"}))).into_response();
    }

    tokio::spawn(run_tracked(
        id,
        method.task_type(),
        do_extract_impl(db, settings, id, method),
    ));

    Json(json!({
        "detail": format!("元数据提取任务已提交（{}）", method.label()),
        "status": "markdown_done",
        "method": method.label()
    }))
    .into_response()
}

#[derive(Deserialize)]
struct NetworkQuery {
    #[serde(default)]
    source: NetworkSource,
}

/// POST /assist/api/pipeline/fetch-meta/{id}?source=auto|crossref|arxiv
/// 仅自动模式允许跨来源回退。
async fn fetch_network_meta(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(query): Query<NetworkQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let Some(doc) = fetch_doc(&db, id).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response();
    };
    if query.source == NetworkSource::Arxiv
        && !doc.doi.as_deref().is_some_and(arxiv::is_arxiv_doi)
    {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "该文献没有有效的 arXiv DOI"}))).into_response();
    }
    tokio::spawn(fetch_from_source(db, settings, doc, query.source));
    Json(json!({"detail": "网络元数据获取任务已提交", "status": "network"})).into_response()
}

async fn extract_pdf_meta(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    if fetch_doc(&db, id).await.is_none() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response();
    }
    tokio::spawn(run_pdf_meta_tracked(id, run_extract_pdf_meta(db, settings, id)));
    Json(json!({"detail": "从 PDF 元数据提取任务已提交", "status": "extract_pdf_meta"})).into_response()
}

async fn index(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(query): Query<IndexQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    let vector_db_id = query.vector_db_id.unwrap_or_else(|| "default".to_string());

    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };

    // 只看文件事实：有 Markdown 就能索引（不受运行时错误记录影响）
    if !doc.has_md() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "当前没有 Markdown，不允许索引"}))).into_response();
    }

    let manager = crate::config_manager::ConfigManager::new("system.json");
    if manager.get_vector_db_by_id(&vector_db_id).is_none() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": format!("向量数据库 {} 配置不存在", vector_db_id)}))).into_response();
    }

    tokio::spawn(run_tracked(id, "index", do_index_impl(db, settings, id, vector_db_id.clone())));

    Json(json!({"detail": format!("索引任务已提交到 {}", vector_db_id), "status": "markdown_done"})).into_response()
}

async fn indexes(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    if fetch_doc(&db, id).await.is_none() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response();
    }

    let rows: Vec<DocumentVectorIndex> = sqlx::query_as(
        "SELECT id, document_id, vector_db_id, collection_name, status, error_message, created_at, updated_at \
         FROM document_vector_index WHERE document_id = ?",
    )
    .bind(id)
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    let indexes: Vec<Value> = rows.iter().map(|idx| {
        json!({
            "vector_db_id": idx.vector_db_id,
            "collection_name": idx.collection_name,
            "status": idx.status,
            "error_message": idx.error_message,
            "updated_at": idx.updated_at,
        })
    }).collect();

    Json(json!({"document_id": id, "indexes": indexes})).into_response()
}

async fn doc_status(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin", "view-only", "view-upload"]) {
        return resp;
    }
    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };

    let state = doc_state(&doc);

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT vector_db_id, status FROM document_vector_index WHERE document_id = ? AND status = 'indexed'",
    )
    .bind(id)
    .fetch_all(db.pool())
    .await
    .unwrap_or_default();

    let indexed_dbs: Vec<Value> = rows.iter().map(|(vdb, status)| {
        json!({"vector_db_id": vdb, "status": status})
    }).collect();

    Json(json!({
        "status": state.status.as_str(),
        "status_message": state.message,
        "progress": state.progress,
        "synced": state.synced,
        "has_markdown": doc.has_md(),
        "has_pdf": doc.has_pdf(),
        "has_meta": doc.title.is_some(),
        "is_indexed": !indexed_dbs.is_empty(),
        "indexed_dbs": indexed_dbs,
    })).into_response()
}

async fn reset(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(query): Query<ResetQuery>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    if fetch_doc(&db, id).await.is_none() {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response();
    }
    if query.target_status.is_some() {
        tracing::warn!("文档 {} 的 reset 收到已删除的 target_status 参数，已忽略", id);
    }

    // 「清空解析产物」：只做文件操作 + 清运行时状态。
    // 删掉 Markdown/资源包后再同步文件事实，派生状态自然回落为「待解析 / PDF 缺失」。
    let md_path = paths::get_markdown_path(&settings, id);
    let zip_path = paths::get_asset_path(&settings, id);
    let md_removed = std::fs::remove_file(&md_path).is_ok();
    let zip_removed = std::fs::remove_file(&zip_path).is_ok();
    // 分片解析的中间产物（chunk_NNN 的分片结果缓存 + 本地切页残留）一并删掉：
    // 否则重新解析会「复用」上一轮的旧分片结果（见 services/mineru.rs 的分片缓存），
    // 用户点了「清空解析产物」却拿到旧结果。
    let upload_dir = std::path::Path::new(&settings.uploads_folder()).join(id.to_string());
    remove_dir_all_ignore(&upload_dir);
    image_cache::invalidate(id);

    let _ = sqlx::query(
        "UPDATE documents SET qdrant_collection = NULL, mineru_task_id = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(now_iso())
    .bind(id)
    .execute(db.pool())
    .await;

    crate::services::file_state::clear_error(&settings, id);
    // 必须重新同步：否则 md_size 会残留，状态会一直显示「解析完成」
    crate::routers::documents::sync_doc_file_sizes(&db, &settings, id).await;

    let state = fetch_doc(&db, id).await.map(|d| doc_state(&d));
    Json(json!({
        "detail": "已清空解析产物（Markdown / 资源包）",
        "removed_markdown": md_removed,
        "removed_asset": zip_removed,
        "status": state.map(|s| s.status.as_str()).unwrap_or("uploaded"),
    }))
    .into_response()
}

async fn full(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    // 顺序触发 parse → extract → index。
    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };
    if doc.has_md() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "已有 Markdown，无需执行完整流水线（如需重跑请先清空解析产物）"}))).into_response();
    }
    if runtime_task(id).is_some() {
        return (StatusCode::BAD_REQUEST, Json(json!({"detail": "该文档已有任务在运行"}))).into_response();
    }

    let db2 = db.clone();
    let settings2 = settings.clone();
    tokio::spawn(async move {
        do_parse_impl(db2.clone(), settings2.clone(), id).await;
        let d = fetch_doc(&db2, id).await;
        if let Some(d) = d {
            if doc_state(&d).status == DocStatus::MarkdownDone {
                do_extract_impl(db2.clone(), settings2.clone(), id, ExtractMethod::Llm).await;
                let d2 = fetch_doc(&db2, id).await;
                if let Some(d2) = d2 {
                    // 提取完成后检查元数据是否已填充
                    let has_meta = d2.title.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
                        && d2.authors.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
                    if has_meta {
                        do_index_impl(db2.clone(), settings2.clone(), id, "default".to_string()).await;
                    }
                }
            }
        }
    });

    Json(json!({"detail": "完整流水线任务已提交", "status": "parsing"})).into_response()
}

async fn stop(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = auth::assert_role(&role, &["admin"]) {
        return resp;
    }
    // 将运行中的任务标记为失败（暂停其后台进度）：只写运行时状态
    let doc = match fetch_doc(&db, id).await {
        Some(d) => d,
        None => return (StatusCode::NOT_FOUND, Json(json!({"detail": "文献不存在"}))).into_response(),
    };
    let state = doc_state(&doc);
    if matches!(state.status, DocStatus::Parsing) {
        let settings = crate::settings::get_settings();
        crate::services::file_state::set_error(&settings, id, "任务已停止");
        track_task_end(id);
    }
    Json(json!({"detail": "任务停止请求已处理", "status": state.status.as_str()})).into_response()
}

#[cfg(test)]
mod meta_tests {
    use super::*;

    fn record() -> MetaRecord {
        MetaRecord {
            title: "错误的标题".to_string(),
            authors: vec!["张三".to_string()],
            year: Some(1999),
            doc_type: "article".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn overwrite_corrects_wrong_values() {
        let mut rec = record();
        let changes = rec.apply(
            &json!({"title": "正确的标题", "year": 2020, "type": "conference"}),
            true,
        );
        assert_eq!(rec.title, "正确的标题");
        assert_eq!(rec.year, Some(2020));
        // type 走标准映射
        assert_eq!(rec.doc_type, "conferencePaper");
        assert_eq!(changes.len(), 3);
    }

    #[test]
    fn overwrite_clears_field_missing_in_markdown() {
        let mut rec = record();
        // 模型判定原值不对但正文里也没有 → 返回空值
        rec.apply(&json!({"title": "", "authors": [], "year": null}), true);
        assert!(rec.title.is_empty());
        assert!(rec.authors.is_empty());
        assert_eq!(rec.year, None);
        assert!(rec.is_blank());
    }

    #[test]
    fn missing_keys_keep_original_values() {
        let mut rec = record();
        let changes = rec.apply(&json!({"doi": "10.1000/x"}), true);
        assert_eq!(rec.title, "错误的标题");
        assert_eq!(rec.doi, "10.1000/x");
        assert_eq!(changes, vec!["doi: （空） → \"10.1000/x\"".to_string()]);
    }

    #[test]
    fn fill_only_mode_never_touches_existing_values() {
        let mut rec = record();
        rec.apply(&json!({"title": "新标题", "journal": "某期刊", "authors": ["李四"]}), false);
        assert_eq!(rec.title, "错误的标题");
        assert_eq!(rec.authors, vec!["张三".to_string()]);
        assert_eq!(rec.journal, "某期刊");
    }

    #[test]
    fn blank_model_output_is_detected() {
        assert!(metadata_is_blank(&json!({})));
        assert!(metadata_is_blank(&json!({"title": "", "authors": [], "year": null})));
        assert!(!metadata_is_blank(&json!({"authors": ["A"]})));
        assert!(!metadata_is_blank(&json!({"title": "T"})));
    }

    #[test]
    fn extraction_updates_only_known_fields_and_preserves_nested_event() {
        let mut rec = record();
        rec.extra = json!({"volume":"1", "event":{"name":"CDC", "custom":"keep"}});
        let extra = json!({
            "volume": 2, "event":{"location":"Paris", "name":"new"}, "isbn":["978"],
            "schema_version":42, "_search":{}, "container_title":"Proceedings", "authors":[{}]
        });
        rec.apply(&extra, false);
        assert_eq!(rec.journal, "Proceedings");
        assert_eq!(rec.extra["volume"], "1");
        assert_eq!(rec.extra["event"]["name"], "CDC");
        assert_eq!(rec.extra["event"]["location"], "Paris");
        rec.apply(&extra, true);
        assert_eq!(rec.authors, vec!["张三"]);
        assert_eq!(rec.extra["volume"], "2");
        assert_eq!(rec.extra["event"]["custom"], "keep");
        assert!(rec.to_json()["event"].get("custom").is_none());
        assert_eq!(rec.extra["isbn"], json!(["978"]));
        assert!(rec.extra.get("_search").is_none());
        assert!(rec.extra.get("schema_version").is_none());
        rec.apply(&json!({"volume":null}), true);
        assert!(rec.extra.get("volume").is_none());
        assert!(!metadata_is_blank(&json!({"pages":"11-25"})));
    }

    #[test]
    fn english_docs_keep_existing_en_fields() {
        let mut rec = record();
        rec.title_en = "Title EN".to_string();
        rec.language = "en".to_string();
        // 英文文档的 *_en 字段模型会给空（无意义），此时保留原值
        rec.apply(&json!({"title": "T", "title_en": "", "language": "en"}), true);
        assert_eq!(rec.title_en, "Title EN");
        // 非英文文档则按模型结果清空
        let mut zh = record();
        zh.title_en = "Title EN".to_string();
        zh.apply(&json!({"language": "zh", "title_en": ""}), true);
        assert!(zh.title_en.is_empty());
    }

    #[test]
    fn list_columns_round_trip() {
        // 历史 JSON 数组格式仍能读（迁移后理论上不再出现）
        assert_eq!(parse_str_list(Some("[\"A\", \"B\"]")), vec!["A", "B"]);
        assert_eq!(parse_str_list(Some("A; B，C")), vec!["A", "B", "C"]);
        assert!(parse_str_list(Some("")).is_empty());
        // 写入统一为 `; ` 分隔纯文本
        assert_eq!(list_to_db(&["A".to_string()]), "A");
        assert_eq!(list_to_db(&["A".to_string(), "B".to_string()]), "A; B");
        assert_eq!(list_to_db(&[]), "");
        // 写读互逆
        let items = vec!["Wei Li".to_string(), "San Zhang".to_string()];
        assert_eq!(parse_str_list(Some(&list_to_db(&items))), items);
    }

    #[test]
    fn doi_is_normalized_on_apply() {
        // 原值里的前缀/尾部标点会被清掉（即使模型没给 doi）
        let mut rec = record();
        rec.doi = "https://doi.org/10.1000/ABC.".to_string();
        let changes = rec.apply(&json!({}), false);
        assert_eq!(rec.doi, "10.1000/ABC");
        assert!(changes.iter().any(|c| c.starts_with("doi:")), "changes={changes:?}");

        // 模型输出的值同样归一化
        let mut rec = record();
        rec.apply(&json!({ "doi": "doi:10.5555/xyz." }), true);
        assert_eq!(rec.doi, "10.5555/xyz");
    }
}

#[cfg(test)]
mod extract_method_tests {
    use super::*;

    #[test]
    fn defaults_to_llm() {
        assert_eq!(ExtractMethod::parse(None).unwrap(), ExtractMethod::Llm);
        assert_eq!(ExtractMethod::parse(Some("  ")).unwrap(), ExtractMethod::Llm);
        assert_eq!(ExtractMethod::parse(Some("LLM")).unwrap(), ExtractMethod::Llm);
    }

    #[test]
    fn parses_heuristic_aliases() {
        for raw in ["heuristic", "FAST", " citation ", "doi", "rule"] {
            assert_eq!(
                ExtractMethod::parse(Some(raw)).unwrap(),
                ExtractMethod::Heuristic,
                "raw={raw}"
            );
        }
    }

    #[test]
    fn rejects_unknown_method() {
        assert!(ExtractMethod::parse(Some("magic")).is_err());
    }

    #[test]
    fn task_types_are_distinct() {
        assert_eq!(ExtractMethod::Llm.task_type(), "extract");
        assert_eq!(ExtractMethod::Heuristic.task_type(), "extract-heuristic");
    }
}

#[cfg(test)]
mod network_source_tests {
    use super::*;

    #[tokio::test]
    async fn network_and_model_share_revision_and_preserve_structured_fields() {
        let db = Database {
            pool: sqlx::sqlite::SqlitePoolOptions::new().max_connections(1)
                .connect("sqlite::memory:").await.unwrap(),
        };
        db.init().await.unwrap();
        sqlx::query("INSERT INTO documents(id,filename) VALUES(1,'t.pdf')")
            .execute(db.pool()).await.unwrap();
        let mut doc = fetch_doc(&db, 1).await.unwrap();
        let message = json!({
            "title":["Title"], "type":"journal-article", "language":"en", "publisher":"IEEE",
            "author":[{"given":"Jane", "family":"Doe", "ORCID":"0000-0000-0000-000X"}],
            "volume":"1", "page":"23-25", "container-title":["Journal"]
        });
        let parsed = crate::services::crossref::parse_crossref_item(&message).unwrap();
        let raw = json!({"message":{"items":[message]}});
        merge_network_record(&mut doc, &parsed, &raw);
        metadata::save(db.pool(), &doc).await.unwrap();
        assert!(metadata::save(db.pool(), &doc).await.is_err());
        let mut doc = fetch_doc(&db, 1).await.unwrap();
        assert_eq!(doc.authors.as_deref(), Some("Jane Doe"));
        assert_eq!(doc.source.as_deref(), Some("IEEE"));
        assert_eq!(doc.meta.0["pages"], "23-25");
        let old = MetaRecord::from_doc(&doc);
        let mut updated = old.clone();
        updated.apply(&json!({"volume":2,"authors":["Jane Doe"]}), true);
        updated.write_back(&old, &mut doc);
        metadata::save(db.pool(), &doc).await.unwrap();
        let mut doc = fetch_doc(&db, 1).await.unwrap();
        assert_eq!(doc.meta.0["volume"], "2");
        assert_eq!(doc.meta.0["authors"][0]["family"], "Doe");
        assert_eq!(doc.meta.0["authors"][0]["orcid"], "0000-0000-0000-000X");
        // 英文记录不能覆盖中文主标题和作者。
        doc.title = Some("中文标题".into());
        doc.language = Some("zh".into());
        doc.authors = Some("张三".into());
        metadata::save(db.pool(), &doc).await.unwrap();
        let mut doc = fetch_doc(&db, 1).await.unwrap();
        merge_network_record(&mut doc, &parsed, &raw);
        metadata::save(db.pool(), &doc).await.unwrap();
        let doc = fetch_doc(&db, 1).await.unwrap();
        assert_eq!(doc.title.as_deref(), Some("中文标题"));
        assert_eq!(doc.authors.as_deref(), Some("张三"));
        assert_eq!(doc.meta.0["i18n"]["en"]["authors"], "Jane Doe");
    }

    #[test]
    fn manual_network_source_is_strict() {
        let doi = Some("https://doi.org/10.48550/arXiv.2612.07609v2");
        let file = "2612.07609v1.pdf";
        assert_eq!(NetworkSource::Crossref.arxiv_id(doi, file), None);
        assert_eq!(NetworkSource::Arxiv.arxiv_id(None, file), None);
        assert_eq!(NetworkSource::Arxiv.arxiv_id(Some("10.1016/example"), file), None);
        assert_eq!(NetworkSource::Arxiv.arxiv_id(doi, file).as_deref(), Some("2612.07609"));
        assert_eq!(NetworkSource::Auto.arxiv_id(None, file).as_deref(), Some("2612.07609"));
    }

    #[test]
    fn arxiv_id_prefers_doi_over_filename() {
        // DOI 就是 arXiv 的 → 用它（版本号会去掉，DOI 里不带版本）
        assert_eq!(
            arxiv_id_of(Some("10.48550/arXiv.2612.07609"), "whatever.pdf").as_deref(),
            Some("2612.07609")
        );
        // 别的 DOI（正式发表版）时**不能**按文件名猜成预印本
        assert_eq!(
            arxiv_id_of(Some("10.1016/j.automatica.2016.11.006"), "2612.07609v1.pdf"),
            None
        );
        // 没有 DOI 时才认 arXiv 下载名
        assert_eq!(
            arxiv_id_of(None, "2612.07609v1.pdf").as_deref(),
            Some("2612.07609")
        );
        assert_eq!(arxiv_id_of(None, "report.pdf"), None);
    }
}
