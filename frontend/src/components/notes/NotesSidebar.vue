<template>
  <aside class="nv-list" aria-label="笔记导航">
    <input v-model="keyword" type="search" class="nv-search" placeholder="搜索标题或正文" aria-label="搜索笔记" />
    <div class="filters">
      <button v-for="f in filters" :key="f.key" :aria-pressed="scope === f.key" @click="scope = f.key">{{ f.label }}</button>
    </div>
    <select v-model="tag" aria-label="标签分类">
      <option value="">全部标签 · {{ tags.length }}</option>
      <option v-for="t in tags" :key="t" :value="t"># {{ t }}</option>
    </select>
    <div class="summary">
      <span>{{ total }} 篇 · 最近更新</span>
      <button :disabled="loading" @click="reload()">刷新</button>
    </div>
    <div ref="scroller" class="nv-side-scroll" :aria-busy="loading">
      <div v-if="!items.length" class="nv-list-hint">{{ loading ? '加载中…' : '暂无匹配笔记' }}</div>
      <button v-for="item in items" :key="item.id" class="nv-item" :class="{active: item.id === current}"
        :disabled="busy" @click="$emit('open', item.id)">
        <div class="nv-item-title">{{ item.favorite ? '★ ' : '' }}{{ item.title }}</div>
        <div class="nv-item-excerpt">{{ item.excerpt || '（空笔记）' }}</div>
        <div class="nv-item-meta">
          <span class="nv-badge" :class="'perm-' + item.permission">{{ item.visibility === 'private' ? '私有' : item.permission_label }}</span>
          <span class="nv-item-owner">{{ item.owner_name }}</span>
          <time>{{ new Date(item.updated_at).toLocaleDateString() }}</time>
        </div>
        <div v-if="item.tags.length" class="tags">#{{ item.tags.join('  #') }}</div>
      </button>
      <button v-if="offset < total" :disabled="loading" @click="reload(true)">{{ loading ? '加载中…' : '加载更多 · ' + offset + '/' + total }}</button>
    </div>
  </aside>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { listNotes } from '@/api/notes'
import { useToast } from '@/composables/useToast'
import { useDebounce } from '@/composables/useDebounce'
import { apiErrorMessage } from '@/utils/apiError'
import type { NoteMeta, NotePermissionOption } from '@/types/notes'

defineProps<{ current?: number; busy: boolean }>()
const emit = defineEmits<{
  open: [id: number]
  options: [permissions: NotePermissionOption[], personal: boolean]
}>()
const { showError } = useToast()
const personal = ref(false)
const filters = computed(() => [
  { key: 'all', label: '全部' }, { key: 'mine', label: '我的' },
  ...(personal.value ? [{ key: 'favorite', label: '★ 收藏' }, { key: 'private', label: '私有' }] : []),
  { key: 'shared', label: '共享' }
])
const scope = ref('all')
const tag = ref('')
const tags = ref<string[]>([])
const keyword = ref('')
const search = useDebounce(keyword)
const total = ref(0)
const offset = ref(0)
const items = ref<NoteMeta[]>([])
const loading = ref(false)
const scroller = ref<HTMLElement>()
let seq = 0
async function reload(more = false) {
  const request = ++seq
  loading.value = true
  try {
    const res = await listNotes({
      q: search.value.trim(), tag: tag.value, mine: scope.value === 'mine', favorite: scope.value === 'favorite',
      visibility: scope.value === 'private' || scope.value === 'shared' ? scope.value : undefined,
      limit: 40, offset: more ? offset.value : 0
    })
    if (request !== seq) return
    if (!more) {
      tags.value = res.tags
      if (tag.value && !tags.value.includes(tag.value)) tag.value = ''
      personal.value = res.personal
      emit('options', res.permissions, res.personal)
      if (scroller.value) scroller.value.scrollTop = 0
    }
    const known = new Set(more ? items.value.map(n => n.id) : [])
    items.value = more ? [...items.value, ...res.notes.filter(n => !known.has(n.id))] : res.notes
    offset.value = res.offset + res.count
    total.value = res.total
  } catch (e) {
    if (request === seq) showError(apiErrorMessage(e, '加载笔记列表失败，请刷新重试'))
  } finally {
    if (request === seq) loading.value = false
  }
}
watch([scope, tag, search], () => { void reload() }, { immediate: true })
function filterTag(value: string) {
  keyword.value = ''
  scope.value = 'all'
  tag.value = value
}
defineExpose({ reload, filterTag })
</script>

<style scoped>

.nv-side-scroll {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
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

.nv-search, select { width: 100%; min-width: 0; box-sizing: border-box; padding: 9px; color: var(--text); background: var(--bg-white); border: 1px solid var(--border); border-radius: 6px; }
.filters, .summary { display: flex; align-items: center; flex-wrap: wrap; gap: 3px; }
.summary { justify-content: space-between; color: var(--text-muted); font-size: 12px; border-bottom: 1px solid var(--border); }
button:not(.nv-item) { background: transparent; border: 0; color: var(--text-secondary); font-size: 12px; padding: 7px; border-radius: 6px; cursor: pointer; }
button[aria-pressed=true], button:not(.nv-item):hover { background: var(--primary-light); color: var(--primary-dark); }
.nv-side-scroll > * { flex-shrink: 0; }
.tags { margin-top: 6px; font-size: 12px; color: var(--primary-dark); overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
@media (max-width: 768px) { button:not(.nv-item) { min-height: 44px; } .nv-side-scroll { max-height: 62dvh; } }
</style>
