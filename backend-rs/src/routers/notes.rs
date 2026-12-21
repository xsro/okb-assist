//! 笔记（Markdown）路由。
//!
//! 设计约定（改动前先读这一节）：
//!
//! - 共享笔记所有登录用户可读；私有笔记仅创建者可见，管理员也不例外。
//! - **编辑权限（每条独立，存在 `notes.permission`）**：
//!   - `readonly`：内容锁定 —— 除管理员外**任何人**都不能改标题/正文（创建者也不行）；
//!     创建者/管理员仍可改权限（否则永久锁死）与删除；
//!   - `owner`：只有创建者可以改（管理员同样可以 —— 管理员的超级权限）；
//!   - `all`：所有登录用户都可以改。
//! - **删除权限**：创建者或管理员。
//! - 管理员的管理权限仅适用于可见笔记。
//! - **权限判定只在服务端做**：响应里直接下发 `mine` / `can_edit` / `can_delete`，
//!   前端不再按角色/创建者重算一遍，避免两套规则漂移（与 `doc_type` / `i18n` 同一套路）。
//! - **存储**：SQLite `notes` 表（`database.rs::init()` 建表），正文上限 1 MiB。
//! - 保存按 revision 原子比较并递增；兼容旧客户端的 base_updated_at。

mod mentions;

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::Extension;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::FromRow;

use crate::auth::{Principal, Role};
use crate::database::Database;

/// 列表默认返回条数
const DEFAULT_LIMIT: i64 = 200;
/// 列表最大返回条数
const MAX_LIMIT: i64 = 500;
/// 标题最大字符数（超出截断，不报错）
const MAX_TITLE_CHARS: usize = 200;
/// 单篇笔记正文上限（字节）：笔记不是文件上传，1 MiB 足够放长文
const MAX_CONTENT_BYTES: usize = 1024 * 1024;
/// 列表摘要字符数（与 SQL 里的 `substr` 保持一致）
const EXCERPT_CHARS: i64 = 240;
/// 标题为空时的兜底值
const DEFAULT_TITLE: &str = "无标题笔记";

pub fn router() -> axum::Router<()> {
    axum::Router::new()
        .route("/assist/api/notes", get(list_notes).post(create_note))
        .route("/assist/api/notes/", get(list_notes).post(create_note))
        .route("/assist/api/notes/mentions/:doc_id", get(mentions::list))
        .route(
            "/assist/api/notes/:id/favorite",
            axum::routing::put(set_favorite),
        )
        .route(
            "/assist/api/notes/:id",
            get(get_note).put(update_note).delete(delete_note),
        )
        .route(
            "/assist/api/notes/:id/",
            get(get_note).put(update_note).delete(delete_note),
        )
}

// ── 编辑权限 ────────────────────────────────────────────

/// 笔记编辑权限（唯一词表，其他代码不要另写映射）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePermission {
    /// 不可编辑：内容锁定（管理员除外），创建者仍可改权限 / 删除
    ReadOnly,
    /// 仅创建者可编辑（管理员可编辑）
    Owner,
    /// 所有人可编辑
    All,
}

impl NotePermission {
    pub fn as_str(&self) -> &'static str {
        match self {
            NotePermission::ReadOnly => "readonly",
            NotePermission::Owner => "owner",
            NotePermission::All => "all",
        }
    }

    /// 前端下拉框展示用的中文标签
    pub fn label(&self) -> &'static str {
        match self {
            NotePermission::ReadOnly => "不可编辑",
            NotePermission::Owner => "仅创建者可编辑",
            NotePermission::All => "所有人可编辑",
        }
    }

    /// 标签下的一句话说明（前端下拉框的说明文字 / 文档一致）
    pub fn desc(&self) -> &'static str {
        match self {
            NotePermission::ReadOnly => "内容锁定：任何人都不能修改（创建者仍可调整权限或删除）",
            NotePermission::Owner => "只有创建者（和管理员）可以修改内容",
            NotePermission::All => "所有登录用户都可以修改内容",
        }
    }

    /// 解析用户输入（宽容大小写与常见别名）；未知值返回 `None` 由调用方决定报错还是取默认值
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().replace(['_', ' '], "-").as_str() {
            "readonly" | "read-only" | "locked" | "none" | "不可编辑" => {
                Some(NotePermission::ReadOnly)
            }
            "owner" | "creator" | "owner-only" | "creator-only" | "仅创建者可编辑" => {
                Some(NotePermission::Owner)
            }
            "all" | "everyone" | "anyone" | "public" | "所有人可编辑" => {
                Some(NotePermission::All)
            }
            _ => None,
        }
    }

    /// 读取数据库值：未知/空值按最严格的「不可编辑」处理（避免脏值变成人人可改）
    fn from_db(raw: &str) -> Self {
        Self::parse(raw).unwrap_or(NotePermission::ReadOnly)
    }

    /// 下拉框选项（列表接口下发，前端不另写词表）
    fn options() -> Vec<Value> {
        [
            NotePermission::ReadOnly,
            NotePermission::Owner,
            NotePermission::All,
        ]
        .iter()
        .map(|p| {
            json!({
                "value": p.as_str(),
                "label": p.label(),
                "desc": p.desc(),
            })
        })
        .collect()
    }
}

fn is_admin(principal: &Principal) -> bool {
    principal.role == Role::Admin
}

/// 能否修改标题/正文：管理员 > 不可编辑（锁死）> 创建者或所有人可编辑
fn can_edit(principal: &Principal, owner_id: &str, permission: NotePermission) -> bool {
    if is_admin(principal) {
        return true;
    }
    match permission {
        NotePermission::ReadOnly => false,
        NotePermission::Owner => owner_id == principal.user_id,
        NotePermission::All => true,
    }
}

/// 能否删除：创建者或管理员
fn can_delete(principal: &Principal, owner_id: &str) -> bool {
    is_admin(principal) || owner_id == principal.user_id
}

/// 能否修改权限：创建者或管理员（不可编辑的笔记也要能解锁，否则永久锁死）
fn can_change_permission(principal: &Principal, owner_id: &str) -> bool {
    is_admin(principal) || owner_id == principal.user_id
}

// ── 数据行 ──────────────────────────────────────────────

#[derive(Debug, Clone, FromRow)]
struct NoteRow {
    id: i64,
    title: String,
    content: String,
    owner_id: String,
    owner_name: String,
    updated_by: String,
    permission: String,
    created_at: String,
    updated_at: String,
    visibility: String,
    tags: String,
    revision: i64,
    #[sqlx(default)]
    favorite: bool,
    #[sqlx(default)]
    content_chars: Option<i64>,
}

// 所有查询（包括聚合和关联）均先按主体限定可见范围。
const VISIBLE: &str = "(notes.visibility = 'shared' OR notes.owner_id = ?)";
const FAVORITE: &str =
    "EXISTS(SELECT 1 FROM note_favorites f WHERE f.note_id = notes.id AND f.user_id = ?)";
const LIST_COLUMNS: &str = "id, title, substr(content, 1, 240) AS content, length(content) AS content_chars,
    owner_id, owner_name, updated_by, permission, created_at, updated_at, visibility, tags, revision";

fn personal(p: &Principal) -> bool {
    p.via != crate::auth::CredentialKind::LocalSubnet
}

fn normalize_tags(tags: Vec<String>) -> Result<String, Response> {
    let mut out = Vec::new();
    for tag in tags {
        let t = tag.trim().trim_start_matches('#').trim();
        if t.is_empty() || out.iter().any(|s: &String| s == t) {
            continue;
        }
        if t.chars().count() > 32
            || out.len() >= 20
            || t.contains([',', '，'])
            || t.chars().any(char::is_control)
        {
            return Err(bad_request(
                "最多 20 个标签，每个不超过 32 字，不能含逗号或控制字符",
            ));
        }
        out.push(t.to_owned());
    }
    Ok(json!(out).to_string())
}

fn conflict() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"code":"conflict", "detail":"笔记已变更，请重新载入或确认覆盖"})),
    )
        .into_response()
}

// ── 请求体 ──────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct NotePayload {
    /// 缺省 = 不修改（新建时为空）
    #[serde(default)]
    title: Option<String>,
    /// 缺省 = 不修改（新建时为空）
    #[serde(default)]
    content: Option<String>,
    /// `readonly` / `owner` / `all`（新建缺省 `owner`）
    #[serde(default)]
    permission: Option<String>,
    /// 乐观并发：上次读取到的 `updated_at`；不一致返回 409
    #[serde(default)]
    base_updated_at: Option<String>,
    base_revision: Option<i64>,
    visibility: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ListQuery {
    /// 关键词（标题或正文，忽略大小写，LIKE 通配符已转义）
    #[serde(default)]
    q: Option<String>,
    tag: Option<String>,
    favorite: Option<String>,
    visibility: Option<String>,
    /// 引用指定笔记的站内 Markdown 链接
    backlink: Option<i64>,
    /// 只看自己创建的
    #[serde(default)]
    mine: Option<String>,
    /// 按编辑权限过滤
    #[serde(default)]
    permission: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

// ── 处理函数 ────────────────────────────────────────────

/// 列出当前用户可见的笔记。
async fn list_notes(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<ListQuery>,
) -> Response {
    let mut where_sql = format!(" WHERE {VISIBLE}");
    let mut binds = vec![principal.user_id.clone()];
    if let Some(tag) = query.tag.as_deref().filter(|s| !s.is_empty()) {
        where_sql.push_str(" AND EXISTS(SELECT 1 FROM json_each(notes.tags) WHERE value = ?)");
        binds.push(tag.to_owned());
    }
    if truthy(query.favorite.as_deref()) {
        where_sql.push_str(&format!(" AND {FAVORITE}"));
        binds.push(principal.user_id.clone());
    }
    if let Some(vis) = query.visibility {
        if !matches!(vis.as_str(), "private" | "shared") {
            return bad_request("可见性无效");
        }
        where_sql.push_str(" AND visibility = ?");
        binds.push(vis);
    }
    if let Some(id) = query.backlink {
        where_sql.push_str(&format!(" AND id != ? AND instr(content, ?) > 0 AND EXISTS(SELECT 1 FROM notes WHERE id = ? AND {VISIBLE})"));
        binds.extend([
            id.to_string(),
            format!("](/assist/notes/{id})"),
            id.to_string(),
            principal.user_id.clone(),
        ]);
    }

    let keyword = query.q.as_deref().map(str::trim).unwrap_or("");
    if !keyword.is_empty() {
        where_sql.push_str(" AND (title LIKE ? ESCAPE '\\' OR content LIKE ? ESCAPE '\\')");
        let pattern = format!("%{}%", escape_like(keyword));
        binds.push(pattern.clone());
        binds.push(pattern);
    }

    if truthy(query.mine.as_deref()) {
        where_sql.push_str(" AND owner_id = ?");
        binds.push(principal.user_id.clone());
    }

    let permission_filter = match query.permission.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => match NotePermission::parse(raw) {
            Some(p) => Some(p),
            None => return bad_request("permission 只能是 readonly / owner / all"),
        },
        _ => None,
    };
    if let Some(p) = permission_filter {
        where_sql.push_str(" AND permission = ?");
        binds.push(p.as_str().to_string());
    }

    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = query.offset.unwrap_or(0).max(0);

    let count_sql = format!("SELECT COUNT(*) FROM notes{}", where_sql);
    let mut count_q = sqlx::query_scalar::<_, i64>(&count_sql);
    for value in &binds {
        count_q = count_q.bind(value.as_str());
    }
    let total: i64 = match count_q.fetch_one(db.pool()).await {
        Ok(v) => v,
        Err(e) => return server_error(format!("统计笔记失败: {}", e)),
    };

    let list_sql = format!(
        "SELECT {LIST_COLUMNS}, {FAVORITE} AS favorite FROM notes{where_sql} ORDER BY updated_at DESC, id DESC LIMIT ? OFFSET ?"
    );
    let mut list_q = sqlx::query_as::<_, NoteRow>(&list_sql).bind(&principal.user_id);
    for value in &binds {
        list_q = list_q.bind(value.as_str());
    }
    list_q = list_q.bind(limit).bind(offset);

    let rows = match list_q.fetch_all(db.pool()).await {
        Ok(rows) => rows,
        Err(e) => return server_error(format!("读取笔记列表失败: {}", e)),
    };

    let tags = if offset == 0 && query.backlink.is_none() {
        match sqlx::query_scalar::<_, String>(&format!(
            "SELECT DISTINCT value FROM notes, json_each(notes.tags) WHERE {VISIBLE} ORDER BY value COLLATE NOCASE"
        )).bind(&principal.user_id).fetch_all(db.pool()).await {
            Ok(tags) => tags,
            Err(e) => return server_error(format!("读取标签失败: {e}")),
        }
    } else {
        vec![]
    };
    let notes: Vec<Value> = rows.iter().map(|row| list_json(row, &principal)).collect();
    Json(json!({
        "count": notes.len(),
        "total": total,
        "tags": tags,
        "personal": personal(&principal),
        "limit": limit,
        "offset": offset,
        "notes": notes,
        "permissions": NotePermission::options(),
    }))
    .into_response()
}

/// `GET /assist/api/notes/:id` —— 读取单篇（含正文）
async fn get_note(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
) -> Response {
    match fetch_note(&db, id, &principal).await {
        Ok(Some(row)) => {
            let mut value = list_json(&row, &principal);
            value["content"] = json!(row.content);
            Json(value).into_response()
        }
        Ok(None) => not_found("笔记不存在"),
        Err(e) => server_error(format!("读取笔记失败: {}", e)),
    }
}

/// `POST /assist/api/notes` —— 新建（创建者 = 当前主体）
async fn create_note(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Json(payload): Json<NotePayload>,
) -> Response {
    let content = payload.content.unwrap_or_default();
    if let Err(resp) = validate_content(&content) {
        return resp;
    }
    let title = normalize_title(payload.title.as_deref().unwrap_or(""), &content);

    let permission = match payload.permission.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => match NotePermission::parse(raw) {
            Some(p) => p,
            None => return bad_request("permission 只能是 readonly / owner / all"),
        },
        // 新建默认「仅创建者可编辑」：最不容易误伤别人
        _ => NotePermission::Owner,
    };

    let visibility = payload.visibility.as_deref().unwrap_or("shared");
    if !matches!(visibility, "shared" | "private") {
        return bad_request("可见性无效");
    }
    if visibility == "private" && !personal(&principal) {
        return forbidden("私有笔记需要个人账号");
    }
    let tags = match normalize_tags(payload.tags.unwrap_or_default()) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let now = now_ts();
    let owner = owner_display_name(&principal);
    match sqlx::query_as::<_, NoteRow>("INSERT INTO notes
        (title, content, owner_id, owner_name, updated_by, permission, created_at, updated_at, visibility, tags)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING *")
        .bind(title).bind(content).bind(&principal.user_id).bind(&owner).bind(&owner)
        .bind(permission.as_str()).bind(&now).bind(&now).bind(visibility).bind(tags)
        .fetch_one(db.pool()).await {
        Ok(row) => (StatusCode::CREATED, Json(detail_json(row, &principal))).into_response(),
        Err(e) => server_error(format!("新建笔记失败: {e}")),
    }
}

/// `PUT /assist/api/notes/:id` —— 修改标题/正文/权限（内容受编辑权限约束）
async fn update_note(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
    Json(payload): Json<NotePayload>,
) -> Response {
    let row = match fetch_note(&db, id, &principal).await {
        Ok(Some(row)) => row,
        Ok(None) => return not_found("笔记不存在"),
        Err(e) => return server_error(format!("读取笔记失败: {}", e)),
    };

    let current_permission = NotePermission::from_db(&row.permission);

    // 「不可编辑」锁的是**内容**（标题 + 正文）：连创建者也不能改，管理员除外。
    // 但只改权限（不碰内容）时仍然放行给创建者/管理员 —— 否则设成不可编辑后就永久锁死。
    let content_locked = !can_edit(&principal, &row.owner_id, current_permission);
    if content_locked && payload_touches_content(&payload, &row) {
        return forbidden(if current_permission == NotePermission::ReadOnly {
            "该笔记已设为「不可编辑」，只有管理员可以修改内容"
        } else {
            "只有创建者可以编辑该笔记"
        });
    }

    if payload.base_revision.is_some_and(|v| v != row.revision)
        || payload
            .base_updated_at
            .as_deref()
            .is_some_and(|v| !v.is_empty() && v != row.updated_at)
    {
        return conflict();
    }
    let visibility = payload.visibility.as_deref().unwrap_or(&row.visibility);
    if !matches!(visibility, "shared" | "private") {
        return bad_request("可见性无效");
    }
    if visibility != row.visibility && (row.owner_id != principal.user_id || !personal(&principal))
    {
        return forbidden("只有创建者本人可切换可见性");
    }
    let tags = match payload.tags {
        Some(tags) => match normalize_tags(tags) {
            Ok(t) => t,
            Err(e) => return e,
        },
        None => row.tags.clone(),
    };
    if content_locked && tags != row.tags {
        return forbidden("无权修改标签");
    }

    // 改权限只允许创建者/管理员；其他人即使能改正文也不能顺手改权限
    let mut permission = current_permission;
    if let Some(raw) = payload.permission.as_deref().map(str::trim) {
        if !raw.is_empty() {
            let Some(requested) = NotePermission::parse(raw) else {
                return bad_request("permission 只能是 readonly / owner / all");
            };
            if requested != current_permission {
                if !can_change_permission(&principal, &row.owner_id) {
                    return forbidden("只有创建者或管理员可以修改编辑权限");
                }
                permission = requested;
            }
        }
    }

    let content = payload.content.unwrap_or_else(|| row.content.clone());
    if let Err(resp) = validate_content(&content) {
        return resp;
    }
    let title = match payload.title.as_deref() {
        Some(raw) => normalize_title(raw, &content),
        None => row.title.clone(),
    };

    // 强制覆盖也只允许写入刚刚鉴权的版本。
    match sqlx::query_as::<_, NoteRow>(
        "UPDATE notes SET title = ?, content = ?, permission = ?,
        updated_by = ?, updated_at = ?, visibility = ?, tags = ?, revision = revision + 1
        WHERE id = ? AND revision = ? RETURNING *",
    )
    .bind(title)
    .bind(content)
    .bind(permission.as_str())
    .bind(owner_display_name(&principal))
    .bind(now_ts())
    .bind(visibility)
    .bind(tags)
    .bind(id)
    .bind(row.revision)
    .fetch_optional(db.pool())
    .await
    {
        Ok(Some(mut saved)) => {
            saved.favorite = row.favorite;
            Json(detail_json(saved, &principal)).into_response()
        }
        Ok(None) => conflict(),
        Err(e) => server_error(format!("保存笔记失败: {e}")),
    }
}

/// `DELETE /assist/api/notes/:id` —— 删除（创建者或管理员）
async fn delete_note(
    Extension(db): Extension<Arc<Database>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<i64>,
) -> Response {
    let row = match fetch_note(&db, id, &principal).await {
        Ok(Some(row)) => row,
        Ok(None) => return not_found("笔记不存在"),
        Err(e) => return server_error(format!("读取笔记失败: {}", e)),
    };

    if !can_delete(&principal, &row.owner_id) {
        return forbidden("只有创建者或管理员可以删除该笔记");
    }

    match sqlx::query("DELETE FROM notes WHERE id = ? AND revision = ?")
        .bind(id)
        .bind(row.revision)
        .execute(db.pool())
        .await
    {
        Ok(r) if r.rows_affected() == 0 => return conflict(),
        Err(e) => return server_error(format!("删除笔记失败: {e}")),
        _ => (),
    }

    tracing::info!(
        note_id = id,
        user = %principal.username,
        owner = %row.owner_name,
        "删除笔记"
    );

    Json(json!({"ok": true, "id": id})).into_response()
}

// ── 内部工具 ────────────────────────────────────────────

#[derive(Deserialize)]
struct FavoritePayload {
    favorite: bool,
}

async fn set_favorite(
    Extension(db): Extension<Arc<Database>>,
    Extension(p): Extension<Principal>,
    Path(id): Path<i64>,
    Json(body): Json<FavoritePayload>,
) -> Response {
    if !personal(&p) {
        return forbidden("收藏需要个人账号");
    }
    // 仅写个人偏好，不改变笔记版本、排序或最后编辑者。
    let sql = if body.favorite {
        format!("INSERT OR IGNORE INTO note_favorites(user_id, note_id) SELECT ?, id FROM notes WHERE id = ? AND {VISIBLE}")
    } else {
        format!("DELETE FROM note_favorites WHERE user_id = ? AND note_id IN (SELECT id FROM notes WHERE id = ? AND {VISIBLE})")
    };
    match sqlx::query(&sql)
        .bind(&p.user_id)
        .bind(id)
        .bind(&p.user_id)
        .execute(db.pool())
        .await
    {
        Ok(result) => {
            // 幂等操作可能没有改动行；只检查可见性，不读取整篇正文。
            if result.rows_affected() == 0 {
                match sqlx::query_scalar::<_, bool>(&format!(
                    "SELECT EXISTS(SELECT 1 FROM notes WHERE id = ? AND {VISIBLE})"
                ))
                .bind(id)
                .bind(&p.user_id)
                .fetch_one(db.pool())
                .await
                {
                    Ok(false) => return not_found("笔记不存在"),
                    Err(e) => return server_error(format!("检查笔记失败: {e}")),
                    Ok(true) => (),
                }
            }
            Json(json!({"favorite": body.favorite})).into_response()
        }
        Err(e) => server_error(format!("更新收藏失败: {e}")),
    }
}

async fn fetch_note(db: &Database, id: i64, p: &Principal) -> Result<Option<NoteRow>, sqlx::Error> {
    sqlx::query_as::<_, NoteRow>(&format!(
        "SELECT notes.*, {FAVORITE} AS favorite FROM notes WHERE id = ? AND {VISIBLE}"
    ))
    .bind(&p.user_id)
    .bind(id)
    .bind(&p.user_id)
    .fetch_optional(db.pool())
    .await
}

fn detail_json(row: NoteRow, p: &Principal) -> Value {
    let mut value = list_json(&row, p);
    value["content"] = Value::String(row.content);
    value
}

fn list_json(row: &NoteRow, principal: &Principal) -> Value {
    let permission = NotePermission::from_db(&row.permission);
    let mine = !row.owner_id.is_empty() && row.owner_id == principal.user_id;
    json!({
        "id": row.id,
        "title": row.title,
        "excerpt": row.content.chars().take(EXCERPT_CHARS as usize).collect::<String>(),
        "content_chars": row.content_chars.unwrap_or_else(|| row.content.chars().count() as i64),
        "revision": row.revision, "visibility": row.visibility, "favorite": row.favorite,
        "tags": serde_json::from_str::<Vec<String>>(&row.tags).unwrap_or_default(),
        "can_change_permission": can_change_permission(principal, &row.owner_id),
        "can_change_visibility": mine && personal(principal),
        "owner_name": row.owner_name,
        "updated_by": row.updated_by,
        "permission": permission.as_str(),
        "permission_label": permission.label(),
        "created_at": row.created_at,
        "updated_at": row.updated_at,
        "mine": mine,
        "can_edit": can_edit(principal, &row.owner_id, permission),
        "can_delete": can_delete(principal, &row.owner_id),
    })
}

/// 归属展示名：受信任子网这类免鉴权主体没有账号，单独给个名字
fn owner_display_name(principal: &Principal) -> String {
    if principal.user_id == "local" {
        return "局域网用户".to_string();
    }
    principal.username.clone()
}

/// 请求是否**真的**改了内容（标题/正文）。
///
/// 不能只看「字段有没有出现」：前端保存时会把整份 draft 发上来，
/// 创建者把「不可编辑」的笔记解锁时也会带上未变的标题 —— 若按「出现即修改」判定，
/// 解锁请求会被内容锁挡住（只有管理员改得动）。
fn payload_touches_content(payload: &NotePayload, row: &NoteRow) -> bool {
    let content_changed = payload
        .content
        .as_deref()
        .map(|c| c != row.content)
        .unwrap_or(false);
    let title_changed = payload
        .title
        .as_deref()
        .map(|raw| {
            let content = payload.content.as_deref().unwrap_or(&row.content);
            normalize_title(raw, content) != row.title
        })
        .unwrap_or(false);
    content_changed || title_changed
}

/// 标题：去空白后截断；空标题从正文首行推导（去掉 Markdown 标题井号），再不行用默认值
fn normalize_title(raw: &str, content: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        return truncate_chars(trimmed, MAX_TITLE_CHARS);
    }
    for line in content.lines() {
        let line = line.trim().trim_start_matches('#').trim();
        if !line.is_empty() {
            return truncate_chars(line, MAX_TITLE_CHARS);
        }
    }
    DEFAULT_TITLE.to_string()
}

/// 当前时间（RFC3339 + 毫秒）：毫秒精度是乐观并发的前提 ——
/// 秒级时间戳下「同一秒内两次保存」的 `base_updated_at` 会相等，冲突检测形同虚设。
fn now_ts() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn truncate_chars(raw: &str, max: usize) -> String {
    if raw.chars().count() <= max {
        raw.to_string()
    } else {
        raw.chars().take(max).collect()
    }
}

fn validate_content(content: &str) -> Result<(), Response> {
    if content.len() > MAX_CONTENT_BYTES {
        return Err(bad_request(&format!(
            "笔记正文超过上限（{} 字节）",
            MAX_CONTENT_BYTES
        )));
    }
    Ok(())
}

/// 查询串里的布尔开关（`1` / `true` / `yes` / `on`）
fn truthy(raw: Option<&str>) -> bool {
    matches!(
        raw.unwrap_or("").trim().to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// LIKE 通配符转义（配合 SQL 里的 `ESCAPE '\'`）
fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

// ── 响应工具 ────────────────────────────────────────────

fn bad_request(detail: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": detail}))).into_response()
}

fn forbidden(detail: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"detail": detail}))).into_response()
}

fn not_found(detail: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": detail}))).into_response()
}

fn server_error(detail: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"detail": detail})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(id: &str, role: Role) -> Principal {
        Principal {
            user_id: id.to_string(),
            username: id.to_string(),
            role,
            mcp: false,
            api: true,
            via: crate::auth::CredentialKind::Session,
            token_id: None,
        }
    }

    #[test]
    fn permission_parse_accepts_aliases_and_rejects_junk() {
        assert_eq!(
            NotePermission::parse("readonly"),
            Some(NotePermission::ReadOnly)
        );
        assert_eq!(
            NotePermission::parse("Read-Only"),
            Some(NotePermission::ReadOnly)
        );
        assert!(NotePermission::parse("随便改").is_none());
        assert_eq!(
            NotePermission::parse("creator"),
            Some(NotePermission::Owner)
        );
        assert_eq!(NotePermission::parse("everyone"), Some(NotePermission::All));
        assert_eq!(
            NotePermission::parse("不可编辑"),
            Some(NotePermission::ReadOnly)
        );
    }

    #[test]
    fn readonly_blocks_everyone_but_admin() {
        let owner = principal("u_a", Role::ViewOnly);
        let other = principal("u_b", Role::ViewUpload);
        let admin = principal("u_c", Role::Admin);

        assert!(!can_edit(&owner, "u_a", NotePermission::ReadOnly));
        assert!(!can_edit(&other, "u_a", NotePermission::ReadOnly));
        assert!(can_edit(&admin, "u_a", NotePermission::ReadOnly));
        // 锁死也允许创建者/管理员解锁，否则永久锁死
        assert!(can_change_permission(&owner, "u_a"));
        assert!(!can_change_permission(&other, "u_a"));
        assert!(can_change_permission(&admin, "u_a"));
    }

    #[test]
    fn owner_and_all_modes() {
        let owner = principal("u_a", Role::ViewOnly);
        let other = principal("u_b", Role::ViewOnly);
        let admin = principal("u_c", Role::Admin);

        assert!(can_edit(&owner, "u_a", NotePermission::Owner));
        assert!(!can_edit(&other, "u_a", NotePermission::Owner));
        assert!(can_edit(&admin, "u_a", NotePermission::Owner));

        assert!(can_edit(&other, "u_a", NotePermission::All));
        // 所有人可编辑 ≠ 所有人可删除
        assert!(!can_delete(&other, "u_a"));
        assert!(can_delete(&owner, "u_a"));
        assert!(can_delete(&admin, "u_a"));
    }

    #[test]
    fn title_falls_back_to_first_content_line() {
        assert_eq!(normalize_title("", ""), DEFAULT_TITLE);
        assert_eq!(normalize_title("  ", "## 第一章\n正文"), "第一章");
        assert_eq!(normalize_title(" 标题 ", "正文"), "标题");
        assert_eq!(
            truncate_chars(&"字".repeat(300), MAX_TITLE_CHARS)
                .chars()
                .count(),
            MAX_TITLE_CHARS
        );
    }

    #[test]
    fn unchanged_fields_do_not_count_as_content_edit() {
        let row = NoteRow {
            tags: "[]".into(),
            visibility: "shared".into(),
            revision: 1,
            favorite: false,
            content_chars: None,
            id: 1,
            title: "标题".to_string(),
            content: "正文".to_string(),
            owner_id: "u_a".to_string(),
            owner_name: "a".to_string(),
            updated_by: "a".to_string(),
            permission: "readonly".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        // 只改权限：把整份 draft 原样回传（标题/正文未变）不算改内容
        let payload = NotePayload {
            title: Some("标题".to_string()),
            content: Some("正文".to_string()),
            permission: Some("owner".to_string()),
            ..Default::default()
        };
        assert!(!payload_touches_content(&payload, &row));
        // 真的动了正文 / 标题才算
        let payload = NotePayload {
            content: Some("新正文".to_string()),
            ..Default::default()
        };
        assert!(payload_touches_content(&payload, &row));
        let payload = NotePayload {
            title: Some("新标题".to_string()),
            ..Default::default()
        };
        assert!(payload_touches_content(&payload, &row));
    }

    async fn request(
        db: &Arc<Database>,
        p: &Principal,
        method: &str,
        path: &str,
        body: Value,
    ) -> (u16, Value) {
        use axum::body::{to_bytes, Body};
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .method(method)
            .uri(format!("/assist/api/notes{path}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = router()
            .layer(Extension(db.clone()))
            .layer(Extension(p.clone()))
            .oneshot(req)
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn migration_and_private_scope_cover_search_tags_links_and_favorites() {
        let db = Arc::new(Database::new("sqlite::memory:").await.unwrap());
        sqlx::query("CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT, content TEXT,
            owner_id TEXT, owner_name TEXT, updated_by TEXT, permission TEXT, created_at TEXT, updated_at TEXT)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO notes VALUES(1,'旧笔记','旧正文','a','a','a','owner','','')")
            .execute(db.pool())
            .await
            .unwrap();
        db.init().await.unwrap();
        db.init().await.unwrap();
        let a = principal("a", Role::ViewOnly);
        let b = principal("b", Role::Admin);
        let (_, old) = request(&db, &b, "GET", "/1", Value::Null).await;
        assert_eq!(old["visibility"], "shared");
        assert_eq!(old["revision"], 1);
        let (status, note) = request(
            &db,
            &a,
            "POST",
            "",
            json!({"visibility":"private", "permission":"readonly",
            "content":"秘密 [旧笔记](/assist/notes/1)", "tags":[" #研究 ","研究"]}),
        )
        .await;
        assert_eq!(status, 201, "{note}");
        assert_eq!(note["tags"], json!(["研究"]));
        assert_eq!(note["can_edit"], false);
        assert_eq!(note["can_change_permission"], true);
        for method in ["GET", "PUT", "DELETE"] {
            assert_eq!(request(&db, &b, method, "/2", json!({})).await.0, 404);
        }
        for path in ["?q=秘密", "?tag=研究", "?backlink=1", "?visibility=private"] {
            let path = path
                .replace("秘密", "%E7%A7%98%E5%AF%86")
                .replace("研究", "%E7%A0%94%E7%A9%B6");
            for (p, count) in [(&a, 1), (&b, 0)] {
                let (s, list) = request(&db, p, "GET", &path, Value::Null).await;
                assert_eq!(s, 200, "{list}");
                assert_eq!(list["total"], count, "{path} {list}");
                if count == 0 {
                    assert_eq!(list["tags"], json!([]));
                }
            }
        }
        let fav = json!({"favorite":true});
        assert_eq!(
            request(&db, &b, "PUT", "/2/favorite", fav.clone()).await.0,
            404
        );
        assert_eq!(request(&db, &a, "PUT", "/1/favorite", fav).await.0, 200);
        for (p, count) in [(&a, 1), (&b, 0)] {
            let (_, list) = request(&db, p, "GET", "?favorite=1", Value::Null).await;
            assert_eq!(list["total"], count);
        }
        let (_, saved) = request(
            &db,
            &a,
            "PUT",
            "/2",
            json!({"base_revision":1, "permission":"owner"}),
        )
        .await;
        assert_eq!(saved["can_edit"], true);
        assert_eq!(saved["revision"], 2);
        let local = Principal::local(Role::Admin, true);
        assert_eq!(
            request(
                &db,
                &local,
                "POST",
                "",
                json!({"title":"私有", "visibility":"private"})
            )
            .await
            .0,
            403
        );
        assert_eq!(
            request(&db, &local, "PUT", "/1/favorite", json!({"favorite":true}))
                .await
                .0,
            403
        );
        assert_eq!(
            request(&db, &b, "PUT", "/1", json!({"visibility":"private"}))
                .await
                .0,
            403
        );
        request(
            &db,
            &a,
            "PUT",
            "/1",
            json!({"content":"[链接](/assist/notes/2)"}),
        )
        .await;
        assert_eq!(
            request(&db, &b, "GET", "?backlink=2", Value::Null).await.1["total"],
            0
        );
        assert_eq!(
            request(&db, &a, "GET", "?backlink=2", Value::Null).await.1["total"],
            1
        );
        request(&db, &a, "DELETE", "/1", Value::Null).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM note_favorites")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn document_mentions_respect_visibility_and_count_each_note_once() {
        let db = Arc::new(Database::new("sqlite::memory:").await.unwrap());
        db.init().await.unwrap();
        let a = principal("a", Role::ViewOnly);
        let b = principal("b", Role::Admin);
        for (visibility, content) in [
            ("shared", "见 OKB#12 和 OKB #12"),
            ("shared", "OKB#123"),
            ("private", "秘密 OKB #12"),
        ] {
            assert_eq!(
                request(
                    &db,
                    &a,
                    "POST",
                    "",
                    json!({"visibility":visibility, "content":content})
                )
                .await
                .0,
                201
            );
        }
        for (p, count) in [(&a, 2), (&b, 1)] {
            let (status, result) = request(&db, p, "GET", "/mentions/12", Value::Null).await;
            assert_eq!(status, 200);
            assert_eq!(result["notes"].as_array().unwrap().len(), count);
            assert_eq!(result.to_string().contains("秘密"), count == 2);
        }
    }

    #[tokio::test]
    async fn only_one_writer_can_save_a_revision() {
        let db = Arc::new(Database::new("sqlite::memory:").await.unwrap());
        db.init().await.unwrap();
        let a = principal("a", Role::ViewOnly);
        let b = principal("b", Role::ViewOnly);
        request(
            &db,
            &a,
            "POST",
            "",
            json!({"title":"共同编辑", "permission":"all"}),
        )
        .await;
        let (first, second) = tokio::join!(
            request(&db, &a, "PUT", "/1", json!({"base_revision":1,"title":"A"})),
            request(&db, &b, "PUT", "/1", json!({"base_revision":1,"title":"B"}))
        );
        assert!(
            matches!((first.0, second.0), (200, 409) | (409, 200)),
            "{first:?} {second:?}"
        );
    }

    #[test]
    fn like_escape_escapes_wildcards() {
        assert_eq!(escape_like("100%_a\\b"), "100\\%\\_a\\\\b");
    }
}
