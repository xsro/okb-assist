<template>
  <div class="logs-tabs">
    <router-link
      v-if="isAdmin"
      :to="{ name: 'logsBackend' }"
      class="logs-tab"
      active-class="active"
    >
      后端日志
    </router-link>
    <router-link
      :to="{ name: 'logsFrontend' }"
      class="logs-tab"
      active-class="active"
    >
      前端日志
    </router-link>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { useTokenStore } from '@/stores/token'

const tokenStore = useTokenStore()
const isAdmin = computed(() => tokenStore.role === 'admin')
</script>

<style scoped>
.logs-tabs {
  display: flex;
  gap: 4px;
  margin-bottom: 16px;
  border-bottom: 1px solid var(--border);
}
.logs-tab {
  padding: 8px 16px;
  font-size: 14px;
  font-weight: 500;
  color: var(--text-secondary);
  border-bottom: 2px solid transparent;
  margin-bottom: -1px;
  transition: color 0.15s, border-color 0.15s;
}
.logs-tab:hover {
  color: var(--text);
  text-decoration: none;
}
.logs-tab.active {
  color: var(--primary);
  border-bottom-color: var(--primary);
}
</style>
