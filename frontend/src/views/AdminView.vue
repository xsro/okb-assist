<template>
  <div class="admin-view">
    <h2>监控面板</h2>

    <!-- 统计卡片 -->
    <div class="stats-grid">
      <div class="stat-card">
        <span class="stat-value">{{ stats?.total_documents || 0 }}</span>
        <span class="stat-label">总文档数</span>
      </div>
      <div class="stat-card">
        <span class="stat-value">{{ stats?.status_counts?.uploaded || 0 }}</span>
        <span class="stat-label">已上传</span>
      </div>
      <div class="stat-card">
        <span class="stat-value">{{ stats?.status_counts?.parsing || 0 }}</span>
        <span class="stat-label">解析中</span>
      </div>
      <div class="stat-card">
        <span class="stat-value">{{ stats?.status_counts?.markdown_done || 0 }}</span>
        <span class="stat-label">解析完成</span>
      </div>
      <div class="stat-card">
        <span class="stat-value">{{ stats?.error_count || 0 }}</span>
        <span class="stat-label">错误</span>
      </div>
    </div>

    <!-- 磁盘占用（按数据库中记录的数据统计） -->
    <div class="section">
      <div class="section-header">
        <h3>磁盘占用</h3>
        <button class="btn btn-sm btn-outline" @click="load" :disabled="false">
          刷新
        </button>
      </div>

      <div class="stats-grid">
        <div
          v-for="card in sizeCards"
          :key="card.key"
          class="stat-card size-card"
          :class="`size-${card.key}`"
          :title="card.hint"
        >
          <span class="stat-value">{{ formatSize(card.value) }}</span>
          <span class="stat-label">{{ card.label }}</span>
        </div>
      </div>

      <div class="health-link-row">
        <button
          class="btn btn-sm btn-outline"
          title="只为 PDF/Markdown/资源包 大小为空（NULL）的文档补写大小，不动已有数据"
          @click="syncMissingFileSizes"
        >补充缺失的大小信息</button>
        <button
          class="btn btn-sm btn-outline"
          title="逐个重新统计所有文档的 PDF/Markdown/资源包 大小（后台执行，进度见下方「活跃任务」）"
          @click="doSyncFileSizes"
        >同步全部文件大小</button>
        <span class="health-link-hint">
          大小来自数据库中的文件事实列（不实时扫盘）；新增/外部改动的文件用「同步全部文件大小」刷新
        </span>
      </div>
    </div>

    <!-- 文件构成（按文件事实列聚合，零磁盘 IO） -->
    <div class="section">
      <div class="section-header">
        <h3>文件构成</h3>
        <button class="btn btn-sm btn-outline" @click="load" :disabled="false">
          刷新
        </button>
      </div>

      <div class="stats-grid">
        <router-link
          v-for="card in fileCards"
          :key="card.key"
          class="stat-card file-card link-card"
          :class="`file-${card.key}`"
          :to="card.to"
          :title="card.hint"
        >
          <span class="stat-value">{{ card.value }}</span>
          <span class="stat-label">{{ card.label }}</span>
        </router-link>
      </div>

      <div class="health-link-row">
        <span class="health-link-hint">
          点击卡片跳转到文献列表（高级搜索自动填入 `PDF=` / `MD=` / `ZIP=`，取值 present / absent / unknown）
        </span>
      </div>
    </div>

    <!-- PDF 健康 -->
    <div class="section">
      <div class="section-header">
        <h3>PDF 健康</h3>
        <button class="btn btn-sm btn-outline" @click="loadPdfHealth" :disabled="healthLoading">
          刷新
        </button>
      </div>

      <div class="stats-grid">
        <router-link
          v-for="card in healthCards"
          :key="card.key"
          class="stat-card health-card link-card"
          :class="`health-${card.key}`"
          :to="card.to"
          :title="card.hint"
        >
          <span class="stat-value">{{ card.value }}</span>
          <span class="stat-label">{{ card.label }}</span>
        </router-link>
      </div>

      <div class="health-link-row">
        <span class="health-link-hint">
          点击卡片跳转到文献列表（高级搜索自动填入 `HEALTH=…`）；当前异常（warning / error / missing）共
          <strong>{{ health?.problem_count ?? 0 }}</strong> 篇
        </span>
      </div>

      <div class="health-link-row">
        <button
          class="btn btn-sm btn-outline"
          title="只检查从未做过健康检查（pdf_health 为空）的文档"
          @click="checkMissingPdfHealth"
        >补充缺失的 PDF 健康信息</button>
        <button
          class="btn btn-sm btn-outline"
          title="逐个检查所有文档的 PDF 能否打开（后台执行，进度见下方「活跃任务」）"
          @click="checkPdfHealthBatch"
        >检查全部 PDF 健康</button>
        <button
          class="btn btn-sm btn-outline"
          title="只为没有 file_hash 的文档计算哈希（后台执行，进度见下方「活跃任务」）"
          @click="recalcMissingHashes"
        >补充缺失的哈希信息</button>
        <button
          class="btn btn-sm btn-outline"
          title="逐个重新计算所有文档的 file_hash（后台执行，进度见下方「活跃任务」）"
          @click="recalcHashes"
        >重算全部哈希</button>
        <span class="health-link-hint">
          健康检查与哈希计算都在后台逐条执行，进度见下方「活跃任务」
        </span>
      </div>
    </div>

    <!-- 维护操作 -->
    <div class="section">
      <h3>维护操作</h3>
      <div class="action-buttons">
        <button
          class="btn btn-outline"
          title="只解析「有 PDF 但还没有 Markdown」的文档；没有 PDF 的记录会被跳过"
          @click="batchParse"
        >批量解析有 PDF 无 Markdown</button>
        <button
          class="btn btn-outline"
          title="只处理已有 Markdown 的文档；只识别 Markdown 里的「引用格式 / 引用本文 / DOI」，没有线索的会跳过（几毫秒一篇）"
          @click="batchExtractHeuristic"
        >批量启发式抽取元数据</button>
        <br>
        <button
          class="btn btn-outline"
          title="只抓取「有 DOI 但本地还没有网络元数据记录」的文档（上传时没查到 / 当时网络不通的都在内）：arXiv 的文献走 arXiv 接口，其余走 Crossref；后台逐条执行，进度见下方「活跃任务」"
          @click="fillMissingCrossref"
        >补充缺失的网络元数据</button>
        <button
          class="btn btn-outline"
          title="逐个按 DOI 重新抓取所有文档的网络元数据并覆盖式回填（arXiv 走 arXiv 接口，其余走 Crossref；后台执行，进度见下方「活跃任务」）"
          @click="fillAllCrossref"
        >重新抓取全部网络元数据</button>
        <br>
        <button class="btn btn-outline" @click="dedup">文献去重</button>
        <button class="btn btn-outline" @click="goDuplicates">手动去重</button>
      </div>
    </div>

    <!-- 流水线监控 -->
    <div class="section monitor-section">
      <div class="section-header">
        <h3>流水线监控</h3>
        <button class="btn btn-sm btn-outline" @click="refresh" :disabled="loading">
          刷新
        </button>
      </div>

      <!-- 队列概览 -->
      <div class="stats-grid">
        <div class="stat-card">
          <span class="stat-value">{{ queue.max_concurrent_tasks }}</span>
          <span class="stat-label">最大并发</span>
        </div>
        <div class="stat-card">
          <span class="stat-value">{{ queue.running_tasks }}</span>
          <span class="stat-label">运行中</span>
        </div>
        <div class="stat-card">
          <span class="stat-value">{{ queue.available_slots }}</span>
          <span class="stat-label">可用槽位</span>
        </div>
      </div>

      <!-- 活跃任务 -->
      <div class="subsection">
        <h4>活跃任务</h4>
        <div class="table-wrap">
          <table class="doc-table">
            <thead>
              <tr>
                <th>文档 ID</th>
                <th>标题</th>
                <th>任务类型</th>
                <th>解析工具</th>
                <th>解析进度</th>
                <th>状态</th>
                <th>开始时间</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="task in activeTasks" :key="task.doc_id">
                <td>{{ task.doc_id }}</td>
                <td>{{ task.doc_title }}</td>
                <td>{{ taskTypeLabel(task.task_type) }}</td>
                <td>
                  <span v-if="task.mineru_config_name" class="tool-tag">
                    {{ task.mineru_config_name }}
                  </span>
                  <span v-else class="text-muted">-</span>
                </td>
                <td>
                  <div v-if="hasTaskProgress(task)" class="parse-progress">
                    <div class="progress-mini-bar-wrap">
                      <div
                        class="progress-mini-bar"
                        :style="{ width: (task.extracted_pages! / task.total_pages! * 100) + '%' }"
                      ></div>
                    </div>
                    <span class="progress-text">{{ task.extracted_pages }}/{{ task.total_pages }}{{ task.task_type === 'parse' ? ' 页' : ' 条' }}</span>
                  </div>
                  <span v-else class="text-muted">-</span>
                </td>
                <td><StatusBadge :status="task.status" /></td>
                <td>{{ formatTime(task.started_at) }}</td>
              </tr>
            </tbody>
          </table>
          <div v-if="activeTasks.length === 0" class="empty-hint">
            暂无活跃任务
          </div>
        </div>
      </div>

      <!-- 批量进度 -->
      <div class="subsection">
        <h4>批量进度</h4>
        <div v-if="batchProgress && batchProgress.active" class="batch-progress">
          <div class="progress-header">
            <span class="stage">{{ batchProgress.stage }}</span>
            <span v-if="batchProgress.vector_db_id" class="target-db">
              目标库: {{ batchProgress.vector_db_id }}
            </span>
          </div>
          <div class="progress-bar-wrap">
            <div
              class="progress-bar"
              :style="{ width: progressPercent + '%' }"
            ></div>
          </div>
          <div class="progress-stats">
            <span>总文档: {{ batchProgress.total }}</span>
            <span>已处理: {{ batchProgress.processed }}</span>
            <span>失败: {{ batchProgress.errors }}</span>
            <span v-if="batchProgress.total_batches > 0">
              批次: {{ batchProgress.current_batch }} / {{ batchProgress.total_batches }}
            </span>
          </div>
        </div>
        <div v-else class="empty-hint">
          无批量任务运行
        </div>
      </div>
    </div>


  </div>
</template>

<script setup lang="ts">
import { ref, onMounted, onUnmounted, computed } from 'vue'
import { useRouter } from 'vue-router'
import {
  getStats,
  getPdfHealthOverview,
  recalculateHashes,
  checkPdfHealth,
  deduplicateDocuments,
  syncFileSizes,
  fillCrossref,
} from '@/api/admin'
import { startBatchParse, startBatchExtract } from '@/api/pipeline'
import { usePipelineStore } from '@/stores/pipeline'
import { useToast } from '@/composables/useToast'
import { apiErrorMessage } from '@/utils/apiError'
import StatusBadge from '@/components/StatusBadge.vue'
import type { ActiveTask } from '@/types/pipeline'
import type { PdfHealthOverview, SystemStats } from '@/api/admin'

const { showToast, showSuccess, showInfo, showError } = useToast()
const router = useRouter()
const pipelineStore = usePipelineStore()

const stats = ref<SystemStats | null>( null)
const loading = computed(() => pipelineStore.loading)
const queue = computed(() => pipelineStore.queue)
const activeTasks = computed(() => pipelineStore.activeTasks)
const batchProgress = computed(() => pipelineStore.batchProgress)

// PDF 健康概览（分布计数 + 异常文档总数）
const health = ref<PdfHealthOverview | null>(null)
const healthLoading = ref(false)

const healthCards = computed(() => {
  const counts = health.value?.counts ?? {}
  return [
    {
      key: 'ok',
      label: '检查正常',
      value: counts.ok ?? 0,
      to: healthSearchLink('ok'),
      hint: 'HEALTH=ok：能正常打开，无结构诊断'
    },
    {
      key: 'warning',
      label: '有警告',
      value: counts.warning ?? 0,
      to: healthSearchLink('warning'),
      hint: 'HEALTH=warning：缺 %%EOF / 加密 / 结构损坏但可自动修复'
    },
    {
      key: 'error',
      label: '无法解析',
      value: counts.error ?? 0,
      to: healthSearchLink('error'),
      hint: 'HEALTH=error：非 PDF / 结构损坏到读不出页数'
    },
    {
      key: 'missing',
      label: '文件缺失',
      value: counts.missing ?? 0,
      to: healthSearchLink('missing'),
      hint: 'HEALTH=missing：PDF 文件不存在（记为无）'
    },
    {
      key: 'unchecked',
      label: '未检查',
      value: health.value?.unchecked ?? 0,
      to: healthSearchLink('unchecked'),
      hint: 'HEALTH=unchecked：从未做过健康检查（pdf_health 为空）'
    }
  ]
})

const progressPercent = computed(() => {
  const p = batchProgress.value
  if (!p || p.total === 0) return 0
  return Math.min(100, Math.round((p.processed / p.total) * 100))
})

/** 磁盘占用卡片（按数据库中记录的文件事实列累加，零磁盘 IO） */
const sizeCards = computed(() => [
  {
    key: 'total',
    label: '总大小',
    value: stats.value?.total_size ?? 0,
    hint: 'PDF + Markdown + 资源包 的总和'
  },
  {
    key: 'pdf',
    label: 'PDF 大小',
    value: stats.value?.pdf_size ?? 0,
    hint: '所有文档的 PDF 原文件大小'
  },
  {
    key: 'md',
    label: 'Markdown 大小',
    value: stats.value?.md_size ?? 0,
    hint: 'MinerU 解析生成的 Markdown 大小'
  },
  {
    key: 'zip',
    label: '资源包大小',
    value: stats.value?.zip_size ?? 0,
    hint: 'Markdown 引用的图片资源包（images.zip）'
  }
])

/** 文件构成计数（后端 `stats.file_counts`；缺失时全部当 0） */
const fileCounts = computed(() => {
  const c = stats.value?.file_counts
  return {
    pdf_only: c?.pdf_only ?? 0,
    pdf_and_md: c?.pdf_and_md ?? 0,
    md_only: c?.md_only ?? 0,
    none: c?.none ?? 0,
    with_zip: c?.with_zip ?? 0
  }
})

/**
 * 统计卡片 → 文献列表的高级搜索（WoS 检索式）链接。
 * 统一走 `?q=…`，由列表页的高级搜索解析（不再用 `?pdf_state=` / `?pdf_health=` 这类专用参数）。
 */
function wosSearchLink(query: string) {
  return { path: '/assist', query: { q: query } }
}

/** PDF 健康卡片链接：`HEALTH=ok / warning / error / missing / unchecked` */
function healthSearchLink(health: string) {
  return wosSearchLink(`HEALTH=${health}`)
}

/** 文件构成卡片（按文件事实三态组合，各自对应一条检索式） */
const fileCards = computed(() => [
  {
    key: 'pdf-only',
    label: '只有 PDF（无 Markdown）',
    value: fileCounts.value.pdf_only,
    to: wosSearchLink('PDF=present AND MD=absent'),
    hint: 'PDF=present AND MD=absent：有 PDF 但还没解析出 Markdown（待解析 / 解析失败）'
  },
  {
    key: 'pdf-and-md',
    label: 'PDF + Markdown',
    value: fileCounts.value.pdf_and_md,
    to: wosSearchLink('PDF=present AND MD=present'),
    hint: 'PDF=present AND MD=present：解析完成的文献'
  },
  {
    key: 'md-only',
    label: '只有 Markdown（缺 PDF）',
    value: fileCounts.value.md_only,
    to: wosSearchLink('PDF=absent AND MD=present'),
    hint: 'PDF=absent AND MD=present：PDF 文件丢了，但解析结果还在'
  },
  {
    key: 'none',
    label: '无文件',
    value: fileCounts.value.none,
    to: wosSearchLink('PDF=absent AND MD=absent'),
    hint: 'PDF=absent AND MD=absent：PDF 与 Markdown 都不存在（如 BibTeX 导入的纯元数据条目）'
  },
  {
    key: 'with-zip',
    label: '有资源包',
    value: fileCounts.value.with_zip,
    to: wosSearchLink('ZIP=present'),
    hint: 'ZIP=present：含图片资源包（MinerU 解析产物）'
  }
])


function formatSize(bytes: number): string {
  if (bytes < 1024) return bytes + ' B'
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KB'
  if (bytes < 1024 * 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB'
  return (bytes / (1024 * 1024 * 1024)).toFixed(1) + ' GB'
}

async function load() {
  try {
    const s = await getStats()
    stats.value = s
  } catch (e) {
    showError(apiErrorMessage(e, '加载失败'))
  }
}

/** 加载 PDF 健康概览（分布计数 + 异常文档总数） */
async function loadPdfHealth() {
  healthLoading.value = true
  try {
    health.value = await getPdfHealthOverview()
  } catch (e) {
    showError(apiErrorMessage(e, 'PDF 健康数据加载失败'))
  } finally {
    healthLoading.value = false
  }
}

async function batchExtractHeuristic() {
  if (
    !confirm(
      '确定对「已有 Markdown」的文档批量做启发式元数据抽取？\n\n只识别 Markdown 里的「引用格式 / 引用本文 / DOI」，没有这些线索的文档会跳过（不会调用大模型）。'
    )
  )
    return
  try {
    const res = await startBatchExtract('heuristic')
    showSuccess(res.detail || '批量启发式抽取已开始')
  } catch (e) {
    showError(apiErrorMessage(e, '批量启发式抽取提交失败'))
  }
}

async function batchParse() {
  if (!confirm('确定批量解析「有 PDF 但缺少 Markdown」的文档？没有 PDF 的记录会被跳过。')) return
  try {
    const res = await startBatchParse()
    showInfo(res.detail)
  } catch (e) {
    showError(apiErrorMessage(e, '批量解析提交失败'))
  }
}

async function recalcHashes() {
  if (!confirm('确定重新计算所有文档哈希？任务在后台逐个执行，进度见下方「活跃任务」。')) return
  try {
    const res = await recalculateHashes()
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '哈希重算提交失败'))
  }
}

async function checkPdfHealthBatch() {
  if (!confirm('确定批量检查所有文档的 PDF 健康？任务在后台逐个执行，进度见下方「活跃任务」。')) return
  try {
    const res = await checkPdfHealth()
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, 'PDF 健康检查提交失败'))
  }
}

async function dedup() {
  if (!confirm('确定按文件哈希去重？相同哈希的文档将保留最早的一个，其余删除。此操作不可逆！')) return
  try {
    const res = await deduplicateDocuments()
    showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '文献去重失败'))
  }
}

function goDuplicates() {
  router.push('/assist/duplicates')
}

async function doSyncFileSizes() {
  if (!confirm('确定同步所有文档的文件信息（PDF/MD/ZIP 大小）到数据库？')) return
  try {
    const res = await syncFileSizes()
    showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '同步文件信息失败'))
  }
}

/** 只补大小信息为空的文档（不动已有数据） */
async function syncMissingFileSizes() {
  if (!confirm('确定只为「大小信息缺失」的文档补写 PDF/Markdown/资源包 大小？任务在后台执行。')) return
  try {
    const res = await syncFileSizes({ onlyMissing: true })
    showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '补充文件大小失败'))
  }
}

/** 只补还没有 Crossref 记录文件的文档（不动已有记录） */
async function fillMissingCrossref() {
  if (!confirm('确定只抓取「有 DOI 但还没有网络元数据记录」的文档？任务在后台逐条执行，进度见下方「活跃任务」。')) return
  try {
    const res = await fillCrossref({ onlyMissing: true })
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '网络元数据补齐提交失败'))
  }
}

/** 逐个重抓全部带 DOI 的文档（覆盖式回填） */
async function fillAllCrossref() {
  if (!confirm('确定按 DOI 重新抓取所有文档的网络元数据？会覆盖式回填非空字段，任务在后台逐条执行，进度见下方「活跃任务」。')) return
  try {
    const res = await fillCrossref()
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '网络元数据重抓提交失败'))
  }
}

/** 只检查尚未做过健康检查的文档 */
async function checkMissingPdfHealth() {
  if (!confirm('确定只检查「从未做过健康检查」的文档？任务在后台逐个执行，进度见下方「活跃任务」。')) return
  try {
    const res = await checkPdfHealth({ onlyMissing: true })
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, 'PDF 健康检查提交失败'))
  }
}

/** 只为缺少 file_hash 的文档计算哈希 */
async function recalcMissingHashes() {
  if (!confirm('确定只为「缺少 file_hash」的文档计算哈希？任务在后台逐个执行，进度见下方「活跃任务」。')) return
  try {
    const res = await recalculateHashes({ onlyMissing: true })
    if (res.started === false) showInfo(res.detail)
    else showToast(res.detail, 'success')
  } catch (e) {
    showError(apiErrorMessage(e, '哈希补齐提交失败'))
  }
}

function refresh() {
  pipelineStore.fetchStatus()
  loadPdfHealth()
}

function taskTypeLabel(type: string): string {
  const labels: Record<string, string> = {
    parse: '解析',
    extract: '元数据提取',
    'extract-heuristic': '启发式抽取',
    index: '索引',
    crossref: '网络元数据',
    'extract-pdf-meta': 'PDF 元数据',
    hash: '重算哈希',
    'pdf-health': 'PDF 健康检查'
  }
  return labels[type] || type
}

/** 「活跃任务」里是否有可展示的进度（MinerU 为页数，重算哈希为条数） */
function hasTaskProgress(task: ActiveTask): boolean {
  return task.extracted_pages != null && task.total_pages != null && task.total_pages > 0
}

function formatTime(iso: string) {
  return new Date(iso).toLocaleString('zh-CN')
}

onMounted(() => {
  load()
  loadPdfHealth()
  pipelineStore.fetchStatus()
  pipelineStore.startPolling(3000)
})

onUnmounted(() => {
  pipelineStore.stopPolling()
})
</script>

<style scoped>
.section-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 16px;
}

.subsection {
  margin-top: 20px;
}

.subsection h4 {
  margin: 0 0 12px 0;
  font-size: 15px;
  color: var(--text-primary);
}

.table-wrap {
  overflow-x: auto;
}

/* ── 磁盘占用 ── */
.size-card .stat-value {
  font-size: 26px;
  color: var(--text-primary);
}

.size-card.size-total .stat-value {
  color: var(--primary);
}

.size-card.size-zip .stat-value {
  color: var(--text-secondary);
}

/* 可点击的统计卡片（文件构成 / PDF 健康共用） */
.link-card {
  text-decoration: none;
  color: inherit;
  cursor: pointer;
  transition: border-color 0.15s, transform 0.15s, box-shadow 0.15s;
}

.link-card:hover {
  border-color: var(--accent, #2f9e44);
  transform: translateY(-1px);
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.06);
}

.link-card:active {
  transform: scale(0.99);
}

/* ── 文件构成 ── */

/* 「只有 PDF 无 Markdown」是待解析的主体，标黄提醒 */
.file-card.file-pdf-only .stat-value {
  color: #9a6400;
}

.file-card.file-md-only .stat-value {
  color: var(--danger-text);
}

.file-card.file-none .stat-value {
  color: var(--text-secondary);
}

/* ── PDF 健康 ── */
.health-card .stat-value {
  color: var(--text-primary);
}

.health-card.health-ok .stat-value {
  color: #1b7f4b;
}

.health-card.health-warning .stat-value {
  color: #9a6400;
}

.health-card.health-error .stat-value,
.health-card.health-missing .stat-value {
  color: var(--danger-text);
}

.health-card.health-unchecked .stat-value {
  color: var(--text-secondary);
}

.health-link-row {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  margin-top: 20px;
}

.health-link-hint {
  font-size: 12px;
  color: var(--text-secondary);
}

/* 多个操作行连用时收紧间距 */
.health-link-row + .health-link-row {
  margin-top: 12px;
}

.tool-tag {
  display: inline-block;
  padding: 2px 8px;
  border-radius: 4px;
  background: var(--bg-secondary);
  border: 1px solid var(--border);
  font-size: 12px;
  white-space: nowrap;
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.parse-progress {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 100px;
}

.progress-mini-bar-wrap {
  width: 50px;
  height: 6px;
  background: var(--border);
  border-radius: 3px;
  overflow: hidden;
  flex-shrink: 0;
}

.progress-mini-bar {
  height: 100%;
  background: var(--primary);
  border-radius: 3px;
  transition: width 0.5s ease;
}

.progress-text {
  font-size: 12px;
  color: var(--text-secondary);
  white-space: nowrap;
}

.text-muted {
  color: var(--text-secondary);
  font-size: 12px;
}

.empty-hint {
  text-align: center;
  padding: 20px;
  color: var(--text-secondary);
  font-size: 13px;
}

.batch-progress {
  background: var(--bg-secondary);
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 16px;
}

.progress-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 12px;
}

.stage {
  font-weight: 600;
  text-transform: uppercase;
}

.target-db {
  font-size: 13px;
  color: var(--text-secondary);
}

.progress-bar-wrap {
  height: 12px;
  background: var(--border);
  border-radius: 6px;
  overflow: hidden;
  margin-bottom: 12px;
}

.progress-bar {
  height: 100%;
  background: var(--primary);
  transition: width 0.3s ease;
}

.progress-stats {
  display: flex;
  gap: 16px;
  flex-wrap: wrap;
  font-size: 13px;
  color: var(--text-secondary);
}

@media (max-width: 768px) {
  .stats-grid {
    grid-template-columns: repeat(2, 1fr);
    gap: 10px;
  }

  .stat-card {
    padding: 14px;
  }

  .stat-value {
    font-size: 24px;
  }

  .action-buttons {
    flex-wrap: wrap;
    gap: 8px;
  }

  .action-buttons .btn {
    flex: 1;
    min-width: 120px;
    padding: 10px 14px;
    font-size: 13px;
  }
}

@media (max-width: 480px) {
  .stats-grid {
    grid-template-columns: 1fr;
    gap: 8px;
  }

  .stat-card {
    padding: 12px;
  }

  .stat-value {
    font-size: 22px;
  }

  .action-buttons .btn {
    min-width: 100px;
    font-size: 12px;
    padding: 8px 10px;
  }
}

</style>