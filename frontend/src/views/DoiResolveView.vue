<template>
  <div class="doi-resolve">
    <DoiQueryPanel :initial-doi="routeDoi" />
  </div>
</template>

<script setup lang="ts">
/**
 * DoiResolveView — `/assist/tool/doi/:doi(.+)`（旧 `/assist/doi/:doi` 已重定向到这里）
 *
 * 带 DOI（短链）：交给 `DoiQueryPanel` 自动查库，命中就 `replace` 到文献详情页；
 * 不带 DOI 的 `/assist/tool/doi` 走工具页的「DOI 查询」tab（同一份 `DoiQueryPanel`）。
 * 本路由 `allowGuest`，访客能直接打开短链（能否查库取决于 `public_detail_enabled`）。
 */
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import DoiQueryPanel from '@/components/DoiQueryPanel.vue'

const route = useRoute()

const routeDoi = computed(() => {
  const raw = route.params.doi
  const value = Array.isArray(raw) ? raw[0] : raw
  return String(value || '')
})
</script>

<style scoped>
.doi-resolve {
  max-width: 680px;
  margin: 32px auto;
}

@media (max-width: 768px) {
  .doi-resolve {
    margin: 16px auto;
  }
}
</style>
