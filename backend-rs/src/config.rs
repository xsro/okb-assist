//! 配置桥接层 — 从 ConfigManager 动态读取配置属性。
//!
//! 使用 axum Extension 注入，支持运行时配置热更新。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use crate::auth::Role;
use crate::config_manager::ConfigManager;
use crate::services::llm::{ExtractOptions, LlmClient, Protocol};

/// MinerU 配置项（V1 API）
///
/// - `tier`: 解析档位，可选 "flash" / "basic" / "standard" / "advanced"
/// - 本地和官方云均使用相同的 V1 API 端点
/// - `enabled`: 是否启用此配置（false 表示跳过，默认 true）
/// - `page_chunk`: 分片解析的每片页数（0 = 不分片），默认 100
#[derive(Debug, Clone)]
pub struct MinerUConfig {
    pub url: String,
    pub token: String,
    pub name: String,
    pub mineru_type: String,
    pub tier: String,
    /// 单个解析任务超时（秒）。分片解析时**每片各自计一份超时**。
    pub task_timeout: u64,
    pub max_tasks: usize,
    /// 分片解析每片页数：官方精准解析 API 单文件最多 200 页，超过这个页数时
    /// 按 `page_chunk` 页切片逐片提交，最后合并 Markdown 与图片。
    /// `0` = 不分片（整份 PDF 一次提交）。
    pub page_chunk: usize,
    /// 解析结果包（ZIP）下载的「停滞超时」（秒）：多少秒没有任何字节进账才算失败，
    /// `0` = 不限。默认 120。**不是整包总超时**，慢链路会一直等到下完为止。
    pub download_timeout: u64,
    /// 解析结果包下载失败的重试次数（0 = 不重试），默认 3；重试会自动断点续传。
    pub download_retries: u64,
}

/// 单个模型端点配置（协议 + 地址 + 凭据 + 模型名）。
///
/// 同时用于三类场景：
/// - `llm.models`（LLM 模型池，用于「问答」tab 与抽取的回退来源）
/// - `llm_extract`（信息补全 / 元数据抽取专用模型）
/// - 各向量库的 `embedding` 段（向量化，与 LLM 完全独立）
#[derive(Debug, Clone)]
pub struct ModelEndpoint {
    /// 展示名（仅 `llm.models` 中的项使用，其余场景为空）
    pub name: String,
    /// "ollama"（原生）或 "openai"
    pub protocol: String,
    pub url: String,
    pub key: String,
    pub model: String,
    /// 工具调用方式："" / "auto" / "native" / "prompt"（仅 `llm.models` 中的项使用）
    pub tool_mode: String,
}

impl Default for ModelEndpoint {
    fn default() -> Self {
        Self {
            name: String::new(),
            protocol: "ollama".to_string(),
            url: "http://127.0.0.1:11434".to_string(),
            key: String::new(),
            model: "qwen3.5:9b".to_string(),
            tool_mode: String::new(),
        }
    }
}

impl ModelEndpoint {
    /// 按 JSON 字段构造（非字符串/空白字段使用 fallback 中的同名属性）
    fn from_value(value: &serde_json::Value, fallback: &ModelEndpoint) -> Self {
        Self {
            name: non_empty_str(&value["name"]).unwrap_or_else(|| fallback.name.clone()),
            protocol: non_empty_str(&value["protocol"])
                .unwrap_or_else(|| fallback.protocol.clone()),
            url: non_empty_str(&value["url"])
                .map(|u| u.trim_end_matches('/').to_string())
                .unwrap_or_else(|| fallback.url.clone()),
            key: non_empty_str(&value["key"]).unwrap_or_else(|| fallback.key.clone()),
            model: non_empty_str(&value["model"]).unwrap_or_else(|| fallback.model.clone()),
            tool_mode: non_empty_str(&value["tool_mode"])
                .unwrap_or_else(|| fallback.tool_mode.clone()),
        }
    }

    /// 构造客户端（LLM 生成 / embedding 均使用同一实现）
    ///
    /// `key` 支持 `!cat <path>` 形式（由 [`crate::utils::resolve_token`] 在构造时解析），
    /// 因此配置里可以只存文件引用，不把密钥写进 `config.json`。
    pub fn client(&self) -> LlmClient {
        let key = crate::utils::resolve_token(&self.key);
        LlmClient::new(
            Protocol::parse(&self.protocol),
            &self.url,
            if key.is_empty() { None } else { Some(&key) },
            &self.model,
        )
    }
}

/// 取出非空字符串字段（去首尾空白）
fn non_empty_str(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[derive(Clone)]
pub struct Settings {
    manager: Arc<ConfigManager>,
}

impl Settings {
    pub fn new(manager: Arc<ConfigManager>) -> Self {
        Self { manager }
    }

    fn get_config(&self) -> serde_json::Value {
        self.manager.get_config()
    }

    fn get_system_config(&self) -> serde_json::Value {
        self.manager.get_system_config()
    }

    // ── MinerU ──

    /// 获取所有 MinerU 配置
    pub fn mineru_configs(&self) -> Vec<MinerUConfig> {
        let arr = self.get_config()["mineru"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        arr.iter()
            .map(|v| MinerUConfig {
                url: v["url"]
                    .as_str()
                    .unwrap_or("http://127.0.0.1:8002")
                    .trim_end_matches('/')
                    .to_string(),
                token: crate::utils::resolve_token(v["token"].as_str().unwrap_or("")),
                name: v["name"].as_str().unwrap_or("").to_string(),
                mineru_type: v["type"]
                    .as_str()
                    .unwrap_or("local")
                    .to_string(),
                tier: v["tier"].as_str().unwrap_or("standard").to_string(),
                task_timeout: v["task_timeout"].as_u64().unwrap_or(300),
                max_tasks: v["max_tasks"].as_u64().unwrap_or(3) as usize,
                // 缺省 100 页：既照顾官方 API 的 200 页上限，也不会把任务切得太碎
                page_chunk: v["page_chunk"].as_u64().unwrap_or(100) as usize,
                // 结果包下载：停滞 120 秒算失败、失败重试 3 次（自动断点续传）
                download_timeout: v["download_timeout"].as_u64().unwrap_or(120),
                download_retries: v["download_retries"].as_u64().unwrap_or(3),
            })
            .collect()
    }

    /// 返回 active_mineru 的值（空字符串表示使用第一个配置）
    pub fn active_mineru(&self) -> String {
        self.get_config()["active_mineru"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    /// 返回当前选中的 MinerU 配置（匹配 active_mineru 中指定的 name），
    /// 若未设置 active_mineru 则返回第一个配置。
    pub fn active_mineru_config(&self) -> Option<MinerUConfig> {
        let configs = self.mineru_configs();
        let active_name = self.active_mineru();

        if !active_name.is_empty() {
            // 有 active_name，按 name 匹配
            if let Some(cfg) = configs.iter().find(|c| c.name == active_name) {
                return Some(cfg.clone());
            }
        }

        // 无 active_name 或未匹配到，返回第一个配置
        configs.into_iter().next()
    }

    /// 返回第一个 MinerU 配置的 URL
    pub fn mineru_url(&self) -> String {
        self.mineru_configs()
            .first()
            .map(|c| c.url.clone())
            .unwrap_or_else(|| "http://127.0.0.1:8002".to_string())
    }

    /// 返回第一个 MinerU 配置的 token
    pub fn mineru_key(&self) -> String {
        self.mineru_configs()
            .first()
            .map(|c| c.token.clone())
            .unwrap_or_else(|| String::new())
    }

    /// 返回第一个 MinerU 配置的 type
    pub fn mineru_type(&self) -> String {
        self.mineru_configs()
            .first()
            .map(|c| c.mineru_type.clone())
            .unwrap_or_else(|| "local".to_string())
    }

    pub fn mineru_tasks(&self) -> usize {
        self.get_config()["mineru"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v.get("max_tasks"))
            .and_then(|v| v.as_u64())
            .unwrap_or(3) as usize
    }

    pub fn mineru_task_timeout(&self) -> u64 {
        self.get_config()["mineru"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v.get("task_timeout"))
            .and_then(|v| v.as_u64())
            .unwrap_or(300)
    }

    /// 返回第一个 MinerU 配置的 tier
    pub fn mineru_tier(&self) -> String {
        self.mineru_configs()
            .first()
            .map(|c| c.tier.clone())
            .unwrap_or_else(|| "standard".to_string())
    }

    // ── 期刊别名 ──

    /// 期刊别名表（`config.json` 的 `journal_aliases` 段，解析规则见 `services::journal_alias`）。
    ///
    /// 检索式 `SO=TRO`、MCP/HTTP 的 `journal=TRO` 都靠它映射到一组期刊全名；
    /// 每次都从配置实时读取，所以 `reload_config` 或保存配置后立即生效。
    pub fn journal_aliases(&self) -> Vec<crate::services::journal_alias::JournalAlias> {
        crate::services::journal_alias::from_value(
            self.get_config().get("journal_aliases").unwrap_or(&serde_json::Value::Null),
        )
    }

    // ── LLM ──
    //
    // `llm.models` 是 LLM 模型池（被「问答」tab 用于选模型，也是抽取/embedding 的回退来源）；
    // `llm_extract` 是信息补全（元数据抽取）实际使用的模型配置，字段留空
    // 即从模型池中 `from` 指定的项（为空取第一项）继承。

    /// `llm.models` 原始数组
    fn llm_models_value(&self) -> Vec<serde_json::Value> {
        self.get_config()["llm"]["models"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// LLM 模型池（「问答」tab 的可选模型）
    pub fn llm_models(&self) -> Vec<ModelEndpoint> {
        self.llm_models_value()
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let fallback = ModelEndpoint {
                    name: format!("model-{}", i + 1),
                    ..Default::default()
                };
                ModelEndpoint::from_value(v, &fallback)
            })
            .collect()
    }

    /// 按名称从模型池取一项（`name` 为空或未命中时取第一项）
    ///
    /// 供对话等交互场景选择模型；与 `llm_extract_config` 的字段继承逻辑不同，
    /// 这里直接返回池中的那一项。
    pub fn llm_model_config(&self, name: Option<&str>) -> ModelEndpoint {
        let models = self.llm_models();
        name.map(str::trim)
            .filter(|n| !n.is_empty())
            .and_then(|n| models.iter().find(|m| m.name == n).cloned())
            .or_else(|| models.into_iter().next())
            .unwrap_or_default()
    }

    /// 信息补全（元数据抽取）使用的模型配置
    pub fn llm_extract_config(&self) -> ModelEndpoint {
        let config = self.get_config();
        let section = config.get("llm_extract").cloned().unwrap_or_else(|| json!({}));

        // 选择继承来源：按 from 指定的名字匹配，未命中则取第一项
        let models = self.llm_models();
        let from = non_empty_str(&section["from"]) ;
        let base = from
            .and_then(|name| models.iter().find(|m| m.name == name).cloned())
            .or_else(|| models.into_iter().next())
            .unwrap_or_default();

        ModelEndpoint::from_value(&section, &base)
    }

    /// 构造信息补全（抽取）客户端
    pub fn extract_client(&self) -> LlmClient {
        self.llm_extract_config().client()
    }

    // ── 信息补全（元数据抽取）策略 ──
    //
    // 与模型端点无关的四项策略同样存放在 `llm_extract` 段（由用户按需修改）：
    // - `prompt`：提示词模板（空 = 内置 `DEFAULT_EXTRACT_PROMPT`，支持 `{content}` / `{metadata}`）
    // - `max_input_chars`：送入模型的 Markdown 最大字符数
    // - `max_tokens`：生成上限（摘要较长时需调大）
    // - `overwrite`：是否允许用抽取结果覆盖/清空已有元数据

    fn llm_extract_section(&self) -> serde_json::Value {
        self.get_config()
            .get("llm_extract")
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    /// 元数据抽取使用的提示词模板（空字符串 = 内置默认模板）
    pub fn extract_prompt_template(&self) -> String {
        self.llm_extract_section()["prompt"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    /// 送入模型的 Markdown 最大字符数（默认 6000，0/负数视为默认值）
    pub fn extract_max_input_chars(&self) -> usize {
        match self.llm_extract_section()["max_input_chars"].as_u64() {
            Some(n) if n > 0 => n as usize,
            _ => 6000,
        }
    }

    /// 抽取生成的最大 token 数（默认 2048，最小 256）
    pub fn extract_max_tokens(&self) -> u32 {
        match self.llm_extract_section()["max_tokens"].as_u64() {
            Some(n) if n >= 256 => n as u32,
            _ => 2048,
        }
    }

    /// 是否允许用抽取结果覆盖/清空已有元数据（默认 true）
    ///
    /// - `true`：模型返回空值即清空该字段（用于“明显不对且正文也没有”的情况）；
    /// - `false`：只补空字段。
    pub fn extract_overwrite(&self) -> bool {
        self.llm_extract_section()["overwrite"].as_bool().unwrap_or(true)
    }

    /// 组装元数据抽取参数（`existing` 由调用方填入已有元数据）
    pub fn extract_options(&self, existing: Option<serde_json::Value>) -> ExtractOptions {
        ExtractOptions {
            prompt_template: self.extract_prompt_template(),
            existing,
            max_input_chars: self.extract_max_input_chars(),
            max_tokens: self.extract_max_tokens(),
        }
    }

    // ── FastEmbed ──
    pub fn fastembed_url(&self) -> String {
        self.get_config()
            .get("fastembed")
            .and_then(|v| v.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("http://127.0.0.1:8003")
            .trim_end_matches('/')
            .to_string()
    }

    // ── Embedding ──
    //
    // embedding 配置完全独立于 LLM：位于各向量库的 `embedding` 段，字段缺失时使用
    // 自身默认值（协议 ollama、地址/密钥为空、模型 nomic-embed-text）。
    // `vdb` 为 None 时使用当前启用中的向量库。

    /// 解析指定向量库的 embedding 配置
    pub fn embedding_config_for(&self, vdb: Option<&serde_json::Value>) -> ModelEndpoint {
        let db = vdb.cloned().or_else(|| self.manager.get_active_vector_db());
        let emb = db
            .as_ref()
            .and_then(|d| d.get("embedding"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let empty = ModelEndpoint {
            protocol: "ollama".to_string(),
            url: String::new(),
            key: String::new(),
            model: "nomic-embed-text".to_string(),
            ..Default::default()
        };
        let mut resolved = ModelEndpoint::from_value(&emb, &empty);
        resolved.name = String::new();
        resolved.tool_mode = String::new();
        resolved
    }

    // ── Qdrant ──
    pub fn qdrant_url(&self) -> String {
        if let Some(db) = self.manager.get_active_vector_db() {
            if db["type"].as_str() == Some("qdrant") {
                if let Some(url) = db.get("url").and_then(|v| v.as_str()) {
                    return url.trim_end_matches('/').to_string();
                }
            }
        }
        "http://127.0.0.1:6333".to_string()
    }

    pub fn qdrant_collection(&self) -> String {
        if let Some(db) = self.manager.get_active_vector_db() {
            if db["type"].as_str() == Some("qdrant") {
                if let Some(col) = db.get("collection").and_then(|v| v.as_str()) {
                    return col.to_string();
                }
            }
        }
        "documents".to_string()
    }

    // ── 权限 ──

    // ── 受信任子网白名单 ──

    /// 返回受信任子网白名单（CIDR 格式字符串列表）。
    ///
    /// 来自匹配子网的请求免 Token/Bearer 鉴权。
    /// 配置缺失或为空数组时，不信任任何子网（全部需要鉴权）。
    pub fn trusted_subnets(&self) -> Vec<String> {
        self.get_system_config()["trusted_subnets"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 是否启用受信任子网免鉴权（**默认关闭**）。
    ///
    /// 即使 `trusted_subnets` 已配置，也必须显式把 `trusted_subnet_enabled`
    /// 置为 `true` 才会生效，避免「局域网即管理员」被默认踩到。
    pub fn trusted_subnet_enabled(&self) -> bool {
        self.get_system_config()["trusted_subnet_enabled"]
            .as_bool()
            .unwrap_or(false)
    }

    /// 是否允许**访客（未登录）**读取单篇文献的公开信息（**默认关闭**）。
    ///
    /// 打开后 `token_middleware` 会放行 `GET /assist/api/documents/public/:id`，
    /// 该端点只返回书目元数据与摘要（不含文件名/哈希/文件大小/PDF 健康/索引库等）。
    /// 改 `system.json` 后需重启进程（进程内缓存）。
    pub fn public_detail_enabled(&self) -> bool {
        self.get_system_config()["public_detail_enabled"]
            .as_bool()
            .unwrap_or(false)
    }

    /// 命中受信任子网时授予的角色（默认 `admin`）
    pub fn trusted_subnet_role(&self) -> Role {
        self.get_system_config()["trusted_subnet_role"]
            .as_str()
            .and_then(Role::from_str)
            .unwrap_or(Role::Admin)
    }

    // ── 系统配置 ──
    /// 把 `system.json` 里的目录字段解析成绝对路径。
    ///
    /// 解析规则与 `static_dirs[].dir` 一致：
    /// - 支持 `{system_dir}`（system.json 所在目录）与 `{env:VAR_NAME}` 变量；
    /// - 绝对路径（`/mnt/disk/data`、`D:/data`）原样使用，可把该目录放到独立磁盘/挂载点；
    /// - 相对路径按 `cwd` 解析（进程启动时已 chdir 到该目录，因此实际就是相对进程工作目录）。
    ///
    /// `system.json` 改后需重启进程才生效（进程内缓存）。
    fn resolve_dir(&self, key: &str, default: &str) -> PathBuf {
        let system_config = self.get_system_config();
        let raw = system_config[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default);
        let expanded = crate::config_manager::ConfigManager::substitute_path_variables_str(
            &raw.replace("{system_dir}", &self.system_dir()),
            "",
        );
        if Path::new(&expanded).is_absolute() {
            PathBuf::from(expanded)
        } else {
            Path::new(&self.cwd()).join(expanded)
        }
    }

    /// 用户网盘根目录（`system.json` 的 `drive_root`，默认 `data/drive`）。
    pub fn drive_root(&self) -> PathBuf {
        self.resolve_dir("drive_root", "data/drive")
    }

    /// 中间产物目录（`system.json` 的 `tmp_folder_path`，默认 `data/tmp`）。
    ///
    /// 目前存放「去重」页的检测结果记录（见 [`crate::services::dup_scan`]）。
    pub fn tmp_folder(&self) -> PathBuf {
        self.resolve_dir("tmp_folder_path", "data/tmp")
    }

    pub fn max_concurrent_tasks(&self) -> usize {
        self.get_system_config()["max_concurrent_tasks"]
            .as_u64()
            .unwrap_or(3) as usize
    }

    pub fn database_url(&self) -> String {
        self.get_system_config()["database_url"]
            .as_str()
            .unwrap_or("sqlite:///data/okb_assist.db")
            .to_string()
    }

    pub fn uploads_folder(&self) -> String {
        self.get_system_config()["uploads_folder"]
            .as_str()
            .unwrap_or("data/_uploads")
            .to_string()
    }

    /// 获取 config.json 中的 base_url（部署基础地址）。
    /// 用于拼接完整的文档链接（MCP 的 pdf_need_auth_url / markdown_url / detail_url）。
    /// 未设置或为空时返回空字符串，调用方需自行拼接相对路径。
    pub fn base_url(&self) -> String {
        self.get_config()["base_url"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string()
    }

    /// 获取 config.json 中的 alias_expiration_hours（别名链接有效期，单位：小时）。
    /// 默认 1 小时。
    pub fn alias_expiration_hours(&self) -> i64 {
        self.get_config()["alias_expiration_hours"]
            .as_i64()
            .unwrap_or(1)
            .max(1)
    }

    // ── 路径模板 ──
    pub fn markdown_path_template(&self) -> String {
        self.get_system_config()["markdown_path"]
            .as_str()
            .unwrap_or("data/uploads/{id}/{id}.md")
            .to_string()
    }

    pub fn info_path_template(&self) -> String {
        self.get_system_config()["info_path"]
            .as_str()
            .unwrap_or("data/uploads/{id}/{id}.json")
            .to_string()
    }

    pub fn arxiv_source_dir_template(&self) -> String {
        self.get_system_config()["arxiv_source_dir"]
            .as_str()
            .unwrap_or("data/sources/{id}")
            .replace("{system_dir}", &self.system_dir())
    }

    pub fn crossref_path_template(&self) -> String {
        self.get_system_config()["crossref_path"]
            .as_str()
            .unwrap_or("data/uploads/{id}/{id}_crossref.json")
            .to_string()
    }

    pub fn markdown_asset_path_template(&self) -> String {
        self.get_system_config()["markdown_asset_path"]
            .as_str()
            .unwrap_or("data/uploads/{id}/{id}.zip")
            .to_string()
    }

    pub fn pdf_path_template(&self) -> String {
        self.get_system_config()["pdf_path"]
            .as_str()
            .unwrap_or("data/uploads/{id}/{id}.pdf")
            .to_string()
    }

    pub fn grep_path(&self) -> String {
        self.get_system_config()["grep_path"]
            .as_str()
            .unwrap_or("grep")
            .to_string()
    }

    /// 问答会话文件路径模板（`{id}` 为会话 ID，字符串）
    pub fn chat_session_path_template(&self) -> String {
        self.get_system_config()["chat_session_path"]
            .as_str()
            .unwrap_or("data/chat_sessions/{id}.json")
            .to_string()
    }

    /// 运行时状态 sidecar 路径模板（`{id}` 为文档 ID；空串 = 只用进程内存）
    pub fn runtime_state_path_template(&self) -> String {
        self.get_system_config()["runtime_state_path"]
            .as_str()
            .unwrap_or("data/pipeline/{id}.json")
            .to_string()
    }

    pub fn mutool_path(&self) -> String {
        self.get_system_config()["mutool_path"]
            .as_str()
            .unwrap_or("mutool")
            .to_string()
    }

    /// PDF 解析引擎配置值（`config.json` 的 `pdf.engine`）：`mutool` / `mupdf`。
    ///
    /// 只返回**配置值**（缺省 `mutool`）；把「当前二进制是否支持 mupdf」
    /// 算进来的是 [`crate::services::pdf_engine::active`]。
    pub fn pdf_engine_name(&self) -> String {
        self.get_config()["pdf"]["engine"]
            .as_str()
            .unwrap_or("mutool")
            .to_string()
    }

    /// 静态目录挂载配置（`system.json` 的 `static_dirs` 段，原始 JSON 数组）。
    ///
    /// 解析与校验见 [`crate::static_files`]；此段需重启进程生效。
    pub fn static_dirs(&self) -> Vec<serde_json::Value> {
        self.get_system_config()["static_dirs"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    pub fn ui_path(&self) -> String {
        self.get_system_config()["ui_path"]
            .as_str()
            .unwrap_or("frontend/dist")
            .to_string()
    }

    pub fn log_path(&self) -> String {
        self.get_system_config()["log_path"]
            .as_str()
            .unwrap_or("okb-log.jsonl")
            .to_string()
    }

    // ── system.json 路径信息（用于路径变量替换） ──
    /// 返回解析后的工作目录（绝对路径）。
    pub fn cwd(&self) -> String {
        self.manager.cwd()
    }

    /// 返回 system.json 所在目录的路径（绝对路径）。
    pub fn system_dir(&self) -> String {
        self.manager.system_dir()
    }

    /// 返回 system.json 的完整路径（绝对路径）。
    pub fn system_path(&self) -> String {
        self.manager.system_path()
    }

    /// 解析路径模板中的变量（仅 {id} 和 {env:VAR}）。
    pub fn substitute_path(&self, template: &str, doc_id: i64) -> String {
        crate::config_manager::ConfigManager::substitute_path_variables(template, doc_id)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_manager::ConfigManager;

    /// 用临时目录构造一个 Settings，写入指定 config.json 内容
    fn settings_with(config_body: serde_json::Value) -> Settings {
        let dir = std::env::temp_dir().join(format!(
            "okb-cfg-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string(&config_body).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("system.json"), "{}").unwrap();
        // ConfigManager::new 接受相对路径，先切换进程 cwd 会污染其它测试，
        // 因此这里直接构造 manager 并写入其内部路径对应的文件
        let manager = ConfigManager::for_tests(dir.join("config.json"), dir.join("system.json"));
        Settings::new(std::sync::Arc::new(manager))
    }

    #[test]
    fn extract_config_inherits_from_named_model() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "a", "protocol": "ollama", "url": "http://a:11434", "key": "ka", "model": "qa-model"},
                {"name": "b", "protocol": "openai", "url": "https://api.example.com/v1", "key": "kb", "model": "qb-model"}
            ]},
            "llm_extract": {"from": "b", "model": "extract-model"},
            "vector_dbs": []
        }));
        let cfg = s.llm_extract_config();
        assert_eq!(cfg.protocol, "openai"); // 继承自 b
        assert_eq!(cfg.url, "https://api.example.com/v1"); // 继承自 b
        assert_eq!(cfg.key, "kb"); // 继承自 b
        assert_eq!(cfg.model, "extract-model"); // 显式覆盖
    }

    #[test]
    fn extract_config_defaults_to_first_model() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "a", "protocol": "openai", "url": "http://a:11434", "key": "ka", "model": "qa-model"}
            ]},
            "llm_extract": {"from": "", "protocol": "", "url": "", "key": "", "model": ""},
            "vector_dbs": []
        }));
        let cfg = s.llm_extract_config();
        assert_eq!(cfg.protocol, "openai");
        assert_eq!(cfg.url, "http://a:11434");
        assert_eq!(cfg.key, "ka");
        assert_eq!(cfg.model, "qa-model");
    }

    #[test]
    fn extract_config_falls_back_when_no_models_configured() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [] },
            "llm_extract": {},
            "vector_dbs": []
        }));
        let cfg = s.llm_extract_config();
        assert_eq!(cfg.protocol, "ollama");
        assert_eq!(cfg.url, "http://127.0.0.1:11434");
        assert_eq!(cfg.model, "qwen3.5:9b");
    }

    #[test]
    fn embedding_is_independent_from_llm() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "qa", "protocol": "openai", "url": "https://api.openai.com/v1", "key": "sk-llm", "model": "gpt-4o"}
            ]},
            "llm_extract": {"from": "qa", "model": "gpt-4o-mini"},
            "vector_dbs": [{
                "id": "default", "type": "qdrant", "enabled": true,
                "embedding": {"protocol": "ollama", "url": "http://embed:11434", "key": "k-embed", "model": "bge-m3"}
            }]
        }));
        let cfg = s.embedding_config_for(None);
        assert_eq!(cfg.protocol, "ollama");
        assert_eq!(cfg.url, "http://embed:11434");
        assert_eq!(cfg.key, "k-embed");
        assert_eq!(cfg.model, "bge-m3");
        // LLM 与抽取配置不受 embedding 影响
        assert_eq!(s.llm_extract_config().model, "gpt-4o-mini");
        assert_eq!(s.llm_models().len(), 1);
    }

    #[test]
    fn embedding_does_not_inherit_llm_fields() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "a", "protocol": "openai", "url": "https://api.openai.com", "key": "sk", "model": "gpt"}
            ]},
            "llm_extract": {},
            "vector_dbs": [{"id": "default", "enabled": true, "embedding": {}}]
        }));
        let cfg = s.embedding_config_for(None);
        // embedding 完全独立于 LLM：缺字段使用自身默认值
        assert_eq!(cfg.protocol, "ollama");
        assert_eq!(cfg.url, "");
        assert_eq!(cfg.key, "");
        assert_eq!(cfg.model, "nomic-embed-text");
        // name 对 embedding 无意义，保持为空
        assert_eq!(cfg.name, "");
    }

    #[test]
    fn llm_models_returns_pool_in_order() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "a", "protocol": "ollama", "url": "http://a:11434", "key": "", "model": "m1"},
                {"name": "b", "protocol": "openai", "url": "http://b:1234", "key": "kb", "model": "m2"}
            ]},
            "llm_extract": {},
            "vector_dbs": []
        }));
        let models = s.llm_models();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "a");
        assert_eq!(models[1].model, "m2");
        assert_eq!(models[1].protocol, "openai");
    }

    #[test]
    fn llm_model_config_picks_by_name_and_defaults_to_first() {
        let s = settings_with(serde_json::json!({
            "llm": { "models": [
                {"name": "a", "protocol": "ollama", "url": "http://a:11434", "key": "", "model": "m1"},
                {"name": "b", "protocol": "openai", "url": "http://b:1234", "key": "kb", "model": "m2"}
            ]},
            "llm_extract": {},
            "vector_dbs": []
        }));

        // 命中指定名称
        let b = s.llm_model_config(Some("b"));
        assert_eq!(b.model, "m2");
        assert_eq!(b.protocol, "openai");

        // 未命中 / 空名称 / None 均回退第一项
        assert_eq!(s.llm_model_config(Some("missing")).model, "m1");
        assert_eq!(s.llm_model_config(Some("  ")).model, "m1");
        assert_eq!(s.llm_model_config(None).model, "m1");
    }

    /// 网盘存储根目录：`drive_root` 来自 system.json
    /// （支持 `{system_dir}` / `{env:VAR}` 变量、绝对路径，相对路径按 cwd 解析）
    #[test]
    fn drive_root_supports_variables_and_absolute_paths() {
        fn settings_with_system(dir: &std::path::Path, body: serde_json::Value) -> Settings {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("config.json"), "{}").unwrap();
            std::fs::write(dir.join("system.json"), body.to_string()).unwrap();
            Settings::new(Arc::new(ConfigManager::for_tests(
                dir.join("config.json"),
                dir.join("system.json"),
            )))
        }

        let base = std::env::temp_dir().join(format!(
            "okb-drive-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = base.join("cfg");

        // 缺省：默认 data/drive，相对 for_tests 的 cwd（"."）解析
        let s = settings_with_system(&dir, serde_json::json!({}));
        assert_eq!(s.drive_root(), Path::new(".").join("data/drive"));

        // 相对路径仍按 cwd 解析
        let s = settings_with_system(&dir, serde_json::json!({"drive_root": "mnt/drive"}));
        assert_eq!(s.drive_root(), Path::new(".").join("mnt/drive"));

        // {system_dir} → system.json 所在目录
        let s = settings_with_system(
            &dir,
            serde_json::json!({"drive_root": "{system_dir}/drive"}),
        );
        assert_eq!(s.drive_root(), dir.join("drive"));

        // {env:VAR} → 环境变量
        let env_key = format!("OKB_TEST_DRIVE_ROOT_{}", std::process::id());
        std::env::set_var(&env_key, base.join("env-drive").to_string_lossy().to_string());
        let s = settings_with_system(
            &dir,
            serde_json::json!({"drive_root": format!("{{env:{env_key}}}")}),
        );
        assert_eq!(s.drive_root(), base.join("env-drive"));
        std::env::remove_var(&env_key);

        // 绝对路径原样使用
        let absolute = base.join("abs-drive");
        let s = settings_with_system(
            &dir,
            serde_json::json!({"drive_root": absolute.to_string_lossy().to_string()}),
        );
        assert_eq!(s.drive_root(), absolute);

        // 空白值回退默认值
        let s = settings_with_system(&dir, serde_json::json!({"drive_root": "  "}));
        assert_eq!(s.drive_root(), Path::new(".").join("data/drive"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
