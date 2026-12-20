<template>
  <div class="doi-panel">
    <!-- DOI 输入表单：工具页「DOI 查询」tab（`/assist/tool/doi`）与短链页（`/assist/tool/doi/<doi>`）共用 -->
    <div class="panel-card">
      <h3 class="form-title">按 DOI 查询文献</h3>
      <p class="doi-hint">
        输入 DOI（如 <code>10.1038/s41586-020-2649-2</code>，整段粘贴
        <code>https://doi.org/…</code> 或 <code>doi:…</code> 也行）
      </p>
      <form class="doi-form" @submit.prevent="queryFromInput">
        <input
          v-model="doiInput"
          class="doi-input"
          type="text"
          placeholder="10.xxxx/xxxx"
          aria-label="DOI"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
        />
        <div class="resolve-actions">
          <button type="submit" class="btn btn-sm" :disabled="state === 'loading'">
            {{ state === 'loading' ? '查询中…' : '查询库内文献' }}
          </button>
          <a
            class="btn btn-sm btn-outline"
            :class="{ disabled: !officialUrl }"
            :href="officialUrl || undefined"
            target="_blank"
            rel="noopener noreferrer"
            :aria-disabled="!officialUrl"
            @click="onOfficialClick"
          >跳转到 doi.org</a>
          <router-link to="/assist" class="btn btn-sm btn-outline">返回文献列表</router-link>
        </div>
        <p v-if="inputError" class="doi-error" role="alert">{{ inputError }}</p>
      </form>

      <!-- 解析结果（短链地址自动查询 / 表单提交后） -->
      <div v-if="state !== 'idle'" class="doi-result">
        <div v-if="state === 'loading'" class="loading">正在按 DOI 定位文献…</div>
        <template v-else>
          <h3>{{ headline }}</h3>
          <p v-if="doi" class="doi-text">{{ doi }}</p>
          <div class="resolve-actions">
            <a
              v-if="doi"
              :href="doiOrgUrl"
              target="_blank"
              rel="noopener noreferrer"
              class="btn btn-sm btn-outline"
            >在 doi.org 打开</a>
            <router-link
              v-if="doi"
              :to="{ path: '/assist', query: { q: `doi:${doi}` } }"
              class="btn btn-sm btn-outline"
            >按 DOI 检索</router-link>
          </div>
        </template>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useRouter } from 'vue-router'
import { resolveDocIdByDoi } from '@/api/documents'

/**
 * DOI 查询面板：工具页「DOI 查询」tab（`/assist/tool/doi`）与短链页（`/assist/tool/doi/:doi`）共用。
 *
 * - 带 `initialDoi`（短链）：挂载即查库，命中 `replace` 到文献详情页；
 * - 不带（工具页 tab）：表单输入后点「查询库内文献」或「跳转到 doi.org」。
 */

const props = defineProps<{
  /** 短链里带来的 DOI（可空） */
  initialDoi?: string
}>()

const router = useRouter()

/** 压平 `https://doi.org/...` / `doi:...` 前缀（后端 normalize_doi 也会剥，这里为了展示/检索式干净） */
function normalizeDoi(raw: string): string {
  return raw
    .replace(/^https?:\/\/(dx\.)?doi\.org\//i, '')
    .replace(/^doi:\s*/i, '')
    .trim()
}

/** 输入框内容 */
const doiInput = ref(normalizeDoi(props.initialDoi || ''))
/** 当前查询 / 展示的 DOI（短链地址里的是 initialDoi；表单提交后是输入值） */
const doi = ref(normalizeDoi(props.initialDoi || ''))
const state = ref<'idle' | 'loading' | 'notfound' | 'failed'>('idle')
const failMessage = ref('')
const inputError = ref('')

/** 输入框里合法的 DOI（用于 doi.org 按钮；空 / 只有前缀时为空串） */
const normalizedInput = computed(() => normalizeDoi(doiInput.value))

// DOI 自带的 `/` 是合法路径字符，encodeURI 只处理空格、`#` 这类真正需要转义的
const officialUrl = computed(() =>
  normalizedInput.value ? `https://doi.org/${encodeURI(normalizedInput.value)}` : ''
)
const doiOrgUrl = computed(() => `https://doi.org/${encodeURI(doi.value)}`)

const headline = computed(() => {
  if (state.value === 'notfound') return '库中没有该 DOI 对应的文献'
  if (state.value === 'failed') return failMessage.value
  return ''
})

/** 输入框为空时 doi.org 按钮不可点（<a> 没有 disabled，用 click 拦下来） */
function onOfficialClick(event: MouseEvent) {
  if (!officialUrl.value) event.preventDefault()
}

/** DOI 查库 → 命中直接进文献详情页；没命中 / 失败就在本页给结果 */
async function resolve(target: string) {
  if (!target) {
    state.value = 'idle'
    return
  }
  doi.value = target
  state.value = 'loading'
  try {
    const res = await resolveDocIdByDoi(target)
    if (res.found && res.id != null) {
      await router.replace({ name: 'detail', params: { id: res.id } })
      return
    }
    state.value = 'notfound'
  } catch (e) {
    const status = (e as { response?: { status?: number } }).response?.status
    // 401 已由全局拦截器接管（跳登录页，登录后回跳本页）
    if (status === 401) {
      state.value = 'idle'
      return
    }
    failMessage.value = status === 400 ? 'DOI 格式无效' : '解析失败，请稍后重试'
    state.value = 'failed'
  }
}

function queryFromInput() {
  const value = normalizedInput.value
  if (!value) {
    inputError.value = '请先输入 DOI'
    return
  }
  inputError.value = ''
  void resolve(value)
}

onMounted(() => {
  const initial = normalizeDoi(props.initialDoi || '')
  if (initial) void resolve(initial)
})
</script>

<style scoped>
.doi-panel {
  width: 100%;
}

.panel-card {
  max-width: 680px;
  padding: 20px;
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
}

.panel-card h3 {
  font-size: 16px;
  margin: 0 0 8px;
}

.form-title {
  margin-top: 0;
}

.doi-hint {
  margin: 0 0 12px;
  color: var(--text-secondary);
  font-size: 13px;
  line-height: 1.6;
}

.doi-hint code {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--bg-hover);
  font-size: 12px;
}

.doi-form {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.doi-input {
  width: 100%;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 14px;
  background: var(--bg-white);
  color: var(--text);
}

.doi-input:focus {
  outline: none;
  border-color: var(--primary);
  box-shadow: 0 0 0 2px var(--primary-light);
}

.doi-error {
  margin: 0;
  color: var(--danger, #c0392b);
  font-size: 13px;
}

.doi-result {
  margin-top: 20px;
  padding-top: 16px;
  border-top: 1px solid var(--border);
}

.doi-text {
  color: var(--text-secondary);
  word-break: break-all;
}

.resolve-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 16px;
}

.doi-form .resolve-actions {
  margin-top: 0;
}

/* <a> 版的「跳转到 doi.org」：输入为空时置灰不可点 */
.btn.disabled {
  opacity: 0.5;
  pointer-events: auto;
  cursor: not-allowed;
}

.loading {
  padding: 16px 0;
  text-align: center;
  color: var(--text-secondary);
}

@media (max-width: 768px) {
  .panel-card {
    padding: 16px;
  }

  .resolve-actions .btn {
    min-height: 44px;
  }
}
</style>
