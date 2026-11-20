<template>
  <div class="home-view">
    <!-- 搜索栏 -->
    <div class="search-bar">
      <div class="search-input-wrap" ref="searchWrapRef">
        <div class="search-input-inner">
          <!-- 语法高亮背景层 -->
          <div
            v-if="searchQuery"
            class="search-highlight"
            aria-hidden="true"
            v-html="highlightedQuery"
          ></div>
          <input
            ref="searchInputRef"
            v-model="searchQuery"
            type="text"
            class="search-input"
            placeholder='WoS 风格检索式：TS=transformer AND PY=2020-2023'
            autocomplete="off"
            spellcheck="false"
            @keyup.enter="search"
          />
        </div>
        <button class="btn btn-search" @click="search" :disabled="loading">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="11" cy="11" r="8"/>
            <line x1="21" y1="21" x2="16.65" y2="16.65"/>
          </svg>
        </button>
        <button class="btn btn-builder" @click="openQueryBuilder" title="高级搜索（WoS 风格检索式）">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <line x1="4" y1="21" x2="4" y2="14"/>
            <line x1="4" y1="10" x2="4" y2="3"/>
            <line x1="12" y1="21" x2="12" y2="12"/>
            <line x1="12" y1="8" x2="12" y2="3"/>
            <line x1="20" y1="21" x2="20" y2="16"/>
            <line x1="20" y1="12" x2="20" y2="3"/>
            <line x1="1" y1="14" x2="7" y2="14"/>
            <line x1="9" y1="8" x2="15" y2="8"/>
            <line x1="17" y1="16" x2="23" y2="16"/>
          </svg>
        </button>
      </div>

      <!-- 语法错误提示（后端仍会校验，这里只做即时反馈） -->
      <div v-if="queryError" class="search-error">
        ⚠ {{ queryError.message }}
        <span v-if="queryError.position !== undefined" class="search-error-pos">
          （第 {{ queryError.position + 1 }} 个字符）
        </span>
      </div>
    </div>

    <!-- 加载状态 -->
    <div v-if="loading" class="loading-skeleton">
      <div v-for="n in 5" :key="n" class="skeleton-row">
        <div class="sk sk-id"></div>
        <div class="sk sk-title"></div>
        <div class="sk sk-authors"></div>
        <div class="sk sk-year"></div>
        <div class="sk sk-type"></div>
        <div class="sk sk-status"></div>
        <div class="sk sk-files"></div>
        <div class="sk sk-action"></div>
      </div>
    </div>

    <!-- 桌面端表格 -->
    <table v-if="!isMobile && !loading" class="doc-table">
      <thead>
        <tr>
          <th v-if="visibleColumns.id">ID</th>
          <th v-if="visibleColumns.title">标题</th>
          <th v-if="visibleColumns.authors">作者</th>
          <th v-if="visibleColumns.journal">期刊</th>
          <th v-if="visibleColumns.year">年份</th>
          <th v-if="visibleColumns.doc_type">类型</th>
          <th v-if="visibleColumns.status">状态</th>
          <th v-if="visibleColumns.files">文件</th>
          <th v-if="visibleColumns.filename">文件名</th>
          <th v-if="visibleColumns.file_hash">哈希</th>
          <th v-if="visibleColumns.created_at">创建时间</th>
          <th v-if="visibleColumns.updated_at">更新时间</th>
          <th v-if="visibleColumns.operations">操作</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="doc in items" :key="doc.id">
          <td v-if="visibleColumns.id">{{ doc.id }}</td>
          <td v-if="visibleColumns.title">
            <router-link :to="{ name: 'detail', params: { id: doc.id } }">
              {{ doc.title || doc.filename || '(无标题)' }}
            </router-link>
          </td>
          <td v-if="visibleColumns.authors">{{ doc.authors || '-' }}</td>
          <td v-if="visibleColumns.journal">{{ doc.journal || '-' }}</td>
          <td v-if="visibleColumns.year">{{ doc.year || '-' }}</td>
          <td v-if="visibleColumns.doc_type">
            <span :title="doc.doc_type || ''">{{ docTypeLabel(doc.doc_type) || '-' }}</span>
          </td>
          <td v-if="visibleColumns.status">
            <StatusBadge :doc="doc" />
            <span v-if="doc.indexed_dbs && doc.indexed_dbs.length" class="index-dbs">
              <span
                v-for="dbId in doc.indexed_dbs"
                :key="dbId"
                class="index-db-tag"
              >{{ dbId }}</span>
            </span>
          </td>
          <td v-if="visibleColumns.files">
            <span class="file-sizes-inline">
              <span>P: {{ formatFile(doc.pdf_size) }}</span>
              <span>M: {{ formatFile(doc.md_size) }}</span>
              <span>Z: {{ formatFile(doc.zip_size) }}</span>
            </span>
          </td>
          <td v-if="visibleColumns.filename" class="col-filename">{{ doc.filename }}</td>
          <td v-if="visibleColumns.file_hash" class="col-hash">{{ doc.file_hash || '-' }}</td>
          <td v-if="visibleColumns.created_at" class="col-date">{{ formatDate(doc.created_at) }}</td>
          <td v-if="visibleColumns.updated_at" class="col-date">{{ formatDate(doc.updated_at) }}</td>
          <td v-if="visibleColumns.operations" class="col-actions">
            <a
              v-if="visibleActions.pdf"
              href="#"
              @click.prevent="openPdf(doc.id)"
              class="btn btn-sm btn-outline"
              title="查看 PDF"
            >PDF</a>
            <router-link
              v-if="visibleActions.markdown"
              :to="{ name: 'markdown', params: { id: doc.id } }"
              class="btn btn-sm btn-outline"
              title="查看 Markdown"
            >MD</router-link>
            <a
              v-if="visibleActions.doi && doiUrl(doc.doi)"
              :href="doiUrl(doc.doi)"
              target="_blank"
              rel="noopener noreferrer"
              class="btn btn-sm btn-outline"
              :title="`在 doi.org 打开：${doc.doi}`"
            >DOI</a>
            <button
              v-if="visibleActions.cite_bibtex"
              type="button"
              class="btn btn-sm btn-outline"
              :disabled="copyingKey === `${doc.id}:bibtex`"
              title="复制 BibTeX 引用条目"
              @click="copyCitation(doc, 'bibtex')"
            >{{ copyingKey === `${doc.id}:bibtex` ? '…' : 'Bib' }}</button>
            <button
              v-if="visibleActions.cite_gbt7714"
              type="button"
              class="btn btn-sm btn-outline"
              :disabled="copyingKey === `${doc.id}:gbt7714`"
              title="复制 GB/T 7714 引用条目"
              @click="copyCitation(doc, 'gbt7714')"
            >{{ copyingKey === `${doc.id}:gbt7714` ? '…' : 'GB' }}</button>
            <router-link
              v-if="visibleActions.manage && tokenStore.canAdmin"
              :to="{ name: 'docManage', params: { id: doc.id } }"
              class="btn btn-sm btn-outline"
              title="管理文档"
            >管理</router-link>
          </td>
        </tr>
      </tbody>
    </table>

    <!-- 移动端卡片 -->
    <div v-else-if="!loading" class="doc-cards-container">
      <div v-for="doc in items" :key="doc.id" class="doc-card">
        <div class="doc-card-header">
          <span class="doc-card-id">#{{ doc.id }}</span>
          <StatusBadge :doc="doc" />
        </div>
        <router-link :to="{ name: 'detail', params: { id: doc.id } }" class="doc-card-title">
          {{ doc.title || doc.filename || '(无标题)' }}
        </router-link>
        <div class="doc-card-meta">
          <span v-if="doc.authors">👤 {{ doc.authors }}</span>
          <span v-if="doc.year">📅 {{ doc.year }}</span>
          <span v-if="doc.doc_type" :title="doc.doc_type">📋 {{ docTypeLabel(doc.doc_type) }}</span>
        </div>
        <div v-if="visibleColumns.files" class="doc-card-files">
          <span>PDF: {{ formatFile(doc.pdf_size) }}</span>
          <span>MD: {{ formatFile(doc.md_size) }}</span>
          <span>ZIP: {{ formatFile(doc.zip_size) }}</span>
        </div>
        <div v-if="doc.indexed_dbs && doc.indexed_dbs.length" class="doc-card-indexes">
          <span
            v-for="dbId in doc.indexed_dbs"
            :key="dbId"
            class="index-db-tag"
          >{{ dbId }}</span>
        </div>
        <div v-if="visibleColumns.filename || visibleColumns.file_hash || visibleColumns.journal || visibleColumns.created_at || visibleColumns.updated_at" class="doc-card-details">
          <span v-if="visibleColumns.journal" class="detail-item">📰 {{ doc.journal || '-' }}</span>
          <span v-if="visibleColumns.filename" class="detail-item">📄 {{ doc.filename }}</span>
          <span v-if="visibleColumns.file_hash" class="detail-item detail-hash"># {{ doc.file_hash || '-' }}</span>
          <span v-if="visibleColumns.created_at" class="detail-item">📅 {{ formatDate(doc.created_at) }}</span>
          <span v-if="visibleColumns.updated_at" class="detail-item">🔄 {{ formatDate(doc.updated_at) }}</span>
        </div>
        <div class="doc-card-actions">
          <a
            v-if="visibleActions.pdf"
            href="#"
            @click.prevent="openPdf(doc.id)"
            class="btn btn-sm btn-outline"
            title="查看 PDF"
          >PDF</a>
          <router-link
            v-if="visibleActions.markdown"
            :to="{ name: 'markdown', params: { id: doc.id } }"
            class="btn btn-sm btn-outline"
            title="查看 Markdown"
          >MD</router-link>
          <a
            v-if="visibleActions.doi && doiUrl(doc.doi)"
            :href="doiUrl(doc.doi)"
            target="_blank"
            rel="noopener noreferrer"
            class="btn btn-sm btn-outline"
            :title="`在 doi.org 打开：${doc.doi}`"
          >DOI</a>
          <button
            v-if="visibleActions.cite_bibtex"
            type="button"
            class="btn btn-sm btn-outline"
            :disabled="copyingKey === `${doc.id}:bibtex`"
            title="复制 BibTeX 引用条目"
            @click="copyCitation(doc, 'bibtex')"
          >{{ copyingKey === `${doc.id}:bibtex` ? '…' : 'Bib' }}</button>
          <button
            v-if="visibleActions.cite_gbt7714"
            type="button"
            class="btn btn-sm btn-outline"
            :disabled="copyingKey === `${doc.id}:gbt7714`"
            title="复制 GB/T 7714 引用条目"
            @click="copyCitation(doc, 'gbt7714')"
          >{{ copyingKey === `${doc.id}:gbt7714` ? '…' : 'GB' }}</button>
          <router-link
            v-if="visibleActions.manage && tokenStore.canAdmin"
            :to="{ name: 'docManage', params: { id: doc.id } }"
            class="btn btn-sm btn-outline"
            title="管理文档"
          >管理</router-link>
        </div>
      </div>
    </div>

    <!-- 分页（当前页码同步在地址栏 ?page=，可刷新 / 分享 / 后退复原） -->
    <div v-if="total > 0" class="pagination">
      <button :disabled="page <= 1 || loading" @click="goPage(page - 1)">上一页</button>
      <span>第 {{ page }} / {{ totalPages }} 页，共 {{ total }} 条</span>
      <button :disabled="page >= totalPages || loading" @click="goPage(page + 1)">下一页</button>
    </div>

    <!-- 空状态 -->
    <div v-if="items.length === 0 && !loading" class="empty">
      <svg class="empty-icon" width="64" height="64" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
        <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"></path>
        <polyline points="14 2 14 8 20 8"></polyline>
        <line x1="12" y1="18" x2="12" y2="12"></line>
        <line x1="9" y1="15" x2="15" y2="15"></line>
      </svg>
      <p>暂无文献</p>
      <router-link v-if="tokenStore.role === 'admin' || tokenStore.role === 'view-upload'" :to="{ name: 'upload' }" class="btn">立即上传</router-link>
    </div>

    <!-- 高级搜索面板（用 ErrorBoundary 局部包裹：面板渲染出错时只降级这一块，不再整页白屏） -->
    <ErrorBoundary compact>
      <QueryBuilder
        ref="queryBuilderRef"
        :all-columns="allColumns"
        :visible-columns="visibleColumns"
        :toggle-column="toggleColumn"
        :all-actions="allActions"
        :visible-actions="visibleActions"
        :toggle-action="toggleAction"
      />
    </ErrorBoundary>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue'
import { useRouter, useRoute } from 'vue-router'
import { listDocuments, searchInfo, getFileAlias, getCitation } from '@/api/documents'
import { useToast } from '@/composables/useToast'
import { useRequireToken } from '@/composables/useRequireToken'
import { useResponsive } from '@/composables/useResponsive'
import { usePagination } from '@/composables/usePagination'
import { useTokenStore } from '@/stores/token'
import StatusBadge from '@/components/StatusBadge.vue'
import QueryBuilder from '@/components/QueryBuilder.vue'
import ErrorBoundary from '@/components/ErrorBoundary.vue'
import { docTypeLabel } from '@/utils/docType'
import type { CitationFormat, Document } from '@/types/document'
import {
  parseWosQuery,
  highlightWosQuery
} from '@/utils/wosQuery'

const router = useRouter()
const route = useRoute()
const { showError, showSuccess } = useToast()
const { requireToken } = useRequireToken()
const tokenStore = useTokenStore()
const { isMobile } = useResponsive()

/**
 * 由文献 DOI 生成 doi.org 链接；没有 DOI 时返回空串（按钮不渲染）。
 * DOI 常被存成 `https://doi.org/…` / `doi:…` 形式，先剥前缀再拼，避免出现 `doi.org/https://doi.org/…`。
 */
function doiUrl(doi?: string | null): string {
  const bare = String(doi ?? '')
    .trim()
    .replace(/^https?:\/\/(dx\.)?doi\.org\//i, '')
    .replace(/^doi:\s*/i, '')
  return bare ? `https://doi.org/${encodeURI(bare)}` : ''
}

/** 通过临时别名在新标签页打开 PDF（免 token） */
async function openPdf(id: number) {
  try {
    const { url } = await getFileAlias(id)
    window.open(url, '_blank')
  } catch (e) {
    showError('获取 PDF 链接失败')
  }
}

// ── 操作按钮管理 ────────────────────────────────────────
//
// 与列管理一样存在 localStorage，只控制「按钮显示与否」，不改变权限判定：
// 例如「管理」按钮即便勾上也只有 admin 才会渲染，PDF/MD 仍照旧可点。
const ACTION_STORAGE_KEY = 'okb-assist-action-visibility'

interface ActionDef {
  key: string
  label: string
  hint: string
}

const allActions: ActionDef[] = [
  { key: 'pdf', label: 'PDF', hint: '查看 PDF' },
  { key: 'markdown', label: 'MD', hint: '查看 Markdown' },
  { key: 'doi', label: 'DOI', hint: '在 doi.org 打开（无 DOI 时不显示）' },
  { key: 'cite_bibtex', label: 'Bib', hint: '复制 BibTeX 引用条目' },
  { key: 'cite_gbt7714', label: 'GB', hint: '复制 GB/T 7714 引用条目' },
  { key: 'manage', label: '管理', hint: '管理文档（仅管理员）' },
]

const DEFAULT_ACTIONS: Record<string, boolean> = {
  pdf: true, markdown: true, doi: true,
  cite_bibtex: true, cite_gbt7714: true, manage: true,
}

function loadActionVisibility(): Record<string, boolean> {
  try {
    const saved = localStorage.getItem(ACTION_STORAGE_KEY)
    if (saved) return { ...DEFAULT_ACTIONS, ...JSON.parse(saved) }
  } catch { /* ignore */ }
  return { ...DEFAULT_ACTIONS }
}

const visibleActions = ref<Record<string, boolean>>(loadActionVisibility())

function toggleAction(key: string) {
  visibleActions.value[key] = !visibleActions.value[key]
  localStorage.setItem(ACTION_STORAGE_KEY, JSON.stringify(visibleActions.value))
}

/** 正在生成/复制的条目（`<文档ID>:<格式>`），用于按钮禁用与占位文案 */
const copyingKey = ref('')

/** 剪贴板写入：优先 Clipboard API，非安全上下文（http / 旧浏览器）退化为临时 textarea + execCommand */
async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch { /* 继续走兜底 */ }
  try {
    const textarea = document.createElement('textarea')
    textarea.value = text
    textarea.setAttribute('readonly', '')
    textarea.style.position = 'fixed'
    textarea.style.top = '-1000px'
    document.body.appendChild(textarea)
    textarea.select()
    const ok = document.execCommand('copy')
    document.body.removeChild(textarea)
    return ok
  } catch {
    return false
  }
}

/**
 * 复制引用条目：按需向后端要一份（不缓存），生成失败/剪贴板不可用时提示原因。
 * source 固定 auto：有 Crossref 记录用 Crossref，否则退化为库内元数据。
 */
async function copyCitation(doc: Document, format: CitationFormat) {
  const key = `${doc.id}:${format}`
  if (copyingKey.value) return
  copyingKey.value = key
  try {
    const res = await getCitation(doc.id, format, 'auto')
    const ok = await copyText(res.content)
    if (!ok) {
      showError('复制失败：当前浏览器不允许写入剪贴板')
      return
    }
    showSuccess(format === 'bibtex' ? '已复制 BibTeX 引用条目' : '已复制 GB/T 7714 引用条目')
  } catch (e) {
    const detail = (e as { response?: { data?: { detail?: string } } })?.response?.data?.detail
    showError(detail || '引用条目生成失败')
  } finally {
    copyingKey.value = ''
  }
}

// ── 列管理 ────────────────────────────────────────────
const COLUMN_STORAGE_KEY = 'okb-assist-column-visibility'

interface ColumnDef {
  key: string
  label: string
  always?: boolean
}

const allColumns: ColumnDef[] = [
  { key: 'id', label: 'ID' },
  { key: 'title', label: '标题' },
  { key: 'authors', label: '作者' },
  { key: 'journal', label: '期刊/会议名' },
  { key: 'year', label: '年份' },
  { key: 'doc_type', label: '类型' },
  { key: 'status', label: '文件' },
  { key: 'files', label: '文件大小' },
  { key: 'filename', label: '文件名' },
  { key: 'file_hash', label: '文件哈希' },
  { key: 'created_at', label: '创建时间' },
  { key: 'updated_at', label: '更新时间' },
  { key: 'operations', label: '操作', always: true },
]

const DEFAULT_COLUMNS: Record<string, boolean> = {
  id: true, title: true, authors: true, year: true,
  doc_type: true, status: true, files: false, operations: true,
  journal: false, filename: false, file_hash: false,
  created_at: false, updated_at: false,
}

function loadColumnVisibility(): Record<string, boolean> {
  try {
    const saved = localStorage.getItem(COLUMN_STORAGE_KEY)
    if (saved) {
      return { ...DEFAULT_COLUMNS, ...JSON.parse(saved) }
    }
  } catch { /* ignore */ }
  return { ...DEFAULT_COLUMNS }
}

const visibleColumns = ref<Record<string, boolean>>(loadColumnVisibility())

function toggleColumn(key: string) {
  visibleColumns.value[key] = !visibleColumns.value[key]
  localStorage.setItem(COLUMN_STORAGE_KEY, JSON.stringify(visibleColumns.value))
}

const { items, loading, page, pageSize, total, totalPages, load } = usePagination<Document>()

const searchQuery = ref('')
const searchWrapRef = ref<HTMLElement | null>(null)
const searchInputRef = ref<HTMLInputElement | null>(null)
const queryBuilderRef = ref<{ show: (q?: string) => Promise<string | null> } | null>(null)

/** 检索式解析结果（高亮 / 错误提示共用） */
const parsedWosQuery = computed(() => parseWosQuery(searchQuery.value))

/** 语法错误提示（后端仍会再校验一次，这里只做即时反馈） */
const queryError = computed(() =>
  searchQuery.value.trim() && !parsedWosQuery.value.ok ? parsedWosQuery.value.error : undefined
)

// 语法高亮：WoS 标签 / 布尔运算符 / 引号 / 括号 / 通配符
const highlightedQuery = computed(() => highlightWosQuery(searchQuery.value))

/** 解析地址栏里的 page 参数（缺失或非法一律当作第 1 页） */
function parsePageQuery(raw: unknown): number {
  const value = Array.isArray(raw) ? raw[0] : raw
  const n = Number.parseInt(String(value ?? ''), 10)
  return Number.isFinite(n) && n > 0 ? n : 1
}

/** 由当前视图状态生成地址栏 query：q 为空、页码为 1 时省略，保持 URL 干净 */
function buildUrlQuery(): Record<string, string> {
  const query = searchQuery.value.trim()
  const next: Record<string, string> = {}
  if (query) next.q = query
  if (page.value > 1) next.page = String(page.value)
  return next
}

/**
 * 把视图状态写回地址栏（与当前 URL 一致时不产生导航）
 * - replace：搜索条件变化 / 页码越界纠正，不新增历史记录
 * - push：翻页，浏览器后退可回到上一页
 */
function syncUrl(mode: 'push' | 'replace') {
  const next = buildUrlQuery()
  const current: Record<string, string> = {}
  const currentQ = (route.query.q as string | undefined) || ''
  if (currentQ) current.q = currentQ
  const currentPage = parsePageQuery(route.query.page)
  if (currentPage > 1) current.page = String(currentPage)
  if (JSON.stringify(next) === JSON.stringify(current)) return
  const target = { query: next }
  if (mode === 'push') router.push(target)
  else router.replace(target)
}

/** 从 URL 读取初始查询参数（搜索词 + 页码） */
function restoreQueryFromUrl() {
  const q = route.query.q as string | undefined
  if (q) {
    searchQuery.value = q
  }
  page.value = parsePageQuery(route.query.page)
}

/**
 * 加载当前页数据
 * @param urlMode 是否把状态写进地址栏：replace（默认）/ push（翻页）/ none（URL 驱动，别再写回去）
 */
async function doLoad(urlMode: 'push' | 'replace' | 'none' = 'replace') {
  if (!requireToken()) return
  if (urlMode !== 'none') syncUrl(urlMode)

  const query = searchQuery.value.trim()

  if (query === '') {
    // 无搜索词时直接列全部（筛选统一走高级搜索的检索式）
    await load(listDocuments)
  } else {
    // 将原始 query string 发送给后端，由后端解析和执行搜索
    await load(
      async (params) => {
        const res = await searchInfo(query, {
          page: params.page as number | undefined,
          page_size: params.page_size as number | undefined,
        })
        return { items: res.items, total: res.total }
      },
      { page: page.value, page_size: pageSize.value }
    )
  }

  // 结果变少（过滤 / 删除）导致当前页越界时，回退到最后一页
  if (page.value > totalPages.value) {
    page.value = totalPages.value
    await doLoad('replace')
  }
}

/** 翻页：页码写进地址栏（push）并重新加载 */
function goPage(target: number) {
  const next = Math.min(Math.max(1, Math.trunc(target) || 1), totalPages.value)
  if (next === page.value) return
  page.value = next
  window.scrollTo({ top: 0, behavior: 'smooth' })
  doLoad('push')
}

function search() {
  page.value = 1
  doLoad('replace')
}

/** 监控路由变化（浏览器前进/后退、手改地址栏），以 URL 为准恢复搜索词/页码 */
watch(
  () => [route.query.q, route.query.page] as const,
  () => {
    const urlQ = (route.query.q as string | undefined) || ''
    const urlPage = parsePageQuery(route.query.page)
    // URL 与视图状态一致：这次变化由本页自己写入，无需重复加载
    if (urlQ === searchQuery.value.trim() && urlPage === page.value) return
    searchQuery.value = urlQ
    page.value = urlPage
    doLoad('none')
  }
)

async function openQueryBuilder() {
  const result = await queryBuilderRef.value?.show(searchQuery.value)
  if (result !== null && result !== undefined) {
    searchQuery.value = result
    search()
  }
}

onMounted(() => {
  // 从 URL 恢复搜索状态（搜索词 + PDF 健康筛选 + 页码）
  restoreQueryFromUrl()
  doLoad('replace')
})



function formatSize(bytes: number | null): string {
  if (!bytes) return '-'
  if (bytes < 1024) return bytes + ' B'
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KB'
  return (bytes / (1024 * 1024)).toFixed(1) + ' MB'
}

function formatFile(size: number | null): string {
  if (size == null) return '不存在'
  return formatSize(size)
}

function formatDate(iso: string): string {
  if (!iso) return '-'
  // 取日期部分 YYYY-MM-DD
  return iso.slice(0, 10)
}
</script>

<style scoped>
.index-dbs {
  display: inline-flex;
  gap: 4px;
  margin-left: 8px;
  flex-wrap: wrap;
  vertical-align: middle;
}
.index-db-tag {
  display: inline-block;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--bg);
  border: 1px solid var(--border);
  font-size: 11px;
  color: var(--text-secondary);
}
.empty {
  text-align: center;
  padding: 60px 20px;
  color: var(--text-secondary);
}
.empty-icon {
  margin-bottom: 16px;
  color: var(--border);
}
.empty p {
  margin-bottom: 16px;
  font-size: 15px;
}

/* ── 操作列 ──────────────────────────────────────────── */
.col-actions {
  display: flex;
  gap: 4px;
  /* 按钮可管理后最多 6 个，窄屏允许换行，避免撑宽表格 */
  flex-wrap: wrap;
}
.col-actions .btn {
  flex-shrink: 0;
}

.doc-card-actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  padding: 8px 14px 10px;
}

/* ── 文件列 ──────────────────────────────────────────── */
.col-files {
  min-width: 130px;
}
.file-sizes {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 11px;
  line-height: 1.4;
}
.file-size-item {
  display: inline-flex;
  gap: 4px;
  align-items: center;
}
.file-label {
  color: var(--text-secondary);
  font-weight: 600;
  min-width: 26px;
}
.file-value {
  color: var(--text);
}

.doc-card-files {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding: 2px 14px 6px;
  font-size: 11px;
  color: var(--text-secondary);
}

.doc-card-details {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 10px;
  padding: 2px 14px 6px;
  font-size: 11px;
  color: var(--text-secondary);
}

.detail-item {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.detail-hash {
  font-family: 'SF Mono', 'Fira Code', monospace;
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ── 骨架屏 ──────────────────────────────────────────── */
.loading-skeleton {
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
}
.skeleton-row {
  display: grid;
  grid-template-columns: 60px 1fr 180px 80px 80px 120px 80px;
  gap: 8px;
  padding: 14px 16px;
  border-bottom: 1px solid var(--border);
  align-items: center;
}
.skeleton-row:last-child {
  border-bottom: none;
}

@keyframes shimmer {
  0% { background-position: -200px 0; }
  100% { background-position: calc(200px + 100%) 0; }
}

.sk {
  height: 14px;
  border-radius: 4px;
  background: linear-gradient(90deg, var(--bg) 25%, var(--bg-muted) 50%, var(--bg) 75%);
  background-size: 200px 100%;
  animation: shimmer 1.5s infinite ease-in-out;
}
.sk-id { width: 40px; }
.sk-title { width: 100%; }
.sk-authors { width: 80%; }
.sk-year { width: 60%; }
.sk-type { width: 60%; }
.sk-status { width: 70%; }
.sk-action { width: 50px; }
.sk-files { width: 100px; }

/* ── 搜索栏 ──────────────────────────────────────────── */
.search-bar {
  position: relative;
}

.search-input-wrap {
  display: flex;
  align-items: stretch;
  gap: 0;
  flex: 1;
  min-width: 200px;
  position: relative;
}

.search-input-inner {
  position: relative;
  flex: 1;
  min-height: 38px;
}

.search-input {
  width: 100%;
  height: 100%;
  padding: 8px 40px 8px 14px;
  border: 1px solid var(--border);
  border-radius: 8px 0 0 8px;
  font-size: 14px;
  background: var(--bg-white);
  color: var(--text);
  outline: none;
  transition: border-color 0.2s, box-shadow 0.2s;
  position: relative;
  z-index: 2;
  font-family: inherit;
  caret-color: var(--primary);
  min-height: 38px;
}

.search-input:focus {
  border-color: var(--primary);
  box-shadow: 0 0 0 3px rgba(25, 118, 210, 0.12);
}

.search-input::placeholder {
  color: var(--text-muted);
  font-size: 13px;
}

/* 语法高亮背景层 */
.search-highlight {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  bottom: 0;
  padding: 8px 40px 8px 14px;
  font-size: 14px;
  font-family: inherit;
  white-space: pre;
  overflow: hidden;
  pointer-events: none;
  z-index: 1;
  color: transparent;
  line-height: 1.6;
}

.search-highlight :deep(.hl-field) {
  color: #1976d2;
  font-weight: 600;
}
.search-highlight :deep(.hl-op) {
  color: #e65100;
  font-weight: 700;
}
.search-highlight :deep(.hl-paren) {
  color: #6a1b9a;
  font-weight: 700;
}
.search-highlight :deep(.hl-negate) {
  color: #d32f2f;
  font-weight: 600;
}
.search-highlight :deep(.hl-or) {
  color: #e65100;
  font-weight: 700;
}
.search-highlight :deep(.hl-quote) {
  color: #2e7d32;
}
.search-highlight :deep(.hl-wildcard) {
  color: #b8860b;
  font-weight: 700;
}

.btn-search {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 0 14px;
  background: var(--primary);
  color: #fff;
  border: 1px solid var(--primary);
  border-right: none;
  border-radius: 0;
  cursor: pointer;
  transition: background 0.2s;
  min-height: 38px;
}
.btn-search:hover {
  background: var(--primary-dark);
}
.btn-search:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

/* 搜索构建器按钮 */
.btn-builder {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 0 10px;
  background: var(--bg-white);
  color: var(--text-secondary);
  border: 1px solid var(--border);
  border-left: none;
  border-radius: 0 8px 8px 0;
  cursor: pointer;
  transition: background 0.15s, color 0.15s;
  min-height: 38px;
}
.btn-builder:hover {
  background: var(--bg);
  color: var(--primary);
}
.btn-builder svg {
  opacity: 0.7;
}
.btn-builder:hover svg {
  opacity: 1;
}



/* 语法错误提示 */
.search-error {
  padding: 4px 10px;
  border-radius: 6px;
  background: rgba(244, 67, 54, 0.08);
  border: 1px solid rgba(244, 67, 54, 0.35);
  color: #c62828;
  font-size: 12px;
  line-height: 1.5;
}
.search-error-pos {
  color: var(--text-muted);
}

/* 表格内文件大小（紧凑） */
.file-sizes-inline {
  display: flex;
  flex-direction: column;
  gap: 1px;
  font-size: 11px;
  line-height: 1.5;
  color: var(--text-secondary);
  white-space: nowrap;
}

/* 表格内文件名/哈希/日期 */
.col-filename {
  max-width: 200px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 13px;
}

.col-hash {
  font-family: 'SF Mono', 'Fira Code', monospace;
  font-size: 11px;
  color: var(--text-secondary);
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.col-date {
  font-size: 12px;
  color: var(--text-secondary);
  white-space: nowrap;
}

/* ── 其它 ────────────────────────────────────────────── */
.doc-cards-container {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

@media (max-width: 640px) {
  .skeleton-row {
    grid-template-columns: 1fr;
    gap: 8px;
  }
  .sk-id { width: 60px; }
  .sk-title { width: 100%; }
  .sk-authors { width: 70%; }
  .sk-year { width: 40%; }
  .sk-type { width: 40%; }
  .sk-status { width: 50%; }
  .sk-files { width: 80px; }
  .sk-action { width: 60px; }
}
</style>