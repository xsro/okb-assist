<template>
  <div class="tools-view">
    <h2>工具面板</h2>

    <div class="tools-tabs">
      <button
        v-for="tab in tabs"
        :key="tab.key"
        class="tab"
        :class="{ active: activeTab === tab.key }"
        @click="selectTab(tab.key)"
      >
        {{ tab.label }}
      </button>
    </div>

    <!-- 全文搜索 -->
    <div v-if="activeTab === 'grep'" class="tab-content">
      <div class="search-input">
        <input
          v-model="grepPattern"
          type="text"
          placeholder="输入搜索关键词..."
          @keyup.enter="doGrepSearch"
        />
        <button class="btn" :disabled="grepSearching" @click="doGrepSearch">
          {{ grepSearching ? '搜索中...' : '搜索' }}
        </button>
      </div>

      <div class="advanced-toggle">
        <button class="btn btn-sm btn-outline" @click="showGrepAdvanced = !showGrepAdvanced">
          {{ showGrepAdvanced ? '收起高级选项' : '高级选项' }}
        </button>
      </div>

      <div v-if="showGrepAdvanced" class="advanced-options">
        <div class="option-row">
          <div class="form-group">
            <label>结果数量</label>
            <input v-model.number="grepLimit" type="number" min="1" max="1000" />
          </div>
          <div class="form-group">
            <label>上下文行数</label>
            <input v-model.number="grepContext" type="number" min="0" max="10" />
          </div>
          <div class="form-group">
            <label>算法</label>
            <select v-model="grepAlgorithm">
              <option value="full">完整</option>
              <option value="fast">快速</option>
            </select>
          </div>
          <label class="checkbox-option">
            <input v-model="grepRegex" type="checkbox" />
            <span>正则表达式</span>
          </label>
        </div>
        <div class="form-group doc-ids-group">
          <label>限定文档 ID（逗号分隔，可选）</label>
          <input
            v-model="grepDocIds"
            type="text"
            placeholder="例如：1,3,7"
          />
        </div>
        <div class="option-row" style="margin-top: 12px;">
          <div class="form-group">
            <label>期刊名</label>
            <input
              v-model="grepJournal"
              type="text"
              placeholder="例如：Nature, Science"
            />
          </div>
          <div class="form-group">
            <label>年份范围</label>
            <div style="display: flex; gap: 8px; align-items: center;">
              <input
                v-model.number="grepYearStart"
                type="number"
                placeholder="起始年"
                min="1900"
                max="2030"
                style="width: 100px;"
              />
              <span>—</span>
              <input
                v-model.number="grepYearEnd"
                type="number"
                placeholder="结束年"
                min="1900"
                max="2030"
                style="width: 100px;"
              />
            </div>
          </div>
        </div>
      </div>

      <div v-if="grepResults" class="search-results">
        <h4>找到 {{ grepResults.length }} 个结果</h4>
        <div v-for="r in grepResults" :key="`${r.id}-${r.snippet}`" class="result-item">
          <div class="result-header">
            <router-link :to="{ name: 'detail', params: { id: r.id } }">
              {{ r.title }}
            </router-link>
            <span class="doc-id">ID: {{ r.id }}</span>
            <div class="result-actions">
              <router-link :to="{ name: 'detail', params: { id: r.id } }" class="btn btn-sm btn-outline">详情</router-link>
              <router-link :to="{ name: 'markdown', params: { id: r.id }, query: { highlight: grepPattern, target_line: r.first_line } }" class="btn btn-sm btn-outline">查看</router-link>
            </div>
          </div>
          <p v-if="r.snippet" class="snippet" v-html="highlightSnippet(r.snippet, grepPattern)" />
        </div>
        <div v-if="grepResults.length === 0" class="empty-hint">无匹配结果</div>
        <div v-if="grepHasMore" class="load-more">
          <button class="btn" :disabled="grepSearching" @click="loadMore">
            {{ grepSearching ? '加载中...' : '加载更多' }}
          </button>
        </div>
      </div>
    </div>

    <!-- 语义搜索 -->
    <div v-if="activeTab === 'semantic'" class="tab-content">
      <div class="search-input">
        <input
          v-model="semanticQuery"
          type="text"
          placeholder="用自然语言描述你想找的文献..."
          @keyup.enter="doSemanticSearch"
        />
        <button class="btn" @click="doSemanticSearch">搜索</button>
      </div>
      <div v-if="semanticResults" class="search-results">
        <h4>找到 {{ semanticResults.length }} 个结果</h4>
        <div v-for="r in semanticResults" :key="r.id" class="result-item">
          <router-link :to="{ name: 'detail', params: { id: r.id } }">
            {{ r.title }}
          </router-link>
          <span class="score">相似度: {{ r.score.toFixed(3) }}</span>
        </div>
        <div v-if="semanticResults.length === 0" class="empty-hint">无匹配结果</div>
      </div>
    </div>

    <!-- DOI 查询（与 /assist/tool/doi/<doi> 短链页共用 DoiQueryPanel） -->
    <div v-if="activeTab === 'doi'" class="tab-content">
      <DoiQueryPanel />
    </div>

    <!-- 问答（原独立的「问答」页，现并入工具页作为 tab） -->
    <div v-if="activeTab === 'chat'" class="tab-content">
      <ChatView embedded />
    </div>

    <!-- 公式编辑 -->
    <div v-if="activeTab === 'formula'" class="tab-content">
      <FormulaEditorView />
    </div>

    <!-- MCP 配置 -->
    <div v-if="activeTab === 'mcp'" class="tab-content">
      <McpConfigPanel />
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { grepSearch, semanticSearch } from '@/api/documents'
import { useToast } from '@/composables/useToast'
import { useRequireToken } from '@/composables/useRequireToken'
import { apiErrorMessage } from '@/utils/apiError'
import McpConfigPanel from '@/components/McpConfigPanel.vue'
import DoiQueryPanel from '@/components/DoiQueryPanel.vue'
import FormulaEditorView from '@/views/FormulaEditorView.vue'
import ChatView from '@/views/ChatView.vue'
import type { SearchResult } from '@/types/document'

const { showError, showSuccess } = useToast()
const { requireToken } = useRequireToken()

const tabs = [
  { key: 'grep', label: '全文搜索' },
  { key: 'semantic', label: '语义搜索（暂未实现）' },
  { key: 'doi', label: 'DOI 查询' },
  { key: 'chat', label: '问答' },
  { key: 'formula', label: '公式编辑' },
  { key: 'mcp', label: 'MCP 配置' }
]
const activeTab = ref('grep')

// 每个工具一个路径：`/assist/tool/<tool>`（旧的 `/assist/tools?tab=` 已在路由里重定向过来）
const route = useRoute()
const router = useRouter()
const TAB_KEYS = tabs.map(t => t.key)
watch(
  () => route.params.tool,
  (tool) => {
    const key = typeof tool === 'string' ? tool : ''
    activeTab.value = TAB_KEYS.includes(key) ? key : 'grep'
  },
  { immediate: true }
)

/** 切换 tab 时同步到地址栏，保证刷新 / 分享链接能回到同一个工具 */
function selectTab(key: string) {
  activeTab.value = key
  if (route.params.tool !== key) {
    void router.replace({ name: 'tool', params: { tool: key } })
  }
}

const grepPattern = ref('')
const grepResults = ref<SearchResult[] | null>(null)
const showGrepAdvanced = ref(false)
const grepLimit = ref(20)
const grepContext = ref(2)
const grepAlgorithm = ref<'full' | 'fast'>('full')
const grepRegex = ref(false)
const grepSearching = ref(false)
const grepDocIds = ref('')
const grepJournal = ref('')
const grepYearStart = ref<number | null>(null)
const grepYearEnd = ref<number | null>(null)
const grepLastId = ref<number | null>(null)
const grepHasMore = ref(false)

const semanticQuery = ref('')
const semanticResults = ref<SearchResult[] | null>(null)

function parseDocIds(raw: string): number[] | undefined {
  const ids = raw
    .split(',')
    .map((s) => parseInt(s.trim()))
    .filter((n) => !isNaN(n) && n > 0)
  return ids.length > 0 ? ids : undefined
}

function highlightSnippet(snippet: string, pattern: string): string {
  if (!pattern.trim()) return snippet
  try {
    if (grepRegex.value) {
      const regex = new RegExp(`(${pattern.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')})`, 'gi')
      return snippet.replace(regex, '<mark>$1</mark>')
    }
    // 非正则模式：简单子串高亮（大小写不敏感）
    const escaped = pattern.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    const regex = new RegExp(`(${escaped})`, 'gi')
    return snippet.replace(regex, '<mark>$1</mark>')
  } catch {
    return snippet
  }
}

async function doGrepSearch() {
  if (!requireToken() || !grepPattern.value.trim()) return
  grepSearching.value = true
  try {
    const res = await grepSearch(grepPattern.value.trim(), {
      limit: grepLimit.value,
      context: grepContext.value,
      algorithm: grepAlgorithm.value,
      regex: grepRegex.value,
      docIds: parseDocIds(grepDocIds.value),
      journal: grepJournal.value.trim() || undefined,
      yearStart: grepYearStart.value || undefined,
      yearEnd: grepYearEnd.value || undefined
    })
    grepResults.value = res.results
    grepLastId.value = res.last_id ?? null
    grepHasMore.value = res.last_id !== null && res.last_id !== undefined
  } catch (e) {
    showError(apiErrorMessage(e, '搜索失败'))
  } finally {
    grepSearching.value = false
  }
}

async function loadMore() {
  if (!requireToken() || grepLastId.value === null) return
  grepSearching.value = true
  try {
    const res = await grepSearch(grepPattern.value.trim(), {
      limit: grepLimit.value,
      context: grepContext.value,
      algorithm: grepAlgorithm.value,
      regex: grepRegex.value,
      docIds: parseDocIds(grepDocIds.value),
      journal: grepJournal.value.trim() || undefined,
      yearStart: grepYearStart.value || undefined,
      yearEnd: grepYearEnd.value || undefined,
      startAfterId: grepLastId.value
    })
    if (grepResults.value) {
      grepResults.value = [...grepResults.value, ...res.results]
    }
    grepLastId.value = res.last_id ?? null
    grepHasMore.value = res.last_id !== null && res.last_id !== undefined
  } catch (e) {
    showError(apiErrorMessage(e, '加载更多失败'))
  } finally {
    grepSearching.value = false
  }
}

async function doSemanticSearch() {
  if (!requireToken() || !semanticQuery.value.trim()) return
  try {
    const res = await semanticSearch(semanticQuery.value.trim())
    semanticResults.value = res.results
  } catch (e) {
    showError(apiErrorMessage(e, '搜索失败'))
  }
}
</script>

<style scoped>
.tools-tabs {
  display: flex;
  gap: 4px;
  margin-bottom: 20px;
  border-bottom: 1px solid var(--border);
  overflow-x: auto;
  -webkit-overflow-scrolling: touch;
  flex-wrap: nowrap;
}

.tools-tabs::-webkit-scrollbar {
  display: none;
}

.tab {
  padding: 10px 20px;
  border: none;
  background: transparent;
  cursor: pointer;
  font-size: 14px;
  color: var(--text-secondary);
  border-bottom: 2px solid transparent;
  transition: all 0.15s;
  white-space: nowrap;
  flex-shrink: 0;
}
.tab.active {
  color: var(--primary);
  border-bottom-color: var(--primary);
}
.search-input {
  display: flex;
  gap: 12px;
  margin-bottom: 12px;
}
.search-input input {
  flex: 1;
  padding: 10px 16px;
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 14px;
}
.advanced-toggle {
  margin-bottom: 12px;
}
.advanced-options {
  background: #f9f9f9;
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 16px;
  margin-bottom: 20px;
}
.option-row {
  display: flex;
  gap: 16px;
  align-items: flex-end;
  flex-wrap: wrap;
}
.form-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.form-group label {
  font-size: 13px;
  color: var(--text-secondary);
}
.form-group input,
.form-group select {
  padding: 6px 10px;
  border: 1px solid var(--border);
  border-radius: 4px;
  font-size: 13px;
  background: #fff;
}
.checkbox-option {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  cursor: pointer;
}
.doc-ids-group {
  margin-top: 12px;
}
.doc-ids-group input {
  width: 100%;
  max-width: 400px;
}
.search-results h4 {
  margin-bottom: 12px;
}
.result-item {
  padding: 12px 0;
  border-bottom: 1px solid var(--border);
}
.result-header {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.result-header a {
  font-weight: 500;
  font-size: 15px;
}
.doc-id {
  font-size: 12px;
  color: var(--text-secondary);
}
.result-actions {
  margin-left: auto;
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}
.result-actions .btn {
  padding: 4px 12px;
  font-size: 12px;
}
.snippet {
  margin-top: 8px;
  font-size: 13px;
  color: var(--text-secondary);
  line-height: 1.6;
  white-space: pre-wrap;
}
.snippet :deep(mark) {
  background: #ffeb3b;
  padding: 0 2px;
  border-radius: 2px;
}
.score {
  font-size: 12px;
  color: var(--primary);
  margin-left: 8px;
}
.empty-hint {
  text-align: center;
  padding: 40px;
  color: var(--text-secondary);
  font-size: 14px;
}

.load-more {
  text-align: center;
  margin-top: 16px;
}

.load-more .btn {
  min-width: 120px;
}

@media (max-width: 768px) {
  .search-input {
    flex-direction: column;
    gap: 8px;
  }

  .search-input input {
    width: 100%;
  }

  .search-input .btn {
    width: 100%;
  }

  .result-actions {
    margin-left: 0;
    width: 100%;
    justify-content: flex-start;
  }

  .result-actions .btn {
    flex: 1;
  }

  .advanced-options {
    padding: 12px;
  }

  .option-row {
    flex-direction: column;
    gap: 12px;
  }

  .form-group {
    width: 100%;
  }

  .form-group input,
  .form-group select {
    width: 100%;
  }

  .checkbox-option {
    width: 100%;
  }

  .doc-ids-group input {
    max-width: 100%;
  }

  .result-header {
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
  }

  .result-header a {
    font-size: 15px;
  }

  .snippet {
    font-size: 13px;
  }
}

@media (max-width: 480px) {
  .tab {
    padding: 8px 14px;
    font-size: 13px;
  }

  .advanced-options {
    padding: 10px;
  }

  .result-item {
    padding: 10px 0;
  }

  .empty-hint {
    padding: 30px 16px;
    font-size: 13px;
  }
}
</style>
