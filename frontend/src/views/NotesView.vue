<template>
  <div class="notes-view" :class="{ 'nv-reading': selected && !editing }">
    <!-- 顶部工具栏 -->
    <header class="nv-bar">
      <div class="nv-bar-title">
        <h2>笔记</h2>
        <span v-if="selected" class="nv-count">#{{ selected.id }}</span>
      </div>
      <div class="nv-bar-actions">
        <button
          class="nv-chip nv-sidebar-toggle"
          :class="{ active: !panelVisible }"
          :title="panelVisible ? '收起左侧栏' : '展开左侧栏'"
          @click="toggleSidebar"
        >
          {{ panelVisible ? '收起列表' : '笔记列表' }}
        </button>
        <button class="nv-chip" :class="{active: rightVisible}" @click="toggleRight">大纲与关联</button>
        <button
          class="nv-chip"
          :class="{ active: linkifyEnabled }"
          :title="
            linkifyEnabled
              ? '已开启：正文里的 OKB#123 / OKB #123 会渲染成文献链接（点一下关闭）'
              : '已关闭：OKB#123 按普通文字显示（点一下开启）'
          "
          @click="linkifyEnabled = !linkifyEnabled"
        >
          OKB#id 链接
        </button>
        <button class="btn btn-sm" :disabled="saving" @click="startNew">＋ 新建笔记</button>
      </div>
    </header>

    <div class="nv-body">
      <NotesSidebar ref="sidebar" v-show="panelVisible" :current="selected?.id" :busy="saving"
        @open="openNote" @options="setOptions" />
      <section v-show="!isMobile || (!listOpen && !mobileRight)" class="nv-main">
        <!-- 空状态 -->
        <div v-if="loadingDetail" class="nv-empty">加载笔记中…</div>
        <div v-else-if="!selected && !creating" class="nv-empty">
          <div class="nv-empty-icon">🗒️</div>
          <p class="nv-empty-title">选择左侧笔记，或新建一篇</p>
          <button class="btn" @click="startNew">＋ 新建笔记</button>
        </div>

        <template v-else>
          <!-- 标题行 -->
          <div class="nv-head">
            <button v-if="selected && personal" class="nv-chip" :disabled="saving || favoriting"
              :aria-pressed="selected.favorite" @click="toggleFavorite">{{ selected.favorite ? '★ 已收藏' : '☆ 收藏' }}</button>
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
                v-if="creating || selected?.can_change_permission"
                :value="draft.permission" :disabled="saving"
                @change="changeSetting('permission', $event)"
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
                <button class="btn btn-sm btn-outline" :disabled="saving" @click="cancelEdit">
                  取消
                </button>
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
                :disabled="saving || !selected?.can_edit"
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

          <div class="nv-head">
            <select v-if="creating ? personal : selected?.can_change_visibility" class="nv-select" aria-label="谁能看到"
              :value="draft.visibility" :disabled="saving" @change="changeSetting('visibility', $event)">
              <option value="shared">共享 · 所有登录用户可见</option>
              <option value="private">私有 · 仅自己可见</option>
            </select>
            <span v-else class="nv-badge">{{ draft.visibility === 'private' ? '私有' : '共享' }}</span>
            <input v-if="editing" class="nv-title-input nv-tags" v-model="draft.tags" placeholder="标签，用逗号分隔" aria-label="标签" />
            <button v-else v-for="t in selected?.tags" :key="t" class="nv-chip" @click="filterTag(t)">#{{ t }}</button>
          </div>
          <div v-if="selected" class="nv-info">
            <span>创建者 {{ selected.owner_name }}</span>
            <span>{{ formatTime(selected.created_at) }}</span>
            <span v-if="selected.updated_by && selected.updated_by !== selected.owner_name">
              最后由 {{ selected.updated_by }} 修改
            </span>
            <span>{{ editing ? draft.content.length : selected.content_chars }} 字</span>
            <span class="nv-info-perm">{{ draft.visibility === 'private' ? '仅本人可见，编辑权限不会扩大可见范围' : permissionDesc(draft.permission) }}</span>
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
              ref="aceRef"
              v-model="draft.content"
              mode="markdown"
              theme="monokai"
              :font-size="14"
            />
            <div v-else ref="previewRef" class="nv-preview" @click="onPreviewClick">
              <MarkdownViewer
                v-if="selected?.content"
                :content="previewContent"
                :trusted="false"
              />
              <p v-else class="nv-list-hint">这篇笔记还没有内容。</p>
            </div>
          </div>
        </template>
      </section>
      <aside v-show="rightVisible" class="nv-list nv-right" aria-label="大纲与关联">
        <div class="nv-side-head"><strong>大纲 · {{ outline.length }}</strong><button class="nv-link" @click="toggleRight">收起</button></div>
        <div class="nv-side-scroll">
          <div v-if="!selected && !creating" class="nv-list-hint">
            打开一篇笔记后，这里显示它的标题大纲
          </div>
          <div v-else-if="!outline.length" class="nv-list-hint">
            这篇笔记还没有标题。用 <code>## 小标题</code> 的写法，阅读时就能在这里点击跳转。
          </div>
          <button
            v-for="(h, i) in outline"
            :key="`.${i}-${h.line}`"
            class="nv-outline-item"
            :class="[`lv-${h.level}`, { active: activeHeading === i }]"
            :title="`${h.text}（第 ${h.line} 行）`"
            @click="jumpToHeading(i)"
          >
            {{ h.text }}
          </button>
          <h4>引用文献 · {{ references.ids.length }}</h4>
          <div class="nv-head">
            <router-link v-for="id in references.ids" :key="id" :to="'/assist/detail/' + id">OKB#{{ id }}</router-link>
          </div>
          <small v-if="!references.ids.length">正文写 OKB#123 可关联文献。</small>
          <template v-if="selected">
            <h4>引用此笔记 · {{ backlinkTotal }}</h4>
            <button class="nv-link" @click="copyLink">复制 Markdown 链接</button>
            <small v-if="backlinkError">加载失败 <button class="nv-link" @click="loadBacklinks()">重试</button></small>
            <button class="nv-outline-item" v-for="n in backlinks" :key="n.id" @click="openNote(n.id)">{{ n.title }}</button>
            <button v-if="backlinks.length < backlinkTotal" class="nv-link" :disabled="linksBusy" @click="loadBacklinks(true)">加载更多</button>
          </template>
        </div>
      </aside>
    </div>

    <ConfirmDialog ref="confirmDlg" />
  </div>
</template>

<script setup lang="ts">
/** 左侧列表独立分页；路由决定当前笔记，右侧展示当前正文的关联信息。 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { onBeforeRouteLeave, onBeforeRouteUpdate, useRoute, useRouter } from 'vue-router'
import AceEditor from '@/components/AceEditor.vue'
import ConfirmDialog from '@/components/ConfirmDialog.vue'
import MarkdownViewer from '@/components/MarkdownViewer.vue'
import NotesSidebar from '@/components/notes/NotesSidebar.vue'
import { createNote, deleteNote, getNote, listNotes, setFavorite, updateNote } from '@/api/notes'
import type { Note, NoteMeta, NotePayload, NotePermission, NotePermissionOption } from '@/types/notes'
import { useToast } from '@/composables/useToast'
import { useDebounce } from '@/composables/useDebounce'
import { useResponsive } from '@/composables/useResponsive'

import { linkifyOkbRefs } from '@/utils/okbRef'
import { extractMarkdownHeadings } from '@/utils/markdownOutline'

const { showSuccess, showError } = useToast()
const { isMobile, isTablet } = useResponsive()
const route = useRoute()
const router = useRouter()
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

const sidebar = ref<InstanceType<typeof NotesSidebar>>()
const personal = ref(false)
const permissions = ref<NotePermissionOption[]>(FALLBACK_PERMISSIONS)
function setOptions(options: NotePermissionOption[], account: boolean) {
  permissions.value = options
  personal.value = account
}
const listOpen = ref(true)

/** 已保存的当前笔记（阅读态用它的正文） */
const selected = ref<Note | null>(null)
function noteDraft(n?: Note | null) {
  return { title: n?.title ?? '', content: n?.content ?? '', permission: n?.permission ?? 'owner' as NotePermission,
    visibility: n?.visibility ?? 'shared' as Note['visibility'], tags: n?.tags.join(', ') ?? '' }
}
const draft = ref(noteDraft())
const baseline = ref(noteDraft())
const loadingDetail = ref(false)
let detailSeq = 0
const creating = ref(false)
const editing = ref(false)
const saving = ref(false)
const conflict = ref(false)
/** 阅读态容器（切笔记 / 保存后回到顶部） */
const previewRef = ref<HTMLElement | null>(null)
const aceRef = ref<InstanceType<typeof AceEditor> | null>(null)

// 桌面记住两侧的展开状态；平板最多开一侧，不改写桌面偏好。
const SIDEBAR_KEY = 'okb_notes_sidebar_open'
const RIGHT_KEY = 'okb_notes_right_open'
const TABLET_PANEL_KEY = 'okb_notes_tablet_panel'
const LINKIFY_KEY = 'okb_notes_okb_links'
type TabletPanel = 'list' | 'outline' | 'none'

function readBool(key: string, fallback: boolean): boolean {
  try {
    const raw = localStorage.getItem(key)
    return raw === null ? fallback : raw === '1'
  } catch {
    return fallback
  }
}

const sidebarOpen = ref(readBool(SIDEBAR_KEY, true))
const rightOpen = ref(readBool(RIGHT_KEY, true))
function initialTabletPanel(): TabletPanel {
  try {
    const saved = localStorage.getItem(TABLET_PANEL_KEY)
    if (saved === 'list' || saved === 'outline' || saved === 'none') return saved
  } catch {
    /* 无法读取偏好时用默认布局 */
  }
  // 沿用旧偏好；如果桌面同时开了两侧，优先保留笔记列表。
  return sidebarOpen.value ? 'list' : readBool(RIGHT_KEY, false) ? 'outline' : 'none'
}
const tabletPanel = ref<TabletPanel>(initialTabletPanel())
const mobileRight = ref(false)
watch(isMobile, mobile => {
  mobileRight.value = false
  if (mobile) listOpen.value = !selected.value && !creating.value
})
const rightVisible = computed(() => {
  if (isMobile.value) return mobileRight.value
  return isTablet.value ? tabletPanel.value === 'outline' : rightOpen.value
})
function toggleRight() {
  if (isMobile.value) {
    mobileRight.value = !mobileRight.value
    listOpen.value = false
  } else if (isTablet.value) {
    tabletPanel.value = rightVisible.value ? 'none' : 'outline'
  } else {
    rightOpen.value = !rightOpen.value
  }
}
function filterTag(t: string) {
  sidebar.value?.filterTag(t)
  if (!panelVisible.value) toggleSidebar()
}
/** 阅读态是否把 `OKB#123` 自动渲染成文献链接（可随时关闭，记住选择） */
const linkifyEnabled = ref(readBool(LINKIFY_KEY, true))
/** 大纲里当前所在的小节（滚动时高亮） */
const activeHeading = ref(-1)

watch(sidebarOpen, (v) => {
  try {
    localStorage.setItem(SIDEBAR_KEY, v ? '1' : '0')
  } catch {
    /* 隐身模式等场景写不了 localStorage，忽略 */
  }
})
watch(rightOpen, (v) => {
  try {
    localStorage.setItem(RIGHT_KEY, v ? '1' : '0')
  } catch {
    /* 同上 */
  }
})
watch(tabletPanel, (v) => {
  try {
    localStorage.setItem(TABLET_PANEL_KEY, v)
  } catch {
    /* 无法存储时仍保留本次选择 */
  }
})
watch(linkifyEnabled, (v) => {
  try {
    localStorage.setItem(LINKIFY_KEY, v ? '1' : '0')
  } catch {
    /* 同上 */
  }
})

const panelVisible = computed(() => {
  if (isMobile.value) return listOpen.value
  return isTablet.value ? tabletPanel.value === 'list' : sidebarOpen.value
})

function toggleSidebar() {
  if (isMobile.value) {
    mobileRight.value = false
    listOpen.value = !listOpen.value
  } else if (isTablet.value) {
    tabletPanel.value = panelVisible.value ? 'none' : 'list'
  } else {
    sidebarOpen.value = !sidebarOpen.value
  }
}

/** 当前笔记的标题大纲（编辑时跟着草稿实时变，方便边写边校对结构） */
const outline = computed(() =>
  extractMarkdownHeadings(editing.value ? delayedContent.value : selected.value?.content || '')
)

function headingNodes(): HTMLElement[] {
  const root = previewRef.value
  if (!root) return []
  return Array.from(root.querySelectorAll<HTMLElement>('h1, h2, h3, h4, h5, h6'))
}



/** 点大纲：阅读态滚动到该标题，编辑态滚动 AceEditor 到该行 */
async function jumpToHeading(index: number) {
  const h = outline.value[index]
  if (!h) return
  mobileRight.value = false
  if (isMobile.value) listOpen.value = false
  await nextTick()
  if (editing.value) {
    aceRef.value?.revealLines(h.line - 1, h.line - 1)
    return
  }
  const nodes = headingNodes()
  if (!nodes.length) return
  const node = nodes.find(el => Number(el.dataset.headingLine) === h.line) ?? nodes[Math.min(index, nodes.length - 1)]
  // 阅读态由浏览器滚动，留出吸顶导航的实际高度。
  window.scrollTo({ top: window.scrollY + node.getBoundingClientRect().top - readingOffset(), behavior: 'smooth' })
  activeHeading.value = index
}

/** 阅读区滚动时高亮当前所在小节（rAF 节流，大纲未显示时不算） */
let scrollRaf = 0
function onPreviewScroll() {
  if (!rightVisible.value || !outline.value.length) return
  if (scrollRaf) return
  scrollRaf = window.requestAnimationFrame(() => {
    scrollRaf = 0
    updateActiveHeading()
  })
}

function readingOffset() {
  return (document.querySelector('.app-header')?.getBoundingClientRect().height ?? 0) + 12
}

function updateActiveHeading() {
  const nodes = headingNodes()
  const root = previewRef.value
  if (!root || !nodes.length) return
  const line = readingOffset() + 4
  let idx = -1
  nodes.forEach((el, i) => {
    if (el.getBoundingClientRect().top <= line) idx = i
  })
  // 还没滚到第一个标题时（开头是导语）也算在第一小节里
  activeHeading.value = idx < 0 ? 0 : idx
}

function changed(a: typeof draft.value, b: typeof draft.value) {
  return a.title !== b.title || a.content !== b.content || a.tags !== b.tags ||
    a.permission !== b.permission || a.visibility !== b.visibility
}
const dirty = computed(() => editing.value && changed(draft.value, baseline.value))
const delayedContent = useDebounce(computed(() => draft.value.content), 350)
const references = computed(() => {
  const ids = new Set<string>()
  const linked = linkifyOkbRefs(editing.value ? delayedContent.value : selected.value?.content || '', ids)
  return { ids: [...ids], linked }
})
const previewContent = computed(() => linkifyEnabled.value ? references.value.linked : selected.value?.content || '')

/**
 * 阅读态的链接点击：同源的 `/assist/*` 链接（相对或绝对都算）走 SPA 路由
 * （默认 <a> 会整页刷新，白白重载一次应用）；外链 / 新窗口链接保持浏览器默认行为。
 */
function onPreviewClick(event: MouseEvent) {
  const anchor = (event.target as HTMLElement | null)?.closest('a')
  if (!anchor || anchor.target === '_blank') return
  const raw = anchor.getAttribute('href') || ''
  if (!raw) return
  let url: URL
  try {
    url = new URL(raw, window.location.origin)
  } catch {
    return
  }
  if (url.origin !== window.location.origin || !url.pathname.startsWith('/assist/')) return
  event.preventDefault()
  void router.push(`${url.pathname}${url.search}${url.hash}`)
}

/** 换一篇笔记时大纲高亮重新算 */
watch(
  () => selected.value?.id,
  () => {
    activeHeading.value = -1
  }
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

const favoriting = ref(false)
async function toggleFavorite() {
  const n = selected.value
  if (!n || favoriting.value) return
  favoriting.value = true
  try {
    const res = await setFavorite(n.id, !n.favorite)
    if (selected.value?.id === n.id) selected.value.favorite = res.favorite
    void sidebar.value?.reload()
  } catch (e) { showError(errorDetail(e, '更新收藏失败')) }
  finally { favoriting.value = false }
}

const backlinks = ref<NoteMeta[]>([])
const backlinkTotal = ref(0)
const backlinkError = ref(false)
const linksBusy = ref(false)
let linkSeq = 0
async function loadBacklinks(more = false) {
  const seq = ++linkSeq
  if (!more) {
    backlinks.value = []
    backlinkTotal.value = 0
  }
  backlinkError.value = false
  if (!selected.value || !rightVisible.value) {
    linksBusy.value = false
    return
  }
  linksBusy.value = true
  try {
    const res = await listNotes({ backlink: selected.value.id, limit: 20, offset: backlinks.value.length })
    if (seq !== linkSeq) return
    backlinks.value.push(...res.notes)
    backlinkTotal.value = res.total
  } catch { if (seq === linkSeq) backlinkError.value = true }
  finally { if (seq === linkSeq) linksBusy.value = false }
}
watch([selected, rightVisible], () => { void loadBacklinks() })
async function copyLink() {
  if (!selected.value) return
  const id = selected.value.id
  const link = '[笔记 #' + id + '](/assist/notes/' + id + ')'
  try {
    await navigator.clipboard.writeText(link)
    showSuccess('已复制，粘贴到其他笔记可建立关联')
  } catch { window.prompt('复制链接', link) }
}

async function changeSetting(key: 'permission' | 'visibility', event: Event) {
  const el = event.target as HTMLSelectElement
  const next = el.value
  el.value = draft.value[key]
  if (editing.value) {
    Object.assign(draft.value, { [key]: next })
    return
  }
  const n = selected.value
  if (!n || saving.value) return
  saving.value = true
  try {
    if (key === 'visibility' && next === 'shared' && !await confirmShare()) return
    applyNote(await updateNote(n.id, { [key]: next, base_revision: n.revision }))
    void sidebar.value?.reload()
  } catch (e) { showError(errorDetail(e, '修改失败，请重新打开笔记')) }
  finally { saving.value = false }
}
function confirmShare() {
  return confirmDlg.value?.show('改为共享？', '所有登录用户都将看到标题、标签和正文，编辑权限也将生效。')
}
function applyNote(note: Note) {
  selected.value = note
  resetDraft()
  resetPreviewScroll()
}

function resetPreviewScroll() {
  void nextTick(() => {
    if (previewRef.value) window.scrollTo(0, 0)
  })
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

/** 路由参数 → 笔记 id（`/assist/notes/12` → 12，列表态 → null） */
function parseNoteId(raw: unknown): number | null {
  const value = Array.isArray(raw) ? raw[0] : raw
  if (!value) return null
  const n = Number(value)
  return Number.isInteger(n) && n > 0 ? n : null
}

function routeNoteId(): number | null {
  return parseNoteId(route.params.id)
}

/**
 * 把「当前打开的笔记」写进地址栏：`/assist/notes/<id>`，列表态是 `/assist/notes`。
 * - `push = true`：从列表点开另一篇笔记（浏览器后退回到上一篇，符合直觉，可分享）；
 * - 默认 `replace`：新建 / 保存出新 id / 删除这类「状态跟着变」的同步，不堆历史。
 */
function syncUrl(id: number | null, push = false) {
  if (routeNoteId() === id) return
  const target =
    id === null ? { name: 'notes' } : { name: 'notes', params: { id: String(id) } }
  void (push ? router.push(target) : router.replace(target))
}

/** 真正去拉一篇笔记并切到阅读态（不碰 URL） */
async function loadNote(id: number) {
  const seq = ++detailSeq
  loadingDetail.value = true
  try {
    const note = await getNote(id)
    if (seq !== detailSeq) return
    applyNote(note)
    editing.value = creating.value = false
    listOpen.value = false
  } catch (e) {
    if (seq !== detailSeq) return
    showError(errorDetail(e, '读取笔记失败'))
    if (selected.value?.id !== id) syncUrl(null)
    void sidebar.value?.reload()
  } finally {
    if (seq === detailSeq) loadingDetail.value = false
  }
}
function clearSelection() {
  ++detailSeq
  loadingDetail.value = false
  selected.value = null
  editing.value = creating.value = mobileRight.value = false
  resetDraft()
  listOpen.value = true
}
function openNote(id: number) {
  if (saving.value) return
  mobileRight.value = false
  if (isMobile.value) listOpen.value = false
  syncUrl(id, true)
}
async function startNew() {
  if (saving.value || !(await confirmDiscard()) || saving.value) return
  clearSelection()
  creating.value = editing.value = true
  if (isMobile.value) listOpen.value = false
  syncUrl(null)
}
function startEdit() {
  if (!selected.value?.can_edit || saving.value) return
  editing.value = true
  resetDraft()
}
async function cancelEdit() {
  if (saving.value || !(await confirmDiscard())) return
  if (creating.value) return clearSelection()
  resetDraft()
  editing.value = false
}
function resetDraft() {
  draft.value = noteDraft(selected.value)
  baseline.value = { ...draft.value }
  conflict.value = false
}

async function save(force: boolean) {
  if (saving.value || !editing.value || !dirty.value || loadingDetail.value) return
  saving.value = true
  try {
    const before = selected.value
    const sent = { ...draft.value }
    if (before?.visibility === 'private' && sent.visibility === 'shared' && !await confirmShare()) return
    const body: NotePayload = {}
    if (sent.title !== before?.title) body.title = sent.title
    if (sent.content !== before?.content) body.content = sent.content
    if (sent.tags !== baseline.value.tags || !before) body.tags = sent.tags.split(/[,，]/)
    if (sent.permission !== before?.permission) body.permission = sent.permission
    if (sent.visibility !== before?.visibility) body.visibility = sent.visibility
    if (before) {
      body.base_revision = before.revision
      if (force) {
        // 覆盖前再次核对可见性，不能把原本私有的草稿意外写进已共享的笔记。
        const latest = await getNote(before.id)
        if (latest.visibility !== before.visibility) {
          showError('笔记可见性已改变，请先复制草稿并重新载入')
          return
        }
        body.base_revision = latest.revision
      }
    }
    const saved = before ? await updateNote(before.id, body) : await createNote(body)
    creating.value = conflict.value = false
    // 请求返回前用户可能继续输入，只合并未再改动的字段。
    if (changed(sent, draft.value)) {
      selected.value = saved
      baseline.value = noteDraft(saved)
      for (const key of Object.keys(sent) as (keyof typeof sent)[]) {
        if (draft.value[key] === sent[key]) Object.assign(draft.value, { [key]: baseline.value[key] })
      }
    } else {
      applyNote(saved)
      editing.value = false
    }
    syncUrl(saved.id)
    showSuccess(dirty.value ? '已保存，后续输入仍待保存' : '已保存')
    void sidebar.value?.reload()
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
  if (selected.value && await confirmDiscard()) await loadNote(selected.value.id)
}
async function removeCurrent() {
  const n = selected.value
  if (!n || saving.value) return
  saving.value = true
  try {
    if (!await confirmDlg.value?.show('删除笔记？', '「' + n.title + '」将被删除，且不可恢复。')) return
    await deleteNote(n.id)
    showSuccess('已删除')
    clearSelection()
    syncUrl(null)
    void sidebar.value?.reload()
  } catch (e) {
    showError(errorDetail(e, '删除失败'))
  } finally {
    saving.value = false
  }
}

// ── 离开保护 ────────────────────────────────────────────

function onBeforeUnload(event: BeforeUnloadEvent) {
  if (!dirty.value && !saving.value) return
  event.preventDefault()
  event.returnValue = ''
}

onBeforeRouteLeave(async () => {
  if (saving.value) return false
  if (!dirty.value) return true
  return await confirmDiscard()
})

/**
 * 同一路由内换 id（含退回列表态）：先确认未保存修改，返回 false 时导航取消、
 * 地址栏停在原处（浏览器后退也不会默默丢掉草稿）。
 */
onBeforeRouteUpdate(async (to) => {
  const nextId = parseNoteId(to.params.id)
  if (nextId === (selected.value?.id ?? null)) return true
  return !saving.value && await confirmDiscard()
})

/** 地址栏里的 id 变了（前进/后退、外链、手改地址）→ 按 URL 重新载入 */
watch(() => route.params.id, () => {
  const id = routeNoteId()
  if (id === null) {
    if (!creating.value) clearSelection()
  } else if (id !== selected.value?.id) {
    clearSelection()
    void loadNote(id)
  }
}, { immediate: true })
function saveShortcut(e: KeyboardEvent) {
  if (editing.value && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
    e.preventDefault()
    if (!conflict.value) void save(false)
  }
}
onMounted(() => {
  window.addEventListener('scroll', onPreviewScroll, { passive: true })
  window.addEventListener('beforeunload', onBeforeUnload)
  window.addEventListener('keydown', saveShortcut, true)
})
onBeforeUnmount(() => {
  ++detailSeq
  ++linkSeq
  window.removeEventListener('scroll', onPreviewScroll)
  window.removeEventListener('keydown', saveShortcut, true)
  window.removeEventListener('beforeunload', onBeforeUnload)
  if (scrollRaf) window.cancelAnimationFrame(scrollRaf)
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

.nv-body { display: flex; gap: 12px; flex: 1; min-height: 0; min-width: 0; }
.nv-main { flex: 1; overflow: auto; }
.nv-list { flex: 0 0 clamp(235px, 22vw, 300px); }
.nv-right { flex-basis: clamp(190px, 17vw, 250px); font-size: 13px; }
.nv-right h4 { margin: 14px 0 4px; padding-top: 12px; border-top: 1px solid var(--border); }
.nv-right small { color: var(--text-secondary); }
.nv-right a { color: var(--primary-dark); }
.nv-right .nv-link { align-self: flex-start; }
.nv-side-scroll > * { flex-shrink: 0; }
.nv-tags { font-size: 13px; font-weight: 400; }
.nv-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
  padding: 8px;
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
  min-width: 0;
  min-height: 0;
}

/* 关联栏头部 */
.nv-side-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-shrink: 0;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--border);
}


/* 侧栏内容区（列表 / 大纲各自滚动） */
.nv-side-scroll {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

/* 大纲条目：按标题层级缩进 */
.nv-outline-item {
  display: block;
  width: 100%;
  padding: 6px 10px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--text);
  font-size: 13px;
  line-height: 1.5;
  text-align: left;
  cursor: pointer;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.nv-outline-item:hover {
  background: var(--bg-hover);
}

.nv-outline-item.active {
  background: var(--primary-light);
  border-color: var(--primary);
  color: var(--primary-dark);
}

.nv-outline-item.lv-1 {
  font-weight: 600;
}

.nv-outline-item.lv-2 {
  padding-left: 22px;
}

.nv-outline-item.lv-3 {
  padding-left: 34px;
  color: var(--text-secondary);
}

.nv-outline-item.lv-4,
.nv-outline-item.lv-5,
.nv-outline-item.lv-6 {
  padding-left: 46px;
  font-size: 12px;
  color: var(--text-muted);
}

.nv-sidebar-toggle {
  white-space: nowrap;
}

.nv-list-hint {
  padding: 24px 12px;
  text-align: center;
  color: var(--text-muted);
  font-size: 13px;
  line-height: 1.6;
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

/* 阅读态按文章自然排版，只有编辑器需要固定高度。 */
.nv-reading {
  height: auto;
  min-height: 0;
}
.nv-reading .nv-body { align-items: flex-start; }
.nv-reading .nv-main {
  overflow: visible;
  border: 0;
  padding: 0 12px;
  background: transparent;
  overflow-wrap: anywhere;
}
.nv-reading .nv-editor { flex: none; height: auto; min-height: 0; }
.nv-reading .nv-preview { position: static; overflow: visible; padding: 0; font-size: 16px; }
@media (min-width: 769px) {
  .nv-reading .nv-list {
    position: sticky;
    top: 69px;
    max-height: calc(100dvh - 81px);
  }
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
    max-height: 72dvh;
  }

  /* 移动端侧栏不再撑满整页，内部滚动（大纲太长时也不会把正文顶走） */
  .nv-side-scroll {
    max-height: 58vh;
  }

  .nv-reading .nv-main { padding: 0; }
  .nv-main {
    margin-top: 10px;
  }

  /* 工具栏和状态栏会占用高度，短屏也给源码与预览各留出可用空间。
     手机笔记页可纵向滚动，不必把分屏压进一屏。 */
  .nv-editor {
    flex: none;
    height: max(480px, 62dvh);
  }

  .nv-chip, .nv-outline-item, .nv-select { min-height: 44px; }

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
