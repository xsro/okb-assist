<template>
  <div v-if="visible" class="qb-overlay" @click.self="close">
    <div class="qb-modal">
      <div class="qb-header">
        <h3>🔧 高级搜索与显示设置（Web of Science 风格）</h3>
        <button class="qb-close" @click="close" title="关闭">×</button>
      </div>

      <!-- 选项卡 -->
      <div class="qb-tabs">
        <button
          class="qb-tab"
          :class="{ active: activeTab === 'search' }"
          @click="activeTab = 'search'"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>
          </svg>
          检索式
        </button>
        <button
          class="qb-tab"
          :class="{ active: activeTab === 'builder' }"
          @click="openBuilderTab"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <line x1="8" y1="6" x2="21" y2="6"/>
            <line x1="8" y1="12" x2="21" y2="12"/>
            <line x1="8" y1="18" x2="21" y2="18"/>
            <circle cx="4" cy="6" r="1"/>
            <circle cx="4" cy="12" r="1"/>
            <circle cx="4" cy="18" r="1"/>
          </svg>
          Query Builder
        </button>
        <button
          class="qb-tab"
          :class="{ active: activeTab === 'columns' }"
          @click="activeTab = 'columns'"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <rect x="3" y="3" width="18" height="18" rx="2" ry="2"/>
            <line x1="3" y1="9" x2="21" y2="9"/>
            <line x1="9" y1="3" x2="9" y2="21"/>
            <line x1="15" y1="3" x2="15" y2="21"/>
          </svg>
          列管理
        </button>
        <button
          class="qb-tab"
          :class="{ active: activeTab === 'actions' }"
          @click="activeTab = 'actions'"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <rect x="3" y="3" width="7" height="7" rx="1"/>
            <rect x="14" y="3" width="7" height="7" rx="1"/>
            <rect x="3" y="14" width="7" height="7" rx="1"/>
            <rect x="14" y="14" width="7" height="7" rx="1"/>
          </svg>
          按钮管理
        </button>
      </div>

      <!-- 检索式面板 -->
      <div v-show="activeTab === 'search'" class="qb-body">
        <!-- 检索式编辑框 -->
        <div class="qb-section">
          <label class="qb-label">检索式</label>
          <textarea
            ref="editorRef"
            v-model="draft"
            class="qb-editor"
            :class="{ 'is-invalid': !!error }"
            rows="4"
            spellcheck="false"
            placeholder='TS=(transformer OR "deep learning") AND PY=2020-2023'
            @keydown.ctrl.enter.prevent="apply"
            @keydown.meta.enter.prevent="apply"
          ></textarea>
          <div class="qb-status" :class="error ? 'is-error' : 'is-ok'">
            <template v-if="!draft.trim()">空检索式：应用后显示全部文献</template>
            <template v-else-if="error">
              ⚠ {{ error.message }}
              <span v-if="error.position !== undefined" class="qb-status-pos">
                （第 {{ error.position + 1 }} 个字符附近）
              </span>
            </template>
            <template v-else>
              ✓ 语法正确 · 共 {{ parsed.conditions.length }} 个条件
              <span v-if="parsed.conditions.length === 0" class="qb-status-pos">
                （只有排序指令）
              </span>
            </template>
          </div>
        </div>

        <!-- 字段标签 -->
        <div class="qb-section">
          <label class="qb-label">插入字段标签</label>
          <div class="qb-chips">
            <button
              v-for="f in WOS_FIELD_PALETTE"
              :key="f.tag"
              class="qb-ins"
              :title="`${f.label}：${f.hint}`"
              @click="insertText(`${f.tag}=`)"
            >{{ f.tag }}</button>
          </div>
        </div>

        <!-- 运算符 / 通配符 -->
        <div class="qb-section">
          <label class="qb-label">布尔运算符与通配符</label>
          <div class="qb-chips">
            <button
              v-for="op in WOS_OPERATORS"
              :key="op"
              class="qb-ins is-op"
              :title="op === 'AND' ? '并且' : op === 'OR' ? '或者' : '排除'"
              @click="insertText(op)"
            >{{ op }}</button>
            <button class="qb-ins" title="括号分组（优先级）" @click="insertText('( ')">(</button>
            <button class="qb-ins" title="括号分组（优先级）" @click="insertText(' )')">)</button>
            <button class="qb-ins is-wild" title="任意字符（0 或多个）" @click="insertText('*')">*</button>
            <button class="qb-ins is-wild" title="单个字符" @click="insertText('?')">?</button>
            <button class="qb-ins" title="给选中的文本包上引号（含空格的值必须加引号）" @click="quoteSelection">“ ”</button>
          </div>
        </div>

        <!-- 已识别条件 -->
        <div v-if="parsed.conditions.length" class="qb-section">
          <label class="qb-label">已识别条件</label>
          <div class="qb-cond-list">
            <span
              v-for="(c, i) in parsed.conditions"
              :key="i"
              class="qb-cond"
              :class="{ 'is-negated': c.negated }"
            >
              <b>{{ c.tag }}</b>: {{ c.value }}
            </span>
          </div>
        </div>

        <!-- 示例 -->
        <div class="qb-section">
          <label class="qb-label">示例</label>
          <div class="qb-examples">
            <button
              v-for="ex in WOS_EXAMPLES"
              :key="ex.query"
              class="qb-example"
              :title="ex.query"
              @click="draft = ex.query"
            >{{ ex.label }}</button>
          </div>
        </div>

        <!-- 语法说明：指向使用文档 -->
        <div class="qb-section">
          <p class="qb-hint qb-docs-tip">
            完整语法说明请见
            <router-link to="/assist/docs/search">使用文档 → 高级搜索语法</router-link>。
          </p>
        </div>
      </div>

      <!-- Query Builder 面板（可视化条件行，与检索式文本实时双向同步） -->
      <div v-show="activeTab === 'builder'" class="qb-body">
        <p class="qb-hint">
          逐条添加条件（字段 + 运算符 + 值），用 AND / OR 连接、勾选 NOT 取反；改动会实时同步到「检索式」文本，
          在「检索式」里修改也会自动还原成条件行。
        </p>

        <div v-if="builderNotice" class="qb-notice">⚠ {{ builderNotice }}</div>

        <div class="qb-section">
          <label class="qb-label">查询条件</label>
          <div v-if="rows.length === 0" class="qb-rows-empty">
            还没有条件，点击下方「＋ 添加条件」开始构建
          </div>
          <div v-else class="qb-rows">
            <div v-for="(row, idx) in rows" :key="row.id" class="qb-row">
              <div class="qb-row-top">
                <select
                  v-if="idx > 0"
                  v-model="row.connector"
                  class="qb-calc qb-row-conn"
                  title="与前一个条件的连接方式"
                >
                  <option value="AND">AND</option>
                  <option value="OR">OR</option>
                </select>
                <span v-else class="qb-row-first">条件</span>
                <label class="qb-row-not" title="排除这个条件（NOT）">
                  <input v-model="row.negated" type="checkbox" />
                  NOT
                </label>
                <button
                  class="qb-row-del"
                  type="button"
                  title="删除条件"
                  @click="removeRow(idx)"
                >✕</button>
              </div>
              <div class="qb-row-main">
                <select
                  v-model="row.tag"
                  class="qb-calc qb-row-field"
                  :title="fieldHint(row.tag)"
                  @change="onTagChange(row)"
                >
                  <option v-for="f in WOS_FIELD_PALETTE" :key="f.tag" :value="f.tag">
                    {{ f.tag }} · {{ f.label }}
                  </option>
                </select>
                <select
                  v-if="isNumberRow(row.tag)"
                  v-model="row.op"
                  class="qb-calc qb-row-op"
                  title="比较运算符"
                >
                  <option value="=">=</option>
                  <option value=">">&gt;</option>
                  <option value=">=">&gt;=</option>
                  <option value="<">&lt;</option>
                  <option value="<=">&lt;=</option>
                </select>
                <span v-else class="qb-row-eq">=</span>
                <select
                  v-if="fieldKind(row.tag) === 'state'"
                  v-model="row.value"
                  class="qb-calc qb-row-value"
                >
                  <option value="">请选择…</option>
                  <option v-for="v in WOS_STATE_VALUES" :key="v" :value="v">{{ v }}</option>
                </select>
                <select
                  v-else-if="fieldKind(row.tag) === 'health'"
                  v-model="row.value"
                  class="qb-calc qb-row-value"
                >
                  <option value="">请选择…</option>
                  <option v-for="v in WOS_HEALTH_VALUES" :key="v" :value="v">{{ v }}</option>
                </select>
                <select
                  v-else-if="fieldKind(row.tag) === 'enum'"
                  v-model="row.value"
                  class="qb-calc qb-row-value"
                >
                  <option value="">请选择…</option>
                  <option v-for="o in enumOptionsFor(row)" :key="o.value" :value="o.value">
                    {{ o.label }}（{{ o.value }}）
                  </option>
                </select>
                <input
                  v-else
                  v-model="row.value"
                  type="text"
                  class="qb-calc qb-row-value qb-row-input"
                  :placeholder="fieldHint(row.tag)"
                  spellcheck="false"
                />
              </div>
            </div>
          </div>
          <button class="btn btn-outline qb-add-row" type="button" @click="addRow">＋ 添加条件</button>
        </div>

        <div class="qb-section">
          <label class="qb-label">排序（可选）</label>
          <div class="qb-sort-row">
            <select v-model="builderSortBy" class="qb-calc">
              <option value="">不排序</option>
              <option v-for="o in BUILDER_SORT_OPTIONS" :key="o.value" :value="o.value">{{ o.label }}</option>
            </select>
            <select v-model="builderSortOrder" class="qb-calc" :disabled="!builderSortBy">
              <option value="">默认</option>
              <option value="asc">升序 asc</option>
              <option value="desc">降序 desc</option>
            </select>
          </div>
        </div>

        <div class="qb-section">
          <label class="qb-label">生成的检索式</label>
          <pre class="qb-preview">{{ draft || '（空）' }}</pre>
          <div class="qb-status" :class="error ? 'is-error' : 'is-ok'">
            <template v-if="!draft.trim()">空检索式：应用后显示全部文献</template>
            <template v-else-if="error">
              ⚠ {{ error.message }}
              <span v-if="error.position !== undefined" class="qb-status-pos">
                （第 {{ error.position + 1 }} 个字符附近）
              </span>
            </template>
            <template v-else>
              ✓ 语法正确 · 共 {{ parsed.conditions.length }} 个条件
            </template>
          </div>
        </div>

        <div class="qb-section">
          <p class="qb-hint qb-docs-tip">
            完整语法说明请见
            <router-link to="/assist/docs/search">使用文档 → 高级搜索语法</router-link>。
          </p>
        </div>
      </div>

      <!-- 列管理面板 -->
      <div v-show="activeTab === 'columns'" class="qb-body qb-body-columns">
        <div class="qb-section">
          <label class="qb-label">表格显示列</label>
          <p class="qb-hint">勾选需要在文献列表中显示的列</p>
          <div class="qb-col-list">
            <div
              v-for="col in allColumns"
              :key="col.key"
              class="qb-col-item"
              :class="{ 'qb-col-disabled': col.always }"
            >
              <label>
                <input
                  type="checkbox"
                  :checked="visibleColumns[col.key]"
                  :disabled="col.always"
                  @change="toggleColumn(col.key)"
                />
                <span class="qb-col-label">{{ col.label }}</span>
                <span v-if="col.always" class="qb-col-always">始终显示</span>
              </label>
            </div>
          </div>
        </div>
      </div>

      <!-- 操作按钮管理面板 -->
      <div v-show="activeTab === 'actions'" class="qb-body qb-body-columns">
        <div class="qb-section">
          <label class="qb-label">操作按钮</label>
          <p class="qb-hint">勾选需要在文献列表「操作」列显示的按钮（权限限制不受影响：管理仅 admin 可见，无 DOI 时不显示 DOI 按钮）</p>
          <div class="qb-col-list">
            <div v-for="act in allActions" :key="act.key" class="qb-col-item">
              <label>
                <input
                  type="checkbox"
                  :checked="visibleActions[act.key]"
                  @change="toggleAction(act.key)"
                />
                <span class="qb-col-label">{{ act.label }}</span>
                <span class="qb-col-always">{{ act.hint }}</span>
              </label>
            </div>
          </div>
        </div>
      </div>

      <div class="qb-footer">
        <template v-if="activeTab === 'search' || activeTab === 'builder'">
          <button class="btn btn-primary" :disabled="!!error" @click="apply">✅ 应用搜索</button>
          <button class="btn btn-outline" @click="close">取消</button>
        </template>
        <button v-else class="btn btn-primary" @click="close">✅ 完成</button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, nextTick, watch } from 'vue'
import {
  parseWosQuery,
  findWosField,
  WOS_FIELD_PALETTE,
  WOS_OPERATORS,
  WOS_EXAMPLES,
  WOS_STATE_VALUES,
  WOS_HEALTH_VALUES
} from '@/utils/wosQuery'
import { DOC_TYPE_OPTIONS } from '@/utils/docType'

type BuilderOp = '=' | '>' | '>=' | '<' | '<='
interface BuilderRow {
  id: number
  /** 与前一个条件的连接方式（第一个条件忽略） */
  connector: 'AND' | 'OR'
  negated: boolean
  tag: string
  op: BuilderOp
  value: string
}

/** 排序下拉：value 与 `parseWosQuery().sortBy` 的归一化值一致 */
const BUILDER_SORT_OPTIONS: { value: string; label: string }[] = [
  { value: 'year', label: '年份 PY' },
  { value: 'title', label: '标题 TI' },
  { value: 'authors', label: '作者 AU' },
  { value: 'journal', label: '期刊 SO' },
  { value: 'doc_type', label: '文献类型 DT' },
  { value: 'id', label: '文献 ID' },
  { value: 'pdf_size', label: 'PDF 大小 filesize_pdf' },
  { value: 'md_size', label: 'MD 大小 filesize_md' },
  { value: 'zip_size', label: 'ZIP 大小 filesize_zip' },
  { value: 'updated_at', label: '更新时间 updated_at' }
]
const SORT_TAG_MAP: Record<string, string> = {
  year: 'PY',
  title: 'TI',
  authors: 'AU',
  journal: 'SO',
  doc_type: 'DT',
  id: 'ID',
  pdf_size: 'filesize_pdf',
  md_size: 'filesize_md',
  zip_size: 'filesize_zip'
}

interface ColumnDef {
  key: string
  label: string
  always?: boolean
}

/** 操作按钮定义（与列定义同形，label 是按钮文字，hint 是右侧说明） */
interface ActionDef {
  key: string
  label: string
  hint?: string
}

defineProps<{
  allColumns: ColumnDef[]
  visibleColumns: Record<string, boolean>
  toggleColumn: (key: string) => void
  allActions: ActionDef[]
  visibleActions: Record<string, boolean>
  toggleAction: (key: string) => void
}>()

const activeTab = ref<'search' | 'builder' | 'columns' | 'actions'>('search')
const visible = ref(false)
/** 检索式草稿（唯一状态；构建器与它实时双向同步） */
const draft = ref('')
const editorRef = ref<HTMLTextAreaElement | null>(null)

// ── Query Builder 状态 ──────────────────────────────────
const rows = ref<BuilderRow[]>([])
const builderSortBy = ref('')
const builderSortOrder = ref<'' | 'asc' | 'desc'>('')
const builderNotice = ref('')
let rowSeq = 0
/** 防同步回环：从文本解析条件行时置位，从条件行生成文本时置位 */
let applyingFromText = false
let applyingFromRows = false

/** 切到 Query Builder：空白且无检索式时先给一行，避免空面板 */
function openBuilderTab() {
  activeTab.value = 'builder'
  if (rows.value.length === 0 && !draft.value.trim()) addRow()
}

function addRow() {
  rows.value.push({
    id: ++rowSeq,
    connector: 'AND',
    negated: false,
    tag: 'TS',
    op: '=',
    value: ''
  })
}

function removeRow(index: number) {
  rows.value.splice(index, 1)
}

function fieldKind(tag: string) {
  return findWosField(tag)?.kind || 'text'
}

function fieldHint(tag: string) {
  return findWosField(tag)?.hint || ''
}

function isNumberRow(tag: string) {
  return fieldKind(tag) === 'number'
}

function enumOptionsFor(row: BuilderRow) {
  if (row.value && !DOC_TYPE_OPTIONS.some((o) => o.value === row.value)) {
    return [...DOC_TYPE_OPTIONS, { value: row.value, label: `${row.value}（原值）` }]
  }
  return DOC_TYPE_OPTIONS
}

/** 切换字段后：运算符复位；枚举类字段的旧值不再适用则清空 */
function onTagChange(row: BuilderRow) {
  row.op = '='
  const kind = fieldKind(row.tag)
  if (kind === 'state' || kind === 'health' || kind === 'enum') {
    row.value = ''
  }
}

/** 值含空白 / 括号 / 引号 / 布尔词时必须加引号 */
function quoteWosValue(raw: string): string {
  const v = raw.trim()
  if (!v) return v
  if (/[\s()"']/.test(v) || /^(and|or|not)$/i.test(v)) {
    return `"${v.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`
  }
  return v
}

/** 条件行 + 排序 → WoS 检索式文本（空值的行被忽略） */
function serializeBuilder(): string {
  const parts: string[] = []
  const filled = rows.value.filter((r) => r.value.trim() !== '')
  filled.forEach((r, idx) => {
    const cond = `${r.tag}${r.op || '='}${quoteWosValue(r.value)}`
    if (idx === 0) {
      parts.push(r.negated ? `NOT ${cond}` : cond)
    } else {
      parts.push(`${r.connector} ${r.negated ? 'NOT ' : ''}${cond}`)
    }
  })
  const sortTag = SORT_TAG_MAP[builderSortBy.value] || builderSortBy.value
  if (sortTag) {
    parts.push(`SORT=${sortTag}`)
    if (builderSortOrder.value) parts.push(`ORDER=${builderSortOrder.value}`)
  }
  return parts.join(' ')
}

/** 文本 → 条件行（仅语法正确时同步；含括号时给出提示） */
function syncRowsFromDraft() {
  const res = parseWosQuery(draft.value)
  if (!res.ok) {
    builderNotice.value = '检索式存在语法错误，构建器暂未同步（修正后会自动同步）'
    return
  }
  builderNotice.value = res.flat
    ? ''
    : '当前检索式含括号分组，构建器已按平面条件近似显示；在构建器中修改会按 AND/OR 优先级重写检索式'

  const nextRows: BuilderRow[] = res.conditions.map((c) => {
    const field = findWosField(c.tag)
    let op: BuilderOp = '='
    let value = c.value
    if (field?.kind === 'number') {
      const m = /^(>=|<=|>|<)([\s\S]*)$/.exec(value)
      if (m) {
        op = m[1] as BuilderOp
        value = m[2]
      }
    }
    return {
      id: ++rowSeq,
      connector: c.connector === 'OR' ? 'OR' : 'AND',
      negated: c.negated,
      tag: c.tag,
      op,
      value
    }
  })

  applyingFromText = true
  rows.value = nextRows
  builderSortBy.value = res.sortBy || ''
  builderSortOrder.value = res.sortOrder || ''
  applyingFromText = false
}

watch(
  rows,
  () => {
    if (applyingFromText) return
    builderNotice.value = ''
    applyingFromRows = true
    draft.value = serializeBuilder()
    applyingFromRows = false
  },
  { deep: true, flush: 'sync' }
)

watch(
  [builderSortBy, builderSortOrder],
  () => {
    if (applyingFromText) return
    builderNotice.value = ''
    applyingFromRows = true
    draft.value = serializeBuilder()
    applyingFromRows = false
  },
  { flush: 'sync' }
)

watch(
  draft,
  () => {
    if (applyingFromRows) return
    syncRowsFromDraft()
  },
  { flush: 'sync' }
)



/** 实时校验：解析结果 / 错误（后端仍会再校验一次） */
const parsed = computed(() => parseWosQuery(draft.value))
const error = computed(() => (parsed.value.ok ? undefined : parsed.value.error))

let resolveFn: ((query: string | null) => void) | null = null

/** 在光标处插入文本（必要时自动补空格） */
function insertText(text: string) {
  const el = editorRef.value
  if (!el) {
    draft.value += text
    return
  }
  const start = el.selectionStart ?? draft.value.length
  const end = el.selectionEnd ?? start
  const before = draft.value.slice(0, start)
  const selected = draft.value.slice(start, end)
  const after = draft.value.slice(end)

  const padBefore = before && !/[\s(]$/.test(before) ? ' ' : ''
  const padAfter = after && !/^[\s)]/.test(after) ? ' ' : ''
  // 有选中内容时不覆盖它：插入点放在选区之前
  draft.value = `${before}${padBefore}${text}${padAfter}${selected}${after}`

  const caret = (before + padBefore + text).length
  nextTick(() => {
    el.focus()
    el.setSelectionRange(caret, caret)
  })
}

/** 给选中的文本包上双引号（含空格的值必须加引号） */
function quoteSelection() {
  const el = editorRef.value
  if (!el) return
  const start = el.selectionStart ?? 0
  const end = el.selectionEnd ?? 0
  if (start === end) {
    insertText('""')
    return
  }
  const selected = draft.value.slice(start, end).replace(/^"|"$/g, '')
  const before = draft.value.slice(0, start)
  const after = draft.value.slice(end)
  draft.value = `${before}"${selected}"${after}`
  const caret = start + selected.length + 2
  nextTick(() => {
    el.focus()
    el.setSelectionRange(caret, caret)
  })
}

/** 打开构建器，可传入初始检索式。返回检索式或 null（取消时）。 */
function show(initialQuery = ''): Promise<string | null> {
  draft.value = (initialQuery || '').trim()
  // 初始文本可能和上次相同（不会触发 watch），显式同步一次条件行
  syncRowsFromDraft()
  activeTab.value = 'search'
  visible.value = true
  nextTick(() => {
    const el = editorRef.value
    if (!el) return
    el.focus()
    el.setSelectionRange(draft.value.length, draft.value.length)
  })
  return new Promise((resolve) => {
    resolveFn = resolve
  })
}

function close() {
  visible.value = false
  resolveFn?.(null)
}

function apply() {
  if (error.value) return
  visible.value = false
  resolveFn?.(draft.value.trim())
}

defineExpose({ show })
</script>

<style scoped>
/* ── 遮罩层 ──────────────────────────────────────────── */
.qb-overlay {
  position: fixed;
  inset: 0;
  z-index: 1000;
  background: rgba(0, 0, 0, 0.45);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

/* ── 模态框 ──────────────────────────────────────────── */
.qb-modal {
  background: var(--bg-white, #fff);
  border-radius: 12px;
  width: 100%;
  max-width: 680px;
  max-height: calc(100vh - 40px);
  display: flex;
  flex-direction: column;
  box-shadow: 0 16px 48px rgba(0, 0, 0, 0.2);
  overflow: hidden;
}

.qb-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 16px 20px 12px;
  border-bottom: 1px solid var(--border, #e0e0e0);
}

.qb-header h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
}

.qb-close {
  background: none;
  border: none;
  font-size: 22px;
  color: var(--text-secondary, #666);
  cursor: pointer;
  padding: 0 4px;
  line-height: 1;
  border-radius: 4px;
}
.qb-close:hover {
  background: var(--bg, #f5f5f5);
  color: var(--text, #333);
}

/* ── 选项卡 ──────────────────────────────────────────── */
.qb-tabs {
  display: flex;
  border-bottom: 1px solid var(--border, #e0e0e0);
  padding: 0 20px;
  gap: 0;
  /* 三个选项卡在小屏放不下时横向滚动，不挤压文字 */
  overflow-x: auto;
  scrollbar-width: thin;
}

.qb-tab {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 10px 16px;
  border: none;
  border-bottom: 2px solid transparent;
  background: transparent;
  font-size: 14px;
  font-family: inherit;
  color: var(--text-secondary, #666);
  cursor: pointer;
  transition: all 0.15s;
  margin-bottom: -1px;
  white-space: nowrap;
}
.qb-tab:hover {
  color: var(--text, #333);
  background: var(--bg, #f5f5f5);
}
.qb-tab.active {
  color: var(--primary, #1976d2);
  border-bottom-color: var(--primary, #1976d2);
  font-weight: 500;
}
.qb-tab svg {
  flex-shrink: 0;
}

/* ── 面板 ────────────────────────────────────────────── */
.qb-body {
  padding: 16px 20px;
  overflow-y: auto;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.qb-body-columns {
  min-height: 200px;
}

.qb-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.qb-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary, #666);
  text-transform: uppercase;
  letter-spacing: 0.3px;
}

.qb-hint {
  font-size: 12px;
  color: var(--text-secondary, #666);
  margin: 0;
  line-height: 1.6;
}
.qb-hint code {
  padding: 1px 4px;
  border-radius: 3px;
  background: var(--bg, #f5f5f5);
  font-size: 12px;
}

/* ── 检索式编辑框 ────────────────────────────────────── */
.qb-editor {
  width: 100%;
  box-sizing: border-box;
  padding: 10px 12px;
  border: 1px solid var(--border, #e0e0e0);
  border-radius: 6px;
  font-family: 'SF Mono', 'Fira Code', 'Cascadia Code', Consolas, monospace;
  font-size: 13px;
  line-height: 1.6;
  color: var(--text, #333);
  background: var(--bg-white, #fff);
  resize: vertical;
  outline: none;
  transition: border-color 0.15s;
}
.qb-editor:focus {
  border-color: var(--primary, #1976d2);
  box-shadow: 0 0 0 2px rgba(25, 118, 210, 0.1);
}
.qb-editor.is-invalid {
  border-color: var(--danger, #f44336);
}
.qb-editor.is-invalid:focus {
  box-shadow: 0 0 0 2px rgba(244, 67, 54, 0.12);
}

.qb-status {
  font-size: 12px;
  line-height: 1.6;
}
.qb-status.is-ok {
  color: #2e7d32;
}
.qb-status.is-error {
  color: #c62828;
}
.qb-status-pos {
  color: var(--text-secondary, #666);
}

/* ── 标签 / 运算符按钮 ───────────────────────────────── */
.qb-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.qb-ins {
  padding: 4px 10px;
  border: 1px solid var(--border, #e0e0e0);
  border-radius: 6px;
  background: var(--bg-white, #fff);
  color: var(--text, #333);
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
  font-size: 12px;
  cursor: pointer;
  transition: all 0.12s;
  min-height: 28px;
}
.qb-ins:hover {
  border-color: var(--primary, #1976d2);
  color: var(--primary, #1976d2);
  background: var(--primary-light, #e3f2fd);
}
.qb-ins.is-op {
  color: #e65100;
  font-weight: 700;
}
.qb-ins.is-wild {
  color: #b8860b;
  font-weight: 700;
}

/* ── 已识别条件 ──────────────────────────────────────── */
.qb-cond-list {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.qb-cond {
  padding: 3px 9px;
  border-radius: 12px;
  background: var(--primary-light, #e3f2fd);
  border: 1px solid var(--primary, #1976d2);
  color: var(--primary, #1976d2);
  font-size: 12px;
  word-break: break-all;
}
.qb-cond.is-negated {
  background: rgba(244, 67, 54, 0.08);
  border-color: var(--danger, #f44336);
  color: #c62828;
}

/* ── 示例 ────────────────────────────────────────────── */
.qb-examples {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.qb-example {
  padding: 4px 10px;
  border: 1px dashed var(--border, #e0e0e0);
  border-radius: 6px;
  background: transparent;
  color: var(--text-secondary, #666);
  font-size: 12px;
  cursor: pointer;
}
.qb-example:hover {
  border-color: var(--primary, #1976d2);
  color: var(--primary, #1976d2);
}

/* ── 语法说明（跳转使用文档） ────────────────────────── */
.qb-docs-tip a {
  color: var(--primary, #1976d2);
  text-decoration: none;
  font-weight: 600;
}
.qb-docs-tip a:hover {
  text-decoration: underline;
}

/* ── 列管理 ──────────────────────────────────────────── */
.qb-col-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.qb-col-item {
  padding: 4px 0;
}
.qb-col-item label {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 14px;
  cursor: pointer;
  padding: 6px 10px;
  border-radius: 6px;
  color: var(--text, #333);
  transition: background 0.12s;
  user-select: none;
}
.qb-col-item label:hover {
  background: var(--bg, #f5f5f5);
}
.qb-col-item input[type="checkbox"] {
  accent-color: var(--primary, #1976d2);
  cursor: pointer;
}

.qb-col-disabled {
  opacity: 0.5;
  pointer-events: none;
}

.qb-col-label {
  flex: 1;
}

.qb-col-always {
  font-size: 11px;
  color: var(--text-tertiary, #999);
  font-style: italic;
}

/* ── 按钮栏 ──────────────────────────────────────────── */
.qb-footer {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  padding: 12px 20px 16px;
  border-top: 1px solid var(--border, #e0e0e0);
}

/* ── Query Builder ───────────────────────────────────── */
.qb-notice {
  padding: 8px 10px;
  border-radius: 6px;
  background: rgba(255, 152, 0, 0.12);
  border: 1px solid rgba(255, 152, 0, 0.45);
  color: #a15c00;
  font-size: 12px;
  line-height: 1.5;
}

.qb-rows-empty {
  padding: 16px;
  border: 1px dashed var(--border, #e0e0e0);
  border-radius: 8px;
  color: var(--text-secondary, #666);
  font-size: 13px;
  text-align: center;
}

.qb-rows {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.qb-row {
  border: 1px solid var(--border, #e0e0e0);
  border-radius: 8px;
  padding: 8px 10px;
  background: var(--bg, #fafafa);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.qb-row-top {
  display: flex;
  align-items: center;
  gap: 8px;
}

.qb-row-first {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary, #666);
  text-transform: uppercase;
  letter-spacing: 0.3px;
  width: 64px;
}

.qb-row-not {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  color: #c62828;
  cursor: pointer;
  user-select: none;
}

.qb-row-not input {
  accent-color: var(--danger, #f44336);
  cursor: pointer;
}

.qb-row-del {
  margin-left: auto;
  border: none;
  background: transparent;
  color: var(--text-secondary, #999);
  cursor: pointer;
  font-size: 13px;
  padding: 2px 6px;
  border-radius: 4px;
}
.qb-row-del:hover {
  background: rgba(244, 67, 54, 0.12);
  color: var(--danger, #f44336);
}

.qb-row-main {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
}

.qb-calc {
  padding: 5px 8px;
  border: 1px solid var(--border, #e0e0e0);
  border-radius: 6px;
  background: var(--bg-white, #fff);
  color: var(--text, #333);
  font-size: 13px;
  font-family: inherit;
  outline: none;
  height: 32px;
  box-sizing: border-box;
  min-width: 0;
}
.qb-calc:focus {
  border-color: var(--primary, #1976d2);
  box-shadow: 0 0 0 2px rgba(25, 118, 210, 0.1);
}
.qb-calc:disabled {
  opacity: 0.55;
}

.qb-row-conn {
  width: 70px;
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
  font-size: 12px;
  font-weight: 700;
  color: #e65100;
}

.qb-row-field {
  flex: 1 1 180px;
  min-width: 140px;
}

.qb-row-op {
  width: 62px;
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
}

.qb-row-eq {
  width: 14px;
  text-align: center;
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
  color: var(--text-secondary, #666);
  flex-shrink: 0;
}

.qb-row-value {
  flex: 2 1 180px;
  min-width: 140px;
  width: 100%;
}

.qb-row-input {
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
  font-size: 12.5px;
}

.qb-add-row {
  align-self: flex-start;
  margin-top: 4px;
  font-size: 13px;
}

.qb-sort-row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.qb-sort-row .qb-calc {
  flex: 1 1 150px;
}

.qb-preview {
  margin: 0;
  padding: 10px 12px;
  border: 1px solid var(--border, #e0e0e0);
  border-radius: 6px;
  background: var(--bg, #f5f5f5);
  color: var(--text, #333);
  font-family: 'SF Mono', 'Fira Code', Consolas, monospace;
  font-size: 12.5px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-all;
  min-height: 34px;
}

/* ── 响应式 ──────────────────────────────────────────── */
@media (max-width: 480px) {
  .qb-modal {
    max-height: calc(100vh - 20px);
  }
  .qb-overlay {
    padding: 10px;
  }
}
</style>
