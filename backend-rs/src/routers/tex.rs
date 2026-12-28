//! 文献 TeX 源码：管理员显式获取，HTTP 与 MCP 共用只读入口。
use super::documents::fetch_doc;
use crate::{
    auth,
    config::Settings,
    database::Database,
    paths,
    services::{arxiv, arxiv_source as source},
};
use axum::{
    extract::{Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

type Failure = (StatusCode, Json<Value>);
fn error(code: StatusCode, reason: impl ToString) -> Failure {
    (code, Json(json!({"detail":reason.to_string()})))
}
fn internal(e: impl std::fmt::Display) -> Failure {
    tracing::error!("TeX 源码访问失败: {e}");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "TeX 源码存储异常，请检查配置和服务日志",
    )
}

pub async fn inspect(
    db: &Database,
    settings: &Settings,
    id: i64,
    opts: Option<source::ReadOptions>,
) -> Result<Json<Value>, Failure> {
    let _guard = source::lock(id).read().await;
    fetch_doc(db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "文献不存在"))?;
    let root = paths::arxiv_source_dir(settings, id).map_err(internal)?;
    let m = source::manifest(&root).await.map_err(internal)?;
    let Some(opts) = opts else {
        return Ok(Json(json!({"exists":m.is_some(),"manifest":m})));
    };
    let m = m.ok_or_else(|| error(StatusCode::NOT_FOUND, "尚未获取 TeX 源码"))?;
    tokio::task::spawn_blocking(move || source::read(&root, &m, opts))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(|e| error(StatusCode::BAD_REQUEST, e))
}

pub async fn info(
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, Failure> {
    inspect(&db, &settings, id, None).await
}
pub async fn read(
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Query(opts): Query<source::ReadOptions>,
) -> Result<Json<Value>, Failure> {
    inspect(&db, &settings, id, Some(opts)).await
}

#[derive(Deserialize, Default)]
pub struct Request {
    arxiv_id: Option<String>,
    #[serde(default)]
    rebuild: bool,
}

pub async fn prepare(
    Extension(role): Extension<auth::Role>,
    Extension(db): Extension<Arc<Database>>,
    Extension(settings): Extension<Arc<Settings>>,
    Path(id): Path<i64>,
    Json(req): Json<Request>,
) -> axum::response::Result<Json<Value>> {
    auth::assert_role(&role, &["admin"])?;
    let _guard = source::lock(id)
        .try_write()
        .map_err(|_| error(StatusCode::CONFLICT, "源码正在使用，请稍后再试").into_response())?;
    let doc = fetch_doc(&db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "文献不存在"))?;
    let root = paths::arxiv_source_dir(&settings, id).map_err(internal)?;
    let arxiv_id = if req.rebuild {
        source::manifest(&root)
            .await
            .map_err(internal)?
            .map(|m| m.arxiv_id)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "没有本地源码包"))?
    } else {
        let raw = req
            .arxiv_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(doc.doi.as_deref())
            .unwrap_or_default();
        arxiv::source_id(raw).ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "请提供有效的 arXiv ID、链接或 arXiv DOI",
            )
        })?
    };
    let m = source::prepare(root, arxiv_id, req.rebuild)
        .await
        .map_err(|e| error(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    Ok(Json(json!({"exists":true,"manifest":m})))
}

pub async fn remove(
    settings: &Settings,
    id: i64,
) -> Result<tokio::sync::RwLockWriteGuard<'static, ()>, Response> {
    let guard = source::lock(id).write().await;
    let root = paths::arxiv_source_dir(settings, id).map_err(|e| internal(e).into_response())?;
    source::remove(&root)
        .await
        .map_err(|e| internal(e).into_response())?;
    Ok(guard)
}
