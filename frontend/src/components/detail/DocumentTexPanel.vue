<template>
  <CollapsiblePanel
    title="arXiv TeX 源码"
    :badge="source ? (source.exists ? '已保存' : '未获取') : ''"
    :hint="manifest?.arxiv_id"
    @open="load('refresh')"
  >
    <div class="tex-panel">
      <div class="toolbar">
        <template v-if="tokenStore.isAdmin">
          <input
            v-model.trim="arxivId"
            aria-label="arXiv ID 或网址"
            placeholder="arXiv ID（可带版本号）或网址，留空使用 DOI"
            :disabled="!!busy"
            @keyup.enter="load('fetch')"
          />
          <button class="btn btn-sm" :disabled="!!busy" @click="load('fetch')">从 arXiv 获取</button>
          <button class="btn btn-sm btn-outline" :disabled="!!busy" @click="load('rebuild')">
            从本地归档重建
          </button>
        </template>
        <button class="btn btn-sm btn-outline" :disabled="!!busy" @click="load('refresh')">刷新</button>
      </div>
      <p v-if="busy" role="status">{{ busy }}</p>
      <p v-if="error" role="alert">{{ error }}</p>
      <p v-if="source && !source.exists">尚未保存 TeX 源码。</p>
      <template v-if="source?.exists">
        <template v-if="manifest">
          <p>主文件：{{ manifest.main_file }} · 生成时间：{{ manifest.generated_at }}</p>
          <ul v-if="manifest.warnings.length" class="warnings">
            <li v-for="(warning, i) in manifest.warnings" :key="i">{{ warning }}</li>
          </ul>
        </template>
        <div class="toolbar">
          <select v-model="path" aria-label="源码文件" :disabled="!!busy" @change="load('read')">
            <option value="">清理后：clean.tex</option>
            <option v-for="file in manifest?.files" :key="file" :value="file">原始：{{ file }}</option>
          </select>
          <template v-if="page">
            <button class="btn btn-sm btn-outline" :disabled="!!busy || start === 0" @click="load('read', start - pageSize)">上一页</button>
            <span v-if="page.total_lines">第 {{ start + 1 }}–{{ Math.min(start + pageSize, page.total_lines) }} 行 / 共 {{ page.total_lines }} 行</span>
            <span v-else>空文件</span>
            <button class="btn btn-sm btn-outline" :disabled="!!busy || start + pageSize >= page.total_lines" @click="load('read', start + pageSize)">下一页</button>
          </template>
          <button v-else-if="!busy" class="btn btn-sm btn-outline" @click="load('read', start)">重新读取</button>
        </div>
        <pre v-if="page" tabindex="0"><code>{{ page.content }}</code></pre>
      </template>
    </div>
  </CollapsiblePanel>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import CollapsiblePanel from '@/components/CollapsiblePanel.vue'
import { getTexSource, prepareTexSource, readTexSource } from '@/api/documents'
import { useTokenStore } from '@/stores/token'
import type { TexSourceResponse, TexSourcePage } from '@/types/document'

const props = defineProps<{ docId: number }>()
const tokenStore = useTokenStore()
const source = ref<TexSourceResponse | null>(null)
const manifest = computed(() => source.value?.manifest)
const arxivId = ref('')
const path = ref('')
const pageSize = 200
const start = ref(0)
const page = ref<TexSourcePage | null>(null)
const busy = ref('')
const error = ref('')

const actions = { refresh: '加载源码信息', fetch: '从 arXiv 获取源码', rebuild: '从本地归档重建', read: '读取源码' }

async function load(action: keyof typeof actions, lineStart = 0) {
  if (busy.value) return
  if ((action === 'fetch' || action === 'rebuild') && !tokenStore.isAdmin) return
  error.value = ''
  busy.value = actions[action]
  try {
    if (action !== 'read') {
      source.value = action === 'refresh'
        ? await getTexSource(props.docId)
        : await prepareTexSource(props.docId, action === 'rebuild'
          ? { rebuild: true }
          : { arxiv_id: arxivId.value || undefined })
      path.value = ''
    }
    page.value = null
    if (!source.value?.exists) return
    busy.value = actions.read
    start.value = lineStart
    page.value = await readTexSource(props.docId, path.value, lineStart, pageSize)
  } catch (e) {
    const detail = (e as { response?: { data?: { detail?: string } } })?.response?.data?.detail
    error.value = detail || `${busy.value}失败`
  } finally {
    busy.value = ''
  }
}
</script>

<style scoped>
.tex-panel {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 10px;
  font-size: 13px;
  color: var(--text-secondary);
  overflow-wrap: anywhere;
}
.toolbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
input, select {
  flex: 1 1 320px;
  min-width: 0;
  min-height: var(--touch-min);
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 6px 8px;
  background: var(--bg-white);
  color: var(--text);
}
[role="alert"] { color: var(--danger-text); }
.warnings { padding-left: 20px; }
pre {
  margin: 0;
  max-height: 60vh;
  overflow: auto;
  padding: 12px;
  background: var(--bg-secondary);
  color: var(--text);
  line-height: 1.6;
  white-space: pre;
}
</style>
