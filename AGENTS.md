# AGENTS.md — OKB-Assist

面向 AI 编程助手的工作指南。修改本仓库前先读此文件。



如果在嵌入式设备上运行，例如 orangepi，请不要编译后端，执行代码检查即可。
```
cargo check
```

## 文献元数据 v1（优先于下文旧列说明）

- `documents.meta` 是唯一书目，`meta_revision` 是乐观锁。旧的 13 个字段和 `container_title` 是只读 SQLite 生成列；不要再对它们 INSERT/UPDATE。迁移见 `backend-rs/src/database/metadata.rs`；升级、备份与回滚见 README。旧表快照 `documents_meta_legacy` 仅用于核验。
- `services/metadata.rs` 负责转换、校验、投影、版本检查和一次性本地缓存补齐。人员对象数组和关键词数组为准，`_search` 为私有派生文本；`journal` 对应 `container_title`，`source` 是兼容显示值，不可直接解释为出版社。双语转换仍走 `services/i18n.rs`，存于 `meta.i18n`。
- HTTP、MCP 和流水线共用 `routers/documents.rs::DOC_COLUMNS`（列表投影）及 `fetch_doc`（完整记录）；只允许对完整记录调用 `metadata::save` / `replace`。详情 PUT 传 `{meta,meta_revision}` 或旧扁平补丁，不能混传。访客使用独立白名单，不回传完整 meta。默认引用来自本地书目，显式 `source=crossref` 才读原始记录。
- 类型与展示字段在 `frontend/src/utils/metadata.ts`。新增扩展字段不需要加数据库列；按需补充校验、导入/抽取适配器、引用和检索标签，保留未识别的扩展字段。

## 项目简介

OKB-Assist 是一个**本地学术文献库管理系统**（论文与专著）。流程：上传/登记 PDF → MinerU 解析为 Markdown → Ollama 抽取元数据 → 向量库（默认 Qdrant）语义建索引 → 通过 Web UI 或 MCP 服务检索。

- **后端**：Rust（Axum + SQLx + Tokio），位于 `backend-rs/`
- **前端**：TypeScript + Vue 3（Vite 8 构建），位于 `frontend/`
- **数据**：SQLx + SQLite（`okb_assist.db`）
- **向量库**：Qdrant（默认），适配器层同时支持 Milvus / Chroma
- **外部服务**：MinerU（解析）、LLM（Ollama 原生 / OpenAI 兼容协议，模型池 + 信息补全模型）、Embedding 服务（各向量库独立配置，默认 Ollama 原生协议）、Qdrant（向量）、Fastembed（嵌入服务）、OpenWebUI（可选前端）、mutool（PDF 元数据提取，未启用 mupdf feature 时使用）
- **客户端工具**：`client-rs/` — Zotero CSV 导入工具（Rust）
- **用户体系**：注册 / 密码登录 / Token 登录 / MCP 授权，用户数据存 `config.json` 的 `users` 段（详见下方「用户与认证」）
- **网盘**：每个用户一个私有目录 + 管理员创建的公有文件夹（按角色阈值授权），与文献库完全独立（详见下方「用户网盘」）

## 包管理与常用命令

### 后端（Rust）

后端代码在 `backend-rs/` 目录下，使用 Cargo：

```bash
cd backend-rs
cargo build                  # 编译（debug，默认不启用 mupdf，使用外部 mutool）
cargo build --features mupdf # 编译（debug，启用内置 mupdf）
cargo build --release        # 编译（release，默认不启用 mupdf）
cargo build --release --features mupdf # 编译（release，启用内置 mupdf）
cargo run                    # 启动（默认 host 0.0.0.0、port 5001）
cargo run --features mupdf   # 启用内置 mupdf 启动
cargo run -- --host 0.0.0.0 --port 5001 --log-level debug   # 指定参数启动
```

> `okb_assist` 支持 argparse 等价命令行参数：`--host`、`--port`（默认 5001）、`--log-level`（trace/debug/info/warn/error，默认 info）。
>
> **Feature `mupdf`**：默认不启用，使用外部 `mutool` 工具提取 PDF 元数据。启用后使用内置 `mupdf` 库，编译时间更长但无需外部依赖。

### 前端

```bash
cd frontend
pnpm install         # 安装前端依赖
pnpm run dev         # 启动开发服务器（端口 5173，代理 /assist 到后端 5001）
pnpm run build       # 构建到 frontend/dist/
```

> `pnpm run type-check` 因 `vue-tsc` 与当前 TypeScript 版本不兼容而不可用，构建通过即视为类型检查通过。

### 客户端工具

```bash
cd client-rs
cargo build --release
# 用法见 client-rs/README.md
```

## 目录结构

| 路径 | 说明 |
|------|------|
| `backend-rs/src/main.rs` | **入口**：Axum app、路由/MCP/中间件 |
| `backend-rs/src/auth.rs` | 角色判定（`Role`/`assert_role`）、凭证解析（`Principal`/`resolve_principal`）、首次启动引导 |
| `backend-rs/src/users.rs` | 用户存储（`config.json` 的 `users` 段，Argon2id 密码、sha256 令牌、最后管理员不变量） |
| `backend-rs/src/session.rs` | 服务端会话表（`sess_…`，内存态，7 天滑动续期） |
| `backend-rs/src/logger.rs` | 三路日志：文件 + 控制台 + **进程内环形缓冲**（实时日志数据源，见易错点 22） |
| `backend-rs/src/routers/` | 路由组：`documents.rs`、`pipeline.rs`、`chat.rs`、`admin.rs`、`config.rs`、`auth.rs`、`users.rs`、`drive.rs`、`notes.rs`、`openapi.rs`、`mod.rs` |
| `backend-rs/src/services/drive.rs` | 用户网盘：路径安全、角色阈值、配额统计、目录列举、Content-Type 推断 |
| `backend-rs/src/services/pdf_engine.rs` | PDF 解析引擎运行时选择（`mutool` 命令行 / 内置 `mupdf`，含能力兜底） |
| `backend-rs/src/services/` | 后端适配器：`bibtex.rs`（BibTeX 解析 / LaTeX 还原）、`doc_type.rs`（**文档类型唯一词表**：归一化 / 标准列表 / Crossref 映射，见下方「文档类型词表」）、`file_state.rs`（文件事实 → 文献状态推导 + 运行时状态注册表 + 三态/PDF 健康 SQL 条件）、`llm.rs`（LLM/Embedding，支持 ollama 原生与 openai 兼容协议）、`qdrant.rs`、`mineru.rs`、`grep_search.rs`、`crossref.rs`、`arxiv.rs`（**arXiv 元数据唯一实现**：arXiv id/DOI 互转 + Atom 接口抓取，见「arXiv 支持」一节）、`pdf_meta.rs`、`citation.rs`（BibTeX / GB/T 7714 引用条目）、`vector_db.rs`、`datalab.rs`、`query_parser.rs`（**检索式唯一解析器**：WoS 风格词法/语法分析 → AST → SQL，见易错点 29）、`journal_alias.rs`（**期刊别名唯一实现**：缩写 → 多个期刊全名，见「期刊别名」一节）、`chat_store.rs`（问答会话文件存取）、`dup_scan.rs`（**重复检测唯一实现**：标题归一化 + 内容词分块 + 分带 Levenshtein + 并查集聚类，结果原子写入 `tmp_folder_path`，见「重复检测」一节）、`image_cache.rs`（图片按条目 LRU 缓存：seek 读中央目录 + 单条目，不整包读入）、`pdf_split.rs`（mutool 按页切分 PDF，供 MinerU 分片解析）、`fetch.rs`（大文件上传/下载兜底：无整体超时的客户端 + 流式落盘 + 重试 + 断点续传，见「解析结果包下载兜底」） |
| `backend-rs/src/config_manager.rs`、`backend-rs/src/config.rs` | 配置加载（JSON 文件，带缓存） |
| `backend-rs/src/database.rs`、`backend-rs/src/models.rs` | 数据模型与 SQLite 连接 |
| `backend-rs/src/paths.rs` | 由 `system.json` 模板解析 PDF/Markdown/info/asset 路径 |
| `backend-rs/src/mcp_server.rs` | MCP 服务 |
| `backend-rs/src/settings.rs`、`backend-rs/src/utils.rs` | 全局 Settings 单例、工具函数（含 `resolve_token`：解析 `!cat <path>` 形式的敏感值） |
| `backend-rs/config.json` | 服务配置（MinerU/LLM/向量库），可由 UI 编辑 |
| `backend-rs/system.json` | 系统配置（token、MCP token、白名单、DB URL、上传路径、路径模板），需手动改 |
| `client-rs/` | Zotero CSV 导入客户端（Rust）。配置默认读 `~/.okb/client.json`（`url`/`base_url`、`token`、`storage_root`、`sync`），成功拉到的 doi-hash 全量索引会自动写到 `~/.okb/client/docs.json`。三个子命令：`zotero`（CSV 导入）、`dir`（目录上传：先用 `lopdf::Document::load_metadata` 从 PDF **Info 字典**取 DOI（只解析结构，不抽正文），Info 字典里没有时回落 **XMP 元数据**（`dir.rs::xmp_text_from_pdf`：先扫原始字节里的 XMP 包、再解 Catalog `/Metadata` 流；`doi_from_xmp` 按 `doi`/`identifier`/`description`/`url` 字段提取，与服务端 `pdf_meta::doi_from_pdf_metadata` 同源）→ 与全量索引比 DOI，库里没有该 DOI 或该 DOI 条目**没有文件**（`file_hash` 空 / `pdf_health = missing`）才列为待上传；提不到 DOI 才计算 sha256 比哈希 → 分组打印清单，`y`/`s` 确认后才上传，`n` 取消（`-y` / `--yes` 与 `zotero` 的三个提示共用：跳过询问直接全部执行；提示行以换行结尾，stdin 不是终端时不阻塞等待输入、直接按取消处理并提示加 `-y`）；DOI **按 Info 键名排序取值**（`*article-doi` > `doi` > 其它含 doi 的键 > 其余），值里含 `(ISSN)`/`(ISBN)` 的刊级/书级标识直接跳过 —— 与后端 `pdf_meta::doi_from_pdf_metadata`（按字典顺序取第一个命中、会拿到刊级 DOI）**故意不一致**，客户端更准，别把它「改回对齐」；单个值的字符规则基本与 `pdf_meta::scan_doi` 对齐（含空白折断接续；客户端额外把 `<>` 算作 DOI 字符、并把以折断点结尾或纯数字的续写段接上 —— `10.1002/(SICI)(1997)5:1<1::AID-NT1>3.0.CO;2-8`、`doi:10.3969/j. issn. 1009-086x. 2022. 05. 013` 这类，服务端尚未同步）、`--skip-no-doi`（提不到 DOI 的文件不哈希比对/不上传/不移动）、`--move-to <目录>`（库中已有或上传成功的文件移到该目录归档，同名加序号后缀，递归扫描跳过该目录，dry-run 不移动））、`sync`（按配置文件同步网盘，无参数：`sync.personal` = 本地目录 ⇄ 个人网盘，`sync.public[]` = 每个公有文件夹一个目标（按名称或 `pf_` id 解析，方向缺省 `download`，只读文件夹自动降级为下载）；状态存 `~/.okb/client/sync-state.json`（v2 按目标分组，v1 自动迁移），上传带 `overwrite=true`，冲突策略 `conflict` = `newer`（默认，取较新一方）/ `strict`（只报告不改动、退出码非 0））。上传走流式 `post_pdf()`，传输时在终端实时显示进度（已发送 / 总大小、百分比、速度、剩余时间，非 TTY 自动降为每 10% 一行），`--no-progress` 关闭（`sync` 无参数，总是显示）。**`url` / `--base-url` 一律过 `util::normalize_base_url()`（去结尾 `/`）**：所有请求都是 `{url}/assist/api/…` 拼出来的，配置里多写一个 `/` 就会拼成 `//assist/…`，axum 对该路径一律回 404，而旧实现把「非 200」当成「库里没有」→ **整目录 PDF 全被报成「需上传（库中没有）」**（实测踩过）；现在 `api_lookup_by_doi` 返回 `Result<Option<..>>` 三态，请求失败记为 `Blocked`「未比对」而不再伪装成「库里没有」，非 200 还会带 `wrong_base_url_hint()` 提示检查端口/前缀/token 作用域 |
| `frontend/src/components/` | Vue 组件 — 见下方「前端架构 → 组件一览」 |
| `frontend/src/views/` | 页面视图 — 见下方「前端架构 → 路由」 |
| `frontend/src/router/index.ts` | Vue Router 配置（14 路由，`base: '/assist/'`） |
| `frontend/src/stores/` | Pinia 存储：`pipeline.ts`、`toast.ts`、`token.ts`、`error.ts` |
| `frontend/src/composables/` | 组合式函数：`useToast.ts`、`useRequireToken.ts`、`useResponsive.ts`、`usePagination.ts`、`useDebounce.ts` |
| `frontend/src/types/` | TypeScript 类型定义：`document.ts`、`config.ts`、`pipeline.ts` |
| `frontend/src/utils/` | 工具：`mathRenderer.ts`（KaTeX/MathJax 公式渲染）、`wosQuery.ts`（WoS 检索式：字段标签表 / 解析校验 / 高亮，检索式真相在后端）、`okbRef.ts`（笔记里的 `OKB #id` → 文献详情页链接，跳过代码块/行内代码/已有链接）、`markdownOutline.ts`（Markdown 标题大纲 + 行号，笔记「大纲」与用户文档页共用）、`docType.ts`、`docStatus.ts` |
| `frontend/src/api/` | API 客户端：`client.ts`、`documents.ts`、`pipeline.ts`、`chat.ts`、`admin.ts`、`config.ts` |
| `frontend/src/docs/` | 用户文档清单与加载器：`userDocs.ts`（`DOC_GROUPS` 分组/顺序/标题、`loadDocContent()` 用 `import.meta.glob('../../public/docs/*.md', { query: '?raw' })` 惰性读原文、`rawDocUrl()`） |
| `frontend/` | **Vue 3 + TypeScript SPA 前端**（Vite 8 构建，输出到 `frontend/dist/`，包管理器 `pnpm`） |
| `frontend/dist/` | 前端构建产物（`index.html`、`assets/`），由后端 serving |
| `data/` | 运行时数据（`okb_assist.db`、`_uploads/`、`tokens/`、`tmp/`（去重检测记录 `duplicate-scan.json`）等），由 `system.json` 模板决定路径；实际位置为 `backend-rs/data/`，已被 `backend-rs/.gitignore` 忽略 |
| `document/` | **开发文档**（同时是 **docsify 文档站**，由 `system.json` 的 `static_dirs` 挂到 `/document`）：`index.html`（docsify 入口）、`README.md`（首页/索引）、`_sidebar.md`（左侧目录）、`_404.md`、`assets/`（自有样式与登录守卫）；内容页 `build.md`（部署构建）、`webdav-plan.md`（网盘 WebDAV 同步方案与 TODO）、`db-status-removal-plan.md`（文献状态去库化）、`datalab.to.md`、`openwebui.md`、`qdrant.md`、`udisks2-automount.md`、`mineru4/`、`skills/`。**面向使用者的说明不在这里**（见下一行） |
| `frontend/public/docs/` | **用户文档（使用文档）** Markdown 原文：`user-management.md`（登录/令牌/用户管理）、`drive.md`（网盘）、`notes.md`（笔记与编辑权限）、`search.md`（高级搜索语法）、`mcp.md`（MCP 连接指南）、`mcp-tools.md`（工具列表）。`pnpm run build` 复制到 `dist/docs/`，可由后端直链 `/assist/docs/<file>.md`（`text/markdown`）；应用内在 `/assist/docs` 页渲染（见「用户文档页」）。导航顺序/标题在 `frontend/src/docs/userDocs.ts` |

## 配置（JSON 文件，非环境变量）

- `backend-rs/config.json`：服务配置（MinerU/LLM/向量库），运行时改后需调用 `reload_config()` 或 `/assist/api/config/reload` 端点才生效。
- `backend-rs/system.json`：系统配置，改后**必须重启进程**才生效（进程内缓存）。
- 配置读取层：`backend-rs/src/config_manager.rs`（带锁 + 进程内缓存）；`backend-rs/src/config.rs:Settings` 是单例代理，属性每次从 JSON 实时读取。
- 添加新配置字段时：在 `config_manager.rs` 的默认值中加默认值；若是敏感字段，扩展脱敏函数。
- `config.json` 的 `journal_aliases` 是**期刊别名表**（缩写 → 一组期刊全名，见下方「期刊别名」一节）：
  `PUT /assist/api/config` 会走 `services::journal_alias::validate` 严格校验（别名重复/空、期刊名为空一律 400），
  落盘前统一规范化（去空白、期刊名忽略大小写去重）。
- `config.json` 中 MinerU 配置支持多配置数组，通过 `active_mineru` 按 `name` 选择当前使用的配置。每个配置的 `max_tasks` 控制该 MinerU 服务的并发解析数（对应 `pipeline.rs` 中独立的 `MINERU_SEMAPHORE`），`task_timeout` 控制单任务超时，`page_chunk` 控制分片解析的每片页数（默认 100，见下方「MinerU 分片解析」），`download_timeout` / `download_retries` 控制解析结果包的下载兜底（默认 120 秒停滞超时 / 重试 3 次，见下方「解析结果包下载兜底」），`token` 为 API 认证凭据。
- 文件路径来自 `system.json` 的路径模板（含 `{id}` 占位符），在 `backend-rs/src/paths.rs` 解析，**不要**在 `Document` 模型里加路径列。

### MinerU 分片解析（`config.json` 的 `mineru[].page_chunk`）

官方精准解析 API 限制**单文件 ≤ 200 页**，超过会直接报错。为此每个 MinerU 配置多了一个
`page_chunk`（每片页数，**默认 100**，`0` = 不分片），前端「配置 → MinerU → 分片页数」可直接改：

```json
{ "mineru": [{ "name": "官方标准", "type": "official", "page_chunk": 100 }] }
```

- **何时切片**：`pdf_health::page_count()`（mutool / 内置 mupdf 的轻量结构检查，只读页数）
  得到的页数 > `page_chunk` 且 `page_chunk > 0`。读不到页数（mutool 不可用 / 文件损坏）时不切片、
  整份提交并打 `warn`；页数 ≤ `page_chunk` 时与以前完全一致（单任务 + 断点续传）。
- **切页方式（首选本地切）**：`mineru::plan_chunks()` 先用 `services/pdf_split.rs`（`mutool clean -ggg -D`
  按页切分）把 PDF 切到 `uploads/{id}/_split/part_NNN.pdf`，**每片只上传自己那部分**
  （总上传量 = 原文件大小，不像页码范围方案那样每片重传整份）。每片结果下载后临时 PDF 立即删除，
  切到一半失败会把 `_split` 整个清掉，不留半成品。
  `-D` 是**去加密**：国内学位论文常见「空用户口令 + AES-128」（CNKI / ReaderEx 导出），
  去加密后 MinerU 不会因权限位拒绝。
- **退路（没有 mutool 时）**：切页失败（未安装 mutool / 文件异常）自动退回「整份原文件 + 页码范围」，
  打 `warn` 说明原因；这条路径要求 API 支持页码参数，且**每片都要重传一次整份 PDF**。
  轻量 API（`official-lightweight`）不支持页码参数，此时只能整份提交（`warn` 提示可能触发页数上限）。
- **主流程**：`mineru::plan_page_ranges()` 生成 `1-100 / 101-200 / …` → `plan_chunks()` 决定每片的
  「文件 + 可选页码范围」→ `MinerUClient::parse_pdf_chunks()` 逐片「提交 → 轮询 → 下载」到
  `uploads/{id}/chunk_NNN/` → `merge_chunk_results()` 按页序拼接 Markdown、合并图片为单一 `images.zip`
  （同名**不同内容**的图片改名为 `chunkN__原名` 并同步改写正文引用）。产物与单任务结果同形，
  直接交给 `finish_parse_result()`，所以后续 extract/index 完全无感。
- **页码参数（退路）因 API 而异**，统一走 `submit_parse_task_with_range()`：
  `local` → `files[].page_range`；`official` → **`files[].page_ranges`（必须放在 `files[]` 条目里，
  放顶层会被静默忽略、返回整份文档——实测踩过）**；`datalab` → multipart 的 `page_range`；
  `official-lightweight` → `supports_page_range()` 为 false。
- `task_timeout` 在分片模式下**按片计时**（每片各自一份超时），不是整份文档的总超时。
- 分片模式不写 `mineru_task_id`：一次调用里串行跑完所有分片（进入分片前会清空），
  进度按「已解析页数 / 总页数」上报（`track_task_progress` + `track_task_clear_progress`，
  文案「分片解析中：已解析 x/y 页」）。进程重启后需重新触发解析，但**已下载的分片结果会被复用**（见下条）。
- **分片结果复用（断点续跑）**：每片结果写完会在 `uploads/{id}/chunk_NNN/chunk.json` 落一个缓存标记，键是
  「分片文件 sha256 + 页码范围 + 分片方式 + MinerU 类型/档位/URL」。重跑时键一致就直接复用那份 Markdown、
  **不再重新提交解析**（官方 API 每次重解析都扣额度，而下载超时/进程重启与解析结果无关）。
  换了 PDF（字节变了）、改了档位、或调了 `POST /pipeline/reset/:id`（会连同 `uploads/{id}` 一起清掉）即失效。

### 解析结果包下载兜底（`services/fetch.rs`，`mineru[].download_timeout` / `download_retries`）

历史问题（实测于 OrangePi + 家庭宽带）：解析结果 ZIP 下载时不时报
`读取 ZIP 响应体失败: request or response body error: operation timed out` →
`分片解析失败: 分片 1/3 获取结果失败: …`。根因不是 MinerU 慢，而是 MinerU 客户端原来**只有一个**
带 `.timeout(120s)` 的 `reqwest::Client`，而这个超时是**整个请求（含响应体读完）**的时限，
几十 MB 的 ZIP 在慢链路上读不完就被掐断，而且失败后**没有任何重试**（整个文档直接判死，已解析的分片全丢）。

现在**控制面与数据面分开**（`MinerUClient` 有两个客户端，`DatalabClient` 同理）：

| 客户端 | 用途 | 超时 |
|---|---|---|
| `http` | 提交任务、轮询状态、读 JSON | 整体 120s + 连接 15s |
| `http_stream`（`fetch::stream_client()`） | **上传 PDF / 下载结果包 / 下载 Markdown** | 只有连接 20s，**无整体超时**；读多久由「停滞超时」控制 |

`fetch::download_to_file()` 是唯一的结果包下载入口，兜底四件事：

1. **流式落盘**：边读边写 `result.zip.part`，成功后才 rename 成 `result.zip`（不会把截断的包当完整结果），
   也不再 `resp.bytes()` 把整包读进内存（小内存设备不再有 2–3 倍文件大小的内存峰值）；
2. **停滞检测**：`download_timeout` 秒（默认 120，`0` = 不限）内**没有任何字节进账**才算失败——
   慢但一直在动的下载会一直等到下完，不会在 120 秒处一刀切；
3. **重试 + 断点续传**：失败后按 `download_retries`（默认 3）重试，重试用 `Range: bytes=N-` 续传，
   只补没下完的部分；服务端不理 Range（回 200）时自动从头写；回 416 时丢弃半成品从头下；
4. **进度与失败原因进日志**：每 5 秒一条 `下载中: x / y (n%)`，失败打「第 n/N 次下载失败: 原因」。

额外两层兜底：`MinerUClient::get_task_result_with_retry()`（分片取结果失败后最多再补 2 次，
重新查 `zip_url` 并继续下载，**不重新解析**）；解析结果解压改为从磁盘文件读（`extract_from_zip_file`），
分片合并的图片也只记「最终名 → 源路径」（`save_images_zip_from_entries`），不再把上千张图全塞进内存。

> 结论：看到 `读取 ZIP 响应体失败 … operation timed out` 时先看前面有没有 `下载中: …` 进度——
> 有进度就是链路慢（把 `download_timeout` 调大或保持默认即可），没进度且连续重试都失败才是网络/服务端问题。

### LLM / 信息补全 / Embedding 配置（`config.json`）

三套模型配置相互独立，互不影响：

- `llm.models`：**LLM 模型池**（数组，每项 `{name, protocol, url, key, model, tool_mode?}`）。前端「问答」tab（工具页 `/assist/tool/chat`）用它在池中选择模型对话（见下方「问答（Chat）」）。`name` 用于其他配置引用；`tool_mode`（`auto`/`native`/`prompt`，缺省 `auto`）控制该模型的工具调用协议。
- `llm_extract`：**信息补全（元数据抽取）专用模型**，字段 `{from, protocol, url, key, model}`。**留空的字段从 `from` 指定的模型池条目继承**（`from` 为空或未命中则取第一项）；`model` 也可留空继承。
  同一段还存放与模型无关的**抽取策略**：`prompt`（自定义提示词模板，空 = 内置默认，支持 `{content}` / `{metadata}` 占位符）、`max_input_chars`（送入模型的正文最大字符数，默认 6000）、`max_tokens`（默认 2048）、`overwrite`（默认 `true`；`false` = 只补空字段）。
- `vector_dbs[].embedding`：**Embedding 配置**，字段 `{protocol, url, key, model}`，每个向量库各自一份，**与 LLM 模型池完全独立**。字段缺失时使用自身默认值（`protocol` = `ollama`、`url`/`key` 为空、`model` = `nomic-embed-text`），不从模型池继承。
- 解析入口（`backend-rs/src/config.rs`）：`Settings::llm_models()`、`Settings::llm_extract_config()`、`Settings::extract_client()`、`Settings::extract_options(existing)`（提示词模板 + 截断长度 + `overwrite`）、`Settings::embedding_config_for(vdb)`；模型类均返回 `ModelEndpoint`（可 `.client()` 得到 `LlmClient`）。
- **协议差异由 `LlmClient`（`backend-rs/src/services/llm.rs`）内部处理**，调用方无需关心：
  - Ollama 原生：`/api/generate`、`/api/embed`、`/api/tags`；生成结果取 `response`，向量取 `embeddings`（**元素是裸数组**）。
  - OpenAI 兼容：`/v1/chat/completions`、`/v1/embeddings`、`/v1/models`；生成结果取 `choices[0].message.content`，向量取 `data[].embedding`（按 `index` 排序）。
  - OpenAI 协议的 `url` 未以 `/v1` 结尾时自动补全（如 `http://127.0.0.1:11434` → `http://127.0.0.1:11434/v1`）。
- **配置归一化**（`ConfigManager::load_service_config()` → `normalize_service_config()`，作用于磁盘原始内容、与默认值合并之前，幂等）只补齐结构性缺省值，不识别任何历史格式：
  - `llm.models` 必须是数组，每项补齐 `name`（`model-N`）与 `protocol`（`ollama`）；文件未提供 `llm` 时不凭空创建空池，否则会盖掉默认模型池（`deep_merge` 对数组是整体替换）。
  - 各向量库 `embedding` 补齐 `protocol`（`ollama`）、`url`/`key`（空串）、`model`（`nomic-embed-text`）。
  - `users` 段必须是对象、`items` 必须是数组。
- 前端对应组件：`LlmConfigSection.vue`（模型池增删/排序/单项连接测试）、`LlmExtractConfigSection.vue`（`from` 选择 + 继承占位符 + 生效值预览 + 提示词模板/截断长度/`overwrite` 开关）、`VectorDbConfigSection.vue`（每个向量库的嵌入协议/URL/Key/模型）。连接测试走 `/assist/api/config/test`：`type=llm` 用请求体参数（表单实时测试），`type=llm_extract` 由服务端按已保存配置（含继承）解析。
- **敏感字段写 `!cat <path>` 引用，不要把密钥写进 JSON**：`mineru[].token` 以及 `llm.models[].key` 都支持以 `!` 开头的值 —— `resolve_token()`（`backend-rs/src/utils.rs`）会读取 `!cat <path>` 指向的文件（路径相对进程 `cwd`，即 `backend-rs/`）并去首尾空白，结果进程内缓存。**LLM 密钥的解析发生在 `ModelEndpoint::client()` 与连接测试的 `test_llm()`**，因此 `config.json` 与 `/assist/api/config` 里只会出现 `!cat ./data/tokens/xxx` 这样的引用，不回显真实密钥；密钥文件放在 `backend-rs/data/tokens/`（已被 git 忽略）。
- 服务状态端点键为 `llm`（不再是 `ollama`），如 `/assist/api/admin/services/status` 返回 `{mineru, llm, fastembed, vector_dbs, qdrant}`；其中 `llm` 探测的是**信息补全所用的端点**（含 `protocol`/`url`/`model`/`models`）。
- `PUT /assist/api/config` 会校验 `llm.models` 每项都有非空 `url` 与 `model`，否则返回 400。`llm_extract` 不做校验（空值即继承）。

### PDF 解析引擎（`config.json` 的 `pdf` 段）

PDF 相关能力（元数据/Info 字典/正文抽取、PDF 信息报告、**PDF 健康检查**）有两套实现，**运行时**按配置选：

```json
{ "pdf": { "engine": "mutool" } }
```

| `engine` | 实现 | 何时可选 |
|---|---|---|
| `mutool`（默认） | 外部命令行 `mutool`（`system.json` 的 `mutool_path`） | 永远可选 |
| `mupdf` | 内置 `mupdf` 库 | 仅当二进制用 `--features mupdf` 编译 |

- 解析入口：`services/pdf_engine.rs` —— `configured()`（只反映配置值）、`active()`（配置值 + 编译特性兜底，选 `mupdf` 但没编入 feature 时自动回退 `mutool`）、`MUPDF_AVAILABLE`（`cfg!(feature = "mupdf")`）。
- **两套实现始终编译**（mutool 路径只依赖 `std::process::Command`），`pdf_meta` / `pdf_health` 的公共入口按 `active()` 分发；`mupdf` 那份仍在 `#[cfg(feature = "mupdf")]` 下。
- 保存时校验：`engine` 只接受 `mutool` / `mupdf`，否则 400；选了 `mupdf` 但当前二进制没编入 feature 也返回 400（回退只用于「配置值来自换过的二进制」这种场景，不在写入口悄悄改写用户选择）。
- `GET /assist/api/config` 额外下发只读的 `pdf_capabilities: {mutool: true, mupdf: bool, active: "mutool"|"mupdf"}`，前端据此禁用「内置 mupdf」选项并标出实际生效的引擎。
- 前端：`components/config/PdfEngineSection.vue`（单选卡片 + 生效中/不可用标记；选 mupdf 时提示「检不出可修复的 xref 损坏」）。
- **版本展示**：日志页「系统版本」的数据来自 `GET /assist/api/admin/` 的 `pdf` 字段 ——
  `{engine:{configured,active,label}, mutool:{path,available,version,error}, builtin_mupdf:{available,version}}`。
  `mutool` 由 `services/pdf_engine.rs::mutool_version()` 在请求时跑一次 `mutool -v`（5s 超时、`kill_on_drop`；
  mutool 把版本打到 **stderr**，所以 stdout/stderr 都看）；`builtin_mupdf.version` 是 `Cargo.toml` 里
  `mupdf` 依赖的版本号（`build.rs` 解析后注入 `MUPDF_CRATE_VERSION`），`builtin_mupdf.available` 是
  `cfg!(feature = "mupdf")`，未编入时前端不显示这个标签。

### 用户与认证（`config.json` 的 `users` 段）

用户数据存在 `config.json` 的 `users` 段，由 `backend-rs/src/users.rs` 独占读写（其他代码不要直接改这段）：

```json
{
  "users": {
    "version": 1,
    "allow_registration": true,
    "require_approval": true,
    "registration_role": "view-only",
    "registration_mcp": true,
    "session_ttl_hours": 168,
    "items": [
      {
        "id": "u_3c420f47d351178f",
        "username": "admin",
        "display_name": "管理员",
        "role": "admin",
        "status": "active",
        "mcp": true,
        "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$…",
        "must_set_password": false,
        "api_tokens": [
          { "id": "at_0ba285287ecd", "label": "zotero", "token_sha256": "…", "scope": "api",
            "created_at": "…", "last_used_at": null },
          { "id": "at_0ba285287ece", "label": "mcp", "token_sha256": "…", "scope": "mcp",
            "token": "okb_…（明文，仅 MCP 令牌有）",
            "created_at": "…", "last_used_at": null }
        ],
        "created_at": "…", "updated_at": "…",
        "failed_logins": 0, "locked_until": null
      }
    ]
  }
}
```

- **密码**：Argon2id PHC 字符串（`Argon2::default()` = m=19456,t=2,p=1），`password_hash` 永不出现在任何 API 响应/日志中（统一走 `User::to_public_json()`）。
- **长期凭证**：鉴权始终只认 `sha256`（`token_sha256`）。明文留存策略按作用域区分：
  - **`scope = mcp`**：**额外存明文字段 `token`**（`ApiToken::token`），并随 `to_public_json()` 回显（响应字段 `api_tokens[].token`）。
    这样账户页与「工具 → MCP 配置」页可以随时回显令牌，直接填进 MCP 客户端配置；
    `ApiToken::plaintext()` 保证只有 MCP 作用域才会吐出明文（API 令牌即使字段有值也不回显）。
    改版前签发的 MCP 令牌没有该字段（哈希不可逆），前端按「明文不可恢复，请重新签发」处理。
  - **`scope = api`**：只存哈希，明文**只在签发响应里出现一次**。
  - 两种来源：
  - **自动生成**：`okb_<32B base64url>`（`users::generate_api_token()`）；
  - **用户自定义**：请求体带 `token` 字段，按 `users::validate_token_plaintext()` 校验 —— 长度
    `MIN_TOKEN_LEN..=MAX_TOKEN_LEN`（8–256 字符）、仅可见 ASCII（`is_ascii_graphic()`，禁止空格/中文/控制字符），
    并**全局唯一**（同一明文不能登记到两个账号，`UserError::TokenTaken` → 409）；同一用户重复登记幂等。
    自定义时建议只用 `[A-Za-z0-9_-]`：静态目录的 `okb_static` cookie 只接受 URL-safe 字符，
    含 `.`/`!` 等字符的令牌走 `?token=` 能认证，但页内相对资源拿不到 cookie。
- **令牌作用域（`scope`，严格二选一）**：`api`（可调 `/assist/api/*`、**不能**调 MCP）/
  `mcp`（可调 `/assist/mcp`、**不能**调 `/assist/api/*`）。`TokenScope` 缺字段默认 `api`（最小权限）。
  `resolve_principal` 把它算成 `Principal.api` / `Principal.mcp`（后者还需 `用户.mcp = true`）；
  `token_middleware` 对 `Principal.api == false` 的令牌返回 401 `code: mcp_only_token`，
  `static_files::authorize` 同样要求 `p.api`。**会话 token（密码登录）不受限**：`api = true`，`mcp = 用户.mcp`。
- **状态**：`pending`（待审核）/ `active` / `disabled`（禁用后会话与令牌立即失效）。
- **自助注册默认权限**：角色取 `registration_role`（不允许 admin），MCP 权限取 `registration_mcp`（**默认 `true`**，即注册即具备 MCP 权限；管理员可在用户管理页关闭或逐个用户调整）。
- **不变量**：至少保留一个 `active` 的 `admin`；最后一个管理员不能降级/禁用/删除（`UserError::LastAdmin` → 409）。
- **登录防护**：连续失败 5 次后按 `30s * 2^n` 指数退避写 `locked_until`（上限 1h）；登录/注册各有内存滑动窗口限流；用户名不存在时跑一次等时 Argon2 校验（`users::verify_dummy`）防枚举。

#### 会话（`session.rs`）

- 密码登录签发 `sess_<32B base64url>`，存**进程内存**（`SessionStore`，`Mutex<HashMap>`），重启即失效。
- TTL 取自 `users.session_ttl_hours`（默认 168h）并**滑动续期**：每次成功校验把 `expires_at` 推到 `now + ttl`，空闲超期才失效。
- `validate()` 顺带惰性清理过期会话；用户被禁用/删除时会话立即作废（`resolve_principal` 里顺手 `revoke`）。

#### 鉴权链路（`main.rs::token_middleware`）

仅保护 `/assist/api/*`，顺序：

1. `/image/` 图片 URL 放行（注入 `ViewOnly`）；
2. **未初始化门禁**：`auth::is_initialized()` 为 false（没有任何 active admin）时，除 `/auth/status|bootstrap` 外一律 401（`code: not_initialized`）；
3. 公开端点放行：`/assist/api/auth/{status,login,register,bootstrap}`；
4. 受信任子网：**仅当** `system.json` 的 `trusted_subnet_enabled = true` 且 IP 命中 `trusted_subnets` 时，注入 `Principal::local(trusted_subnet_role, true)`；
5. `auth::resolve_principal()`：`sess_` 前缀 → 会话表；否则按 sha256 匹配用户 `api_tokens`；
6. 未命中 → 401。

命中后注入 **三样** Extension：`auth::Principal`（新代码用）、`auth::Role`（兼容既有 40+ 处 `Extension<Role>`）、`auth::OwnerKey`（会话归属，`u:<user_id>`，免鉴权为 `local`）。

#### 启动引导（`main()`）

首个管理员**只**由前端初始化页调 `POST /assist/api/auth/bootstrap` 创建；`system.json` 里没有任何全局凭据字段。启动时没有 active admin 只打一条 `warn`。

#### 接口一览

| 方法 | 路径 | 权限 | 说明 |
|---|---|---|---|
| GET | `/assist/api/auth/status` | 公开 | 初始化状态、用户数/待审核数、注册策略、会话 TTL |
| POST | `/assist/api/auth/bootstrap` | 无 admin 时 | 创建首个管理员并登录 |
| POST | `/assist/api/auth/register` | 公开（受开关控制） | 自助注册 → 默认 `pending` |
| POST | `/assist/api/auth/login` | 公开 | 用户名+密码 → 会话 token |
| POST | `/assist/api/auth/logout` | 已登录 | 撤销当前会话 |
| GET | `/assist/api/auth/me` | 已登录 | 当前主体（含令牌元数据，无哈希）＋ `permissions` / `must_set_password`；**前端用它做 Token 登录与启动恢复**，成功时顺带下发 `okb_static` cookie |
| POST | `/assist/api/auth/password` | 已登录 | 改密（撤销该用户全部会话；有密码时需 `old_password`） |
| GET/POST | `/assist/api/auth/tokens` | 已登录 | 查看/签发**自己的**令牌（`{label, scope: api\|mcp, token?}`，`token` 留空自动生成） |
| DELETE | `/assist/api/auth/tokens/:id` | 已登录 | 撤销自己的令牌 |
| GET | `/assist/api/admin/users` | admin | 用户列表（`?status=`），返回 `count/pending/users` |
| POST | `/assist/api/admin/users` | admin | 新建用户 |
| PUT/DELETE | `/assist/api/admin/users/:id` | admin | 改角色/状态/mcp/备注名；删除（级联撤销会话） |
| POST | `/assist/api/admin/users/:id/approve` | admin | 审核通过 |
| POST | `/assist/api/admin/users/:id/password` | admin | 重置密码（`revoke_tokens` 可选） |
| GET/POST | `/assist/api/admin/users/:id/tokens` | admin | 查看/签发该用户令牌（请求体同上） |
| DELETE | `/assist/api/admin/users/:id/tokens/:token_id` | admin | 撤销 |
| GET/PUT | `/assist/api/admin/users/settings` | admin | 注册策略 / 会话 TTL |

- `GET /assist/api/config` 不再返回 `users` 段，只给 `users_summary: {count, pending, allow_registration}`；`PUT /assist/api/config` 也无法改写 `users`（`ConfigManager` 的 `PROTECTED_CONFIG_SECTIONS`）。
- CLI 兜底：`okb_assist --reset-password <用户名> --new-password '<密码>'`（省略密码则从 stdin 读）。

#### MCP 鉴权（`mcp_server.rs`）

依次接受：用户会话（`mcp = 用户.mcp`）/ **MCP 权限的个人令牌**（`Principal.mcp = 用户.mcp && scope == mcp`）→ 受信任子网（需 `trusted_subnet_enabled`）。**不再有全局 `mcp_token` 入口**；`scope = api` 的令牌调 MCP 会被拒（`Unauthorized`），未开 MCP 的用户返回 `Unauthorized: MCP access not granted`。

### 用户网盘（`config.json` 的 `drive` 段 + `system.json` 的 `drive_root`）

每个用户有独立私有目录，另有管理员创建的**公有文件夹**（按**角色阈值**授权）。网盘与文献库
（`documents` / 解析流水线 / 向量库）**完全独立**：上传到网盘的文件不会入库、不会解析。

#### 存储布局

```
{drive_root}/users/{user_id}/...        # 私有：只有本人可读写
{drive_root}/_public/{folder_id}/...    # 公有：按 read_role / write_role 阈值判定
```

路径全部来自 `system.json` 的 `drive_root`（解析规则同 `static_dirs[].dir`：相对路径按 `cwd`、
绝对路径原样使用、支持 `{system_dir}` 与 `{env:VAR}` 变量，改后需重启），目录懒创建。

#### 策略（`config.json.drive`）

```json
{
  "drive": {
    "enabled": true,
    "max_upload_mb": 200,
    "default_quota_mb": 0,
    "quota_overrides": { "u_3c420f47d351178f": 5120 },
    "public_folders": [
      { "id": "pf_1a2b3c4d", "name": "团队资料",
        "read_role": "view-only", "write_role": "admin",
        "created_at": "2026-01-01T00:00:00Z" }
    ]
  }
}
```

- **角色阈值**：等级 `admin(3) > view-upload(2) > view-only(1)`，`角色等级 >= 阈值` 即可读/写。
  例：`read_role=view-only` + `write_role=admin` = 全站可读、仅管理员可写。
- **配额**：`default_quota_mb`（0 = 不限），`quota_overrides` 按 `user_id` 覆盖（值 `0` = 该用户不限）。
  统计方式为遍历该用户私有目录累加文件大小；**配额只约束私有目录**。
- **`drive` 是受保护段**：`ConfigManager::PROTECTED_CONFIG_SECTIONS = ["users", "drive"]`，
  `PUT /assist/api/config` 无法改写它；所有写操作走 `ConfigManager::update_section("drive", ..)`
  （加写锁 → 读盘 → 只改这段 → 原子写）。

#### 接口

| 方法 | 路径 | 权限 | 说明 |
|---|---|---|---|
| GET | `/assist/api/drive` | 已登录 | 概览：开关、配额、当前用户可访问的公有文件夹（含 `can_write`） |
| GET | `/assist/api/drive/list?scope&path` | 已登录 | 列目录（`scope=private` 或 `public:<id>`），返回面包屑/占用/上限 |
| POST | `/assist/api/drive/upload` | 已登录 | multipart：`scope`、`path`、可选 `overwrite`（`true` = 同名直接覆盖，缺省 false 仍自动加 `(1)`）+ 一个或多个 `file`（字段顺序敏感，`overwrite` 必须在 `file` 之前） |
| POST | `/assist/api/drive/mkdir` | 有写权限 | 新建文件夹 |
| POST | `/assist/api/drive/rename` | 有写权限 | 重命名 |
| POST | `/assist/api/drive/move` | 有写权限 | 移动到目录（同名自动加 `(n)` 后缀） |
| DELETE | `/assist/api/drive/file?scope&path&recursive` | 有写权限 | 删除；非空目录需 `recursive=1` |
| GET | `/assist/api/drive/download?scope&path&token` | 已登录 | 附件下载（支持 Range） |
| GET | `/assist/api/drive/raw?scope&path&token` | 已登录 | 内联预览（图片/PDF；非可预览类型强制下载防 XSS） |
| GET | `/assist/api/drive/text?scope&path` | 已登录 | 文本预览（≤512KB，超长 `truncated=true`） |
| GET/POST | `/assist/api/admin/drive/folders[/:id]` | admin | 公有文件夹列表/创建（`PUT` 改名称与阈值，`DELETE ?force=1`） |
| GET/PUT | `/assist/api/admin/drive/quotas[/:user_id]` | admin | 配额总览/设置（`{quota_mb, clear}`） |
| GET/PUT | `/assist/api/admin/drive/settings` | admin | `enabled` / `max_upload_mb` / `default_quota_mb` |

- `download`/`raw` 支持 `?token=`（`<img>`/`<iframe>` 无法带 `X-Token` 头），由中间件的查询参数解析兜底。
- 上传上限：`routers::drive::body_limit_bytes()` 计算 `DefaultBodyLimit`（10 个文件 + 1MB 余量，上限 512MB），
  单个文件另按 `max_upload_mb` 边读边校验；先写 `.upload-*.part` 再 rename，超限/失败即删除临时文件。
- 若要让新的 `max_upload_mb` 完全生效需重启（body limit 在启动时计算）。

#### 路径安全（`services/drive.rs`）

- `validate_name()`：拒绝 `/`、`\`、`..`、`.`、控制字符、>200 字节；
- `sanitize_rel_path()`：逐段过滤空段/`.`，拒绝 `..`/绝对路径/控制字符/超长（1024 字节）；
- `resolve_path()`：拼接后对**最近的已存在祖先**做 `canonicalize()`，必须仍在作用域根内（防符号链接逃逸）；
- `validate_folder_id()`：`[A-Za-z0-9_-]{1,32}`（同时用于 `user_id` 与 `folder_id`）；
- 列目录时跳过符号链接；删除时禁止删除作用域根目录。

#### 前端

- `views/DriveView.vue`（`/assist/drive`，全部角色）：左侧作用域（我的网盘 + 公有文件夹，标注可写/只读），
  右侧文件表（进入目录 / 预览 / 下载 / 重命名 / 移动 / 删除）、拖拽上传 + 进度、配额条；
  预览支持图片、PDF、文本/Markdown（文本走 `/drive/text`）；只读作用域不显示写操作按钮。
- `views/DriveAdminView.vue`（`/assist/drive/admin`，admin）：网盘开关/单文件上限/默认配额、
  公有文件夹增删改（名称 + 读写阈值）、逐用户配额覆盖。
- `api/drive.ts`、`types/drive.ts`；导航「网盘」（`/assist/drive/admin` 仅 admin 可见）。

### 笔记（`routers/notes.rs` + `views/NotesView.vue`）

轻量的 **Markdown 笔记**，与文献库/网盘完全独立（不入库、不解析、不进向量库）。

- **可见性**：所有登录用户看到全部笔记（列表 + 正文），没有私有可见性。
- **编辑权限（`notes.permission`，三档 + 唯一词表）**：
  - `readonly`（不可编辑）：内容锁定 —— 除管理员外**任何人**都不能改标题/正文，**创建者也不能**；
    但创建者/管理员仍可改权限（否则永久锁死）与删除；
  - `owner`（默认，仅创建者可编辑）：创建者 + 管理员可改；
  - `all`（所有人可编辑）：所有登录用户可改。
- **删除**只允许创建者/管理员（`all` ≠ 所有人可删）；**改权限**只允许创建者/管理员。
- **管理员是超级权限**：任何笔记都能改、能删、能改权限（`routers::notes` 的 `can_edit` / `can_delete`）。
- **权限判定只在服务端**：列表/详情直接下发 `mine` / `can_edit` / `can_delete` 与 `permission_label`，
  前端不再按角色重算（与 `doc_type` / `i18n` / `file_state` 同一套规矩）。
- **存储**：SQLite `notes` 表（`database.rs::init()` 建表 + `idx_notes_updated_at` / `idx_notes_owner`），
  正文上限 1 MiB；`updated_at` 用**毫秒** RFC3339（`notes::now_ts()`）—— 秒级时间戳下乐观并发形同虚设。
- **乐观并发**：`PUT` 可带 `base_updated_at`，不一致返回 409 `{code:"conflict", updated_at}`；
  不带 = 强制覆盖（前端「仍然覆盖」按钮）。
- 接口（全部需登录，所有角色可用）：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/assist/api/notes` | 列表：`?q=` 关键词（标题/正文，LIKE 已转义 `% _ \`）、`?mine=1`、`?permission=`、`?limit=&offset=`；响应含 `permissions` 词表 |
| POST | `/assist/api/notes` | 新建（`{title?, content?, permission?}`，标题留空取正文首行；默认 `owner`） |
| GET | `/assist/api/notes/:id` | 详情（含 `content`） |
| PUT | `/assist/api/notes/:id` | 保存（`{title?, content?, permission?, base_updated_at?}`；内容受编辑权限约束，权限只允许创建者/管理员改） |
| DELETE | `/assist/api/notes/:id` | 删除（创建者或管理员） |

- 前端 `views/NotesView.vue`（路由 `/assist/notes/:id(\d+)?`，导航「笔记」）：左列表（搜索 / 只看我的 / 权限徽标）+ 右正文；
  **阅读优先**：打开笔记默认阅读态（`MarkdownViewer` + KaTeX），只有点「编辑」才进编辑态
  （`AceEditor` 自带 Markdown 分屏预览），保存成功后自动回到阅读态；新建笔记直接进编辑态。
  **URL 是打开哪篇笔记的真相**：`/assist/notes/<id>`（列表态 `/assist/notes`），点开笔记/保存出新 id
  用 `router.push`（后退可回上一篇），新建/删除等状态变化用 `router.replace`；直接打开带 id 的地址、
  前进/后退都按 `route.params.id` 载入（不存在/无权限时退回列表态），`onBeforeRouteUpdate` 先确认未保存草稿，
  取消则地址停在原处（vue-router 会回滚 popstate）。**新增入口不要绕过 `syncUrl()` / `loadNote()`**。
  移动端（≤768px）列表与正文二选一；有未保存修改时切笔记/离页/关标签页都会先确认。
  **左侧栏可整体收起 + 两个页签**：「◀ 侧栏」切换 `sidebarOpen`（桌面，写 `localStorage.okb_notes_sidebar_open`），移动端同一个按钮改的是 `listOpen`；
  可见性统一走 `panelVisible`（桌面看 `sidebarOpen`、移动端看 `listOpen`），**折叠时只改 CSS 不行** ——
  `v-show` 不隐列宽，必须同时给 `.nv-body` 加 `no-sidebar`（`grid-template-columns: minmax(0, 1fr)`）。
  页签「列表 / 大纲」写 `localStorage.okb_notes_side_mode`；大纲来自 `utils/markdownOutline.ts::extractMarkdownHeadings()`
  （与 `DocsView` 的标题扫描共用同一份实现，文档站传 `maxLevel = 4` 与它只渲染 h1–h4 对齐），
  编辑态用草稿实时算；跳转在阅读态是「只滚 `.nv-preview`」（**不要用 `scrollIntoView`**：它会连带滚动整个页面，顶栏被盖住），
  编辑态走 `AceEditor.revealLines()`；`onPreviewScroll` 做滚动高亮（阈值 +20px，顶部尚未到第一个标题时算第 0 条）。
- **`OKB#id` 自动成链**（只在阅读态渲染时做，**不写回笔记**）：`frontend/src/utils/okbRef.ts::linkifyOkbRefs()`
  把普通文本 `OKB#123` / `OKB #123` 转成 `[OKB#123](https://<当前站点>/assist/detail/123)`
  （**绝对 URL**：`okbRefHref()` 拼 `window.location.origin`，域名随部署走，拷到别处也能点开），
  `NotesView` 用 `computed` 算出行 `previewContent` 再交给 `MarkdownViewer`；预览容器上的 `onPreviewClick`
  把**同源且以 `/assist/` 开头**的链接（相对/绝对都算）拦成 `router.push`（不整页刷新）。
  - 语法：`OKB` + **最多一个空格** + `#` + 数字（正则 `OKB ?#(\d+)`，`#` 与数字之间不能有空格）；
    链接文字保留原文空格。两个空格、`OKB # 123` 都不转（有回归用例的约定，改 `okbRef.ts` 时注意）。
  - **开关**：笔记页顶部「OKB#id 链接」chip（`linkifyEnabled`，`localStorage.okb_notes_okb_links`，默认开启）；
    关闭时 `previewContent` 直接用原文。
  - 转换会跳过围栏代码块、行内代码、已有链接/图片、`<…>` 标签与「前后非边界」的情况，只认大写 `OKB`；
    **要改语法/规则就改 `okbRef.ts`**（纯函数、无 Vue 依赖），不要另写一份正则。
- 用户文档：`frontend/public/docs/notes.md`（**讲用户怎么用**，设计/取舍留在本节）。

### PDF 元数据启发式抽取（`services/pdf_meta.rs`）

> ⚠ **注意（实测结论，别把它当批量工具）**：PDF 启发式抽取处理**非英文文献时很耗时、而且常常不可靠**
> （缺 ToUnicode 的字体、双栏版面、学位论文封面版式都会让题名/作者/年份跑偏，且 `mutool draw -F text`
> 会把整份正文抽一遍）。因此结果**只能当参考**，落库后需人工在「文档管理 → 编辑元数据」核对；
> **不适合批量运行**——批量补元数据请用启发式 Markdown 抽取（`?method=heuristic`，只读引用格式/DOI）
> 或大模型抽取，不要对整库逐篇循环 `POST /pipeline/extract-pdf-meta/:id`。

上传/解析时先用规则从 PDF 里抽题名、作者、年份、DOI、刊名、卷期页、摘要、关键词（不需要 LLM，也不依赖 MinerU），
抽到的字段按「只补空」落库（`pipeline.rs` 的 `run_extract_pdf_meta` 与 `services::i18n::fill_doc_missing`）。
**语义：基础列存 PDF 主要语言，翻译统一进 `i18n` JSON**（英文文献没有翻译）：
`title`/`authors`/`journal`/`keywords`/`abstract` 是主语言，英文译名写
`i18n = {"en":{"title":…,"authors":…,"journal":…,"keywords":…,"abstract":…}}`（见下方「双语元数据（i18n）」）。

抽取按可靠性从高到低分层，先到先得、后面的只补空：

1. **引用块**（最准，很多期刊首页/页脚自带）：`引用格式：/引用本文：/Cite this article as:`（冒号可省）后面那段，
   再解析 `作者．题名[J/OL]．刊名，年，卷（期）：起-止`；没有 `[J]` 标记时退化为「作者．题名．刊名，年，卷（期）：页」。
   页码范围支持 `- – — ‐ ‑ − ⁃ ~ ～`，期号允许 `S1` 这类。
2. **显式字段标签**：`题目：/论文题目:/作者:/DOI:`（期刊「网络首发」封面版式）。
3. **版面推断**（仅 mutool 引擎）：`mutool draw -F stext` 读**首页**逐行字号，最大字号且不是刊头/封面字段/作者行的视为题名，
   同量级（≥0.7 倍）的后续行接着拼（最多 3 行，重复描边行会去重）；作者取「字号小于题名、形似人名、离题名最近」的一行。
   刊名 = 短中文行 + 与其行距/字号相近的英文行（`AIR & SPACE DEFENSE` 这种）。
4. **行序兜底**：没有字号信息时按文本行顺序猜（`title_from_text_order` / `authors_from_text`）。
5. **文件名兜底**：题名抽不到（扫描件/乱码 PDF）时用文件名（去掉 `_作者` 尾缀、开头的 `20220725` 日期与 ` (1)` 序号）。

几个**必须保留**的清洗规则（都是被真实样本教出来的）：

- `is_garbage_text`：字体没带 ToUnicode 的 PDF 会抽出成片乱码，实义字符（汉字/字母/数字）占比 < 55% 的行既不能当题名也不能当作者；
  占比按**去空白**后的文本算（中文宽间距不是乱码）。
- `compact`：去空白 + 去私有区字符（U+E000–U+F8FF）。字体映射残留的私有区占位符会把「导 师」打断成「导\uE5E5师」，
  导致封面字段识别失效。
- `has_common_surname`：中文姓名必须以常见姓氏（百家姓 + 复姓表 `SURNAMES`）开头，否则「障碍物」「与状」「方案」这类版面碎片会被当作者；
  整行一个常见姓氏都没有时才整行否决（宽松保留，避免稀有姓氏丢失）。
- `COVER_FIELDS` / `COVER_LABEL_PREFIXES` / `JUNK_TITLES` / `NAME_BAD`：学位论文封面（`论文题目` `作者姓名` `指导教师` `学号` `密级`
  `分类号` `万方数据` `MASTER THESIS` …）既不能当题名也不能当作者，能剥掉前缀的就剥掉（`strip_cover_prefix` / `strip_row_labels`）。
- 年份：年份候选来源依次是引用块、首页日期行（取最大）、全文（截到「参考文献」之前）四位数、Info 字典 `CreationDate`；
  比 `CreationDate` 旧 5 年以上时改信 `CreationDate`（正文年份多半来自参考文献），且不允许晚于当前年 + 1。
- DOI 兼容「10. 19942/j. issn. …」这种被空格拆开的排版，以及从 `/`、`-`、`_`、`.` 处断行的情况：
  `join_wrapped_doi_lines()` 先把「本行已有 `10.xxxx/` + 行尾是折断点 + 下一行整行都是 DOI 字符集」的
  折行拼回，`extend_doi_over_space()` 再处理版式抽取把两行合成一行、中间留空格的情形
  （`doi:10.3969/j. issn.1007-130X.2024.12.001`）。**版面行与纯文本各扫一遍取更长的那个**，
  并且 `apply_labels` 的 `doi:` 行内标签只接受「后缀 ≥4 位」的完整 DOI、用 `entry().or_insert()`
  不覆盖已扫出的结果 —— 否则会退化成 `10.3969/j` 这种半截值（DOI 指纹与去重就全对不上）。
  先在首页行里找，再在「参考文献之前」的全文里找（避免抓到参考文献的 DOI）。
- **「别人的 DOI」必须跳过**：评论 / 勘误 / 回复类 PDF（Elsevier 的 Correspondence、Springer 的 Comment）
  首页有一行 `DOI of original article: http://dx.doi.org/10.xxxx`，**本篇自己的 DOI** 往往在它后面
  （版权页脚）。`scan_doi()` 因此改成「逐个候选往下找」，`is_foreign_doi_line()` / `is_foreign_doi_label_tail()`
  命中 `DOI of original/related/commented-on … article`、`原文/原文献/参考文献 DOI` 等标签的行（含标签折行、
  落在上一行的情况）一律跳过；**整篇只有别人的 DOI 时返回 `None`**，让调用方不写 DOI、不跑 Crossref ——
  交出别人的 DOI 会让 Crossref 把题名/作者/年份/卷期页全写成另一篇的（实测样张：Automatica 的
  `Comments on “Global stabilization of rigid formations in the plane”` 被抽成原文的
  `10.1016/j.automatica.2013.01.057`，正确值是 `10.1016/j.automatica.2016.11.006`）。
- **同一个 `OnceLock` 只能配一个 pattern**（`re()` 只认第一次传入的那个）：`RE_DOI_PLAIN` 曾在
  `join_wrapped_doi_lines()` 里先被短 pattern `10\.\d{4,9}/` 初始化，于是 `scan_doi()` 的长 pattern 实际是短的，
  只能抽出 `10.1016/` 这种半截值。判断「有没有 `10.xxxx/`」请用 `RE_DOI_HEAD`，要新 pattern 就新开 `OnceLock`。
- 摘要/关键词先扫首页版面，没有再看全文行序（「网络首发」的摘要常在正文第 2 页）；双栏版式下宁可放弃，也不要拼出「关键词+正文」的垃圾。

引擎差异：`config.json` 的 `pdf.engine = "mupdf"` 时拿不到逐行字号，第 3 层退化为第 4 层（行序兜底），
要用版面级抽取请把引擎切回 `mutool`（默认）。

### 双语元数据（`i18n`）

`documents` 只有一个 `i18n TEXT` 列（JSON），**不再有 `title_en` / `authors_en` / `journal_en` /
`keywords_en` / `abstract_en` 任一列**。语义：

- **基础列 = PDF 主要语言**（`title`/`authors`/`journal`/`keywords`/`abstract`）；
- **`i18n` 只存翻译**：`{"en":{"title":…,"authors":…,"journal":…,"keywords":…,"abstract":…}}`，
  键是归一化语言码（`en-US` → `en`），列表字段是 `; ` 分隔纯文本；
- **英文文献不存 `en` 镜像**（`i18n = NULL`）；语言无法判定时也不拆，全部写基础列；
- 空字段省略、空语言省略、整体为空 → `NULL`；API/前端恒下发对象（空为 `{}`）。

**唯一转换入口是 `backend-rs/src/services/i18n.rs`**（与 `services::doc_type` 同样的定位），新增读写路径必须走它：

| 场景 | 入口 |
|---|---|
| 扁平元数据（模型 / Crossref / PDF 启发式）→ 只补空写入文档 | `i18n::fill_doc_missing(doc, meta)` |
| 模型输出的 `*_en` → `i18n` 列 | `MetaRecord::i18n_db()`（内部走 `i18n::to_db` / `single_lang_map`） |
| 单语言权威源（Crossref）按语言路由 | `i18n::base_language` + `i18n::route_target_lang`（基础语言非 en 时文本字段只写 `i18n.en`，不覆盖中文基础列） |
| 手工编辑 `PUT /documents/:id` | 请求体 `i18n`（对象整体替换、`null` 清空）；校验走 `i18n::from_value` |
| 去重合并 | `i18n::merge_missing`（目标优先） |
| 搜索 | `json_extract(i18n, '$.en.title')` 等表达式（`query_parser` 的文本列常量 `C_ALL` / `C_TOPIC`、`grep_search`；MCP `search_info` 也走 `query_parser::compile`，不再有自造的多列 LIKE）；字段搜索不再有 `title_en:` 这类别名 |

- 存量迁移：`database.rs::migrate_i18n()` 在 `init()` 里把五个旧列搬进 `i18n`（与基础列相同的镜像值丢弃、
  已有 `i18n` 只补空），原值先备份到 `documents_i18n_legacy`，然后 `DROP COLUMN`；幂等。
- 模型契约**不变**：提示词/模型输出仍是扁平 `title_en` 等键（`MetaRecord::to_json()` 负责把 `i18n` 还原成该形状，
  自定义提示词模板继续可用）；前端/接口/搜索/MCP 输出里**没有** `*_en` 别名。
- 前端：`types/document.ts` 的 `I18nFields` / `i18n`；详情页按语言渲染「英文标题/英文摘要…」，
  文档管理页编辑 `i18n.en`，保存时与基础字段一起提交。

### 文档类型（`doc_type`）词表与归一化

`documents.doc_type` **只认 Zotero 标准类型名**，唯一真相是 `backend-rs/src/services/doc_type.rs` 的 `STANDARD`：

```
journalArticle / conferencePaper / thesis / book / bookSection / preprint / report /
patent / review / webpage / presentation / manuscript / document
```

历史教训：同一列上叠过至少四套词表 —— Crossref 回填写 `journal` / `conference`（`crossref.rs::doc_type_map` 当时返回的是 Crossref 风格值）、
BibTeX 导入写 `inproceedings`（现在 `bibtex.rs` 已映射）、旧版实现写 `article`、手改过 `book_section` / `misc`。
后果有两个：MCP `library_stats` 的 `type_counts` 被拆成一堆一次性碎片；`citation.rs::from_document`
手工匹配小写连字符形式（`journal` / `conference` / `book-chapter`），反而**匹配不到**库里真正的标准名，
生成出来的 BibTeX 全是 `@misc`、GB/T 7714 类型标识全是 `Z`。

现在的约定：

| 场景 | 入口 |
|---|---|
| 归一化（所有写入路径） | `services::doc_type::normalize()`（`pipeline::normalize_doc_type` 是薄封装，保留旧名字） |
| 逗号分隔的筛选值（`?doc_type_filter=`、`type:a,b`、MCP `doc_type`） | `services::doc_type::normalize_many()` |
| 需要 Crossref 词表（引用条目） | `services::doc_type::to_crossref()` |
| 前端候选列表 | `GET /assist/api/documents/doc-types` 的 `standard`（值 + 中文标签） |

- **写入口**：上传/登记（`doc_type` 为空）、网络元数据回填（`apply_network_record` 里再归一一次，双保险）、
  元数据抽取（`MetaRecord::apply`）、手工编辑（`update_document`，顺手 `info` 日志说明归一到谁）、BibTeX 导入、`merge_documents`。
  **新增任何写 `doc_type` 的路径必须先过 `normalize()`**，不要在别处再造映射表。
- **存量数据**：`database.rs::init()` 里的 `migrate_doc_types()` 启动时把历史同义词一次性改写为标准名（幂等，
  已标准的行走快路径跳过），日志打「N 行的 doc_type 归一化」。
- **筛选宽容**：列表 `?doc_type_filter=`、高级搜索 `type:`、MCP 工具的 `doc_type` 参数都会先归一化，
  所以用户/模型写 `type:article`、`type:journal` 照样命中（否则一改词表旧条件就全空）。
- **前端**：`frontend/src/utils/docType.ts` 是候选词表（`DOC_TYPE_OPTIONS`）与中文标签的唯一来源（
  `docTypeLabel()` / `normalizeDocType()`）；`DocManageView.vue` 里是真正的 `<select>`（拉不到后端词表时用静态表，
  历史脏值单独列一项提示「保存后归一为 …」），`QueryBuilder.vue` 的「文献类型」筛选也用它，
  列表/详情页显示中文标签（原始值放 `title` / 括号里）。**不要在模板里手写 `<option>`**。

### 期刊别名（`services/journal_alias.rs` + `config.json` 的 `journal_aliases`）

期刊缩写（`TRO` / `TAC` / `RAL` …）在检索里曾经只能靠子串 `LIKE` 硬碰：`journal=TAC` 在 7541 篇的库里
只命中 **1** 篇（期刊名里带 "TAC" 的），而库里 `IEEE Transactions on Automatic Control` 实际有 **2965** 篇。
别名表就是把这个缺口补上——**一个缩写映射到一组期刊全名**，命中后按期刊全名精确匹配。

```json
{
  "journal_aliases": {
    "version": 1,
    "items": [
      { "alias": "TRO", "journals": ["IEEE Transactions on Robotics", "IEEE Transactions on Robotics and Automation"] },
      { "alias": "TAC", "journals": ["IEEE Transactions on Automatic Control"] }
    ]
  }
}
```

| 场景 | 入口 | 行为 |
|---|---|---|
| 检索式 `SO=TRO` / `journal:TRO` / `SO=(TRO OR TAC)` | `query_parser::compile_with`（`FieldSpec::Journal` → `Node::JournalSet`） | 编译期展开成 `(journal COLLATE NOCASE IN (…) OR json_extract(i18n,'$.en.journal') COLLATE NOCASE IN (…))` |
| MCP/HTTP 的 `journal` 参数（`list_documents`、`get_facets`、`search_info`） | `mcp_server::append_list_filters` | 同上（与 `journal_exact` 无关：别名命中就是精确集合） |
| `grep_search` 的 `journal` 参数 | `services::grep_search::meta_filter_ids` | 同上 |
| 未命中别名 | 全部回退 | 仍是原来的忽略大小写**子串** `LIKE`，行为不变 |

- **匹配语义**：别名大小写/多余空白不敏感（`normalize_key()`）；**期刊名精确匹配**（`COLLATE NOCASE`），
  不做片段模糊 —— `SO=TRO` 不会把 `IEEE Robotics and Automation Letters` 带进来。
  想按片段搜就直接写片段（走 LIKE）。
- **一对多**：`journals` 是数组，旧刊名/另一种拼写各占一条（默认表里 `TRO` 同时挂了
  `…on Robotics` 与 `…on Robotics and Automation`，`JIRS` 挂了 `&` / `and` 两种写法）。
- **只影响过滤**：不改库里已存的 `journal` 值，**也不合并 `get_facets` 的分桶**（分面仍按原始值分组，
  所以库里的两种大小写写法还是两个桶 —— 这是刻意的，免得统计口径和数据库对不上）。
- **默认表**：`config_manager::default_journal_aliases_section()` 预置 13 条常用机器人/控制期刊缩写
  （TRO / T-RO / TAC / RAL / RA-L / TASE / T-ASE / TIE / TMECH / TII / IJRR / RAS / JIRS）；
  文件里没有这一段时默认值生效，保存过一次后就落盘可见。
- **UI**：`components/config/JournalAliasConfigSection.vue`（配置页「期刊别名」区，增删改 + 行内校验，
  保存失败会显示服务端 detail）。别名重复/为空在**前端就地提示**，服务端再兜一层。
- **约定**：新增任何「按期刊过滤」的入口都必须先 `journal_alias::resolve()`，不要在别处另写映射表
  （与 `doc_type` / `i18n` / `file_state` 同一套规矩）。

### 重复检测（`services/dup_scan.rs`）

去重页的两条依据（**标题相似** / **DOI 重复**）只有一套实现：`backend-rs/src/services/dup_scan.rs`。
`GET/POST /assist/api/documents/duplicate-scan` 与 `similar-titles` / `similar-dois` 都调 `scan()`，
区别只在于**要不要把结果写进 `tmp_folder_path`**（旧端点传 `None`，只算不存）。

**标题比较**（`title_groups`）四步：

1. **归一化**（`normalize_key`）：全角转半角 → 小写 → 「非字母数字且非 CJK」的字符压成一个空格 → `trim`。
   `i18n.en.title` 拍平成 `title_alt` 一起参与比较（中文主标题 ↔ 英文译名互认，由别名牵进来的组记 `cross_lang`）。
2. **分块**（`title_groups` 里的倒排表）：内容词（`content_tokens`）= 拉丁词去 `STOPWORDS` + CJK 连续串取二元组去 `CJK_STOPCHARS`；
   只把「文档频率 ∈ [2, `MAX_DF_RATIO`×N]」的**稀有词**投进倒排表，每篇最多取 `MAX_BLOCK_TOKENS`=8 个词，
   另有一张「归一化全等」精确表。两篇标题共享一个稀有词（或完全相同）才成为候选对；
   每篇最多比 `MAX_PAIRS_PER_DOC`=256 对（含被拒的），所以候选规模与文档数成正比而不是平方。
3. **打分**（`pair_score` → `title_similarity`）：先算便宜的统计量（长度差、内容词 Jaccard / 重合度），
   据此定「最低可接受编辑相似度」，再用**分带 Levenshtein**（`levenshtein_band`：Ukkola 带宽 + 整行超带宽提前放弃）算编辑距离，
   带宽之外的距离直接返回 `None`（= 不可接受）：

   | 情形 | 要求 |
   |---|---|
   | 归一化完全相同 | 直接 1.0 |
   | 常规标题 | 编辑相似度 ≥ `EDIT_ACCEPT`(0.90)；或 ≥ `EDIT_LOOSE`(0.78) 且内容词重合（`JACCARD_ACCEPT`0.65 / `CONTAINMENT_ACCEPT`0.90 + `CONTAINMENT_MIN_TOKENS`4） |
   | 内容词高度重合（Jaccard ≥ `JACCARD_STRONG`0.85） | 编辑仍须 ≥ `EDIT_FLOOR_STRONG_JAC`(0.60) —— 专门拦「A and B」↔「B and A」这类词序改写（实测样本：*Sliding-Mode Control and Variable-Structure Systems* vs *Variable-Structure Systems and Sliding-Mode Control*，两本不同 DOI 的书） |
   | 短标题（< `SHORT_MAX_LEN`15 或内容词 < `SHORT_MIN_TOKENS`3） | 只认编辑 ≥ `SHORT_EDIT_ACCEPT`(0.95)（两三个词的库重合度毫无区分力） |

   最终分数 = 编辑相似度与内容词重合度各半（`blend`）。
4. **聚类**：候选对按分数降序做**并查集**（单链接，路径压缩 + 按秩合并），组分数取**组内最弱一条边**（`min`）——
   靠传递关系连起来的链条只能拿到 0.7x，前端徽标写「相似 7x%」，与 `doi_conflict` 一起提示人工核对。

**DOI 分组**（`doi_groups`）按 `pdf_meta::doi_key()` 归组，另算 `title_score`（组内两两标题的最高相似度）与
`title_conflict`（没有一对达到 `EDIT_ACCEPT` → DOI 大概率填错）；标题组反过来得到 `same_doi` / `doi_conflict` 佐证。

**性能**：7452 篇（含 418 篇长英文标题）纯算法 release **1.3s**、debug 17s（旧实现 debug 要 512s），
HTTP 端到端 release **1.7s**。`scan()` 是 CPU 密集，router 里必须 `spawn_blocking`（易错点 11），
回归哨兵是 `tests::real_library_pairs_stay_linear` 与 `#[ignore]` 的 `bench_scan_on_real_library`
（用 `cargo test --release -- --ignored --nocapture` 跑）。

**落盘**：`tmp_folder_path`（默认 `data/tmp`）下的 `duplicate-scan.json`，原子写（`*.json.tmp` + `rename`），
内容只有分组 + `doc_ids` + `generated_at` + `signature` + `scanned_docs`，见易错点 30。

### arXiv 支持（`services/arxiv.rs` + 详情页「从网络获取信息」）

arXiv 自 2022 年起给每篇论文注册 **DataCite** DOI（`10.48550/arXiv.<id>`）。它**不在 Crossref 注册**，
`api.crossref.org/works/10.48550/arXiv.…` 一律 404，所以「按 DOI 查 Crossref」对 arXiv 文献永远拿不到东西
（表现：上传后元数据只剩文件名，或干脆空着）。现在的做法是**按 DOI 前缀分流**：

| DOI | 数据源 | 入口 |
|---|---|---|
| `10.48550/arXiv.*` | arXiv Atom 接口（`export.arxiv.org/api/query?id_list=…`） | `services::arxiv::ArxivClient` |
| 其它 | Crossref（老行为不变） | `services::crossref::CrossrefClient` |

- **arXiv id 归一化**：`arxiv::normalize_id()` 认 `2612.07609` / `2612.07609v3` / `arXiv:…` /
  `https://arxiv.org/abs/…` / `arxiv.org/pdf/….pdf` / 老格式 `hep-th/9901001`、`math.OC/0601001`；
  **版本号一律丢掉**（DOI 里不带版本）。新格式 `YYMM.NNNNN` 的「MM」必须是 01–12（既符合真实 id 规律，
  也顺便拦掉 `2024.12345` 这种形似但不是 id 的数字）。
- **DOI ↔ id**：`arxiv::doi_of()` / `id_from_doi()`（只认 `10.48550/arXiv.*`，大小写不敏感）/ `is_arxiv_doi()`。
- **从 PDF 认出 arXiv id**（`pdf_meta`）：先看 Info 字典（新版直接有 `/DOI (https://doi.org/…)`，
  也有 `/arXivID (https://arxiv.org/abs/…)` —— `info_dict_from_entries` 会把整份 Info 文本扫一遍，
  `scan_doi` 拿不到时用 `arxiv::id_from_text`），再退到文件名（`2612.07609v1.pdf` 或含 `arxiv` 的名字，
  见 `id_from_filename`），最后才看首页前 1500 字里的 arXiv stamp（`arXiv:2612.07609v1 [math.OC] …`）。
  `id_from_text` **只认 arXiv 链接与行首的 `arXiv:`**，正文/参考文献里引用的别人的 id 不会被当成本篇。
- **网络元数据抓取**（`pipeline::run_network_override`，单篇按钮与批量补齐共用）：
  arXiv DOI → arXiv 接口；**arXiv 抓取失败（接口挂了 / 没有该 id）才回退 Crossref**；没有 DOI 时按题名查 Crossref
  （老行为）。结果**覆盖式**回填（非空值覆盖），语言不同的处理与 Crossref 完全一致（走 `crossref_route`）。
- **落盘格式**：arXiv 与 Crossref 共用 `crossref_path` 那个 JSON，靠 `source` 字段区分。
  arXiv 记录的 `message` 是**按 Crossref `message` 形状拼的**（title/author/DOI/type=posted-content/
  publisher=arXiv/container-title=arXiv/issued/abstract/subject/URL，外加 `arxiv_id` / `arxiv_journal_ref` /
  `arxiv_comment` / `arxiv_primary_category`），因此 `parse_crossref_item`、引用条目生成
  （`CitationRecord::from_crossref`，BibTeX 走 `@unpublished`、GB/T 7714 走 `EB/OL`）、详情页的卷期页展示
  全都无需改代码；`source` 只用于文案（「数据来源：arXiv / Crossref」）。
- **接口与按钮**：`POST /assist/api/pipeline/fetch-meta/:id`（后台任务；老路径 `/pipeline/crossref/:id` 保留兼容）。
  前端文案统一叫**「从网络获取信息」**：详情页折叠面板「网络元数据记录」（`DocumentCrossrefPanel.vue`）、
  文档管理页「从网络获取」、管理页「补充缺失/重新抓取全部网络元数据」。
- **礼貌**：arXiv 官方建议同一 IP 间隔 3 秒，本程序只在「上传一份 arXiv PDF」「手点一次按钮」时各发一次请求，
  没有额外限速器；**不要**在批量循环里并发猛拉 arXiv。

### arXiv TeX 源码（独立于 PDF / MinerU）

- `GET/POST /assist/api/documents/:id/tex` 查询清单 / 管理员同步下载（`arxiv_id` 可带版本，缺省从 DOI 取；`rebuild:true` 仅校验并重新处理本地包）。`GET .../tex/read` 与 MCP `read_source` / `grep_source` / `get_source_info` / `list_source_files` 共用 `routers::tex::inspect`，只读权限同文献正文。
- `services/arxiv_source.rs` 在临时目录处理后原子切换清单，`tex_archive.rs` 限额流式转存完整工程到 `source.zip`，首次转换逐条校验 CRC，清单分别保存下载包 `source_sha256` 和本地 `zip_sha256`。按路径读取只解压目标条目；旧清单无 `zip_sha256` 时仍可读 `files/`，本地重建会校验 `source.bin` 并离线迁移，成功后才清理旧快照，`tex_clean.rs` 仅静态处理，不运行 TeX。清单只列可读文本；不覆盖 Markdown、不参与向量索引。删除、合并、去重必须清理快照并持锁至删行，防止 ID 复用。

### 元数据抽取（信息补全）的校对语义

实现在 `backend-rs/src/routers/pipeline.rs` 的 `do_extract_impl` + `backend-rs/src/services/llm.rs` 的 `extract_metadata` / `build_extract_prompt`。

- **提示词可配置**：`config.json` 的 `llm_extract.prompt` 为空时用内置 `DEFAULT_EXTRACT_PROMPT`；否则整体替换。占位符：`{content}`（按 `max_input_chars` 截断的 Markdown 正文）、`{metadata}`（数据库里已有元数据的 JSON）。自定义模板漏写 `{content}` 时自动在末尾补正文。
- **输入包含原元数据**：`MetaRecord::from_doc` 把数据库中的 12 个元数据字段（含 `i18n` 里的英文翻译）拍成 16 个扁平键（含 `*_en`）的 JSON 一起送入模型，由模型逐字段校对。
- **输出是纠错结果而非只填空**：`MetaRecord::apply` 按 `overwrite` 合并 ——
  - `overwrite = true`（默认）：模型返回的字段以模型为准；返回 `""` / `[]` / `null` 表示“请清空”（对应“原值明显不对且正文里也没有”的情况）；模型未返回的字段保持原值。
  - `overwrite = false`：只补空字段。
  - `type` 走 `normalize_doc_type()` 的 Zotero 标准映射；`year` 只接受 1000–2200。
- **安全阀**：模型输出全空（`metadata_is_blank`）直接放弃写入；合并后标题与作者同时为空也放弃写入。因此可以对同一文档反复抽取以纠正旧值。
- **两种抽取方式**（`POST /assist/api/pipeline/extract/:id?method=llm|heuristic`，批量端点同样支持 `?method=`）：
  - `llm`（默认）：上面的模型路径；
  - `heuristic`：`services/md_meta.rs`，**不调用模型**，只从 Markdown 里的「引用格式 / 引用本文 / Cite this article as」引用块与 `DOI` 抽取
    （复用 `pdf_meta` 的 `find_citation` / `parse_citation_fields` / `scan_doi`，并截掉「参考文献」之后的内容）。
    两者都**没有**时返回空对象并打 `warn` 跳过 —— 不做版面/行序猜测。结果与模型输出同形，走同一条 `MetaRecord::apply` 落库；
    活跃任务类型为 `extract-heuristic`（前端文案「启发式抽取元数据中」）。单篇通常 < 5 ms，适合批量回填。
- **日志**：`info!` 依次输出“原元数据 → 模型输出 → 字段变化清单（`字段: 旧 → 新`）→ 更新后元数据”，失败/放弃路径用 `warn!`。

### 问答（Chat，工具页「问答」tab：`/assist/tool/chat`）

基于 `llm.models` 模型池的**对话 + MCP 工具调用**（非 RAG：不自动向量检索，改由模型自己选工具查库）。

- `backend-rs/src/routers/chat.rs`：
  - `GET /assist/api/chat/models` —— 返回模型池列表 `{models:[{name,protocol,model,tool_mode}], count, default}`（**不返回 key**）。
  - `GET /assist/api/chat/tools` —— 可被模型调用的 MCP 工具清单 `{count, tools:[{name,description}]}`。
  - `POST /assist/api/chat` —— 请求 `{model?, messages, system?, temperature?, max_tokens?, tools?, tool_mode?, max_tool_rounds?}`，返回 `{content, steps, delta, notes, name, protocol, model, tool_mode, tool_rounds}`。
- 模型选择：`Settings::llm_model_config(name)`（`backend-rs/src/config.rs`）按 `name` 取池中一项，未命中/留空回退第一项。
- 对话生成：`LlmClient::chat_with_tools()`（`backend-rs/src/services/llm.rs`），Ollama 走 `/api/chat`，OpenAI 兼容走 `/chat/completions`；消息 role 允许 `system`/`user`/`assistant`/`tool`，无 `system` 时自动补默认系统提示词（开工具时再追加工具规则）；`max_tokens` 上限 8192、`temperature` 限幅 0-2。
- **MCP 工具接入**：直接复用 `McpServer`（`backend-rs/src/mcp_server.rs`）的工具集（`list_tools()` / `call_tool()`，与 `/assist/mcp` 同一套实现；15 个只读工具 + `upload_pdf` 上传工具（admin/view-upload）+ 3 个 Markdown 写工具），服务端在**本请求内**完成「模型 → 工具 → 模型」循环（默认最长 5 轮、可用 `max_tool_rounds` 调整至 8），单条工具结果截断 12k 字符，重复的相同调用复用结果。**写工具按调用方角色过滤**：`McpServer::new()` 需传 `Role`，非 admin 的 `list_tools()` 不返回 `edit_markdown` / `replace_markdown` / `find_replace_markdown`，`call_tool()` 也直接拒绝（`forbidden`）；`upload_pdf` 对 `admin` / `view-upload` 可见可用（与 HTTP 上传端点一致），复用 `documents::ingest_pdf_upload`（支持服务端本地 `path` 流式读取或 ≤20MB `content_base64`；只入库不触发解析；MCP 请求体上限 32MB）。
- **两种工具协议（`tool_mode`）**：
  - `native`：原生 function calling（请求带 `tools`，响应取 `tool_calls`）；
  - `prompt`：提示词协议（system 里给出工具 JSON Schema，模型输出 `{"tool_calls":[{"name","arguments"}]}`，解析后以 `user` 消息回传结果）——适用于不支持 function calling 的网关/思考型模型；
  - `auto`（默认）：先试 native，服务商报错含 tool/function 或模型首轮不动手反而声称自己“无法访问文献库”时，自动降级为 prompt（响应里的 `notes` 会说明）。
  - 取值来源：请求参数 `tool_mode` > 模型条目的 `llm.models[].tool_mode` > `auto`。**注意：没有充分系统提示词时，部分模型（如 dots3-note-prev）不会主动发起工具调用。**
- **认证与权限**：`GET/POST /assist/api/*` 仍是全局 Token/子网鉴权；chat 本身允许全部已认证角色（含 `view-only`），工具集对非 admin 只有只读查询（`view-upload` 额外可见 `upload_pdf`），admin 额外可见 3 个 Markdown 写工具（`edit_markdown` / `replace_markdown` / `find_replace_markdown`），与 MCP 端点同一套角色过滤。
- **非流式**：一次请求返回完整回答（前端 axios 超时单独放大到 300s，支持「停止」中止）。前端把 `delta`（含 `assistant.tool_calls` 与 `tool` 结果）追加到本地 transcript 并回传，以保留跨轮工具上下文（裁剪时不能把 `tool` 消息与其前置 `assistant.tool_calls` 拆开）。
- 前端：`ChatView.vue` + `api/chat.ts` + `types/chat.ts`；已并入「工具」页的问答 tab（`ChatView` 支持 `embedded` 属性：隐藏自带的页面标题、压低高度），导航栏不再单独放「问答」入口；展示工具调用卡片（工具名/参数/结果预览/失败标记）、本轮协议与降级提示；本地状态存 `localStorage`（`okb_chat_messages` 展示条目、`okb_chat_history` transcript、`okb_chat_model`、`okb_chat_tools`、`okb_chat_tool_mode`、`okb_chat_session` 当前会话绑定）。

### 问答会话历史（显式保存，一个会话一个文件）

**只有用户在前端点击「保存会话」才会落盘**；对话过程中后端不写任何东西（`localStorage` 只是前端草稿）。

- **存储**：`services/chat_store.rs`，一个会话一个 JSON 文件，路径模板 `system.json` 的 `chat_session_path`（默认 `data/chat_sessions/{id}.json`，`{id}` 为**字符串**，走 `ConfigManager::substitute_path_variables_str`）。会话 ID 形如 `20261015T081515912-523019`（UTC 时间到毫秒 + 随机后缀，字典序即时间序），写入为**原子写**（`*.tmp` + rename）。
- **文件内容**：`version`/`id`/`title`/`owner_key`/`role`/`model`/`tool_mode`/`message_count`/`created_at`/`updated_at`/`items`（展示条目）/`transcript`（完整对话，含 `assistant.tool_calls` 与 `tool` 结果，重新打开后可继续对话）。
- **按角色/人归属（复用现有 permissions 机制）**：`owner_key` 由认证主体派生（`Principal::owner_key()`：用户 → `u:<user_id>`；受信任子网这类免鉴权主体 → `local`），**只在服务端比对、绝不在 API 响应里回传**；列表只返回 `mine` 与保存时的 `role`。规则：**admin 可看/可删全部，其余只能看自己的**（同一角色不同 token 相互不可见）。归属与 `created_at` 在更新时保持文件原值，客户端无法改写归属。
- **接口**（均在 `/assist/api/chat/*`，角色限制与 chat 一致）：
  - `GET /assist/api/chat/sessions` —— 列表（`{count, sessions:[{id,title,role,model,tool_mode,message_count,created_at,updated_at,mine}]}`，默认最多 200 条，按 `updated_at` 倒序）；
  - `GET /assist/api/chat/sessions/:id` —— 读取（额外含 `items`/`transcript`）；
  - `POST /assist/api/chat/sessions` —— 新建（显式保存）；
  - `PUT /assist/api/chat/sessions/:id` —— 覆盖保存（归属人或 admin）；
  - `DELETE /assist/api/chat/sessions/:id` —— 删除（归属人或 admin）。
- **校验/限制**：ID 白名单 `[A-Za-z0-9_-]` 且 ≤64 字符（防路径穿越，非法 ID 一律 404）；`items` ≤ 200 条、`transcript` ≤ 300 条、各自序列化后 ≤ 2MB，否则 400。标题缺省时取首条用户消息首行（截断 40 字）。
- **前端**：工具栏「保存会话 / 更新会话」+ 状态行（`已保存：<标题>` / `未保存`，有修改时提示）+「历史会话」面板（标题、归属徽标（我 / 角色名 / 他人会话标记）、条数、模型、时间、打开/删除）；打开会覆盖当前对话（有未保存内容时先确认），清空对话会解除会话绑定。

### 工作目录与路径解析

程序启动时会 `chdir` 到 `cwd` 指定的目录，后续所有相对路径都相对于该目录解析。

- `cwd` 的值支持 `{system_dir}` 变量替换（在 `ConfigManager::new()` 中解析）
- `config_path` 不支持变量替换，为相对于 system.json 所在目录的路径
- 其他路径属性均为相对于 `cwd` 的相对路径，仅支持 `{id}` 变量（文档 ID）
- `env:VAR_NAME` 语法在所有路径属性中均支持

### system.json 字段一览

| 字段 | 说明 | 默认值 |
|------|------|--------|
| `cwd` | 工作目录，支持 `{system_dir}` 替换 | `{system_dir}` |
| `trusted_subnets` | 受信任子网白名单（CIDR 数组） | `[]` |
| `trusted_subnet_enabled` | 是否启用受信任子网免鉴权（**默认关闭**，需显式打开） | `false` |
| `trusted_subnet_role` | 命中受信任子网时授予的角色 | `admin` |
| `public_detail_enabled` | 是否允许**访客（未登录）**读取单篇文献的公开信息（放行 `GET /assist/api/documents/public/:id`，数据面只含书目 + 摘要）与 `GET /assist/api/documents/public/by-doi/*doi`（只回 `id`，供 `/assist/tool/doi/{doi}` 短链换页） | `false` |
| `max_concurrent_tasks` | 全局 extract/index 最大并发数 | `3` |
| `database_url` | SQLite 连接串 | `sqlite:///data/okb_assist.db` |
| `markdown_path` | Markdown 文件路径模板 | `data/markdowns/{id}.md` |
| `info_path` | 元信息 JSON 路径模板 | `data/markdowns/{id}.json` |
| `chat_session_path` | 问答会话文件路径模板（`{id}` 为会话 ID，字符串） | `data/chat_sessions/{id}.json` |
| `runtime_state_path` | 运行时状态 sidecar 路径模板（`{id}` = 文档 ID；空串 = 只用进程内存） | `data/pipeline/{id}.json` |
| `tmp_folder_path` | **临时/结果文件目录**：目前存放去重检测记录 `duplicate-scan.json`；相对路径按 `cwd`，支持 `{system_dir}` / `{env:VAR}`（与 `drive_root` 共用 `Settings::resolve_dir`） | `data/tmp` |
| `drive_root` | 用户网盘根目录（私有 `users/{user_id}/`、公有 `_public/{folder_id}/`）；相对路径按 `cwd`，也可写绝对路径（独立磁盘/挂载点），支持 `{system_dir}` / `{env:VAR}` | `data/drive` |
| `arxiv_source_dir` | 每篇文献独立的 TeX 源码目录，必须含 `{id}`，支持 `{system_dir}` / `{env:VAR}`。清单 `tex-manifest.json` 指向 `tex-<UUID>/` 下的 source.zip、clean.tex、macros.json、sourcemap.json。改后需迁移目录并重启 | `data/sources/{id}` |
| `crossref_path` | 网络元数据记录路径模板（arXiv 与 Crossref 共用，靠文件里的 `source` 区分） | `data/markdowns/{id}_crossref.json` |
| `markdown_asset_path` | Markdown 资产包路径模板 | `data/pdfs/{id}/{id}.zip` |
| `pdf_path` | PDF 文件路径模板 | `data/pdfs/{id}/{id}.pdf` |
| `uploads_folder` | 上传目录 | `data/_uploads` |
| `static_dirs` | 静态目录挂载数组（把本地文件夹挂到 URL 前缀下），见下方小节 | `[]` |
| `config_path` | config.json 路径（相对于 system.json 所在目录） | `config.json` |
| `log_path` | 日志路径 | `okb-log.jsonl` |
| `mutool_path` | mutool 可执行文件路径 | `mutool` |
| `ui_path` | 前端 UI 构建产物路径 | `frontend/dist` |

> **路径模板**：`cwd` 支持 `{system_dir}` 替换；其他路径属性相对于 `cwd`，支持 `{id}` 和 `{env:VAR_NAME}` 变量。
> **trusted_subnets**：空数组 `[]` 表示不信任任何子网。即使配置了网段，也必须把 `trusted_subnet_enabled` 设为 `true` 才生效（默认关闭，避免「在局域网内即管理员」被默认踩到）。

### 静态目录挂载（`system.json` 的 `static_dirs`）

把本地文件夹挂到任意 URL 前缀下做只读文件服务（下载/预览 PDF、放前端 demo、把导出目录交给外部工具抓取）。实现在 `backend-rs/src/static_files.rs`，**路由在启动时注册，改配置需重启进程**。

```json
"static_dirs": [
  {
    "path": "/static",
    "dir": "data/static",
    "try_index": true,
    "index": "index.html",
    "list_dir": false,
    "auth": true,
    "cache_control": true
  }
]
```

| 字段 | 默认 | 说明 |
|---|---|---|
| `path` | — | URL 前缀，必填、以 `/` 开头；`/static/a.txt` → `<dir>/a.txt`。与内置路由（`/assist/api`、`/assist/mcp`、`/assist/uploads`、`/assist/file`、`/assist/assets`、`/assist/openapi`）冲突的挂载会被跳过并打 `warn` |
| `dir` | — | 本地目录，必填；相对路径按 `cwd` 解析，支持 `{system_dir}` 与 `{env:VAR}` |
| `try_index` | `true` | 命中目录时补 `index` 指定的首页（语义同 nginx `index`，**没有** SPA 全量回退） |
| `index` | `index.html` | 首页文件名 |
| `list_dir` | `false` | 目录无首页时返回简单文件列表（默认关闭） |
| `auth` | `true` | 是否需要凭证：会话 cookie（`okb_static`）/ 会话 token / 用户 API token（`X-Token` 头、`Authorization: Bearer`、`?token=`），受信任子网需 `trusted_subnet_enabled = true`；`false` 为完全公开 |
| `cache_control` | `true` | 是否附带 `Cache-Control`（静态资源长缓存，`index.html` 不缓存；关闭时统一 `no-cache`） |

- **只读**：只注册 `get()`（axum 的 GET 路由同时响应 `HEAD` 并自动去掉响应体），其他方法 405。
- **安全**：请求子路径做 percent-decoding 后拒绝 `..` / 反斜杠 / NUL，最终路径必须 `canonicalize()` 且仍在挂载根目录内（指向目录外的软链同样被拒）。
- **目录补斜杠**：命中目录但 URL 未以 `/` 结尾时返回 301 补 `/`，保证首页里的相对链接正确。
- **自动登录跳转**：`auth: true` 且未通过鉴权时 ——
  - 浏览器页面导航（`Accept` 含 `text/html`）→ **302 到 `/assist/login?redirect=<原路径%3Fquery>`**，登录/已登录自动回跳（`LoginView.vue::redirectAfterLogin` 对非 SPA 路径用 `window.location.replace` 整页跳回）；
  - 其他请求（curl / fetch / 下载工具）→ 401 JSON，不会被重定向搞坏。
- **凭证 cookie（`okb_static`）**：浏览器直接导航带不了 `X-Token`，所以登录成功（`POST /auth/login`）、`GET /auth/me`（刷新页面 / Token 登录）、以及静态目录上用 `?token=` 认证成功时都会下发
  `Set-Cookie: okb_static=<token>; Path=/; HttpOnly; SameSite=Lax; Max-Age=<session_ttl_hours>`；登出（`POST /auth/logout`）下发 `Max-Age=0` 清除并顺手`revoke` cookie 里的会话。
  **只有 `static_files` 读这个 cookie，`token_middleware` / API 一律不认**（避免扩大 API 鉴权面）；下发时顺带解决页面内相对资源（图片/子页面）的鉴权问题。
- 重复 `path`、`path` 为 `/`、缺 `path`/`dir` 的条目一律忽略并打 `warn`；**前缀不允许互相嵌套**（`/a` 与 `/a/b` 在 axum 的路由表里会冲突，只保留更长的 `/a/b`），匹配时最长前缀优先。
- **仓库自带的文档站**：`system.json` 默认把 `/document` 挂到仓库 `document/` 目录（`try_index: true`、`index: index.html`、`cache_control: false`，改完 Markdown 刷新即可见）。该目录是 docsify 站点：
  - `README.md` 首页（卡片式索引）、`_sidebar.md` 左侧目录、`_404.md` 未找到页、子目录各自的 `_sidebar.md`（docsify 会就近取用，新增子目录最好补一个，否则会多一次 404 探测）；
  - docsify 运行时 / 主题 / 插件走 **jsDelivr CDN**（版本已锁定），`assets/css/custom.css`（多巴胺绿主调）与 `assets/js/auth-guard.js` 是站内自有文件；
  - 鉴权靠 `static_dirs` 自己的判定（`okb_static` cookie）：未登录时 `auth-guard.js` 用一次 `README.md` 探针拿到 401 就整页跳 `/assist/login?redirect=<当前地址>`，登录后自动回跳；否则 docsify 会把 401 渲染成「404」；
  - **新增开发文档后要在 `_sidebar.md` 与首页 `README.md` 里各补一条链接**（搜索索引也按侧栏链接生成）。
    面向使用者的说明不放这里 —— 它们属于 `frontend/public/docs/`（应用内 `/assist/docs`，见「用户文档页」）。

## 架构与请求流

1. **Web/API 层**：`backend-rs/src/main.rs` + `backend-rs/src/routers/*`。`TokenMiddleware` 仅对 `/assist/api/*` 校验凭证（`X-Token` 头 → `Authorization: Bearer` → query `token`），放行 `/assist/mcp`、`/assist/assets`（前端静态资源）、`/assist/uploads`、`/assist/file`、`/redirect`，以及 `/assist/api/documents/` 下含 `/image/` 的图片 URL。凭证由 `auth::resolve_principal` 解析成 `Principal`（会话 `sess_…` → 用户 API token `okb_…`）；**系统未初始化（没有任何 active admin）时只允许 `/auth/status|bootstrap`**；受信任子网仅在 `trusted_subnet_enabled = true` 时生效。CORS 限定前端来源（开发 `localhost:5173`，生产同源 `localhost:5001`）。
2. **数据模型**：`Document`（主记录 + **文件事实**）、`DocumentVectorIndex`（每个向量库的索引状态，唯一键 `(document_id, vector_db_id)`）。**`documents` 不再有 `status` / `status_message` / `progress` 列**：文献状态在读取时由 `services/file_state.rs::derive_state()` 从「文件事实列（`pdf_size`/`md_size`/`zip_size` + `fs_synced_at`）+ 进程内运行时状态」推导，枚举仍沿用 `DocStatus`（`backend-rs/src/models.rs`），索引状态仍用 `IndexStatus`。
3. **摄取流水线**（`backend-rs/src/routers/pipeline.rs`，核心状态机）：
   - parse（MinerU）→ `parsing`（**仅运行时**）→ `markdown_done`（= `md_size` 落库）
   - extract（信息补全模型，`llm_extract`）→ `extracting` → `meta_done`
   - index（向量库）→ `indexing` → `indexed`
   - 含批量控制器、暂停/恢复/重置、两级信号量并发限制：MinerU 解析使用独立 `Semaphore(max_tasks)`（按配置），extract/index 使用全局 `Semaphore(max_concurrent_tasks)`（`system.json`）。
   - **所有阶段均在后台执行**（见下方「后台任务」一节）—— 请求先返回，协程在事件循环继续；进度与状态机记录在 `Document` 上，可轮询查询。
4. **文档管理**（`documents.rs`）：CRUD、上传、按路径登记、语义搜索 `/search`、全文搜索 `/grep-search`、`/assist/markdown` 读写、PDF/图片服务、去重。
   - **上传/替换一律流式**：`upload`、`replace-pdf`、`replace-markdown`、`replace-asset` 都用 `stream_field_to_temp_file()` 把 multipart 分片边写盘边算 sha256（临时文件放 `pdf_path` 模板的上两级目录，即 `data/pdfs/.upload-*.part`，同盘 rename 到最终位置；失败/去重命中时由 `TempUpload` 守卫自动删除）。**不要再改成 `field.bytes()` + `Vec` 然后 clone**，那会让峰值内存变成文件体积的 2–3 倍。`register`（按路径登记）只流式算哈希 + `tokio::fs::copy`，不读入内存。新建记录统一走 `insert_document()`：id 用 `NEXT_GAP_ID_SQL` 在 INSERT 语句内取最小空号（并发安全，见下方 BibTeX 条目），**不要再**「先 `SELECT` 取号再 `INSERT`**（两步之间会被并发请求抢到同一个号，PDF 路径也会撞）。
   - **PDF 元数据只传路径**（`pdf_meta::extract_pdf_metadata_from_path_async` / `extract_pdf_report_from_path_async`）：mutool 直接读原文件（不再写临时副本），mupdf feature 用 `Document::open`。
   - **`/image/:filename` 走按条目的 LRU 缓存**（`services/image_cache.rs`，64 MB 图片字节预算、单图 8 MB 上限、中央目录索引按 512 篇、mtime+size 失效）：只 `open` + 解析中央目录 + seek 读目标条目，**不再整包读入内存**；同一篇文档的中央目录只解析一次、命中缓存时零磁盘 I/O。`ImageLookup` 区分 `Found` / `Missing`（404 图片不存在）/ `NoPackage`（404 图片包不存在）/ `Corrupt(msg)`（500 图片包损坏或无法读取）。换包（`replace-asset`）与删文档时必须调 `image_cache::invalidate(doc_id)`。
   - `GET /assist/api/documents/:id/markdown/?line_start&line_count&full&raw` —— 按行切片读取；`raw=1` 返回文件原始内容（不做图片路径重写），供 Markdown 编辑器保证无损读写；响应含 `hash`（文件真实字节的 sha256）。
   - `PUT /assist/api/documents/:id/markdown/lines` —— 按行范围替换源码（admin）。语义：`line_start` 0-based 含端点，`line_count` 为被替换行数（0 = 纯插入），新行数 = `content.split('\n').count()`（与「切片 join('\n')」严格互逆），写入为原子写且不做图片路径还原（与 `raw=1` 配对）。删行必须显式传 `delete: true`（空字符串固定等于 1 个空行，不能表达删行）。
   - **乐观并发控制**：`PUT .../markdown/` 与 `.../markdown/lines/` 都接受可选 `base_hash`（取自 GET 的 `hash`），不一致时返回 **409** `{code:"conflict", hash, detail}`；不传则跳过校验。两个写接口的响应都返回写入后的 `hash`。
   - `GET /assist/api/documents/:id/pdf-info` —— PDF 元信息报告：`{pdf: {file_size, pdf_version, page_count, encrypted, info, xmp, heuristics}}`。`info` 为 PDF Info 字典原始键值（mupdf feature 下只有标准字段；否则由 `mutool show trailer.Info` 解析，含自定义键如 `/doi`）；`xmp` 为 XMP 元数据字段（`dc:title`/`prism:doi`/`pdfx:doi` 等，`mutool show trailer/Root/Metadata` 或原始字节包解析）；`heuristics` 复用 `pdf_meta` 的启发式抽取结果。页数取 `trailer/Root/Pages/Count`，回退 `mutool pages` 计数；加密判断取 trailer 的 `/Encrypt`。
   - `GET /assist/api/documents/:id/crossref` —— 读取 `crossref_path` 模板对应的已保存**网络元数据记录**，返回 `{exists, path, source, raw, parsed, modified_at}`。`raw` 对 Crossref 是 API 完整应答，对 arXiv 是 `{"source":"arxiv","arxiv_id":…,"message":<按 Crossref 形状拼的>}`（`message` 同形，所以 `parsed`/引用条目/详情页展示全不用区分数据源，`source` 只用于文案）。
   - `GET /assist/api/documents/:id/citation?format=bibtex|gbt7714&source=auto|crossref|document` —— 生成引用条目，返回 `{format, source, key, content}`（`source` 可能是 `arxiv`）。默认 `source=auto`：有网络记录（arXiv / Crossref）就用它，否则退化为数据库元数据（`source=document`，卷期页会缺失）；`source=crossref` 且无记录时返回 404。引用键为「第一作者姓 + 年份 + 标题首个实词」。
   - **访客公开详情**（`GET /assist/api/documents/public/:id`）：仅当 `system.json` 的 `public_detail_enabled = true` 时由 `token_middleware` 放行（匿名主体注入 `ViewOnly`）；返回 `PublicDocumentOut`（`documents.rs`）—— 只有书目元数据 + 摘要（含 `i18n` 翻译），**不含**文件名/哈希/文件大小/PDF 健康/索引库/运行时任务/时间戳，也不做实时 stat。前端 `DetailView.vue` 用 `isGuest = !tokenStore.isAuthenticated` 区分：访客不渲染操作按钮与三个折叠区（改为「登录后可查看」占位卡），顶部给登录横幅；访问其它路由仍会被守卫跳登录页。
   - **DOI 短链 + DOI 查询页**（`/assist/tool/doi/{doi}` 与工具页 `/assist/tool/doi`；旧 `/assist/doi/…` 重定向到新地址）：查询面板抽成 `components/DoiQueryPanel.vue`（**工具页「DOI 查询」tab 与短链页是同一份组件**），`DoiResolveView.vue`（路由 `/assist/tool/doi/:doi(.+)`，`allowGuest`）只是壳：带 DOI 时把整段余量交给 `initialDoi` 自动查库，调 `GET /assist/api/documents/public/by-doi/*doi` 换成 `id`，再 `router.replace` 到 `/assist/detail/:id`。**没带 DOI（工具页 tab `/assist/tool/doi`）时就是查询表单**：输入框（预净 `https://doi.org/…` / `doi:` 前缀，空输入行内报错，回车等同提交）+ 三个按钮 ——「查询库内文献」（命中 replace 到详情页，没命中在下方给结果 + doi.org / 按 DOI 检索入口）、「跳转到 doi.org」（`<a target=_blank>`，实际是 `https://doi.org/<encodeURI(doi)>`，输入为空时无 `href` 并拦掉 click）、「返回文献列表」；表单查库**不改 URL**（短链地址仍直进直解析）。该端点只回 `{found, id}`（不碰 `doc_to_out()`），因挂在 `public/` 前缀下，访客能否解析同样取决于 `public_detail_enabled`；未开启时 401 → 全局拦截器跳登录页并带 `redirect=/assist/tool/doi/...`，登录后回跳继续解析。**DOI 必然带 `/`，所以两侧都不能用单段参数**：后端用通配符 `*doi`（`Path<String>` 会解码 `%2F`），前端用 `:doi(.+)`（必须非空，`/assist/tool/doi` 留给工具页 tab；vue-router 会解码 `%2F`）；前端发送时整段 `encodeURIComponent`。
   - **DOI 比对统一归一化**：`doi_key()`（`normalize_doi` 去 `https://doi.org/` 等前缀与尾部标点 + 转小写）用于 `GET /documents/by-doi/:doi`（先精确匹配，未命中再 `LIKE` 粗筛 + `doi_key` 校验，兼容历史数据里带前缀/大小写不一致的值）、`GET /documents/public/by-doi/*doi`（DOI 短链换页，同一套匹配）与 `POST /documents/diff-dois`；写入口也归一化 —— `PUT /documents/:id`（`update_document`）与 `pipeline` 的 `MetaRecord::apply`。新增 DOI 写/比对照旧走这几个入口，别再直接字符串相等比较。
   - **元数据编辑语义**（`PUT /documents/:id`，`update_document`）：请求体的 12 个元数据字段（11 个基础字段 + `i18n`）遵循「**键缺省 = 不修改**、**空串 / 纯空白 = 清空为 `NULL`**、其他值 = 去首尾空白后写入」；`i18n` 为对象整体替换、`null` 清空（保存时统一规整：英文文献清 en 镜像、与基础列相同的翻译值丢弃）；`year` 接受数字 / 数字字符串 / `null` / `""`（后两者清空；`<input type="number">` 清空后的 `""` 不再引发 422）；摘要键 `abstract` 与 `abstract_text` **都接受**（`DocumentOut` 下发的是 `abstract`，历史上前端只发 `abstract` 而结构体只认 `abstract_text`，导致摘要永远存不进去）；`doc_type` 与抽取路径共用 `services::doc_type::normalize`（`pipeline::normalize_doc_type` 是它的薄封装）；客户端填了同义词（`article` / `book_section` …）时会打一条 `info` 日志说明归一到哪个标准值；**响应回传更新后的完整 `DocumentOut`**（不要再回 `{status:"ok"}`，前端会把它当文档赋回去）。前端 `DocManageView.vue` 的表单覆盖全部字段（基础信息 + `i18n.en`）并只提交这些字段的白名单（不再回传整份 `DocumentOut`），`DetailView.vue` 展示 `source` / `category` / `language`。
   - **列表列的存储格式**：`authors` / `keywords` 两列以及 `i18n.<lang>.authors` / `i18n.<lang>.keywords` 统一存 **`; ` 分隔纯文本**（写入一律走 `services::i18n::list_to_db`，空数组 → 空串；**不要再写 JSON 数组字符串**）。历史数据里的 `["A","B"]` 由 `database.rs::migrate_list_columns` 在启动时一次性转换（幂等，解析失败的行原样保留）。读取侧一律用 `services::i18n::parse_str_list`（先试 JSON、再按 `; , 、 ，` 拆），**不要再 `serde_json::from_str` 猜格式**——它遇到纯文本会直接落到 `[]`（向量库 payload 的 `authors`/`keywords` 就是这么丢的）。向量库 payload 仍下发字符串数组（`parse_str_list` 产出，`vector_db.rs` 按数组写入）。
   - **文件事実筛选与文件构成统计**：列取端点 `?pdf_state=｜md_state=｜zip_state=`（`present` / `absent` / `unknown`，逗号多选，非法值 400）与 `search-info` **共用** `documents::state_condition(kind, raw)`（不占绑定参数），所以从监控面板带入的筛选在搜索时不会丢掉；`GET /assist/api/admin/stats` 额外返回 `file_counts`（`pdf_only` / `pdf_and_md` / `md_only` / `none` / `with_zip`，按 `pdf_size`/`md_size`/`zip_size` 聚合，零磁盘 IO），前端「监控面板」的「文件构成」卡片点进去就是带 `?pdf_state=&md_state=` 的文献列表（`md_size` 为 `NULL`/`0` 都算「不存在」）。
   - **全量比对索引**（`GET /documents/doi-hash-index`）：一次返回库内全部文献的 `{count, with_doi, with_hash, generated_at, documents:[{id, doi, doi_key, file_hash, pdf_health}]}`（`doi_key` 已归一化小写，空 DOI/空哈希为 `null`），供 `client-rs` 批量比对；客户端拉一次就完成整库比对，不再按 DOI 逐条请求 `by-doi`。只返回比对必需字段（不带 title/abstract），新增字段时注意保持轻量。
   - **元数据抽取模式**（表单字段 `extract_meta`，三态，缺省 `full`）：
     - `full`（默认，Web 上传不传即此值）：先读 PDF **Info 字典 + XMP 元数据** 拿 DOI（`pdf_meta::doi_from_pdf_metadata_async`：`mutool show trailer.Info` / `trailer/Root/Metadata`，mupdf 遍历 `/Info` 与 XMP 包；现代出版商常只写 XMP、不写 `/Info`）→ 有 DOI 就直接 `tokio::spawn(pipeline::run_crossref_or_heuristic)` 走**网络元数据回填**（arXiv DOI 走 arXiv 接口，其余走 Crossref，见「arXiv 支持」），同步阶段不再抽正文；两处**都没有** DOI 时才退化为启发式抽取（`extract_pdf_metadata_from_path_async`，题名/作者/年份/刊名/摘要/关键词 + 从正文里搜 DOI），搜到 DOI 也走网络回填。**网络源都没有记录（arXiv 失败 + Crossref 无记录 / 断网）时 `run_crossref_or_heuristic` 会回退为「PDF 启发式抽取」（复用 `pipeline::run_extract_pdf_meta`，只补空字段）**—— 但上传阶段已经跑过启发式的（Info 字典没 DOI 的那条路径）不会重复跑；想补网络记录可事后调 `POST /assist/api/admin/fill-crossref`。arXiv 的 PDF 即使 Info 字典里没有 `/DOI`（旧版只有 `/arXivID`）也能兜出 DOI：`/arXivID` → `services::arxiv::id_from_text`，连 PDF 元数据都没有时用文件名（`2612.07609v1.pdf`）。
     - `light`：只做 Info 字典 / XMP 里的 DOI（含 `/arXivID` 推出的 arXiv DOI）+ 文件名里的 arXiv id → 网络元数据，**不抽正文**（不再起 `mutool draw -F text`，上传后「等服务端处理」基本只剩落盘 + 落库）。**`client-rs` 的 `zotero` / `dir` 默认就是这一档**；它的 `--extract-meta` 取值为 `light` / `full` / `off`（`off` 发的是 `extract_meta=false`），**单独写 `--extract-meta` 不带值 = `full`**（兼容旧的开关写法），见 `ExtractMeta`（`client-rs/src/util.rs`）。
     - `false`：完全跳过（`meta` 为空对象、不读 PDF、不跑 Crossref），记录只有文件名 / 哈希 / 调用方显式传入的 `doi`。事后可用 `POST /assist/api/pipeline/extract-pdf-meta/:id`（文档管理页 / 流水线）补上。
     - 其他值 → **400**；`true`/空串 按 `full` 处理（兼容旧布尔写法）。**不要再加 `auto_process` 字段**（已删除）：Crossref 回填由「模式 ≠ false 且解析出 DOI」决定。
   - **上传去重**（`POST /documents/upload`，`upload_document`）：先用 `find_doc_by_hash`（只查 `file_hash` 索引，**不抽 PDF 元数据**）比哈希；未命中再比 DOI —— DOI 来源：**显式表单字段优先**，否则 `extract_meta` ≠ `false` 时读一次 **PDF Info 字典与 XMP**（`light`/`full` 都走，成本只有结构读取）；`full` 模式且两处都没有 DOI 时才退化为启发式抽取拿 DOI（结果缓存进 `meta_cache`，建记录时复用，不重复拆 PDF）；`extract_meta=false` 且没有显式 `doi` 时不做这层 DOI 去重。

     **DOI 命中的两种处置**（这是 Web 上传的主流程）：
     - 已有条目**没有 PDF**（`doc_has_pdf_file()`：`pdf_size > 0` 或磁盘上确实有非空文件）→ **自动补入**那个条目，不新建记录，200 `{status:"attached", attached:true, reason:"doi", existing_id, id, doc}`（前端显示「已补入已有条目」）；
     - 已有条目**已有 PDF** → 409 `{error:"duplicate", kind:"doi", has_pdf:true, existing_id, existing:{…,has_pdf}}`，前端提示「是否覆盖已有条目中的 PDF」：确认后带 `on_duplicate=replace` 重传 → 200 `{status:"replaced"}`（复用 `persist_pdf_for_doc`，与 `POST /{id}/pdf` 同一套副作用）；不确认则放弃。

     `on_duplicate` 其余取值照旧：`error`（默认，409）/ `skip`（200 `{status:"skipped"}`）/ `replace`（同哈希等价 skip，否则覆盖 PDF）。`force=true` 跳过全部去重检查。新文档的 `doi` 取显式字段或 PDF 元数据（`fill_meta_fields` 只补空）。去重依赖 `database.rs::init` 建的 `idx_documents_file_hash` / `idx_documents_doi`（`CREATE INDEX IF NOT EXISTS`，幂等），新增按列等值查找的功能时同步补索引。
   - **BibTeX 批量新建条目**（`POST /assist/api/documents/import-bibtex`，`import_bibtex`）：请求体 `{content, dry_run}`，`content` 为 `.bib` 文件原始文本（≤8 MB，单次最多处理 2000 条）。服务端用 `services/bibtex.rs` 手写解析器（`@article{key,…}` / `@article(key,…)`、花括号嵌套、`"…"` 引号值、`#` 拼接、`@string` 宏、`@comment`/`@preamble` 跳过、LaTeX 重音与转义还原），把条目映射到 `documents` 的 11 个基础元数据字段（**不写 `i18n`**，语言未知时不拆；`filename` 用 `<引用键>.bib` 占位，`source` 取 `publisher` 否则 `bibtex`，类型走 Zotero 名）。**只新建库里缺失的条目**：先按文件内 DOI/标题去重，再与全库比对（`doi_key` 归一化 DOI 优先，其次 `normalize_title` + 年份），命中则跳过并回传 `existing_id`；`dry_run=true` 只返回预览统计（不做写库）。新建记录**复用最小可用 ID**（与上传/登记路径一致：`INSERT INTO ... SELECT {NEXT_GAP_ID_SQL}, ...` 在同一条语句里算空号，有空洞就补进去、没有则 `NULL` 触发 SQLite 分配 `max(id)+1`；并发写由 SQLite 写锁串行化，外层另有唯一约束重试兜底），并**直接写入 `fs_synced_at`**（三个 size 保持 `NULL` = 三个文件全部「已同步且不存在」），`pdf_health = 'missing'`，因此派生状态为 `uploaded` + 「PDF 缺失」。响应 `{dry_run,total,processed,truncated,missing,created_count,existing_count,duplicate_count,invalid_count,failed_count,created,items,items_truncated,warnings,detail}`，`items[].action ∈ created|create|exists|duplicate|invalid|error`。
   - **手动去重的检测端点**（都只读，`admin` 才能访问，供 `/assist/duplicates` 页使用）：
    - `GET /assist/api/documents/duplicate-scan/` —— **读取上次比较记录**（不重新比较）：`{found, stale, record_path, result}`；
      记录不存在 → `{found:false, detail}`，文件损坏/不可解析 → `{found:false, detail:"…不是有效的检测记录…"}`（不静默当成「没检测过」）。
    - `POST /assist/api/documents/duplicate-scan/` —— **重新比较整库并覆盖写记录**（同步执行，7000 篇约 1.7s / release）：
      `{found:true, saved, stale:false, record_path, result}`；写盘失败时 `saved:false` + `detail` 说明（结果照样返回，只是下次打开还得重新比较）；
      比较失败 → 500 `{error, detail}`。
    - `result`（即落盘内容）：`{generated_at, signature, scanned_docs, title:{groups,total_groups,total_documents}, doi:{…}}`，
      **分组里只存 `doc_ids`**，`documents`（完整 `DocumentOut`）由 `docs_by_ids()` 按 ID 回查 —— 元数据改了、或库外文件换了，打开页面看到的都是最新值；
      `signature` = `文档数|归一化后的 MAX(updated_at)`，与当前库不一致 → `stale:true`（前端显示「库已变化，建议重新比较」）。
    - `GET /assist/api/documents/similar-titles`、`GET /assist/api/documents/similar-dois` —— **只算不存**的兼容端点
      （内部走同一个 `dup_scan::scan()`，只是把 `record_path` 传 `None`），返回形状与改造前一致（组数组 + `total_groups` / `total_documents`，
      每组多给 `score` / `same_doi` / `doi_conflict` / `cross_lang`、`title_score` / `title_conflict`）。
    - 合并统一走 `POST /assist/api/documents/merge`（`{target_id, source_ids}`，会合并元数据、删源文档与其文件/向量）；
      算法与阈值见「重复检测（`services/dup_scan.rs`）」一节与易错点 30。
5. **配置/管理**（`config.rs`、`admin.rs`）：查看/更新服务配置、重连测试、统计、按文件哈希去重、索引重置。
6. **问答**（`chat.rs`）：`GET /assist/api/chat/models`、`GET /assist/api/chat/tools` 列出模型池与可调用的 MCP 工具，`POST /assist/api/chat` 基于 `llm.models` 做多轮对话，并可在本请求内循环调用 MCP 工具（非流式）。见下方「问答（Chat）」。
7. **向量库抽象**（`vector_db.rs` 工厂 `get_vector_db(db_id)` → Qdrant/Milvus/Chroma 适配器）。
8. **MCP 服务**（`mcp_server.rs`）：**只有一个** `POST /assist/mcp/stream` 端点（Streamable HTTP 的最小可用子集：读完请求体 → 返回单个 JSON 响应；**没有 SSE 传输**、没有 `Mcp-Session-Id` 会话、没有事件流）；Bearer 认证接受用户会话/个人令牌（`Principal.mcp`）、受信任子网（需 `trusted_subnet_enabled`，角色取 `trusted_subnet_role`，与 API 中间件一致，**不再硬编码 admin**）。工具集 = 15 个只读工具 + `upload_pdf`（**admin / view-upload 可见/可用**，复用 `documents::ingest_pdf_upload`，输入 `path` 本地文件或 `content_base64`，只入库不解析）+ 3 个 Markdown 写工具（`edit_markdown` / `replace_markdown` / `find_replace_markdown`，**仅 admin 可见/可用**，`McpServer::new()` 必须传调用方 `Role`；写路径复用 `documents.rs` 的 `write_atomic` + `sync_doc_file_sizes`，不重写图片路径）。完整工具列表见 `frontend/public/docs/mcp-tools.md`（应用内 `/assist/docs/mcp-tools`）。

## 后台任务（异步执行）

后端大量耗时操作**不在请求内同步完成**，而是在后台运行，请求通常立即返回、由前端轮询状态。

- **机制**：摄取阶段（parse / extract / crossref / extract-pdf-meta / index / process）及批量端点通过 `tokio::spawn` 提交 Tokio 协程。协程在 HTTP 响应发出后由同一个 Tokio 运行时调度，状态机流转记录在数据库中。
- **并发限制**：两级信号量独立控制。**全局** `Semaphore(max_concurrent_tasks)`（`system.json` 默认 `3`）限制 extract（Ollama 元数据抽取）和 index（向量索引）的并发。**MinerU 专用** `Semaphore(max_tasks)`（每个配置独立，默认 `3`）限制 PDF 解析并发。两者互不抢占，避免 MinerU 慢解析阻塞其他文档的抽取/索引。
- **批量进度 / 暂停状态存于进程内存**：模块级全局变量，**进程重启即丢失**。重启后需手动重新触发。
- **维护类任务也走后台**：`POST /assist/api/admin/recalculate-hashes`（重算 `file_hash`）、`POST /assist/api/admin/check-pdf-health`（批量 PDF 健康检查）、`POST /assist/api/admin/sync-file-sizes`（同步文件大小）都立即返回、后台执行。三者都支持 `?only_missing=1`（也接受 `true` / `yes` / `on`）：只处理「缺失」的文档 —— `file_hash` 为空 / `pdf_health` 为空 / **`fs_synced_at` 为空（从未同步过文件事实）**，即「补缺」而非全量重做（注意：`size` 列为 `NULL` 现在表示「文件确实不存在」，**不再**是「缺失」），返回体里的 `only_missing` 回显实际模式；管理页「维护操作」里「补充缺失 …」与「… 全部」按钮成对使用同一端点。重算哈希与健康检查都是**逐个串行**（不并发、不占流水线信号量），每条用 `pipeline::track_maintenance_task()` 登记到「活跃任务」表（`task_type = "hash"` / `"pdf-health"`，进度为「第 i/N 条」，文案只存进程内、不写 `documents.status_message`）；进程内各有 `HASH_RECALC_RUNNING` / `PDF_HEALTH_RUNNING` 标记防止重复提交，进程重启即中断。

另有 **网络元数据补齐**端点 `POST /assist/api/admin/fill-crossref`（admin）：按 `documents.doi` 逐个调
`pipeline::run_network_override()`（arXiv DOI → arXiv 接口，其余 → 一次 Crossref 查询；写 `crossref_path`
原始记录 → 覆盖式回填元数据），
`?only_missing=1` 只处理「有 DOI 但本地还没有非空网络记录文件」的文档（上传时没查到 / 当时断网）；
同样**后台串行 + `track_maintenance_task(task_type = "crossref")` + `CROSSREF_FILL_RUNNING` 防重复**，
管理页「维护操作」里是「补充缺失的网络元数据 / 重新抓取全部网络元数据」一对按钮。

另有**同步**运维端点 `POST /assist/api/admin/database/checkpoint?mode=truncate`（admin）：执行
`PRAGMA wal_checkpoint(<mode>)` 把 WAL 合并回主库（`passive` / `full` / `restart` / `truncate`，默认 `truncate`）。
备份前想让「只拷 `okb_assist.db`」也完整时用它；TRUNCATE/RESTART 需要没有活跃读事务，5 秒内拿不到就返回
`ok=false` + `busy`/`timed_out`（稍后重试即可），响应同时给出 `database_path` 与三个文件大小。
项目没有注册优雅停机，所以停服不会自动 checkpoint —— 要么调这个端点，要么停服后用 `sqlite3 db "PRAGMA wal_checkpoint(TRUNCATE);"`。

### PDF 健康检查（`services/pdf_health.rs`）

后台串行检查每篇文档的 PDF 能否使用，结果写 `documents.pdf_health`（`ok` / `warning` / `error` / `missing`，`NULL` = 未检查）与 `documents.pdf_health_message`（原因）。

- 两个入口：批量 `POST /assist/api/admin/check-pdf-health`（后台串行，见上）；**单篇** `POST /assist/api/admin/documents/:id/check-pdf-health`（**同步**返回 `{id,status,message,page_count,engine,pdf_path}` 并回写这两列，供文档管理页「PDF 健康」按钮使用，仅 admin）。
- 检查顺序：文件存在 → 非空文件 → 文件头 1 KB 含 `%PDF-` → 结构（页数、是否加密，按 `config.json` 的 `pdf.engine` 用 `mutool show` / `mutool pages` 或内置 mupdf）→ 文件尾 2 KB 含 `%%EOF` → **解析器 stderr 诊断**。
- 判级：缺文件/空文件/非 PDF/读不出页数 = `error`/`missing`；缺 `%%EOF`、加密、`mutool` 不可用（跳过结构检查）= `warning`；**结构损坏但解析器自动修复成功（stderr 有诊断）= `warning`**。
- **必须看 mutool 的 stderr，不能只看页数**：`startxref` 偏移错误 / xref 表偏移全错这类文件，mutool 会打印 `format error: cannot recognize xref format`、`warning: trying to repair broken xref`、`warning: repairing PDF document` 到 stderr，然后**自动修复**并正常输出页数，**退出码仍是 0**。旧实现只看页数，会把这类「已损坏」的文件误判成 `ok`（实测 `data/pdfs/1016/1016.pdf`、`3613.pdf` 就是这种：startxref 指向 xref 表中段）。
- 诊断处理：`push_diagnostics()` 去重收集 stderr 行（探活/`trailer/Encrypt`/`Pages/Count`/`pages` 四次调用都收），`summarize_diagnostics()` 归为「交叉引用表(xref)损坏 / 数据被截断 / 对象语法错误 / 对象引用无效」并附原始首行；只要诊断非空就判 `warning`，消息写明损坏类型与「严格阅读器可能打不开」。**正常文件 mutool 的 stderr 为空**，因此误报率低（实测本库 13 个文件只有上述 2 个触发）。
- 限制：内置 `mupdf` 引擎（`pdf.engine = "mupdf"`）没有回传修复警告的接口，只能拿到页数，检不出「xref 损坏但能自动修复」；查看这类问题请把引擎切回 `mutool`。
- **刻意不复用** `pdf_meta::extract_pdf_report_from_path`：那会整份抽取正文，批量检查太贵；这里只读文件头尾各几 KB + 读一次页数 + 收一次 stderr（单文件几十毫秒）。
- 替换 PDF（`POST /assist/api/documents/:id/pdf`）会把这两列重置为 `NULL`（旧结果对新文件无效），**且不影响解析阶段**：状态由文件事实推导，已解析的文档换扫描件后仍是 `markdown_done`。`reset_status` 字段已**删除**（收到则忽略并 `warn`）；要重新解析必须调 `POST /assist/api/pipeline/reset/:id`（清空 Markdown + 资源包，破坏性）。上传去重 `on_duplicate=replace` 同样不再重置状态。
- **真·fire-and-forget**：删除文档时，SQLite 记录与本地文件先同步删除，而 Qdrant 中对应向量点的删除通过 `tokio::spawn` 异步执行，**请求不等待、失败也不可见**。
- **前台（非后台）操作**：连接测试、服务状态、语义/全文搜索、上传、问答（`/assist/api/chat`）均在前端 `await` 内同步完成。MCP 端点也是「收完整请求体 → 返回一个 JSON」，**不是流式长连接**，工具函数内部检索同样是同步 await。
- **无定时任务**：没有 `APScheduler`/`schedule`/守护线程；后台仅为 Tokio 协程。

### 文献状态：由文件事实推导（无状态列）

`documents` **没有** `status` / `status_message` / `progress` 列（已删除，旧值备份在 `documents_status_legacy`）。
状态在读取时由 `services/file_state.rs::derive_state()` 推导，输入只有两样：

1. **文件事实**（数据库列，写时同步）：`pdf_size` / `md_size` / `zip_size` + `fs_synced_at`；
2. **运行时状态**（进程内）：`pipeline::active_tasks_map()` + `file_state::LAST_ERROR`（可镜像到 sidecar 文件）。

三态语义（每个文件独立）：`fs_synced_at IS NULL` = **未同步/未知**；`fs_synced_at` 非空且 `size` 为 `NULL`/`0` = **确定不存在**；`size > 0` = **存在**。

推导顺序（`derive_state`）：

| # | 条件 | status | message |
|---|---|---|---|
| 1 | 有活动任务 | `parsing` | 任务实时文案（进度取页数比或百分比） |
| 2 | 有运行时错误 | `error` | 错误原文 |
| 3 | `md_size > 0` | `markdown_done` | `PDF 解析完成` |
| 4 | `mineru_task_id` 非空 | `parsing` | `正在恢复上次解析任务…` |
| 5 | `fs_synced_at` 为空 | `uploaded` | `文件状态未同步`（`synced=false`） |
| 6 | `pdf_size > 0` | `uploaded` | `待解析` |
| 7 | 其他 | `uploaded` | `PDF 缺失，请先上传 PDF` |

- **错误不落库**：重启后 `error` 消失，文档回到规则 5/6/7（即「可以重新解析」）。若 `system.json` 配了 `runtime_state_path`（默认 `data/pipeline/{id}.json`），启动时 `file_state::load_all()` 会把上次失败原因读回内存。
- **启动时后台全量同步一次文件事实**（`main.rs`，`tokio::spawn`），修复带外文件改动 / 崩溃遗留 / 迁移后偏差。
- 单篇 `GET /assist/api/documents/:id` 会**实时 stat 并回写**这三列（详情页永远准；列表用同步列，零 stat）。
- 原「人工改状态」端点 `POST /assist/api/admin/documents/status` 与 `StatusFixBody` **已删除**；替代品是 `GET /assist/api/admin/file-state/reconcile?fix=0`（只读报告「同步列 vs 磁盘」差异，`fix=1` 重新同步）。
- **阶段门禁与 worker 的分工（别搞混）**：
  - 门禁（`parse` / `extract` / `index` / `full` 的 handler，以及批量选择 SQL）只读**文件事实**（`has_md()` / `has_pdf()` / `COALESCE(md_size,0)`）+ `runtime_task(id)` 判断是否已有任务在跑，**不读派生状态、也不 stat 文件**，所以可能滞后（带外改动需要 sync 才反映），但贵在零 IO。
  - worker（`do_parse_impl` / `do_extract_impl` / `do_index_impl` / `run_extract_pdf_meta`）在真正干活前会 **stat 真实文件**并优雅退出（缺 PDF/MD 直接 return 或写 `document_vector_index.error_message`），所以门禁滞后最多「白跑一次」，不会损坏数据。
  - 由此得出一条约定：**门禁判断用文件事实，不要用 `doc_state(...).status`** —— 否则一条残留的运行时错误会把 `extract`/`index` 误挡在门外（有 Markdown 也报「没有 Markdown」）。
- 「替换 PDF」不再影响解析阶段；重新解析唯一通道是 `POST /assist/api/pipeline/reset/:id`（删除 Markdown + 资源包 + `image_cache::invalidate` + 重新同步，破坏性、UI 需二次确认）。
- 迁移：`database.rs::init()` 若发现 `status` 列存在，先建 `documents_status_legacy` 备份再 `DROP COLUMN`；`fs_synced_at` 不回填（NULL = 未同步），由启动同步补齐。

## 路由前缀

- 前端 SPA：`/assist/*` → fallback 到 `frontend/dist/index.html`（由 Vue Router 处理客户端路由）
- 静态目录挂载：`system.json` 的 `static_dirs[].path` 决定前缀（默认无挂载）
- API：`/assist/api/documents`、`/assist/api/pipeline`、`/assist/api/chat`、`/assist/api/admin`、`/assist/api/config`、`/assist/api/auth/me`、`/assist/openapi`
- 文件别名（免 token）：`/assist/file/{filename}`
- MCP：`/assist/mcp/stream`（Streamable HTTP，仅 POST/OPTIONS；SSE 与 stdio 均未实现，`/assist/mcp/*` 其它路径 404）
- 上传文件：`/assist/uploads/`（由后端直接 serving）

## 前端架构

### 构建与部署
- **包管理器**：`pnpm`（锁文件 `pnpm-lock.yaml`）
- **构建工具**：Vite 8，输出到 `frontend/dist/`
- **base 路径**：`vite.config.ts` 设 `base: '/assist/'`，因此所有 JS/CSS 资源 URL 以 `/assist/assets/` 开头。后端 `serve_spa` 路由通过 `/assist/{full_path:path}` 匹配资源路径并返回对应文件。
- **Vite proxy**：开发模式下代理 `/assist` → `http://localhost:5001`，前后端分离开发

### 响应式设计
- **断点**：`<= 480px`（小屏手机）、`<= 768px`（平板/大屏手机）、`769px-1024px`（平板横屏）
- **导航**：桌面端水平导航（`AppNav`），移动端汉堡菜单（`MobileMenu` 侧滑面板）
- **文档列表**：桌面端表格，移动端卡片式布局
- **信息表**：桌面端表格，移动端纵向堆叠
- **表单**：多列布局在移动端自动堆叠为单列
- **触摸目标**：最小 44px，按钮支持 `:active` 缩放反馈
- **横向滚动**：表格、代码块、编辑器工具栏在小屏自动横向滚动
- **表格类页面的横向溢出坑**：只要表格有 `min-width`（如网盘 620px），**所有 grid / flex 祖先项都要写 `min-width: 0`**（默认 `auto` 会被内容撑开），否则溢出会跑到整个文档上，表现为「整页要左右拖动」。正确做法：`min-width: 0` 归零 + 让 `.table-wrap { overflow-x: auto }` 内部滚动，或 ≤768px 直接改卡片式布局（`DriveView.vue` 两者都做了）

### 组件一览（`src/components/`）

| 组件 | 说明 |
|------|------|
| `AppHeader.vue` | 顶部导航栏（含汉堡菜单） |
| `AppNav.vue` | 桌面端水平导航 |
| `MobileMenu.vue` | 移动端侧滑菜单 |
| `StatusBadge.vue` | 文件事实徽章：**主文字直接显示实际存在的文件类型**（`pdf\|md\|zip` / `pdf\|md` / `无文件` / `未知`），PDF 健康有问题时内嵌标注（`pdf(bad)` 损坏 / `pdf(warn)` 警告，如 `pdf(bad)\|md`），另附「解析中 42%」「未同步」「⚠」等小标；也支持直接传 `status` 给流水线任务状态用 |
| `Toast.vue` | 全局消息弹窗：同一时刻只显示一个（新消息覆盖旧弹窗并重置倒计时），点击跳转 `/assist/logs/frontend`；所有弹窗消息记入前端日志（仅 localStorage） |
| `LogsTabs.vue` | 日志页页签：后端日志（`/assist/logs/backend`，admin）/ 前端日志（`/assist/logs/frontend`，所有登录用户） |
| `ConfirmDialog.vue` | 确认对话框 |
| `TokenModal.vue` | 账号面板（当前用户/角色、凭证来源、「退出登录」、跳转账户页）。**不提供页内切换账号** —— 切换走「退出登录 → 登录页选择账号」 |
| `views/UsersView.vue` | 用户管理（表格/待审核/令牌/注册策略），既可作为独立页面也可 `embedded` 嵌入配置页 tab |
| `ErrorBoundary.vue` | 错误边界（catch 渲染异常）；默认整块降级，`compact` 模式为页内局部降级（小巧卡片、不渲染全局浮动徽章与错误面板），用于包裹「高级搜索构建器」这类小功能，避免一个字段抛错就把整页卸载 |
| `SkeletonLoading.vue` | 骨架屏 |
| `MarkdownViewer.vue` | Markdown 渲染（marked + KaTeX + DOMPurify） |
| `InlinePdfViewer.vue` | 页内 PDF 预览浮层（详情页「查看 PDF（网页内）」）：经**需 Token** 的 `GET /documents/:id/pdf/` 拉成 Blob（`timeout: 0`，不走免 token 的 `/assist/file/`）→ `URL.createObjectURL` 挂 `<iframe>`，带下载进度条、保存 / 新窗口打开、Esc 与遮罩关闭；关闭 / 切文档 / 卸载时 `revokeObjectURL` + `AbortController.abort()`（取消不报错），并用自增 `requestId` 丢弃过期响应 |
| `CollapsiblePanel.vue` | 通用折叠面板（默认收起，首次展开才触发 `open` 事件，供懒加载使用） |
| `detail/DocumentPdfInfoPanel.vue` | 详情页「PDF 元信息」折叠面板（页数/Info 字典/启发式抽取） |
| `detail/DocumentCrossrefPanel.vue` | 详情页「Crossref 记录」折叠面板（摘要 + 原始 JSON，可触发抓取） |
| `detail/DocumentCitationPanel.vue` | 详情页「引用条目」折叠面板（BibTeX / GB/T 7714，可复制/下载） |
| `QueryBuilder.vue` | 高级搜索面板：**WoS 风格检索式编辑器**（字段标签 / 运算符一键插入、实时语法校验、示例、语法说明）+ 列管理（双选项卡） |
| `AceEditor.vue` | Markdown 编辑器（ace-builds 1.44.0），编辑+自适应分屏预览+KaTeX（桌面左右 / 移动上下，可拖拽比例）；`showToolbar` / `showPreviewControls` / `readOnly` 可裁剪为纯源码编辑器 |
| `McpConfigPanel.vue` | MCP 配置面板：展示当前账号/MCP 权限 + **「我的 MCP 令牌」管理**（本页直接创建、显示/复制明文、撤销、选用哪一把写入参考配置；没有令牌时提醒先创建；不再要求粘贴令牌、也不再用会话 token 生成配置） |
| `McpSkillPanel.vue` | MCP Skill 面板 |
| `config/` | 配置子组件：`BaseUrlSection.vue`、`PdfEngineSection.vue`、`MineruConfigSection.vue`、`LlmConfigSection.vue`、`LlmExtractConfigSection.vue`、`VectorDbConfigSection.vue`、`JournalAliasConfigSection.vue`（期刊别名增删改 + 行内校验） |
| `BibtexImportPanel.vue` | 上传页的「从 BibTeX 批量新建条目」面板（选 `.bib` → 预览可新建/已存在 → 只为缺失条目建记录，逐条结果可跳转已有/新建文档）；`api/documents.ts::importBibtex(content, dryRun)` |
| `DoiQueryPanel.vue` | DOI 查询面板（输入框 + 「查询库内文献」/「跳转到 doi.org」/「返回文献列表」）；**工具页「DOI 查询」tab（`/assist/tool/doi`）与短链页 `/assist/tool/doi/:doi(.+)` 共用**，传 `initial-doi` 时挂载即自动查库 |

### 路由与视图（`src/router/index.ts` + `src/views/`）

所有前端路由前缀为 `/assist/`，由 Vue Router 的 `createWebHistory()` 处理：

| 路由 | 视图 | 说明 | 权限 |
|------|------|------|------|
| `/assist/login` | `LoginView.vue` | 登录 / 注册 / Token 登录 / 首次初始化管理员（`meta.public`）；本机登录过的账号以卡片列表列出（点一下填好用户名，仍需输密码），另有「登录新账号」入口 | 公开 |
| `/assist/account` | `AccountView.vue` | 账户：资料、修改密码、个人访问令牌（Zotero/MCP） | 全部 |
| `/assist/config` | `ConfigView.vue` | 配置页（内含两个 tab：**服务配置** / **用户管理**——用户管理由 `UsersView.vue` 以 `embedded` 模式渲染） | admin |
| `/assist/drive` | `DriveView.vue` | 网盘：我的网盘 + 公有文件夹（列目录/上传/下载/预览/重命名/移动/删除） | 全部 |
| `/assist/drive/admin` | `DriveAdminView.vue` | 网盘管理：开关/单文件上限/默认配额、公有文件夹与角色阈值、逐用户配额 | admin |
| `/assist/notes/:id(\d+)?` | `NotesView.vue` | 笔记：Markdown 阅读（默认）→ 点「编辑」才进 AceEditor 分屏编辑，三档编辑权限（不可编辑 / 仅创建者 / 所有人），管理员可改可删。左侧栏可整体收起，页签切「列表 / 大纲」（大纲点击跳转 + 滚动高亮）。**地址栏带当前笔记 id**（`/assist/notes/12`，列表态 `/assist/notes`）：点开笔记用 `push`（后退回上一篇），保存/删除等状态变化用 `replace`；直接打开带 id 的地址、前进/后退都按 URL 载入，脏草稿时先确认 | 全部 |
| `/assist` | `HomeView.vue` | 文献列表（桌面表格/移动卡片 + 列管理 + 高级搜索） | 全部 |
| `/assist/detail/:id` | `DetailView.vue` | 文档详情（元信息 + PDF 元信息 / Crossref 记录 / 引用条目三个懒加载折叠区）。**访客可读**（路由 `meta.allowGuest`）：只显示书目信息 + 摘要，隐藏操作按钮/PDF 元信息等并给登录提示 | 全部（含访客） |
| `/assist/tool/doi/:doi(.+)` | `DoiResolveView.vue` | **DOI 短链**：按 DOI 查出 `id` 后 `replace` 到详情页（`DoiQueryPanel` 传 `initial-doi`）；`(.+)` 非空，所以 `/assist/tool/doi` 落在工具页的 DOI tab。DOI 带 `/`，用 `(.+)` 收整段余量（也兼容 `%2F`） | 全部（含访客） |
| `/assist/markdown/:id` | `MarkdownView.vue` | Markdown 阅读（浮动设置按钮收纳全部工具；行号默认开、移动端默认关；设置面板的「源码编辑」跳到编辑器并从当前阅读行开始载入；「返回」回文档详情页） | 全部 |
| `/assist/markdown/:id/edit` | `MarkdownEditView.vue` | Markdown 编辑（AceEditor）；支持 `?line=a-b` 只载入指定行范围（阅读页「源码编辑」即跳到这里），可选 `?focus=a-b` 加载后选中并滚动到这段（公式渲染失败点「编辑」用，公式可能跨多行）；「← / 退出」回文档详情页（不返回阅读页） | admin |
| `/assist/upload` | `UploadView.vue` | 上传 PDF；命中重复时按情况提示（DOI 相同且已有条目缺 PDF → 服务端自动补入并显示「已补入已有条目」；已有 PDF → 队列项上出现「覆盖已有 PDF / 保留原 PDF」；同哈希 → 「强制上传（新建一条）」） | admin / view-upload |
| `/assist/doc/:id` | `DocManageView.vue` | 文档管理（含「PDF 健康」单篇检查，仅 admin 可见） | 全部 |
| `/assist/admin` | `AdminView.vue` | 监控面板（统计 + PDF 健康概览 + 维护操作 + 流水线监控） | admin |
| `/assist/duplicates` | `DuplicatesView.vue` | 去重（两种检测依据：标题相似 / DOI 重复。**打开页面自动 `GET` 服务端上次的比较记录**（不重新比较），状态条显示检测时间 / 参与比较篇数 / 「库已变化」提示；「开始比较 · 重新比较」按钮 `POST` 一次整库比较并覆盖写记录。组头徽标给出 `相似 xx%`、`同 DOI` / `DOI 冲突`、`中英标题`、`标题相似 xx%` / `标题不符`；默认全部勾选（全部保留），取消勾选即标记为将被合并删除，「每组只留第一篇」+「一键去重」做批量处理，合并后自动重新比较） | admin |
| `/assist/point` | `PointView.vue` | 向量库管理 | admin |
| `/assist/tool/:tool` | `ToolsView.vue` | 工具面板，**每个工具一个路径**：`/assist/tool/{grep,semantic,doi,chat,formula,mcp}`（全文搜索 / 语义搜索 / **DOI 查询** / 问答 / 公式编辑 / MCP 配置），切 tab 用 `router.replace` 同步路径；`/assist/tool` → `/assist/tool/grep`，未知 tool 也回 grep（`beforeEach` 守卫）。导航「工具」指向 `/assist/tool/grep`，`AppNav`/`MobileMenu` 用 `isToolActive()` 按 `/assist/tool` 前缀补 `router-link-active`（参数不同 router-link 自己不算 active） | 全部 |
| `/assist/docs/:slug?` | `DocsView.vue` | **用户文档阅读页**（见下方「用户文档页」）：左侧目录 + 正文 + 右侧本页目录，内容来自 `frontend/public/docs/*.md` | 全部 |
| `/assist/doi/:doi(.*)?` | —（重定向） | 旧 DOI 短链 → `/assist/tool/doi/<doi>`；不带 DOI 的 `/assist/doi/` → `/assist/tool/doi` | 全部（含访客） |
| `/assist/tools` | —（重定向） | 旧工具页地址 → `/assist/tool/<tool>`（`?tab=<tool>` 映射到对应工具，无/非法则 `grep`，并清空 query） | 全部 |
| `/assist/mcp-setup` | —（重定向） | 旧路径，重定向到 `/assist/tool/mcp` | 全部 |
| `/assist/chat` | —（重定向） | 旧路径，重定向到 `/assist/tool/chat`（问答已并入工具页） | 全部 |
| `/assist/logs` | —（重定向） | 默认转到 `/assist/logs/backend`；非管理员在守卫里转到 `/assist/logs/frontend` | 全部（登录） |
| `/assist/logs/backend` | `LogViewer.vue` | 后端日志（轮询进程内环形缓冲） | admin |
| `/assist/logs/frontend` | `FrontendLogView.vue` | 前端日志：所有弹窗消息的历史记录（只存浏览器 localStorage `okb_frontend_logs`，最多 500 条，不上传后端） | 全部（登录） |

### 用户文档页（`views/DocsView.vue` + `docs/userDocs.ts`）

面向使用者的文档从开发文档站（`document/`，docsify）里**分出来**，原文放 `frontend/public/docs/*.md`，
应用内用 `/assist/docs` 页面渲染（导航「文档」，需登录）：

- **内容来源**：`frontend/src/docs/userDocs.ts` 用 `import.meta.glob('../../public/docs/*.md', { query: '?raw' })`
  把 Markdown 原文按篇打成独立 chunk（**懒加载**）。`public/` 下的文件不能普通 import，必须走 glob + `?raw`；
  同一批文件仍会随 `pnpm run build` 复制到 `dist/docs/`，所以原始 Markdown 也能直链（`/assist/docs/mcp.md`，
  后端按 `text/markdown` 返回）。
- **导航元数据不在 Markdown 里**：分组 / 顺序 / 标题 / 简介写在 `DOC_GROUPS`，新增文档 = 放一个 `.md` + 加一条
  `{ slug, file, title, desc }`。`DOC_INDEX` 是扁平清单（决定上一篇 / 下一篇）。
- **渲染**：复用 `MarkdownViewer`（KaTeX 公式、代码高亮、表格样式由本页 `:deep()` 覆盖）。
- **标题 id 与右侧目录**：marked 不生成 heading id，所以标题列表由 `utils/markdownOutline.ts::extractMarkdownHeadings()`
  从源码扫出（**跳过代码块**，传 `maxLevel = 4` 与本页只渲染 h1–h4 对齐，笔记「大纲」用的是同一份实现），
  再在 `MutationObserver` 里按**同一顺序**给 DOM 里的 `h1–h4` 补 id —— 不要改成「用 textContent 重新 slug」，
  含反引号 / 加粗的标题会算错。`scroll-margin-top: 72px` 用于避开 sticky 顶栏。
- **站内链接**：点击 `.md` 互链（`./x.md`、`x.md`、`/assist/docs/x.md`）被 `onClick` 拦成路由跳转
  （`/assist/docs/x`），`#锚点` 走平滑滚动，外链自动补 `target=_blank rel=noopener`。
- **移动端**：≤768px 隐藏右侧目录，左侧目录收成「目录」按钮切换的折叠面板；正文宽表格在表格自身内横向滚动。
- **分工约定**：讲「用户怎么操作」→ `frontend/public/docs/`；讲「怎么部署 / 为什么这么设计 / 运维排查」→ `document/`。
  两边的首页（`document/README.md`）都写了这条规则，移动文件时一起改。

### AceEditor 编辑器组件（`src/components/AceEditor.vue`）
基于 `ace-builds@1.44.0` 封装的 Markdown 编辑器，内置完整编辑工具栏：
- **Markdown 快捷插入**：加粗/斜体/删除线/H1-H3/列表/引用/链接/图片/行内代码/代码块/表格/分割线
- **分屏预览（自适应）**：`showPreviewControls` 为真时默认开启分屏 —— **桌面端（>768px）左编辑器 / 右预览**，**移动端（≤768px）上编辑器 / 下预览**；中间分隔条可拖拽（`--split-ratio` CSS 变量，20%–80%）或双击复位 50:50
- **视口跟随的实现要点**：Ace 没有 `scroll` 事件，`session` 的 `changeScrollTop` 只覆盖程序化滚动，鼠标滚轮/拖动滚动条必须监听 renderer 里原生可滚动的 `.ace_scrollbar-v` 的 `scroll`；**`editor.getFirstVisibleRow()` / `getLastVisibleRow()` 返回的已经是文档行号**（`$computeLayerConfig` 内部已做过 screen→document 转换），**不能再调 `screenToDocumentRow()` 二次转换**（否则自动换行时会算错、预览只覆盖部分可见行）；容器尺寸变化靠 `ResizeObserver` 触发 `editor.resize()` + 重新计算可见行
- **预览行范围由用户设定（不再跟随滚动）**：头部两个输入框即渲染范围（`第 [起] – [止] 行`，文件行号 1-based、已加 `firstLineNumber` 偏移，回车/失焦生效）；编辑器滚动**不再**改变预览，预览面板可独立上下滚动；同一范围内编辑时保留预览滚动位置，范围变化时回到顶部。
- **「同步可见」按钮**：把渲染范围设为编辑器当前可视范围（`getFirstVisibleRow()/getLastVisibleRow()`，不足 6 行时自动补足）。首次挂载自动同步一次（`initialRangeSynced`），之后完全由用户控制。
- **范围约束**：单次最多渲染 `MAX_PREVIEW_LINES = 1000` 行；边界落在 `$$` 块级公式中间时会自动向外吸附到完整公式块（`snapRangeToMathBlocks`），避免预览里出现半截 `$$`。全屏预览（`⛶`）仍渲染本段全文。
- **全屏模式**：固定定位铺满窗口
- **搜索替换**：Ctrl+F / Ctrl+H（`ext-searchbox`）
- **字体缩放**：Ctrl+滚轮 / A+ A− 按钮（范围 8-30px）
- **撤销/重做**：Ctrl+Z / Ctrl+Shift+Z
- **光标/选中信息**：行号列号 + 选中字符数 + 总字数
- **数学公式**：预览通过 `MarkdownViewer` 组件渲染 KaTeX（`katex@0.18.4`）
- **模块加载**：核心模块静态 import；`ext-searchbox` 和 `ext-language_tools` 动态 import
- **移动端**：工具栏横向滚动，状态栏自动折行（桌面左右分栏 ⇄ 移动上下堆叠由 `useResponsive()` 的 `isMobile` 驱动）

### MarkdownViewer 渲染组件（`src/components/MarkdownViewer.vue`）
- 按 chunk 增量渲染：`chunk.id` 不变则不重渲染（`renderedChunkIds`）
- 公式：`extractMathPlaceholders()` 先把 `$..$` / `$$..$$` 换成占位符，再按**视口惰性**用 KaTeX 渲染；MathJax 模式按 chunk 增量 `typesetPromise`
- **公式渲染出错时只显示错误信息**：KaTeX 用 `throwOnError: true, strict: 'ignore'`，解析失败替换为 `.math-error`（`⚠ 公式渲染失败：<KaTeX 错误信息>`），**不显示 LaTeX 源码**（原文只放在 `title` 里供悬停查看）；KaTeX 整体加载失败时统一转为 `.math-error`（`markAllMathErrors`）。`mathMode: 'none'` 属于用户选择，仍显示原始 LaTeX。
- **公式错误可直接去编辑**：`mathEdit` 为 true（阅读页对 admin 开启）且已知行号时，错误块里多一个「✎ 编辑」按钮；`MathMatch.line`（0-based，`utils/mathRenderer.ts` 单次扫描时记录）+ `lineSpan` 换算成文件绝对行号写在 `data-math-line` / `data-math-line-end`（块级公式可能跨多行，是**行范围**不是单行），点击 `emit('edit-line', {start, end})` → `MarkdownView` 跳 `markdownEdit`（`line` = 公式前后窗口、`focus` = 公式行范围）→ `AceEditor.revealLines()` 选中并滚动。编辑器预览/聊天/文档页（`content` 模式无 chunk 起始行）不显示该按钮。
- 支持 `mathMode` / `loadImages` / `showLineNumbers` / `lazyMath` 等开关
- **行号映射（`data-line`）**：行号为 1-based 且与原始 md 文件严格对应。实现方式是按 `marked` 的 top-level token 顺序累加 `token.raw` 的换行数；**多行块级公式被占位符折叠，必须用 `MathMatch.lineSpan` 把被吃掉的换行数补回**，否则每个跨 N 行的 `$$` 片段都会让后续行号漂移 N-1 行。逐块渲染用 `marked.parser([token])`，保证每个块能带上自己的起始行号
- `data-line` 的消费方：阅读页行号栏、`?target_line=` 深链、搜索/TOC 跳转、「源码编辑」定位起点行（`currentReadingLine`）

### 状态管理
- `useToast()`（`src/composables/useToast.ts`）：`showSuccess()` / `showError()` / `showInfo()` / `showToast()`
- `useRequireToken()`（`src/composables/useRequireToken.ts`）：需登录操作的前置校验；未登录时不再弹 Token 面板，而是跳 `/assist/login?redirect=<当前地址>`
- `useResponsive()`（`src/composables/useResponsive.ts`）：响应式断点检测（`isMobile` / `isDesktop` / `isTablet` / `isSmallMobile`）
- `usePagination()`（`src/composables/usePagination.ts`）：分页加载封装（`items` / `loading` / `page` / `total` / `load`）
- `useDebounce()`（`src/composables/useDebounce.ts`）：防抖工具
- Pinia stores：`pipeline.ts`（任务状态）、`toast.ts`（当前唯一弹窗 + 前端日志历史，持久化到 localStorage）、`token.ts`（**认证状态**：会话 token + 当前用户 + 角色/权限位，导出 `useTokenStore`，别名 `useAuthStore`）、`error.ts`（错误记录）

### API 层
`src/api/` 通过 `axios` 请求后端：
- `client.ts`：axios 实例（baseURL `/assist/api`，自动附加 X-Token）
- `documents.ts`：CRUD + 搜索 + 上传 + 文件访问 URL 生成
- `pipeline.ts`：流水线操作
- `admin.ts`、`config.ts`：管理/配置

### 类型定义
- `src/types/document.ts` — `Document`（含 `synced` / `fs_synced_at` / `has_pdf` / `has_md` / `has_zip`，`status` 是派生值）、`DocStatus`、`SearchResult`、`SearchResultList`、`TocItem`、`MarkdownResponse`、`ChunkResponse`
- `src/types/chat.ts` — `ChatMessage`、`ChatModelInfo`、`ChatModelsResponse`、`ChatRequest`、`ChatResponse`
- `src/types/config.ts` — `ServiceConfig`、`SystemConfig`
- `src/types/pipeline.ts` — `PipelineState`、`BatchProgress`

## MinerU 解析与图片处理

OKB-Assist 通过 MinerU API 将 PDF 解析为 Markdown，支持三种接口类型：
- **local**（自部署 V1 API）：通过 `mineru-kit api-server` 部署，`document/mineru4/mineru-api-server-report.md` 包含完整 API 参考。
- **official**（官方云 V4 精准解析 API）：通过 Token 认证，`document/mineru4/mineru-cloud-api.md`。
- **official-lightweight**（官方云 V1 Agent 轻量 API）：无需 Token，IP 限频。

`backend-rs/src/services/mineru.rs` 实现了完整的 API 客户端。

### 请求的输出格式

`submit_job()` 请求 `["markdown", "zip"]` 两种输出格式：
- **`markdown`**：独立 Markdown，图片以 `data:image/...;base64,...` 内嵌
- **`zip`**：自包含 ZIP 包，含独立图片文件 + 引用本地路径的 Markdown

### 图片存储逻辑（`get_task_result()`）

1. **优先从 ZIP 中提取 Markdown**（图片引用为本地路径如 `images/xxx.png`）
2. ZIP 中的图片同时提取为独立文件
3. 回退方案：若 ZIP 中无 Markdown，使用独立 Markdown 输出（保留 data URI）
4. 图片同时打包为 `images.zip` 存入 asset 路径

### `finish_parse_result()` 的职责

完成解析后：
1. 复制 `.md` 到 `data/markdowns/{id}.md`
2. 复制目录中的独立图片文件到同一目录
3. 复制 `images.zip` 到 `data/pdfs/{id}/{id}.zip`（asset 路径）

> **注意**：ZIP 中的 Markdown 引用的是相对路径图片（如 `images/xxx.png`），因此独立图片文件必须与 Markdown 放在同一目录层级，否则前端无法渲染图片。

## 编码约定

- **注释与 docstring 用中文**，与现有代码保持一致。
- 后端：Rust 2021 edition，使用 `tokio::main` 异步运行时，`axum` 路由，`sqlx` 数据库。
- 前端：Vue 3 + TypeScript，`<script setup lang="ts">`，`<style scoped>`。
- 状态用 `enum`（`DocStatus`、`IndexStatus`）。
- 新增路径需求改 `system.json` 模板，而非数据库。
- 前端响应式断点：`480px` / `768px` / `1024px`，移动优先。

## ⚠️ 易错点（编辑前必读）

1. **鉴权现状**：只认 `users` 段（会话 token / 用户个人令牌）。`system.json` 里**没有任何全局凭据字段**；`trusted_subnets` 默认不生效，需 `trusted_subnet_enabled = true`；系统未初始化时只有 `/auth/status|bootstrap` 可用。`TokenMiddleware` 仅对 `/assist/api/*` 生效。个人令牌的 `scope` **严格互斥**（api 只能调 API、mcp 只能调 MCP），新增受凭证保护的端点时记得同步判断 `Principal.api` / `Principal.mcp`，不要只看「令牌有效」。**匿名可读的只有 `public_detail_enabled = true` 时 `public/` 前缀下的两个端点**（`public/:id` 返回收窄后的 `PublicDocumentOut`，`public/by-doi/*doi` 只返回 `id`），新增匿名端点时必须同样收窄返回字段，不要直接复用 `doc_to_out()`；也别忘了放行判定只看前缀（`PUBLIC_DETAIL_PREFIX`），新端点放错前缀就会变成需要凭证。
2. **配置改动不会自动生效**：`config.json` 改后需 reload；`system.json` 改后需重启进程（进程内缓存）。
3. **MCP 只有一条路由，没有 SSE**（`backend-rs/src/main.rs`）：`.route("/assist/mcp/stream", post(..).options(..))`，处理器在 `mcp_server.rs::mcp_stream_handler`。全仓库没有任何 `axum::response::Sse` / `text/event-stream` / `Mcp-Session-Id` 代码；`/assist/mcp/sse`、`GET /assist/mcp/stream` 等未注册路径会走 `spa_fallback` 的 `mcp/` 前缀判定返回 404 JSON（不会回退到 index.html）。若要新增 SSE 传输，需自行实现 `GET` 流 + `POST` 消息通道，并在文档里同步说明。
4. **没有测试、没有 lint**：编辑后需手动 `cargo build` 确认编译通过，并用 curl 校验端点。
5. **局域网白名单配置**：`TokenMiddleware` 和 MCP 鉴权的 LAN 免 Token 白名单由 `system.json` 的 `trusted_subnets`（CIDR 数组）+ `trusted_subnet_enabled`（默认 `false`）+ `trusted_subnet_role`（默认 `admin`）共同控制；网段配了但开关没开时**不生效**。
6. **SQLite 单写者**：并发写入可行但仍是瓶颈，勿引入大量并发写。
7. **SPA Fallback 路由**（`backend-rs/src/main.rs`）：`@app.get("/assist/{full_path:path}")` 必须放在所有路由之后。命中 `api/`、`mcp/`、`uploads/`、`file/` 前缀时避免吞掉 API 和 MCP 端点。
8. **前端构建产物在 `frontend/dist/`**：`pnpm run build` 输出到 `frontend/dist/`。`vite.config.ts` 的 `base: '/assist/'` 使所有资源 URL 以 `/assist/assets/` 开头。
9. **CORS 已限定**：开发环境只允许 `localhost:5173`，生产环境只允许同源 `localhost:5001`。
10. **移动端导航**：`MobileMenu` 通过 Vue 的 `provide/inject` 机制与 `AppHeader` 通信。`App.vue` 提供 `toggleMobileMenu` / `closeMobileMenu`，`AppHeader` 注入并控制汉堡菜单状态。
11. **Rust 异步**：后台任务用 `tokio::spawn`，不要在 `async` 块中使用 `std::thread::sleep` 或阻塞 I/O。
12. **SQLx 编译时检查**：`sqlx` 默认在 `debug` 模式下会校验 SQL 查询，如果迁移了数据库结构需运行 `cargo sqlx prepare`（需安装 `sqlx-cli`）。
    **给 `documents` 加列的完整清单**（漏一处就会在运行时 `FromRow` 缺列报错/静默取空）：
   - `database.rs::init()` 的 `CREATE TABLE` + 同一个函数里的**轻量迁移数组**（`CREATE TABLE IF NOT EXISTS` 不会改已有库，新列必须在迁移数组里逐个 `ALTER TABLE`）；`documents` 现有列：12 个元数据字段（含 `i18n`）+ `mineru_task_id` / `fs_synced_at` / `qdrant_collection` / `vector_db_id` / `created_at` / `updated_at` / `pdf_size` / `md_size` / `zip_size` / `pdf_health` / `pdf_health_message`（**没有** `status` / `status_message` / `progress`，**也不再有任何 `*_en` 列**）；
   - `models.rs::Document` 字段；
   - 三份 `DOC_COLUMNS`：`routers/documents.rs`、`routers/pipeline.rs`、`mcp_server.rs`（列顺序需与 `Document` 字段顺序一致）；
   - `documents.rs::DocumentOut` + `doc_to_out()`（**不返回 `status` / `status_message`**：只给数据库记录 + `has_*` / `synced` / `fs_synced_at` / `pdf_health*` / `qdrant_collection` / `vector_db_id`，以及非数据库的 `runtime_task`、`last_error`；展示状态由前端 `utils/docStatus.ts::deriveDocStatus()` 推导）；
   - `documents.rs` 里两处 `Document { .. }` 字面量（上传 / 按路径登记）。
13. **MinerU Markdown 图片处理**（`backend-rs/src/services/mineru.rs`）：`get_task_result()` 必须优先从 ZIP 输出提取 Markdown（含本地图片引用），而非从独立 Markdown 输出（含 data URI）。`finish_parse_result()` 在 `pipeline.rs` 中还需**复制独立图片文件**到目标目录，否则 Markdown 中的相对路径引用会失效。
14. **MinerU API 的 output_formats 顺序无关**：`submit_job()` 必须同时请求 `"markdown"` 和 `"zip"` 两个格式。`zip` 格式包含解析结果的完整输出（Markdown + 图片），而 `markdown` 格式是自包含的 data URI 版本。两套输出分别下载后合并处理。
15. **`users` / `drive` 段不要手改、不要经 `/assist/api/config` 写入**：`ConfigManager::save_config()` 会跳过 `PROTECTED_CONFIG_SECTIONS = ["users", "drive"]` 并从磁盘取回真值；用户写操作必须走 `users::UserStore`（内部 `update_users_section` 原子写 + 写锁）。密码哈希/令牌哈希永不回显。
    **注意 MCP 令牌明文会落盘**（`users.items[].api_tokens[].token`，仅 `scope = mcp`）：`config.json` 的读权限等同于对应账号的 MCP 权限，新增备份/导出/日志功能时不要顺手把 `users` 段带出去。
16. **删改用户要级联撤销凭据**：禁用/删除用户、重置密码都要 `sessions.revoke_user(&id)`（`routers/users.rs` 已处理）；`set_password` **不会**吊销用户已签发的令牌（需管理员显式 `revoke_tokens`）。
17. **网盘路径必须过 `resolve_path()`**：任何来自客户端的相对路径都要经 `sanitize_rel_path` + canonicalize 校验，禁止直接 `base.join(user_input)`（防 `../` 与符号链接逃逸）；新增文件操作端点时同样处理。
18. **`drive` 段是受保护配置**：修改公有文件夹/配额/设置必须走 `/assist/api/admin/drive/*`（内部 `update_section`），不要扩展 `PUT /assist/api/config` 去写它，否则会与 `save_config` 的“从磁盘取回真值”逻辑打架。
19. **全屏（`meta.bare`）路由的高度链**：`main-content-bare` → `.error-boundary-wrap` → 页面容器 → `AceEditor` 每一层都必须是纵向 flex（`flex:1; min-height:0`）。`App.vue` 用 `.main-content-bare :deep(.error-boundary-wrap)` 补了这一层；漏掉就会让内部 `height:100%/flex:1` 的编辑器塌陷成内容高度（表现为编辑区只有 200px 高、下方一大片空白）。
18. **静态目录挂载（`static_dirs`）的路由注册顺序**（`main.rs::create_app`）：这些路由必须在 `.layer(middleware)` **之前**注册 —— 处理器靠 Extension 里的 `Settings`/`UserStore`/`SessionStore` 做鉴权，而 axum 的 `Router::layer` 只对已存在的路由生效（这也是 `spa_fallback` 改用全局 `settings` 单例的原因）。另外 axum 的 `/*rest` 通配符**不匹配空剩余路径**，`/prefix`、`/prefix/`、`/prefix/*rest` 三条都要注册，否则访问不了 `/prefix/`。
19. **静态目录的鉴权与内置路由不同**：它不走 `token_middleware`（后者只覆盖 `/assist/api/*`），而是在处理器内自己判（`static_files::authorize`：`okb_static` cookie / 会话・用户令牌 / 受信任子网），所以新增挂载时要保留这条判定，不能直接读文件。另外：`axum::body::Body` **不是 `Sync`**，`serve_mount` 里不能把 `&Request` 跨 `await` 传给 helper，否则整个 future 不再是 `Send`，axum 会报 `Handler` 未实现（现已改成传 `&str` / `&StaticMount`）。
20. **前端启动重定向必须先 `await router.isReady()`**（`App.vue`）：硬导航（直接输入 URL / 外链）时 `route` 还是初始 `START_LOCATION`，`route.fullPath` 是 `/`，不等待会把 `?redirect=` 覆盖成 `/`，导致“登录后回跳”失效。
21. **大文件唯一路径是流式**：上传/解析链路里 **禁止** `tokio::fs::read(整份 PDF)`、`field.bytes()`、`resp.bytes().to_vec()` 之后只为了“顺手算个哈希/交给下一个函数”。哈希用 `utils::calculate_file_hash_async`（流式）或 `stream_field_to_temp_file` 里顺带算；上传请求体用 `reqwest::Body::wrap_stream(ReaderStream::new(file))` **并显式给 `Content-Length`**（否则退化成 chunked，OSS 预签名 URL 会校验失败）；multipart 用 `Part::stream_with_length`。
    - **大文件传输不能用带 `.timeout()` 的客户端**：`reqwest` 的 `Client::timeout` 是**整个请求（含响应体读完）**的时限，几十 MB 的解析结果 ZIP 在慢链路上会被它提前掰断（症状：`读取 ZIP 响应体失败: … operation timed out`）。所有上传/结果包下载一律用 `services/fetch.rs::stream_client()`（无整体超时 + 连接超时）+ `fetch::download_to_file()`（流式落盘 / 停滞超时 / 重试 / `Range` 续传），**不要**给下载客户端补 `.timeout()`，也不要走 `resp.bytes()`。
22. **日志查看只读进程内环形缓冲，不读日志文件**：`logger.rs` 在文件层 / stdout 层之外多挂了一个 `fmt::layer().json()`（`RingBufferWriter`）——每条事件写完（写入器的 `Drop`）把**整行 JSON** 追加进 `LogStore` 的 `VecDeque`（`RING_CAPACITY = 2000`，进程重启即清空）。因为与 JSONL 文件层同源，缓冲里的行与 `okb-log.jsonl` 里的行逐字节一致。
    - `GET /assist/api/admin/logs?since=&level=&limit=&include_self=` 是**纯内存**增量接口（无 `spawn_blocking`、无磁盘 IO）：`since` 传上次响应的 `next_seq`，返回 `seq > since` 且不低于 `level` 的条目；`truncated = true` 表示命中数超过 `limit`（前端应立刻再拉一次追平），`lost` 是 `since` 之后被挤出缓冲区的条数。
    - **默认过滤掉本接口自身的请求日志**（`SELF_LOG_PATH = "/assist/api/admin/logs"`，匹配 `fields.path` / `fields.uri` / `spans[].uri`），否则前端每秒轮询会把自己的请求日志刷进列表；要看它们就传 `include_self=1`。过滤谓词在 `LogStore::snapshot` 内生效，`matched` / `truncated` / 游标都按过滤后的结果算，不会卡住游标。
    - 每条返回的条目都会补一个 `seq` 字段：前端拿它做 `v-for` 的 key 和「展开哪一条」的标识，**不要改回用数组下标**（追加新日志会让展开项错位，历史 bug 就是展开后自动折叠）。
    - 环层的序列化**不受 `--log-level` 限制**（`EnvFilter` 用 `.with_filter()` 只贴在文件层与 stdout 层上），否则前端把等级切到 debug/trace 会永远是空的。`--log-level` 依旧只决定落盘/终端能看到什么。
    - 前端 `LogViewer.vue` 每 1 秒拉一次增量、`MAX_ENTRIES = 2000` 封顶（页面隐藏时暂停、回前台补一次），关键词过滤是纯客户端 `computed`（不触发请求、不重连），改等级 = 重置游标重新载入。
    - **不要再改回读日志文件**（旧的 `ReverseLines` / 字节游标 `since` / 半行处理 / `scanned_bytes` 已随 `get_logs` 一并删除）；历史日志的去处是 `system.json` 的 `log_path` 文件，页面只回显路径。
    - **访问者（谁在调）记在两条通道上，新增日志时不要另造字段**：
      - **API 的「请求开始」由 `token_middleware` 在鉴权结论确定后记**（`main.rs::log_api_request_start`，**不在** `request_start_log_middleware` 里），`fields` 带 `user` / `user_id` / `role` / `via`（`session` / `api_token` / `local_subnet`）/ `auth`（`authorized` / `public` / `guest` / `image` / `trusted_subnet` / `mcp_only_token` / `unauthorized` / `not_initialized` …），未认证写 `-` 占位。这条中间件**每条分支都必须调用它**，否则该路径的访问没有日志。
      - **请求 span**：`IpMakeSpan` 预留了 `user` / `user_id` / `role` / `via` 的 `Empty` 字段，`record_span_identity()`（鉴权成功后调用）把它们补进去，因此该请求内后续的任何日志（含 `error_log_middleware` 的 warn/error）在 `span` / `spans` 里都有访问者；MCP 在 `mcp_stream_handler` 里自己记（「MCP request authorized」+ span）。
      - `request_start_log_middleware` 现在只负责 `/assist/mcp*` 的「请求开始」（MCP 鉴权在处理器内部，中间件层拿不到身份）。前端 `LogViewer.vue` 用 `callerOf()` / `callerTitle()` 先读 `fields`、再回退到 `span`，在每条请求前显示 `👤 用户名 · 角色`。

23. **PDF 引擎是运行时选择，不是编译期开关**：`pdf_meta` / `pdf_health` 的公共入口一律先 `services::pdf_engine::active()` 再分发，mutool 那套实现**必须始终编译**（不要再加 `#[cfg(not(feature = "mupdf"))]`）。新增 PDF 能力时要两套实现都补，否则切引擎后会静默失能；另外 `mupdf` 引擎拿不到 stderr 诊断，依赖诊断的功能（如「损坏但可修复」判定）要在 UI 上提示用户切回 `mutool`。
24. **BibTeX 导入的条目没有 PDF**：`import_bibtex` 建的记录写入 `fs_synced_at`（三个 size = NULL，即「已同步且确定不存在」）+ `pdf_health = 'missing'`，派生状态自然是 `uploaded` / 「PDF 缺失」；**不要**在 `do_parse_impl` 里把这种记录打成 `error`（worker 里已加「PDF 不存在就跳过」的真实文件守卫，批量解析只能空转一次）。后续补 PDF 有两条路：文档管理页的「替换 PDF」（`POST /documents/:id/pdf`），或直接在**上传页**传这份 PDF —— 只要 PDF 的 DOI 能拿到（Info 字典直接有，或 `extract_meta=full` 时启发式从正文搜到），就不会另建记录，而是**自动补进这个缺 PDF 的条目**（200 `status:"attached"`）。要强行建新记录用「强制上传」。

25. **`year` 列是 SQLite 动态类型，取出时必须 `CAST(NULLIF(TRIM(year), '') AS INTEGER)`**：老库里存在写成 `''`（TEXT 类型）的年份，sqlx 把 TEXT 解码成 `Option<i64>` 会直接报
    `mismatched types; Rust type Option<i64> (as SQL type INTEGER) is not compatible with SQL type TEXT`，**整条 `fetch_all` 一起失败**。
    历史教训：`import_bibtex` 用 `sqlx::query_as(...).fetch_all().await.unwrap_or_default()` 吞掉这个错误，索引变成空表 → 一个重复都检不出来（131 条全部报「可新建」，直接导入会造出 131 条重复记录）。
    现有约定：`DOC_COLUMNS`（documents.rs / pipeline.rs / mcp_server.rs 三份）+ `import_bibtex` 的索引查询都带这个 CAST；`database.rs::init()` 启动时还会把历史 TEXT 年份一次性修成 INTEGER/NULL。
    **新增任何读取 `year` 的查询都必须带 CAST，且不要再对查询结果 `unwrap_or_default()`**（读不到就该报错，不能静默当成空库）。

26. **`doc_type` 只能写标准名，写入口必须先过 `services::doc_type::normalize()`**：库里现在只保留
    `journalArticle` / `conferencePaper` / `thesis` / `book` / `bookSection` / `preprint` / `report` / `patent` /
    `review` / `webpage` / `presentation` / `manuscript` / `document` 十三种值。历史上 Crossref 回填写 `journal` / `conference`、
    旧实现写 `article`、手改过 `book_section`，把 `type_counts` 拆成了碎片，也让 `citation.rs` 的类型判断失效（引用退化成 `@misc` / `Z`）。
    - 新增写 `doc_type` 的路径：先 `normalize()`；需要其他词表（Crossref / BibTeX）用 `to_crossref()`，**不要另写 match**；
    - 新增加 `doc_type` 筛选：先 `normalize_many()`，否则 `type:article` 这类旧写法会搜不到；
    - 前端候选只从 `frontend/src/utils/docType.ts` 取（与后端 `STANDARD` 对应，`doc-types` 接口下发 `standard`），不要手写 `<option>`；
    - 存量数据由 `database.rs::migrate_doc_types()` 在启动时归一（幂等）。
    - 注意 `list_doc_types` / MCP `library_stats` 的 `type_counts` 是**按原值分组**的：一旦有脏值回流，这里会立刻多条一次性碎片，请拿它当回归哨兵。

27. **双语元数据只认 `i18n` 单列，不要再加 `*_en` 列**：基础列存 PDF 主要语言，翻译在
    `i18n` JSON（`{"en":{…}}`），列表字段是 `; ` 分隔纯文本。所有扁平 ↔ i18n 的转换必须走
    `services::i18n`（`fill_doc_missing` / `to_db` / `parse` / `merge_missing` / `route_target_lang`），
    不要在 `documents.rs` / `pipeline.rs` 里手写 `serde_json` 映射（历史教训同 `doc_type`）。
    注意：英文文献不存 `en` 镜像；语言未知时全部写基础列；`migrate_i18n()` 先备份到
    `documents_i18n_legacy` 再删旧列，回滚只能恢复 DB 文件。存量 `*_en` 列已由启动迁移删除，
    新增代码 **不要** 再引用它们（`DOC_COLUMNS` 三份、`DocumentOut`、`PublicDocumentOut`、MCP 输出）。

28. **MinerU 分片先本地切页，退路的页码范围参数位置别写错**：分片优先用
    `mutool clean -ggg -D <in> <out> <pages>` 本地切（模块 `services/pdf_split.rs`；
    `-D` 顺带去掉「空用户口令」加密，产物必须校验非空——mutool 对写空的产物也返回 0），
    只有切页不可用时才退回「整份 + 页码范围」。退路里官方 V4 的 `page_ranges` **必须放在
    `files[]` 条目里**（`{"files":[{"name":..,"page_ranges":"1-100"}]}`），放**顶层**时 API 返回 `code:0`
    且不报错，但会**静默忽略**、照整份文档解析——症状是两个分片各返回一份全文，合并后正文重复两遍。
    判断依据：`/api/v4/extract-results/batch/{id}` 的 `extract_progress.total_pages` 仍是全文页数
    （切片成功时是这片页数）。本地 V1 是 `files[].page_range`（单数），Datalab 是 multipart 字段
    `page_range`，轻量 API 不支持页码参数（但支持本地切页）。
    另外：**「分片解析失败: 分片 1/3 获取结果失败: 读取 ZIP 响应体失败: … operation timed out」不是解析失败**，
    而是结果包下载被整体超时掰断（已修）。现象是 MinerU 那边任务已 `done`、日志里这个文档却没任何
    `下载中:` 进度；处置与新增约定见上方「解析结果包下载兜底」与易错点 21。

29. **检索式只有一套解析器：`services/query_parser.rs`（WoS 风格，兼容旧 `field:value`）**：`compile()` 直接返回
    `where_clause` + `binds` + `sort_by/order`，调用方是 `routers/documents.rs::search_info`（HTTP）与
    `mcp_server.rs::tool_search_info`（MCP）—— 两者共用同一份解析，MCP 侧语法错误同样回 `query_error` 带字符位置，
    **不要**再在别处另写 `LIKE '%整串%'`（历史 bug：MCP 曾自己拼 14 列 LIKE，`SO="…" AND PY=2020` 这类检索式
    被当成一个超长字面量，静默返回 0 条，调用方误以为「库里没有」）。
    - 语法：`TAG=值`（旧写法 `tag:值` 等价）、`AND/OR/NOT`（`-条件` 是 `NOT` 的旧拼法）、括号任意嵌套、
      `TAG=(a OR b)` 把标签压进组内裸值、通配符 `*`→`%` `?`→`_` `$`→`%`；
    - **文本值必须过 `like_pattern()`**：`%`/`_`/`\` 转义，SQL 里配 `ESCAPE '\'`，不要把用户值直接拼进 LIKE；
      `binds` 的顺序必须与 SQL 里 `?` 的出现顺序一致（`emit()` 里成对写）；
    - **字段标签唯一真相是 `resolve_tag()`**：新增字段先改它，再补前端 `utils/wosQuery.ts` 的 `WOS_FIELDS`
      （面板按钮、高亮、chips 都从那里取，不要在模板里手写标签）；
    - **文件事实 / PDF 健康不走本模块自造的 SQL**：`services::file_state::{state_condition, health_condition}`
      是唯一实现（列表端点 `?pdf_state=` / `?pdf_health=` 与检索式 `PDF=` / `HEALTH=` 共用）；
    - 语法错误一律回 400 `{code:"query_error", detail, position}`（`position` 是字符下标，前端据此高亮），
      **不要**把无法解析的检索式静默降级成空结果；
    - `status:` 已彻底删除（`documents` 没有 status 列），别再把它加回标签表；
      `NEAR/n` / `SAME` 目前按 AND 处理（没做词距判定）。

    前端 `HomeView.vue` 只做三件事：把原始检索式发给 `search-info`、用 `parseWosQuery()` 显示语法错误、用 `highlightWosQuery()` 给背景层上色。**前端校验比后端宽松是有意的**，别在前端实现第二套 SQL 语义。

30. **重复检测：算法只有一套、读记录绝不回写、阈值与分带成对**（`services/dup_scan.rs`，详见「重复检测」一节）：
    - **唯一实现**：`duplicate-scan` 的 GET/POST 与 `similar-titles` / `similar-dois` 全部走 `scan()`。新增证据（作者、年份、卷页）
      请改 `pair_score` / `title_groups` 并补 `tests`，**不要**在 router 或前端另写一套比较（`title_similarity` 已公开，是共用的打分入口）。
    - **GET 只读文件**：旧实现会在「没有记录」时顺手比较一次并写盘，结果一次页面访问就把上次的结论换掉了，
      既说不清结果是哪一刻的，也让「自动加载上次记录」形同虚设。读就是读，比较必须由 `POST`（页面上的按钮）触发。
    - **记录里只存 `doc_ids`**，元数据由 `docs_by_ids()` 按 ID 回查；把整份 `DocumentOut` 存进 JSON 会立刻过时（改了标题、换了 PDF 也看不出来）。
    - `signature` 用**归一化后的** `MAX(updated_at)`：`updated_at` 有两种历史写法（`2026-11-17T06:24:16Z` 与 SQLite `CURRENT_TIMESTAMP`
      的 `2026-11-17 06:29:31`），文本比序时 `T` > 空格，直接 `MAX(updated_at)` 会把**刚写入的空格格式当成更早**，
      于是「库已变化」永远不亮（实测踩过）。用 `MAX(COALESCE(strftime('%Y-%m-%dT%H:%M:%SZ', updated_at), updated_at))`
      —— 也就是 `dup_signature()` 现在的写法（两种写法是真实并存的：建表默认值与 `update_document` 用
      `datetime('now')`（空格、无 `Z`），而 `sync_doc_file_sizes` / 重算哈希等路径把 Rust 的 RFC3339 字符串直接绑进 `updated_at`）。
      签名查询失败要**报错并回 `detail`**，不要 `unwrap_or_default()`（易错点 25）。
    - **阈值和分带宽度是同一件事**：`pair_score` 里的 `min_sim` 决定 `max_dist`，改 `EDIT_ACCEPT` / `EDIT_LOOSE` /
      `EDIT_FLOOR_STRONG_JAC` 任一个都会改变候选是否落在带内；只调其一会让高重合度对**静默判成不相似**
      （带宽外 `levenshtein_band` 返回 `None`，没有分数也没有日志）。`EDIT_FLOOR_STRONG_JAC` 存在的意义是拦住词序改写，
      想放宽成「只要内容词全重合就算重复」必须连带想清楚误报（上面那对书名就是反例）。
    - 记录落在 `Settings::tmp_folder()`（`system.json` 的 `tmp_folder_path`，默认 `data/tmp`）下的 `duplicate-scan.json`，
      写盘失败**不影响本次结果**（响应 `saved:false` + `detail`，前端显示「未写入服务端」)；
      新增临时/结果文件同样走 `resolve_dir("tmp_folder_path", …)`，不要硬拼 `data/tmp` 或塞进 `documents` 表。
    - `scan()` 是 CPU 重活，router 里必须 `spawn_blocking`（易错点 11）；比较规模由
      `MAX_BLOCK_TOKENS` / `MAX_DF_RATIO` / `MAX_PAIRS_PER_DOC` 三个上界兜住，**不要**改回全矩阵比较
      （7000+ 篇时是分钟级）。回归哨兵：`real_library_pairs_stay_linear`（配对数应约为文档数量级）+
      `bench_scan_on_real_library`（`--ignored`，打印秒级耗时，别让它超过几秒）。

## 入口与关键文件速查

- 后端入口：`backend-rs/src/main.rs`
- 配置：`backend-rs/config.json`、`backend-rs/system.json`、`backend-rs/src/config_manager.rs`、`backend-rs/src/config.rs`
- PDF 引擎选择：`backend-rs/src/services/pdf_engine.rs`（`mutool` / `mupdf`，`config.json` 的 `pdf.engine`）
- 架构核心：`backend-rs/src/routers/pipeline.rs`、`backend-rs/src/routers/documents.rs`、`backend-rs/src/models.rs`、`backend-rs/src/services/vector_db.rs`、`backend-rs/src/mcp_server.rs`
- 前端：`frontend/`（Vue 3 + TypeScript + Vite 8）
- MCP 工具参考（用户文档）：`frontend/public/docs/mcp.md`
- 开发文档站（docsify）：`document/index.html`、`document/README.md`、`document/_sidebar.md`、`document/assets/css/custom.css`
- 用户文档页：`frontend/src/views/DocsView.vue`、`frontend/src/docs/userDocs.ts`、`frontend/public/docs/`
- 搜索语法参考（用户文档）：`frontend/public/docs/search.md`
- 启动说明：`README.md`