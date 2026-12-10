<template>
  <div class="notes-view">
    <!-- 顶部工具栏 -->
    <header class="nv-bar">
      <div class="nv-bar-title">
        <h2>笔记</h2>
        <span class="nv-count">共 {{ total }} 篇</span>
      </div>
      <div class="nv-bar-actions">
        <input
          v-model="keyword"
          class="nv-search"
          type="search"
          placeholder="搜索标题或正文"
          aria-label="搜索笔记"
        />
        <button class="nv-chip" :class="{ active: onlyMine }" @click="onlyMine = !onlyMine">
          只看我的
        </button>
        <button class="btn btn-sm" :disabled="listLoading" title="刷新列表" @click="reloadList()">
          ↻
        </button>
        <button class="btn btn-sm" @click="startNew">＋ 新建笔记</button>
      </div>
    </header>

    <div class="nv-body">
      <!-- 左：笔记列表 -->
      <aside v-show="!isMobile || listOpen" class="nv-list">
        <div v-if="listLoading && !notes.length" class="nv-list-hint">加载中…</div>
        <div v-else-if="!notes.length" class="nv-list-hint">
          {{ keyword || onlyMine ? '没有匹配的笔记' : '还没有笔记，点「新建笔记」开始写' }}
        </div>
        <button
          v-for="item in notes"
          :key="item.id"
          class="nv-item"
          :class="{ active: selected && selected.id === item.id }"
          @click="openNote(item.id)"
        >
          <div class="nv-item-title">{{ item.title || '无标题笔记' }}</div>
          <div class="nv-item-excerpt">{{ item.excerpt || '（空笔记）' }}</div>
          <div class="nv-item-meta">
            <span class="nv-badge" :class="`perm-${item.permission}`">
              {{ permissionLabel(item.permission) }}
            </span>
            <span class="nv-item-owner">{{ item.owner_name }}</span>
            <span class="nv-item-time">{{ formatTime(item.updated_at) }}</span>
          </div>
        </button>
      </aside>

      <!-- 右：阅读 / 编辑 -->
      <section v-show="!isMobile || !listOpen" class="nv-main">
        <!-- 空状态 -->
        <div v-if="!selected && !creating" class="nv-empty">
          <div class="nv-empty-icon">🗒️</div>
          <p class="nv-empty-title">选择左侧笔记，或新建一篇</p>
          <button class="btn" @click="startNew">＋ 新建笔记</button>
        </div>

        <template v-else>
          <!-- 标题行 -->
          <div class="nv-head">
            <button v-if="isMobile" class="btn btn-sm btn-outline" @click="listOpen = true">← 列表</button>
            <input
              v-if="editing"
              v-model="draft.title"
              class="nv-title-input"
              maxlength="200"
              placeholder="笔记标题（留空则取正文首行）"
            />
            <h3 v-else class="nv-title">{{ selected?.title || '无标题笔记' }}</h3>

            <div class="nv-head-actions">
              <span v-if="dirty" class="nv-dirty">● 未保存</span>

              <select
                v-if="editing && canChangePermission"
                v-model="draft.permission"
                class="nv-select"
                title="编辑权限"
              >
                <option v-for="opt in permissions" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
              <span v-else class="nv-badge" :class="`perm-${draft.permission}`">
                {{ permissionLabel(draft.permission) }}
              </span>
              <span v-if="!editing && selected && !selected.can_edit" class="nv-readonly">只读</span>

              <template v-if="editing">
                <button class="btn btn-sm btn-outline" :disabled="!dirty || saving" @click="resetDraft">
                  重置
                </button>
                <button class="btn btn-sm" :disabled="!dirty || saving" @click="save(false)">
                  {{ saving ? '保存中…' : '保存' }}
                </button>
              </template>
              <button
                v-else
                class="btn btn-sm"
                :disabled="!selected?.can_edit"
                :title="selected?.can_edit ? '编辑内容' : '该笔记的编辑权限不允许你修改'"
                @click="startEdit"
              >
                编辑
              </button>

              <button
                v-if="selected?.can_delete"
                class="btn btn-sm btn-outline-danger"
                :disabled="saving"
                @click="removeCurrent"
              >
                删除
              </button>
            </div>
          </div>

          <!-- 元信息 -->
          <div v-if="selected" class="nv-info">
            <span>创建者 {{ selected.owner_name }}</span>
            <span>{{ formatTime(selected.created_at) }}</span>
            <span v-if="selected.updated_by && selected.updated_by !== selected.owner_name">
              最后由 {{ selected.updated_by }} 修改
            </span>
            <span>{{ editing ? draft.content.length : selected.content_chars }} 字</span>
            <span class="nv-info-perm">{{ permissionDesc(draft.permission) }}</span>
          </div>

          <!-- 并发冲突 -->
          <div v-if="conflict" class="nv-conflict">
            <span>⚠ 这篇笔记已被他人修改（或你的版本已过期）。</span>
            <button class="nv-link" :disabled="saving" @click="reloadCurrent">重新载入</button>
            <button class="nv-link nv-link-danger" :disabled="saving" @click="save(true)">
              仍然覆盖
            </button>
          </div>

          <!-- 编辑器 / 阅读器 -->
          <div class="nv-editor">
            <AceEditor
              v-if="editing"
              v-model="draft.content"
              mode="markdown"
              theme="monokai"
              :font-size="14"
            />
            <div v-else class="nv-preview">
              <MarkdownViewer
                v-if="selected?.content"
                :content="selected.content"
                trusted
              />
              <p v-else class="nv-list-hint">这篇笔记还没有内容。</p>
            </div>
          </div>
        </template>
      </section>
    </div>

    <ConfirmDialog ref="confirmDlg" />
  </div>
</template>

<script setup lang="ts">
/**
 * NotesView — Markdown 笔记（/assist/notes）
 *
 * - 所有登录用户都能看到全部笔记（列表 + 正文），编辑权限由每篇笔记自己的
 *   `permission` 决定（不可编辑 / 仅创建者可编辑 / 所有人可编辑）；
 *   管理员是超级权限，任何笔记都能改、能删、能改权限。
 * - **权限判定不在这里重算**：直接用后端下发的 `can_edit` / `can_delete` / `mine`，
 *   避免前后端两套规则漂移（后端 `routers/notes.rs` 是唯一真相）。
 * - 编辑期用 `AceEditor`（自带 Markdown 分屏预览）；阅读态用 `MarkdownViewer`（KaTeX）。
 * - 并发：保存时带 `base_updated_at`，服务端发现别人改过就回 409 —— 页面给出
 *   「重新载入 / 仍然覆盖」两条出路；本地的未保存内容不会被静默丢掉。
 * - 移动端（≤768px）列表与正文二选一显示，选完笔记自动切到正文。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { onBeforeRouteLeave } from 'vue-router'
import AceEditor from '@/components/AceEditor.vue'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import MarkdownViewer from '@/components/MarkdownViewer.vue'
import { createNote, deleteNote, getNote, listNotes, updateNote } from '@/api/notes'
import type { Note, NoteMeta, NotePayload, NotePermission, NotePermissionOption } from '@/types/notes'
import { useToast } from '@/composables/useToast'
import { useDebounceFn } from '@/composables/useDebounce'
import { useResponsive } from '@/composables/useResponsive'
import { useTokenStore } from '@/stores/token'

const { showSuccess, showError } = useToast()
const { isMobile } = useResponsive()
const tokenStore = useTokenStore()
const confirmDlg = ref<InstanceType<typeof ConfirmDialog> | null>(null)

/** 服务端词表拉不到时的兜底（正常情况下用列表接口下发的 `permissions`） */
const FALLBACK_PERMISSIONS: NotePermissionOption[] = [
  {
    value: 'readonly',
    label: '不可编辑',
    desc: '内容锁定：任何人都不能修改（创建者仍可调整权限或删除）'
  },
  { value: 'owner', label: '仅创建者可编辑', desc: '只有创建者（和管理员）可以修改内容' },
  { value: 'all', label: '所有人可编辑', desc: '所有登录用户都可以修改内容' }
]

const notes = ref<NoteMeta[]>([])
const permissions = ref<NotePermissionOption[]>(FALLBACK_PERMISSIONS)
const total = ref(0)
const listLoading = ref(false)
const keyword = ref('')
const onlyMine = ref(false)
/** 移动端：列表 / 正文切换（桌面端忽略） */
const listOpen = ref(true)

/** 已保存的当前笔记（阅读态用它的正文） */
const selected = ref<Note | null>(null)
const draft = ref<{ title: string; content: string; permission: NotePermission }>({
  title: '',
  content: '',
  permission: 'owner'
})
/** 初始快照（JSON 字符串），用于判断是否有未保存修改 */
const baseline = ref('')
const creating = ref(false)
const editing = ref(false)
const saving = ref(false)
const conflict = ref(false)

function snapshot(): string {
  return JSON.stringify({
    title: draft.value.title,
    content: draft.value.content,
    permission: draft.value.permission
  })
}

const dirty = computed(() => editing.value && snapshot() !== baseline.value)

/** 改权限只允许创建者 / 管理员（后端同样会校验，这里只控制控件可见） */
const canChangePermission = computed(
  () => creating.value || selected.value?.mine === true || tokenStore.isAdmin
)

function permissionLabel(value: NotePermission | string): string {
  return permissions.value.find((p) => p.value === value)?.label || String(value)
}

function permissionDesc(value: NotePermission | string): string {
  return permissions.value.find((p) => p.value === value)?.desc || ''
}

function errorDetail(e: unknown, fallback: string): string {
  const err = e as { response?: { data?: { detail?: string } } }
  return err.response?.data?.detail || fallback
}

/** RFC3339 / SQLite 时间 → 本地 `YYYY-MM-DD HH:mm` */
function formatTime(raw: string): string {
  if (!raw) return ''
  const normalized = raw.includes('T') ? raw : `${raw.replace(' ', 'T')}Z`
  const date = new Date(normalized)
  if (Number.isNaN(date.getTime())) return raw
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours()
  )}:${pad(date.getMinutes())}`
}

// ── 列表 ────────────────────────────────────────────────

let listSeq = 0
async function reloadList() {
  const seq = ++listSeq
  listLoading.value = true
  try {
    const res = await listNotes({ q: keyword.value.trim(), mine: onlyMine.value })
    if (seq !== listSeq) return
    notes.value = res.notes
    total.value = res.total
    if (res.permissions?.length) permissions.value = res.permissions
  } catch (e) {
    if (seq === listSeq) showError(errorDetail(e, '加载笔记列表失败'))
  } finally {
    if (seq === listSeq) listLoading.value = false
  }
}

const searchDebounced = useDebounceFn(() => {
  void reloadList()
}, 300)

watch(keyword, () => searchDebounced())
watch(onlyMine, () => void reloadList())

// ── 选择 / 新建 / 编辑 ──────────────────────────────────

function applyNote(note: Note) {
  selected.value = note
  draft.value = {
    title: note.title,
    content: note.content,
    permission: note.permission
  }
  baseline.value = snapshot()
}

/** 有未保存修改时先确认 */
async function confirmDiscard(): Promise<boolean> {
  if (!dirty.value) return true
  const ok = await confirmDlg.value?.show(
    '放弃修改？',
    '当前笔记有未保存的修改，继续将丢弃这些改动。'
  )
  return ok === true
}

async function openNote(id: number) {
  if (selected.value?.id === id && editing.value) return
  if (!(await confirmDiscard())) return
  try {
    const note = await getNote(id)
    applyNote(note)
    editing.value = false
    creating.value = false
    conflict.value = false
    if (isMobile.value) listOpen.value = false
  } catch (e) {
    showError(errorDetail(e, '读取笔记失败'))
  }
}

function startNew() {
  selected.value = null
  creating.value = true
  editing.value = true
  conflict.value = false
  draft.value = { title: '', content: '', permission: 'owner' }
  baseline.value = snapshot()
  if (isMobile.value) listOpen.value = false
}

function startEdit() {
  if (!selected.value?.can_edit) return
  editing.value = true
  draft.value = {
    title: selected.value.title,
    content: selected.value.content,
    permission: selected.value.permission
  }
  baseline.value = snapshot()
  conflict.value = false
}

function resetDraft() {
  if (creating.value) {
    draft.value = { title: '', content: '', permission: 'owner' }
  } else if (selected.value) {
    draft.value = {
      title: selected.value.title,
      content: selected.value.content,
      permission: selected.value.permission
    }
  }
  baseline.value = snapshot()
  conflict.value = false
}

// ── 保存 / 删除 ─────────────────────────────────────────

/**
 * 保存：`force = true` 时不带 `base_updated_at`，用于「仍然覆盖」。
 * 新建走 POST，已有笔记走 PUT（带上读取时的 updated_at 做乐观并发）。
 */
async function save(force: boolean) {
  if (saving.value || !editing.value) return
  saving.value = true
  try {
    let saved: Note
    if (creating.value) {
      saved = await createNote({
        title: draft.value.title,
        content: draft.value.content,
        permission: draft.value.permission
      })
    } else if (selected.value) {
      // 只发真正改过的字段：内容锁（不可编辑）时把未变的标题/正文一起发上去
      // 会被服务端当成「改内容」挡掉（创建者解锁权限就发不出去）。
      const before = selected.value
      const body: NotePayload = {}
      if (draft.value.title !== before.title) body.title = draft.value.title
      if (draft.value.content !== before.content) body.content = draft.value.content
      if (draft.value.permission !== before.permission) body.permission = draft.value.permission
      if (!force) body.base_updated_at = before.updated_at
      saved = await updateNote(before.id, body)
    } else {
      return
    }
    applyNote(saved)
    creating.value = false
    // 存完若已无权编辑（例如刚把权限改成「不可编辑」），自动回到阅读态
    editing.value = saved.can_edit
    conflict.value = false
    showSuccess('已保存')
    void reloadList()
  } catch (e) {
    const err = e as { response?: { status?: number; data?: { detail?: string } } }
    if (err.response?.status === 409) {
      conflict.value = true
      showError(err.response.data?.detail || '笔记已被他人修改，请重新载入后再保存')
    } else {
      showError(errorDetail(e, '保存失败'))
    }
  } finally {
    saving.value = false
  }
}

async function reloadCurrent() {
  if (!selected.value) return
  try {
    applyNote(await getNote(selected.value.id))
    conflict.value = false
    showSuccess('已载入最新内容')
  } catch (e) {
    showError(errorDetail(e, '重新载入失败'))
  }
}

async function removeCurrent() {
  if (!selected.value) return
  const title = selected.value.title || '无标题笔记'
  const ok = await confirmDlg.value?.show('删除笔记？', `「${title}」将被删除，且不可恢复。`)
  if (ok !== true) return
  saving.value = true
  try {
    await deleteNote(selected.value.id)
    showSuccess('已删除')
    selected.value = null
    creating.value = false
    editing.value = false
    conflict.value = false
    draft.value = { title: '', content: '', permission: 'owner' }
    baseline.value = snapshot()
    void reloadList()
  } catch (e) {
    showError(errorDetail(e, '删除失败'))
  } finally {
    saving.value = false
  }
}

// ── 离开保护 ────────────────────────────────────────────

function onBeforeUnload(event: BeforeUnloadEvent) {
  if (!dirty.value) return
  event.preventDefault()
  event.returnValue = ''
}

onBeforeRouteLeave(async () => {
  if (!dirty.value) return true
  return await confirmDiscard()
})

onMounted(() => {
  window.addEventListener('beforeunload', onBeforeUnload)
  void reloadList()
})

onBeforeUnmount(() => {
  window.removeEventListener('beforeunload', onBeforeUnload)
})
</script>

<style scoped>
.notes-view {
  display: flex;
  flex-direction: column;
  gap: 12px;
  /* 顶栏 56px + 上下内边距 + 页脚，剩下的都给编辑区 */
  height: calc(100vh - 150px);
  min-height: 460px;
}

/* ── 顶部工具栏 ── */
.nv-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  flex-shrink: 0;
}

.nv-bar-title {
  display: flex;
  align-items: baseline;
  gap: 8px;
}

.nv-bar-title h2 {
  font-size: 20px;
  margin: 0;
}

.nv-count {
  color: var(--text-muted);
  font-size: 12px;
}

.nv-bar-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.nv-search {
  width: 200px;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 13px;
  background: var(--bg-white);
  color: var(--text);
}

.nv-search:focus {
  outline: none;
  border-color: var(--primary);
}

.nv-chip {
  padding: 7px 12px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--bg-white);
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  min-height: 34px;
}

.nv-chip.active {
  background: var(--primary-light);
  border-color: var(--primary);
  color: var(--primary-dark);
}

/* ── 主体：列表 + 正文 ── */
.nv-body {
  display: grid;
  grid-template-columns: 300px minmax(0, 1fr);
  gap: 12px;
  flex: 1;
  min-height: 0;
}

.nv-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  overflow-y: auto;
  padding: 8px;
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
  min-width: 0;
  min-height: 0;
}

.nv-list-hint {
  padding: 24px 12px;
  text-align: center;
  color: var(--text-muted);
  font-size: 13px;
  line-height: 1.6;
}

.nv-item {
  display: block;
  width: 100%;
  text-align: left;
  padding: 10px 12px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  cursor: pointer;
  transition: background 0.15s, border-color 0.15s;
}

.nv-item:hover {
  background: var(--bg-hover);
}

.nv-item.active {
  background: var(--primary-light);
  border-color: var(--primary);
}

.nv-item-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.nv-item-excerpt {
  margin-top: 3px;
  font-size: 12px;
  color: var(--text-secondary);
  line-height: 1.5;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.nv-item-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 6px;
  font-size: 11px;
  color: var(--text-muted);
  flex-wrap: wrap;
}

.nv-item-owner,
.nv-item-time {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ── 正文区 ── */
.nv-main {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  min-height: 0;
  padding: 12px;
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
}

.nv-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  flex-shrink: 0;
}

.nv-title {
  flex: 1;
  min-width: 160px;
  margin: 0;
  font-size: 18px;
  line-height: 1.4;
  word-break: break-word;
}

.nv-title-input {
  flex: 1;
  min-width: 160px;
  padding: 8px 10px;
  font-size: 16px;
  font-weight: 600;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-white);
  color: var(--text);
}

.nv-title-input:focus {
  outline: none;
  border-color: var(--primary);
}

.nv-head-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.nv-select {
  padding: 7px 8px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-white);
  color: var(--text);
  font-size: 13px;
  min-height: 34px;
}

.nv-dirty {
  font-size: 12px;
  color: var(--warning-text);
}

.nv-readonly {
  font-size: 12px;
  color: var(--text-muted);
  padding: 2px 6px;
  border: 1px dashed var(--border);
  border-radius: 4px;
}

.nv-info {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  font-size: 12px;
  color: var(--text-muted);
  flex-shrink: 0;
}

.nv-info-perm {
  color: var(--text-secondary);
}

/* 权限徽标 */
.nv-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  line-height: 1.6;
  white-space: nowrap;
  border: 1px solid transparent;
}

.perm-readonly {
  background: var(--danger-bg);
  color: var(--danger-text);
  border-color: var(--danger);
}

.perm-owner {
  background: var(--primary-light);
  color: var(--primary-dark);
  border-color: var(--primary);
}

.perm-all {
  background: var(--success-bg);
  color: var(--success-text);
  border-color: var(--success);
}

/* 并发冲突提示条 */
.nv-conflict {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 8px 12px;
  border-radius: 6px;
  background: var(--warning-bg);
  color: var(--warning-text);
  font-size: 13px;
  flex-shrink: 0;
}

.nv-link {
  border: none;
  background: none;
  color: var(--primary);
  font-size: 13px;
  cursor: pointer;
  text-decoration: underline;
  padding: 0;
}

.nv-link-danger {
  color: var(--danger-text);
}

/* 编辑器 / 阅读器：撑满剩余高度（AceEditor 根节点是 height:100%） */
.nv-editor {
  position: relative;
  flex: 1;
  min-height: 0;
}

.nv-editor :deep(.ace-editor-wrapper) {
  position: absolute;
  inset: 0;
  height: auto;
}

.nv-preview {
  position: absolute;
  inset: 0;
  overflow-y: auto;
  padding: 4px 8px;
  line-height: 1.75;
  font-size: 14px;
  color: var(--text);
}

.nv-preview :deep(img) {
  max-width: 100%;
}

.nv-preview :deep(pre) {
  overflow-x: auto;
}

/* 空状态 */
.nv-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  color: var(--text-muted);
}

.nv-empty-icon {
  font-size: 40px;
}

.nv-empty-title {
  margin: 0;
  font-size: 14px;
}

/* ── 移动端 ── */
@media (max-width: 768px) {
  .notes-view {
    height: auto;
    min-height: 0;
  }

  .nv-body {
    display: block;
  }

  .nv-list {
    max-height: none;
    overflow: visible;
  }

  .nv-main {
    margin-top: 10px;
  }

  .nv-editor {
    height: 62vh;
    min-height: 320px;
  }

  .nv-search {
    flex: 1;
    min-width: 120px;
    width: auto;
  }

  .nv-bar-actions {
    width: 100%;
  }

  .nv-head-actions {
    width: 100%;
    justify-content: flex-end;
  }

  .nv-empty {
    min-height: 200px;
  }
}
</style>
