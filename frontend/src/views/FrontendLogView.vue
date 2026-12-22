<template>
  <div class="frontend-log-view">
    <LogsTabs />

    <div class="log-header">
      <h2>前端日志</h2>
      <span class="log-note">所有弹窗消息只保存在当前浏览器本地（localStorage），不会上传到后端</span>
    </div>

    <div class="log-filters">
      <select v-model="typeFilter" class="filter-select">
        <option value="">全部类型</option>
        <option value="success">成功</option>
        <option value="error">错误</option>
        <option value="info">提示</option>
      </select>
      <input
        v-model="keywordFilter"
        type="text"
        class="filter-input"
        placeholder="搜索弹窗消息..."
      />
      <span class="log-count">
        显示 {{ visibleLogs.length }} 条<span v-if="store.logs.length !== visibleLogs.length"> / 共 {{ store.logs.length }} 条</span>
        （最多保留最近 {{ FRONTEND_LOGS_MAX }} 条）
      </span>
      <button class="btn btn-outline" @click="clearAll" :disabled="store.logs.length === 0">
        🗑 清空
      </button>
    </div>

    <div class="log-list">
      <div v-if="store.logs.length === 0" class="log-empty">
        暂无前端日志（页面弹出消息时会自动记录在这里）
      </div>
      <div v-else-if="visibleLogs.length === 0" class="log-empty">
        当前筛选条件下没有匹配的消息
      </div>
      <div
        v-for="entry in visibleLogs"
        :key="entry.id"
        class="log-entry"
        :class="'type-' + entry.type"
      >
        <span class="log-timestamp">{{ formatTimestamp(entry.timestamp) }}</span>
        <span class="log-type" :class="'type-' + entry.type">{{ typeLabel(entry.type) }}</span>
        <span class="log-message">{{ entry.message }}</span>
        <button
          class="log-remove"
          type="button"
          title="删除这条记录"
          aria-label="删除这条记录"
          @click="removeOne(entry.id)"
        >
          ×
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import LogsTabs from '@/components/LogsTabs.vue'
import {
  useToastStore,
  FRONTEND_LOGS_MAX,
  type ToastType
} from '@/stores/toast'

const store = useToastStore()

const typeFilter = ref<'' | ToastType>('')
const keywordFilter = ref('')

/** 最新消息排在最上面；纯客户端筛选 */
const visibleLogs = computed(() => {
  const kw = keywordFilter.value.trim().toLowerCase()
  return [...store.logs].reverse().filter((entry) => {
    if (typeFilter.value && entry.type !== typeFilter.value) return false
    if (kw && !entry.message.toLowerCase().includes(kw)) return false
    return true
  })
})

function typeLabel(type: ToastType): string {
  if (type === 'success') return '成功'
  if (type === 'error') return '错误'
  return '提示'
}

function formatTimestamp(ts: string): string {
  if (!ts) return ''
  const d = new Date(ts)
  if (isNaN(d.getTime())) return ts
  return d.toLocaleString('zh-CN', {
    hour12: false,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit'
  })
}

function removeOne(id: number) {
  store.removeLog(id)
}

function clearAll() {
  if (!window.confirm('确定清空所有前端日志吗？（只清除当前浏览器本地记录）')) return
  store.clearLogs()
}
</script>

<style scoped>
.frontend-log-view {
  padding: 0;
}

.log-header {
  display: flex;
  align-items: baseline;
  gap: 12px;
  flex-wrap: wrap;
  margin-bottom: 12px;
}

.log-note {
  font-size: 12px;
  color: var(--text-secondary);
}

.log-filters {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 12px;
}

.filter-select {
  padding: 6px 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 13px;
  background: var(--bg-white);
  color: var(--text);
  outline: none;
  cursor: pointer;
  min-height: 34px;
}

.filter-input {
  flex: 1;
  min-width: 160px;
  padding: 6px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 13px;
  outline: none;
  min-height: 34px;
}

.filter-input:focus,
.filter-select:focus {
  border-color: var(--primary);
}

.log-count {
  font-size: 12px;
  color: var(--text-secondary);
  margin-left: auto;
}

.log-list {
  background: var(--bg-white);
  border: 1px solid var(--border);
  border-radius: 8px;
  max-height: calc(100vh - 240px);
  overflow-y: auto;
}

.log-empty {
  padding: 32px 24px;
  text-align: center;
  color: var(--text-secondary);
  font-size: 14px;
}

.log-entry {
  display: flex;
  align-items: baseline;
  gap: 12px;
  padding: 8px 12px;
  border-bottom: 1px solid #f0f0f0;
  border-left: 3px solid transparent;
  font-size: 13px;
}

.log-entry:last-child {
  border-bottom: none;
}

.log-entry.type-success { border-left-color: var(--success); }
.log-entry.type-error { border-left-color: var(--danger); background: #fff8f8; }
.log-entry.type-info { border-left-color: var(--primary); }

.log-timestamp {
  flex-shrink: 0;
  color: var(--text-secondary);
  font-family: 'SF Mono', 'Cascadia Code', 'Fira Code', 'Consolas', monospace;
  font-size: 12px;
  min-width: 160px;
}

.log-type {
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 600;
  padding: 1px 8px;
  border-radius: 10px;
  background: var(--bg-muted);
  color: var(--text-secondary);
}
.log-type.type-success { background: var(--success-bg); color: var(--success-text); }
.log-type.type-error { background: var(--danger-bg); color: var(--danger-text); }
.log-type.type-info { background: var(--primary-light); color: var(--primary-dark); }

.log-message {
  flex: 1;
  min-width: 0;
  word-break: break-word;
  white-space: pre-wrap;
}

.log-remove {
  flex-shrink: 0;
  background: transparent;
  border: none;
  color: var(--text-muted);
  font-size: 18px;
  line-height: 1;
  cursor: pointer;
  padding: 0 4px;
  border-radius: 4px;
}
.log-remove:hover {
  color: var(--danger);
  background: var(--bg-hover);
}

@media (max-width: 768px) {
  .log-filters {
    flex-direction: column;
    align-items: stretch;
  }
  .filter-input {
    min-width: 0;
  }
  .log-count {
    margin-left: 0;
  }
  .log-entry {
    flex-wrap: wrap;
    gap: 4px 8px;
  }
  .log-timestamp {
    min-width: 0;
  }
  .log-message {
    flex: 1 1 100%;
  }
}
</style>
