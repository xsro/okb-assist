//! OKB-Assist 后端 — Rust 重实现。
//!
//! 基于 Axum + SQLx + Tokio。

use std::net::SocketAddr;
use std::sync::Arc;

use clap::Parser;
use axum::extract::ConnectInfo;
use axum::Extension;
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tower::ServiceBuilder;
use tower_http::{cors::CorsLayer, trace::{MakeSpan, OnResponse, TraceLayer}};

mod config_manager;
mod config;
mod database;
mod models;
mod paths;
mod settings;
mod utils;
mod services;
mod routers;
mod logger;
mod mcp_server;
mod static_files;
mod auth;
mod session;
mod users;

use config::Settings;
use config_manager::ConfigManager;
use database::Database;

/// 日志级别
#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

/// 命令行参数
#[derive(Parser, Debug)]
#[command(name = "okb_assist", about = "OKB-Assist 后端（Rust 版）")]
struct Args {
    /// 显示版本与编译信息并退出
    #[arg(long = "version", short = 'v')]
    version: bool,

    /// 监听地址
    #[arg(long, short = 'H', default_value = "0.0.0.0")]
    host: String,

    /// 监听端口
    #[arg(long, short = 'p', default_value = "5001", value_parser = clap::value_parser!(u16))]
    port: u16,

    /// 日志级别
    #[arg(long, short = 'l', value_enum, default_value = "info")]
    log_level: LogLevel,

    /// system.json 文件路径（config.json 路径由此文件中的 config_path 字段确定）
    #[arg(long, short = 's', default_value = "system.json")]
    system_path: String,

    /// 重置指定用户的密码后退出（忘记管理员密码时的兜底手段）
    #[arg(long = "reset-password", value_name = "USERNAME")]
    reset_password: Option<String>,

    /// 配合 --reset-password 使用的新密码（省略则从标准输入读取）
    #[arg(long = "new-password", value_name = "PASSWORD")]
    new_password: Option<String>,
}

fn print_version() {
    let build_time = env!("BUILD_TIME");
    let build_time_str = chrono::DateTime::from_timestamp(build_time.parse::<i64>().unwrap_or(0), 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "unknown".to_string());

    let git_commit = env!("GIT_COMMIT");
    let git_commit = if git_commit.is_empty() { "N/A".to_string() } else { git_commit.to_string() };

    println!("{}", format_version_info(build_time_str, git_commit));
}

fn format_version_info(build_time: String, git_commit: String) -> String {
    format!(
        "{} v{}\n\n  Build Time: {}\n  Build Profile: {}\n  Rust Compiler: {}\n  Build Target: {}\n  Git Commit: {}\n",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        build_time,
        env!("BUILD_PROFILE"),
        env!("RUSTC_VERSION"),
        env!("BUILD_HOST"),
        git_commit,
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    if args.version {
        print_version();
        return Ok(());
    }

    // 加载 system.json 并切换到工作目录
    let config_manager = Arc::new(ConfigManager::new(&args.system_path));
    let cwd = config_manager.cwd();
    std::env::set_current_dir(&cwd)
        .map_err(|e| anyhow::anyhow!("无法切换到工作目录 {}: {}", cwd, e))?;
    let abs_cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| cwd.clone());

    // 初始化双输出日志
    let level = args.log_level.as_str();
    let filter_str = format!("okb_assist={level},tower_http={level}");
    let system = config_manager.load_system_config();
    let log_path_raw = system
        .get("log_path")
        .and_then(|v| v.as_str())
        .unwrap_or("okb-log.jsonl")
        .to_string();
    let log_path = ConfigManager::substitute_path_variables(&log_path_raw, 0);
    let (_log_abs_path, _log_guard) = logger::init_dual_logging(&log_path, &filter_str);

    tracing::info!("工作目录: {}", abs_cwd);
    let settings = Arc::new(Settings::new(config_manager.clone()));
    settings::init_settings(settings.clone());

    // 用户 / 会话状态（用户持久化在 config.json 的 users 段，会话在内存）
    let user_store = Arc::new(users::UserStore::new(config_manager.clone()));
    // 首个管理员由前端初始化页创建（`POST /assist/api/auth/bootstrap`）。
    if !auth::is_initialized(&user_store) {
        tracing::warn!("系统尚未初始化：请在 /assist/login 初始化页创建第一个管理员账号");
    }
    // CLI 兜底：重置密码后退出（不启动服务）
    if let Some(username) = args.reset_password.clone() {
        let password = match args.new_password.clone() {
            Some(p) if !p.is_empty() => p,
            _ => {
                println!(
                    "请输入 {} 的新密码（至少 {} 位，输入可见）：",
                    username,
                    users::MIN_PASSWORD_LEN
                );
                let mut buf = String::new();
                std::io::stdin().read_line(&mut buf)?;
                buf.trim().to_string()
            }
        };
        match user_store.find_by_username(&username) {
            Some(user) => match user_store.set_password(&user.id, &password) {
                Ok(_) => {
                    println!(
                        "已重置用户 {} 的密码（历史会话在服务重启后清空）",
                        user.username
                    );
                    return Ok(());
                }
                Err(e) => {
                    eprintln!("重置失败：{}", e);
                    std::process::exit(1);
                }
            },
            None => {
                eprintln!("用户不存在：{}", username);
                std::process::exit(1);
            }
        }
    }

    let session_ttl = user_store.section().session_ttl_hours;
    let session_store = Arc::new(session::SessionStore::new(session_ttl));
    tracing::info!(
        users = user_store.user_count(),
        initialized = auth::is_initialized(&user_store),
        session_ttl_hours = session_store.ttl_hours(),
        "用户体系就绪"
    );

    // 初始化数据库
    let db = Database::new(&settings.database_url()).await?;
    db.init().await?;
    services::metadata::backfill_cache(db.pool(), &settings).await?;
    tracing::info!("数据库初始化完成: {}", settings.database_url());
    let db_arc = Arc::new(db);

    // 启动引导：恢复运行时 sidecar（上次失败原因）+ 后台全量同步文件事实。
    // 文献状态不再存数据库，全靠这三列 size + fs_synced_at，因此启动时兜一次：
    // 修复带外文件改动、崩溃遗留、迁移后偏差。不阻塞启动。
    crate::services::file_state::load_all(&settings);
    {
        let db = db_arc.clone();
        let settings = settings.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let ids: Vec<(i64,)> = sqlx::query_as("SELECT id FROM documents")
                .fetch_all(db.pool())
                .await
                .unwrap_or_default();
            let total = ids.len();
            for (id,) in &ids {
                crate::routers::documents::sync_doc_file_sizes(&db, &settings, *id).await;
            }
            tracing::info!(
                "启动同步：{} 条文档的文件事实已同步，耗时 {:?}",
                total,
                started.elapsed()
            );
        });
    }

    // 构建应用
    let app = create_app(
        db_arc.clone(),
        config_manager.clone(),
        settings.clone(),
        user_store,
        session_store,
    );

    let addr = format!("{}:{}", args.host, args.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("OKB-Assist (Rust) listening on http://{}", addr);
    // 注入 TCP 对端地址，供 extract_client_ip 在直连环境下取真实客户端 IP。
    axum::serve::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

fn create_app(
    db: Arc<Database>,
    config_manager: Arc<ConfigManager>,
    settings: Arc<Settings>,
    user_store: Arc<users::UserStore>,
    session_store: Arc<session::SessionStore>,
) -> axum::Router<()> {
    let cors = CorsLayer::new()
        .allow_origin([
            "http://localhost:5173".parse().unwrap(),
            "http://localhost:5001".parse().unwrap(),
        ])
        .allow_credentials(true)
        .allow_methods([
            http::Method::GET,
            http::Method::POST,
            http::Method::PUT,
            http::Method::DELETE,
            http::Method::PATCH,
            http::Method::OPTIONS,
        ])
        .allow_headers([
            http::header::CONTENT_TYPE,
            http::header::AUTHORIZATION,
            http::HeaderName::from_static("x-token"),
        ]);

    let middleware = ServiceBuilder::new()
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(IpMakeSpan)
                .on_response(ResponseLog),
        )
        .layer(cors)
        .layer(Extension(config_manager.clone()))
        .layer(Extension(settings.clone()))
        .layer(Extension(db.clone()))
        .layer(Extension(user_store))
        .layer(Extension(session_store))
        .layer(middleware::from_fn(error_log_middleware))
        // MCP 的「请求开始」放在 token_middleware 外侧；API 的那一条由
        // token_middleware 在鉴权结论确定后自己记录（见 `log_api_request_start`），
        // 否则拿不到「访问者是谁」，只能记到「有人在调」。
        .layer(middleware::from_fn(request_start_log_middleware))
        .layer(middleware::from_fn(token_middleware));

    let app = axum::Router::new()
        .merge(routers::documents::router())
        .merge(routers::pipeline::router())
        .merge(routers::admin::router())
        .merge(routers::config::router())
        .merge(routers::chat::router())
        .merge(routers::notes::router())
        .merge(routers::openapi::router())
        .merge(routers::auth::router())
        .merge(routers::users::router())
        .merge(routers::drive::router().layer(axum::extract::DefaultBodyLimit::max(
            routers::drive::body_limit_bytes(&config_manager),
        )))
        .route("/assist/mcp/stream", post(mcp_server::mcp_stream_handler).options(mcp_server::mcp_options_handler))
        .route("/assist/file/:filename", get(serve_file_alias))
        .route("/", get(root_redirect))
        .nest_service("/assist/uploads", tower_http::services::ServeDir::new(settings.uploads_folder()));

    // 静态目录挂载（system.json 的 static_dirs）：只注册 GET（axum 自动兼容 HEAD），
    // 必须在 `.layer(middleware)` 之前注册，才能拿到 Extension 里的配置/用户/会话。
    let mut app = app;
    for mount in static_files::load_mounts(&settings) {
        for pattern in static_files::route_patterns(&mount.path) {
            app = app.route(&pattern, get(static_files::serve_mount));
        }
        tracing::info!(
            path = %mount.path,
            dir = %mount.dir,
            try_index = mount.try_index,
            index = %mount.index,
            list_dir = mount.list_dir,
            auth = mount.auth,
            "静态目录挂载已启用"
        );
    }

    let app = app.layer(middleware);

    // SPA fallback
    app.fallback(spa_fallback)
}

/// 根路由重定向到 /assist
async fn root_redirect() -> impl IntoResponse {
    (
        http::StatusCode::FOUND,
        [(http::header::LOCATION, "/assist")],
    )
}

/// 通过文件别名提供 PDF（无需 token，URL 不可猜测）
async fn serve_file_alias(
    axum::extract::Path(filename): axum::extract::Path<String>,
    axum::Extension(db): axum::Extension<Arc<Database>>,
    axum::Extension(settings): axum::Extension<Arc<Settings>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    use crate::routers::documents::{get_doc_by_alias, serve_pdf_file, extract_doc_id_from_alias};

    let doc_id = match get_doc_by_alias(&filename) {
        Some(id) => id,
        None => {
            // 别名已过期 — 尝试从文件名中提取 doc_id，返回详情页链接
            if let Some(extracted_id) = extract_doc_id_from_alias(&filename) {
                return axum::Json(serde_json::json!({
                    "detail": "链接已过期，请重新获取",
                    "redirect_url": format!("/assist/detail/{}", extracted_id)
                })).into_response();
            }
            return axum::Json(serde_json::json!({"detail": "文件不存在或链接已过期"})).into_response();
        }
    };

    // 列清单必须覆盖 `Document` 的全部字段（含 pdf_size/md_size/zip_size），
    // 否则 `FromRow` 会因缺列报错，导致所有别名链接都返回“文件不存在”。
    let doc = match crate::routers::documents::fetch_doc(&db, doc_id).await {
        Ok(Some(d)) => d,
        Ok(None) => return axum::Json(serde_json::json!({"detail": "文件不存在"})).into_response(),
        Err(e) => {
            tracing::warn!(doc_id, error = %e, "按别名读取文档失败");
            return axum::Json(serde_json::json!({"detail": "文件不存在"})).into_response();
        }
    };

    let pdf_path = crate::paths::get_pdf_path(&settings, doc.id);
    serve_pdf_file(&pdf_path, &headers).await
}

/// 错误日志中间件：当响应状态码为 4xx/5xx 时，在控制台打印错误详情。
async fn error_log_middleware(req: axum::extract::Request, next: Next) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let client_ip = extract_client_ip(&req);

    let response = next.run(req).await;

    let status = response.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return response;
    }

    // 读取响应体以提取错误详情（错误响应通常为 JSON `{"detail": ...}`）
    let (parts, body) = response.into_parts();
    let body_bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap_or_default();
    let body_text = String::from_utf8_lossy(&body_bytes).to_string();
    let detail = serde_json::from_str::<serde_json::Value>(&body_text)
        .ok()
        .and_then(|v| v.get("detail").and_then(|d| d.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| format!("(非 JSON 响应，{} 字节)", body_bytes.len()));

    if status.is_server_error() {
        tracing::error!(
            client_ip = %client_ip,
            method = %method,
            uri = %uri,
            status = %status.as_u16(),
            detail = %detail,
            "API 请求失败"
        );
    } else {
        tracing::warn!(
            client_ip = %client_ip,
            method = %method,
            uri = %uri,
            status = %status.as_u16(),
            detail = %detail,
            "API 请求返回错误"
        );
    }

    axum::response::Response::from_parts(parts, axum::body::Body::from(body_bytes))
}

/// 请求开始日志中间件（MCP）：每次 `/assist/mcp*` 调用开始时打一条 info 日志。
///
/// 位于 `TraceLayer` 的 span 内部，因此 JSONL 里这条记录会带上 `IpMakeSpan` 采集的
/// 客户端 IP / User-Agent / Referer 等字段；查询串中的凭证类参数（`token`、`password` 等）
/// 会被 `sanitize_query` 脱敏，避免令牌落进日志文件。
///
/// **API（`/assist/api/*`）的「请求开始」不在这里记**：那一条由 [`token_middleware`]
/// 在鉴权结论确定之后调用 [`log_api_request_start`] 记录，所以能带上访问者
/// （`user` / `user_id` / `role` / `via` / `auth`）。放在外侧的话鉴权还没跑，
/// 只能记到「有人在调」，记不到「谁在调」。
///
/// MCP 的鉴权发生在处理器内部（`mcp_server::mcp_stream_handler` 里另有带 `user` 的
/// 「MCP request authorized」日志），因此这里仍保留「调用开始」这一条。
async fn request_start_log_middleware(req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path();

    if path.starts_with("/assist/mcp") {
        let method = req.method().clone();
        let client_ip = extract_client_ip(&req);
        let query = sanitize_query(req.uri().query());
        tracing::info!(
            kind = "mcp",
            client_ip = %client_ip,
            method = %method,
            path = %path,
            query = %query,
            "请求开始"
        );
    }

    next.run(req).await
}

/// API 请求的「请求开始」日志（由 [`token_middleware`] 在鉴权结论确定后调用一次）。
///
/// - `caller`：鉴权得出的主体；公开端点 / 访客 / 未授权的请求为 `None`（日志里写 `-`）；
/// - `auth`：鉴权结论（`authorized` / `public` / `guest` / `trusted_subnet` / `image` /
///   `mcp_only_token` / `unauthorized` / `not_initialized` …），用来区分「谁在调」与「为什么被拒」。
fn log_api_request_start(
    req: &axum::extract::Request,
    caller: Option<&auth::Principal>,
    auth: &str,
) {
    // 未认证请求在日志里的占位值（保持字段齐全，便于 grep / 过滤）
    const ANON: &str = "-";
    let (user, user_id, role, via) = match caller {
        Some(p) => (
            p.username.as_str(),
            p.user_id.as_str(),
            p.role.as_str(),
            p.via.as_str(),
        ),
        None => (ANON, ANON, ANON, ANON),
    };
    tracing::info!(
        kind = "api",
        client_ip = %extract_client_ip(req),
        method = %req.method(),
        path = %req.uri().path(),
        query = %sanitize_query(req.uri().query()),
        user = %user,
        user_id = %user_id,
        role = %role,
        via = %via,
        auth = %auth,
        "请求开始"
    );
}

/// 把访问者身份记录到**当前请求 span**（`IpMakeSpan` 里预留的 Empty 字段）。
///
/// 这样该请求内后续产生的任何日志（含 `error_log_middleware` 的 warn/error、
/// 业务处理器的 info）在 JSONL 的 `span` / `spans` 里都会带上
/// `user` / `user_id` / `role` / `via`，不需要逐条手动传。
pub(crate) fn record_span_identity(principal: &auth::Principal) {
    let span = tracing::Span::current();
    // 未进入任何 span（单测 / CLI 路径）时 record 是空操作
    if span.is_disabled() {
        return;
    }
    span.record("user", tracing::field::display(&principal.username));
    span.record("user_id", tracing::field::display(&principal.user_id));
    span.record("role", tracing::field::display(principal.role.as_str()));
    span.record("via", tracing::field::display(principal.via.as_str()));
}

/// 日志用的 URI 脱敏：路径原样保留，查询串交给 `sanitize_query`。
fn redact_uri(uri: &axum::http::Uri) -> String {
    let query = sanitize_query(uri.query());
    if query.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), query)
    }
}

/// 日志用的查询串脱敏：把 `token` / `key` / `password` 之类的值替换成 `***`。
fn sanitize_query(query: Option<&str>) -> String {
    const SENSITIVE_KEYS: &[&str] = &[
        "token",
        "key",
        "password",
        "old_password",
        "new_password",
        "secret",
        "api_key",
    ];

    let Some(query) = query else {
        return String::new();
    };

    query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _))
                if SENSITIVE_KEYS
                    .iter()
                    .any(|s| name.eq_ignore_ascii_case(s)) =>
            {
                format!("{}***", name)
            }
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// 无需凭证即可访问的认证端点（`/assist/api/auth/*`）
const PUBLIC_AUTH_PATHS: &[&str] = &[
    "/assist/api/auth/status",
    "/assist/api/auth/login",
    "/assist/api/auth/register",
    "/assist/api/auth/bootstrap",
];

/// 系统尚未初始化（还没有任何管理员）时唯一允许访问的端点
const UNINITIALIZED_ALLOWED_PATHS: &[&str] = &[
    "/assist/api/auth/status",
    "/assist/api/auth/bootstrap",
];

/// MCP 专属令牌（`okb_...` 且权限为 `MCP`）允许访问的**只读** API 前缀。
///
/// 语义：MCP 令牌本来只能在 `/assist/mcp/stream` 上工作；但「取全文 / 批注 / 统计」这类
/// 只读操作如果必须再签一个 API 令牌，会让 agent 侧配置变复杂。这里放行 GET/HEAD 的
/// 只读端点，写操作（POST/PUT/PATCH/DELETE）仍然一律拒绝。
const MCP_READONLY_PREFIXES: &[&str] = &[
    // 列表/详情/markdown/toc/chunks/search-info/grep-search/doc-types
    "/assist/api/documents",
    // 批量与导出
    "/assist/api/markdown/",
    // 分面统计
    "/assist/api/stats/",
];

/// 白名单里的「读语义 POST」端点（批量读取参数太长时用 POST 传 ids）。
const MCP_READONLY_POST_PATHS: &[&str] = &["/assist/api/markdown/batch"];

/// 判断请求是否属于「MCP 令牌可读」的只读端点。
fn is_mcp_readonly(method: &http::Method, path: &str) -> bool {
    let normalized = path.trim_end_matches('/');
    if method == http::Method::POST {
        return MCP_READONLY_POST_PATHS.contains(&normalized);
    }
    if !(method == http::Method::GET || method == http::Method::HEAD) {
        return false;
    }
    MCP_READONLY_PREFIXES.iter().any(|p| path.starts_with(p))
}

/// 鉴权中间件（仅保护 `/assist/api/*`）。
///
/// 判定顺序：
/// 1. `/image/` 图片 URL 放行（免 token，注入 `ViewOnly` 角色）；
/// 2. **未初始化门禁**：还没有 active admin 时，除 `status` / `bootstrap`
///    外一律 401（避免新装实例裸奔）；
/// 3. 公开的认证端点（`status` / `login` / `register` / `bootstrap`）放行；
/// 4. 受信任子网：仅在 `system.json` 的 `trusted_subnet_enabled = true` 时生效，
///    注入「本地用户」主体（角色取 `trusted_subnet_role`，默认 admin）；
/// 5. 凭证解析（`auth::resolve_principal`）：服务端会话 `sess_...` → 用户 API token；
/// 6. 未命中 → 401。
///
/// 命中后向 request extensions 注入三样东西：
/// - `auth::Principal`：用户身份（新代码用它取 `user_id` / `username` / `mcp`）；
/// - `auth::Role`：供既有 `Extension<Role>` 处理器使用；
/// - `auth::OwnerKey`：会话历史的归属标识（`u:<user_id>`，免鉴权为 `local`）。
///
/// 每条分支都在返回前调用 [`log_api_request_start`] 记一条带访问者的「请求开始」日志
/// （命中凭证时还会 `record_span_identity`，让该请求的后续日志都带上 user），
/// 因此这条日志**位置在 token_middleware 内部**、但时间点仍是请求开始。
async fn token_middleware(mut req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path().to_string();

    // 仅保护 API 路径（MCP 的「请求开始」由 request_start_log_middleware 记）
    if !path.starts_with("/assist/api/") {
        return next.run(req).await;
    }

    // 会话归属：默认按免鉴权处理，拿到有效凭证后再覆盖为用户维度。
    req.extensions_mut().insert(auth::OwnerKey::local());

    // 图片 URL 放行（免 token，但注入 ViewOnly 角色以便后续处理）
    if path.contains("/image/") {
        req.extensions_mut().insert(auth::Role::ViewOnly);
        log_api_request_start(&req, None, "image");
        return next.run(req).await;
    }

    let normalized = path.trim_end_matches('/').to_string();

    let settings = req.extensions().get::<Arc<Settings>>().cloned();
    let user_store = req.extensions().get::<Arc<users::UserStore>>().cloned();
    let sessions = req.extensions().get::<Arc<session::SessionStore>>().cloned();

    let (Some(settings), Some(user_store), Some(sessions)) = (settings, user_store, sessions) else {
        // 状态未注入（理论上不会发生）：退化为放行
        log_api_request_start(&req, None, "no_state");
        return next.run(req).await;
    };

    // 未初始化门禁：只放行 status / bootstrap
    if !auth::is_initialized(&user_store) {
        if UNINITIALIZED_ALLOWED_PATHS.contains(&normalized.as_str()) {
            log_api_request_start(&req, None, "not_initialized");
            return next.run(req).await;
        }
        log_api_request_start(&req, None, "not_initialized_denied");
        return (
            http::StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({
                "detail": "系统尚未初始化：请先创建管理员账号",
                "code": "not_initialized",
            })),
        )
            .into_response();
    }

    // 公开的认证端点
    if PUBLIC_AUTH_PATHS.contains(&normalized.as_str()) {
        log_api_request_start(&req, None, "public");
        return next.run(req).await;
    }

    // 访客公开详情：仅在 `system.json` 的 `public_detail_enabled = true` 时放行，
    // 且只放行单篇公开详情端点（数据面已收窄为书目元数据 + 摘要）。
    // 匿名主体注入 `ViewOnly` 角色，其余文档接口仍需凭证。
    if settings.public_detail_enabled()
        && path.starts_with(routers::documents::PUBLIC_DETAIL_PREFIX)
    {
        req.extensions_mut().insert(auth::Role::ViewOnly);
        log_api_request_start(&req, None, "guest");
        return next.run(req).await;
    }

    // 受信任子网（默认关闭；即使配置了网段也需显式开启）
    if settings.trusted_subnet_enabled() {
        let subnets = settings.trusted_subnets();
        let client_ip = extract_client_ip(&req);
        if !subnets.is_empty() && crate::utils::ip_matches_subnets(&client_ip, &subnets) {
            let role = settings.trusted_subnet_role();
            tracing::debug!(client_ip = %client_ip, role = %role.as_str(), "受信任子网免鉴权");
            let principal = auth::Principal::local(role.clone(), true);
            record_span_identity(&principal);
            log_api_request_start(&req, Some(&principal), "trusted_subnet");
            req.extensions_mut().insert(auth::OwnerKey::local());
            req.extensions_mut().insert(role);
            req.extensions_mut().insert(principal);
            return next.run(req).await;
        }
    }

    // 凭证：会话 token → 用户 API token
    if let Some(token) = auth::extract_token(&req) {
        if let Some(principal) = auth::resolve_principal(&token, &user_store, &sessions) {
            // 作用域互斥：MCP 专属令牌不能**写** `/assist/api/*`；
            // 但只读端点（取全文 / TOC / 统计 / 分面）放行，避免 agent 侧再配一个 API 令牌。
            if !principal.api && !is_mcp_readonly(req.method(), &path) {
                log_api_request_start(&req, Some(&principal), "mcp_only_token");
                return (
                    http::StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({
                        "detail": "该令牌仅用于 MCP，不能访问此 API；只读端点（GET /assist/api/documents*、/assist/api/markdown/*、/assist/api/stats/*）除外",
                        "code": "mcp_only_token",
                    })),
                )
                    .into_response();
            }
            let owner = principal.owner_key();
            let role = principal.role.clone();
            record_span_identity(&principal);
            log_api_request_start(&req, Some(&principal), "authorized");
            req.extensions_mut().insert(owner);
            req.extensions_mut().insert(role);
            req.extensions_mut().insert(principal);
            return next.run(req).await;
        }
    }

    log_api_request_start(&req, None, "unauthorized");
    (
        http::StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({"detail": "未授权：无效或缺失的 token"})),
    )
        .into_response()
}

/// SPA fallback：命中 frontend/dist 真实文件则返回文件，否则返回 index.html。
///
/// - api/、mcp/、uploads/、file/ 前缀应由其他路由处理，未命中则 404；
/// - 命中真实文件时按扩展名返回 MIME 与缓存策略；
/// - 其余客户端路由回退到 index.html。
async fn spa_fallback(uri: axum::http::Uri) -> Response {
    let ui_rel = crate::settings::get_settings().ui_path();
    let cwd = crate::settings::get_settings().cwd();
    let dist_dir = std::path::PathBuf::from(&cwd).join(&ui_rel);
    let index = dist_dir.join("index.html");

    let path = uri.path();
    let full_path = match path.strip_prefix("/assist") {
        Some(rest) => rest.trim_start_matches('/'),
        None => {
            // 仅处理 /assist 前缀的 SPA 路径，其余 404
            return (
                http::StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({"detail": "Not Found"})),
            )
                .into_response();
        }
    };

    // 这些前缀应由其他路由处理，未命中则 404
    for prefix in ["api/", "mcp/", "uploads/", "file/"] {
        if full_path.starts_with(prefix) {
            return (
                http::StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({"detail": "Not Found"})),
            )
                .into_response();
        }
    }

    // 命中真实文件（防路径穿越）
    if !full_path.is_empty() {
        if let Some(file) = resolve_frontend_file(&dist_dir, full_path) {
            if let Ok(bytes) = std::fs::read(&file) {
                return (
                    http::StatusCode::OK,
                    [
                        (http::header::CONTENT_TYPE, mime_for_path(&file)),
                        (http::header::CACHE_CONTROL, cache_control_for(&file)),
                    ],
                    bytes,
                )
                    .into_response();
            }
        }
    }

    // 返回 index.html
    if index.exists() {
        (
            http::StatusCode::OK,
            [
                (http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (http::header::CACHE_CONTROL, "no-cache, must-revalidate"),
            ],
            std::fs::read(&index).unwrap_or_default(),
        )
            .into_response()
    } else {
        (
            http::StatusCode::OK,
            [(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"Frontend not built. Run: cd frontend && pnpm run build".to_vec(),
        )
            .into_response()
    }
}

/// 在 frontend/dist 内解析请求路径（防路径穿越）。
fn resolve_frontend_file(dist_dir: &std::path::Path, path: &str) -> Option<std::path::PathBuf> {
    let normalized = path.trim_start_matches('/');
    let candidate = dist_dir.join(normalized);
    let candidate = candidate.canonicalize().ok()?;
    let dist_canon = dist_dir.canonicalize().ok()?;
    if candidate.starts_with(&dist_canon) && candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

/// 根据扩展名返回 MIME 类型（静态目录挂载复用）。
pub(crate) fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "eot" => "application/vnd.ms-fontobject",
        "txt" => "text/plain; charset=utf-8",
        // Markdown 以文本返回：`static_dirs` 直接打开 .md 时浏览器按文本显示，
        // 而不是弹下载（docsify 文档站也依赖它按文本取回页面内容）。
        "md" | "markdown" => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 从请求中提取真实客户端 IP（基于 TCP 连接，不可伪造）。
///
/// 优先使用 `ConnectInfo` 获取 TCP 对端地址；若不可用（如测试环境），
/// 回退到 `X-Forwarded-For` 头部。
pub(crate) fn extract_client_ip<B>(req: &axum::extract::Request<B>) -> String {
    // 代理环境优先使用 X-Forwarded-For（由 nginx 等反代写入真实客户端 IP）
    if let Some(xff) = req.headers().get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
    {
        let ip = xff.split(',').next().unwrap_or("").trim();
        if !ip.is_empty() {
            return ip.to_string();
        }
    }
    // 回退到 TCP 对端地址（直连环境，无 X-Forwarded-For 时）
    if let Some(connect_info) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        return connect_info.0.ip().to_string();
    }
    "unknown".to_string()
}

/// 自定义 MakeSpan：在每个请求的 span 中包含真实客户端 IP 和请求头信息。
#[derive(Clone, Default)]
struct IpMakeSpan;

impl<B> MakeSpan<B> for IpMakeSpan {
    fn make_span(&mut self, req: &axum::extract::Request<B>) -> tracing::Span {
        let client_ip = extract_client_ip(req);
        let user_agent = req
            .headers()
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let referer = req
            .headers()
            .get("referer")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let content_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let x_forwarded_for = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let x_real_ip = req
            .headers()
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let origin = req
            .headers()
            .get("origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        tracing::span!(
            tracing::Level::INFO,
            "request",
            client_ip = %client_ip,
            method = %req.method(),
            uri = %redact_uri(req.uri()),
            user_agent = %user_agent,
            referer = %referer,
            content_type = %content_type,
            x_forwarded_for = %x_forwarded_for,
            x_real_ip = %x_real_ip,
            origin = %origin,
            // 以下字段由 token_middleware（`record_span_identity`）在鉴权后补填，
            // 供该请求内的全部后续日志（如 error_log_middleware 的 warn/error）带上访问者。
            user = tracing::field::Empty,
            user_id = tracing::field::Empty,
            role = tracing::field::Empty,
            via = tracing::field::Empty,
            // 以下字段由 OnResponse 回调填充
            status = tracing::field::Empty,
            resp_content_type = tracing::field::Empty,
            resp_content_length = tracing::field::Empty,
        )
    }
}

/// 自定义 OnResponse：记录响应状态码和响应头到 span。
#[derive(Clone, Default)]
struct ResponseLog;

impl<B> OnResponse<B> for ResponseLog {
    fn on_response(
        self,
        response: &http::Response<B>,
        _latency: std::time::Duration,
        span: &tracing::Span,
    ) {
        let status = response.status();
        let resp_content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_content_length = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        span.record("status", &tracing::field::display(status.as_u16()));
        span.record("resp_content_type", &tracing::field::display(resp_content_type));
        span.record("resp_content_length", &tracing::field::display(resp_content_length));
    }
}

/// 静态资源的缓存策略（静态目录挂载复用）。
pub(crate) fn cache_control_for(path: &std::path::Path) -> &'static str {
    let basename = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    // 安装元数据与 Service Worker 不带内容哈希，部署后必须重新验证。
    if matches!(basename, "index.html" | "sw.js") || ext == "webmanifest" || ext.is_empty() {
        return "no-cache, must-revalidate";
    }
    match ext.as_str() {
        "js" | "css" | "png" | "jpg" | "jpeg" | "gif" | "svg" | "ico" | "woff"
        | "woff2" | "ttf" | "eot" | "map" | "webp" | "avif" => {
            "public, max-age=31536000, immutable"
        }
        _ => "public, max-age=86400",
    }
}
#[cfg(test)]
mod mcp_readonly_tests {
    use super::*;

    #[test]
    fn mcp_token_readonly_rules() {
        // 读：允许
        assert!(is_mcp_readonly(&http::Method::GET, "/assist/api/documents/96/markdown"));
        assert!(is_mcp_readonly(&http::Method::HEAD, "/assist/api/documents"));
        assert!(is_mcp_readonly(&http::Method::GET, "/assist/api/stats/facets"));
        assert!(is_mcp_readonly(&http::Method::GET, "/assist/api/markdown/export"));
        // 批量读取：GET 与 POST 都允许（POST 参数放 body）
        assert!(is_mcp_readonly(&http::Method::GET, "/assist/api/markdown/batch"));
        assert!(is_mcp_readonly(&http::Method::POST, "/assist/api/markdown/batch/"));
        // 写：拒绝
        assert!(!is_mcp_readonly(&http::Method::PUT, "/assist/api/documents/96/markdown"));
        assert!(!is_mcp_readonly(&http::Method::POST, "/assist/api/documents/upload"));
        assert!(!is_mcp_readonly(&http::Method::DELETE, "/assist/api/documents/96"));
        assert!(!is_mcp_readonly(&http::Method::POST, "/assist/api/documents/96/rehash"));
    }
}
