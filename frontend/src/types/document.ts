// ── 文档相关类型 ────────────────────────────────────────

export type DocStatus =
  | 'uploaded'
  | 'parsing'
  | 'markdown_done'
  | 'error'

export type IndexStatus = 'not_indexed' | 'indexing' | 'indexed' | 'error'

/**
 * 单语言的翻译元数据（键名与基础列同名）。
 *
 * 基础列（title/authors/journal/keywords/abstract）存 **PDF 主要语言**，
 * 这里只存翻译（如中文文献的英文译名）；`authors` / `keywords` 为 `; ` 分隔纯文本。
 * 英文文献不存 `en` 镜像。
 */
export interface I18nFields {
  title?: string | null
  authors?: string | null
  journal?: string | null
  keywords?: string | null
  abstract?: string | null
}

/** 完整姓名和拆分的姓、名均可保存；扩展属性（例如机构标识）原样往返。 */
export interface Creator {
  name?: string
  family?: string
  given?: string
  orcid?: string
  affiliations?: string[]
  [key: string]: unknown
}

/** 登录详情的权威书目对象。列表、访客接口仍使用扁平投影。 */
export interface Metadata {
  schema_version: number
  type?: string
  title?: string
  authors?: Creator[]
  year?: number
  doi?: string
  url?: string
  category?: string
  language?: string
  abstract?: string
  keywords?: string[]
  container_title?: string
  publisher?: string
  university?: string
  institution?: string
  event?: Record<string, unknown>
  i18n?: Record<string, I18nFields>
  [key: string]: unknown
}

export interface DocumentDetail extends Document {
  meta: Metadata
  meta_revision: number
}

export interface Document {
  id: number
  title: string
  authors: string | null
  journal: string | null
  year: number | null
  doc_type: string | null
  doi: string | null
  /** 多个 URL，每行一个 */
  url?: string | null
  is_arxiv_doi?: boolean
  abstract: string | null
  keywords: string | null
  /** 翻译元数据：语言码 → 字段；无翻译时后端返回 `{}` */
  i18n?: Record<string, I18nFields>
  language?: string | null
  source?: string | null
  category?: string | null
  /**
   * 注意：接口**不返回** `status` / `status_message`。
   * 展示用状态由 `utils/docStatus.ts::deriveDocStatus(doc)` 从前面的原始字段推导。
   */
  /** 文件事实是否已从磁盘同步过（false = 状态未知） */
  synced: boolean
  fs_synced_at?: string | null
  has_pdf: boolean
  has_md: boolean
  has_zip: boolean
  /** 进程内的活动任务（非数据库字段）；存在即「有任务在跑」 */
  runtime_task?: {
    /** `parse` / `extract` / `index` / `hash` / `pdf-health` … */
    task_type: string
    message: string
    /** 0-100 */
    progress: number
  } | null
  /** 进程内记录的最近一次失败原因（非数据库字段）；存在即「出错」 */
  last_error?: string | null
  /** 数据库列：索引成功后回填的 Qdrant collection */
  qdrant_collection?: string | null
  /** 数据库列：上次索引使用的向量库 ID */
  vector_db_id?: string | null
  index_status: IndexStatus
  indexed_dbs?: string[]
  filename: string
  file_hash: string | null
  file_size: number | null
  /** 文件大小：来自「从磁盘同步」的列，可能滞后（详情页会实时校正） */
  pdf_size: number | null
  md_size: number | null
  zip_size: number | null
  /** PDF 健康检查结果（`ok` / `warning` / `error` / `missing`，未检查时为 null/undefined） */
  pdf_health?: string | null
  /** 健康检查原因 */
  pdf_health_message?: string | null
  /** 上传者 / 创建者用户 ID（免鉴权本地来源为 `local`） */
  uploaded_by?: string | null
  created_at: string
  updated_at: string
  has_markdown: boolean
}

/**
 * 访客（未登录）可见的文献公开信息（`GET /assist/api/documents/public/:id`）。
 *
 * 字段刻意收窄：只有书目元数据与摘要（含双语），**不含**文件名、哈希、
 * 文件大小、PDF 健康、索引库、运行时任务/错误与时间戳。
 * 仅在 `system.json` 的 `public_detail_enabled = true` 时可用。
 */
export interface PublicDocument {
  id: number
  title?: string | null
  authors?: string | null
  journal?: string | null
  year?: number | null
  doc_type?: string | null
  doi?: string | null
  source?: string | null
  category?: string | null
  language?: string | null
  keywords?: string | null
  abstract?: string | null
  /** 翻译元数据（与 `Document.i18n` 同结构） */
  i18n?: Record<string, I18nFields>
}

export interface SearchResult {
  id: number
  title: string
  score: number
  snippet: string | null
  /** grep 搜索时返回首个匹配行号 */
  first_line?: number
}

export interface SearchResultList {
  items: Document[]
  total: number
  page: number
  page_size: number
  total_pages: number
}

export interface SearchParams {
  q?: string
  doc_type_filter?: string
  sort_by?: 'created_at' | 'title' | 'year' | 'id' | 'authors' | 'updated_at' | 'pdf_size' | 'md_size' | 'zip_size'
  sort_order?: 'asc' | 'desc'
  page?: number
  page_size?: number
  /** 文件事实三态：present / absent / unknown（逗号多选） */
  md_state?: string
  pdf_state?: string
  zip_state?: string
  /** 1 = 已同步文件事实，0 = 未同步 */
  synced?: 0 | 1
  has_md?: 0 | 1
  has_pdf?: 0 | 1
  has_zip?: 0 | 1
  pdf_size_min?: number
  pdf_size_max?: number
  md_size_min?: number
  md_size_max?: number
  zip_size_min?: number
  zip_size_max?: number
  /** ok / warning / error / missing / unchecked（逗号多选） */
  pdf_health?: string
}

export interface TocItem {
  level: number
  title: string
  line: number
}

/** Markdown 内容响应（行切片 API） */
export interface MarkdownResponse {
  content: string
  total_length: number
  total_lines: number
  line_start: number
  line_count: number
  lines_returned: number
  /** 文件版本（sha256），用于保存时的乐观并发校验 */
  hash: string
}

/** 按行范围保存 Markdown 的响应 */
export interface MarkdownLinesSaveResult {
  detail: string
  line_start: number
  line_count: number
  lines_written: number
  total_lines: number
  md_size: number | null
  /** 写入后的文件 hash */
  hash: string
}

/** Markdown 区块 */
export interface ChunkInfo {
  id: number
  start_line: number
  end_line: number
  content: string
  heading: string | null
}

/** Chunks API 响应 */
export interface ChunkResponse {
  chunks: ChunkInfo[]
  total_lines: number
  doc_id: number
}

/** 标题相似组：除成员外还带算法给出的分数与 DOI / 跨语言证据 */
export interface SimilarTitleItem {
  normalized_title: string
  /** 组内最弱一条边的相似度（0–1），分数低说明是靠「重合度」而非「改写程度」聚上来的 */
  score?: number
  count: number
  /** 组内 DOI 全部一致（或至多一篇有 DOI） */
  same_doi?: boolean
  /** 组内出现互不相同的 DOI：标题像但 DOI 冲突，需人工核对 */
  doi_conflict?: boolean
  /** 由 `i18n.en.title` 别名牵进来的组（中英标题互认） */
  cross_lang?: boolean
  documents: Document[]
}

export interface SimilarTitleGroup {
  groups: SimilarTitleItem[]
  total_groups: number
  total_documents: number
}

/** 按归一化 DOI 分组的重复文献 */
export interface SimilarDoiItem {
  /** 归一化后的 DOI（小写、去 `https://doi.org/` 前缀与尾部标点），用于分组去重 */
  doi_key: string
  /** 组内第一个非空的原始 DOI，仅用于展示 */
  doi: string
  count: number
  /** 组内标题之间的最高相似度；标题都取不到时为 null */
  title_score?: number | null
  /** 同 DOI 但标题完全不像：多半是 DOI 填错，提示人工核对而不是直接合并 */
  title_conflict?: boolean
  documents: Document[]
}

export interface SimilarDoiGroup {
  groups: SimilarDoiItem[]
  total_groups: number
  total_documents: number
}

/** 一次全库比较的结果（记录在 system.json 的 tmp_folder_path/duplicate-scan.json） */
export interface DuplicateScanRecord {
  /** 检测完成时间（UTC ISO8601） */
  generated_at: string
  /** 检测时的库签名（`文档数|MAX(updated_at)`），与当前不一致即结果过期 */
  signature: string
  /** 参与比较的文档数 */
  scanned_docs: number
  title: SimilarTitleGroup
  doi: SimilarDoiGroup
}

/** GET / POST /documents/duplicate-scan 的响应 */
export interface DuplicateScanResponse {
  /** false = 还没有可用的检测记录 */
  found: boolean
  /** GET：记录里的库签名与当前库不一致（结果是旧的） */
  stale?: boolean
  /** POST：本次结果是否写盘成功 */
  saved?: boolean
  record_path?: string
  detail?: string
  result?: DuplicateScanRecord
}

// ── PDF 元信息 / Crossref / 引用条目 ──────────────────────

/** PDF 元信息报告（后端 /pdf-info） */
export interface PdfInfoReport {
  file_size: number | null
  pdf_version: string | null
  page_count: number | null
  encrypted: boolean | null
  /** PDF Info 字典原始键值 */
  info: Record<string, string>
  /** XMP 元数据字段（dc:title / prism:doi / pdfx:doi 等） */
  xmp: Record<string, unknown>
  /** 启发式抽取结果（标题/作者/DOI/卷期页等） */
  heuristics: Record<string, unknown>
  /** 仅在解析失败时出现 */
  error?: string
}

export interface PdfInfoResponse {
  id: number
  filename: string
  pdf: PdfInfoReport
}

/** 网络元数据记录响应（后端 /documents/:id/crossref，arXiv 与 Crossref 共用） */
export interface CrossrefRecordResponse {
  id: number
  exists: boolean
  path: string
  /** 实际数据源：arxiv / crossref */
  source: NetworkSource | null
  /** 原始 JSON（Crossref 应答，或按 Crossref 形状拼的 arXiv 记录） */
  raw: Record<string, unknown> | null
  /** 解析后的摘要（字段与元数据补全一致） */
  parsed: Record<string, unknown> | null
  /** 记录文件修改时间（≈ 抓取时间） */
  modified_at: string | null
}

/** 网络元数据来源 */
export type NetworkSource = 'arxiv' | 'crossref'

export interface TexSourceResponse {
  exists: boolean
  manifest?: {
    arxiv_id: string
    main_file: string
    files: string[]
    warnings: string[]
    generated_at: string
  }
}

export interface TexSourcePage {
  content: string
  total_lines: number
}

export type CitationFormat = 'bibtex' | 'gbt7714'

/** 引用条目响应（后端 /citation） */
export interface CitationResponse {
  id: number
  format: CitationFormat
  /** 数据来源：网络记录（arXiv / Crossref），或退化为文档元数据 */
  source: 'arxiv' | 'crossref' | 'document'
  key: string
  content: string
}

// ── BibTeX / IEEE CSV 批量新建条目 ───────────────────────

/** 单条导入条目（BibTeX / IEEE CSV）的处理结果 */
export interface BibtexImportItem {
  /** created 新建 / create 可新建（预览）/ exists 已存在 / duplicate 文件内重复 / invalid 无效 / error 失败 */
  action: 'created' | 'create' | 'exists' | 'duplicate' | 'invalid' | 'error'
  /** 条目引用键（BibTeX 原键 / CSV 推导键） */
  key: string
  title: string
  year: number | null
  doi: string
  /** 命中已有文档时的文档 ID */
  existing_id?: number
  /** 新建成功时的文档 ID */
  id?: number
  /** 命中依据：doi / title / in-file-doi / in-file-title / no-title */
  reason?: string
  /** 可读说明 */
  detail?: string
}

/** BibTeX / IEEE CSV 批量导入响应（后端 /documents/import-bibtex） */
export interface BibtexImportResponse {
  dry_run: boolean
  /** 文件里解析到的条目数 */
  total: number
  /** 实际处理的条目数（受 entry_limit 截断） */
  processed: number
  truncated: boolean
  entry_limit: number
  /** 库中缺失的条目数（预览时即“可新建”） */
  missing: number
  created_count: number
  existing_count: number
  duplicate_count: number
  invalid_count: number
  failed_count: number
  created: { id: number; key: string; title: string; doi: string; year: number | null }[]
  items: BibtexImportItem[]
  items_truncated: boolean
  warnings: string[]
  skipped_entries: number
  detail: string
}
