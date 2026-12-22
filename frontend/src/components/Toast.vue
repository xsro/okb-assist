<template>
  <div v-if="store.current" class="toast-container">
    <div
      class="toast toast-single"
      :class="store.current.type"
      role="button"
      tabindex="0"
      title="点击查看全部弹窗消息"
      @click="openLogs"
      @keydown.enter="openLogs"
    >
      <button
        class="toast-close"
        type="button"
        aria-label="关闭"
        @click.stop="store.dismiss()"
      >
        <span aria-hidden="true">×</span>
      </button>
      <span class="toast-message">{{ store.current.message }}</span>
      <span class="toast-countdown" :class="{ urgent: store.current.remaining <= 3 }">
        {{ store.current.remaining }}s
      </span>
      <span class="toast-more">查看全部 →</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { useRouter } from 'vue-router'
import { useToastStore } from '@/stores/toast'

const store = useToastStore()
const router = useRouter()

/** 点击弹窗：关闭当前提示并跳转到前端日志页查看全部弹窗消息 */
function openLogs() {
  store.dismiss()
  router.push({ name: 'logsFrontend' })
}
</script>

<style scoped>
.toast-countdown {
  margin-left: 8px;
  font-size: 12px;
  font-weight: 600;
  color: #888;
  background: rgba(0, 0, 0, 0.06);
  border-radius: 8px;
  padding: 0 6px;
  line-height: 20px;
  white-space: nowrap;
  flex-shrink: 0;
  transition: color 0.3s, background 0.3s;
}
.toast-countdown.urgent {
  color: #e74c3c;
  background: rgba(231, 76, 60, 0.12);
  animation: pulse 1s ease-in-out infinite;
}
@keyframes pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.5; }
}

.toast-single {
  display: flex;
  align-items: center;
  cursor: pointer;
  max-width: min(460px, calc(100vw - 48px));
}
.toast-single:hover {
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.16);
}
.toast-single:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.toast-message {
  flex: 1;
  min-width: 0;
}
.toast-more {
  margin-left: 8px;
  font-size: 12px;
  color: var(--primary);
  white-space: nowrap;
  flex-shrink: 0;
}

/* 移动端 Toast 适配 */
@media (max-width: 768px) {
  .toast-container {
    top: 56px;
    right: 0;
    left: 0;
    padding: 0 12px;
  }

  .toast {
    min-width: 0;
    width: 100%;
    margin: 0;
    padding: 12px 16px 12px 44px;
    font-size: 14px;
  }

  .toast-close {
    width: 36px;
    height: 36px;
  }
  .toast-more {
    display: none;
  }
}

@media (max-width: 480px) {
  .toast {
    padding: 10px 14px 10px 40px;
    font-size: 13px;
  }
}
</style>
