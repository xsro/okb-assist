<template>
  <nav class="app-nav">
    <router-link
      v-for="item in navItems"
      :key="item.path"
      :to="item.path"
      active-class="router-link-active"
      :class="{ 'router-link-active': isToolActive(item.path) }"
    >
      {{ item.label }}
    </router-link>
  </nav>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'
import { useTokenStore } from '@/stores/token'

const tokenStore = useTokenStore()
const route = useRoute()

/**
 * 工具页每个 tab 是一个路径 `/assist/tool/<tool>`；router-link 指向的是
 * `/assist/tool/grep`，参数不同（grep ≠ chat）时它自己不算 active，这里按前缀补上。
 */
function isToolActive(path: string): boolean {
  return path === '/assist/tool/grep' && route.path.startsWith('/assist/tool')
}

const adminOnlyPaths = [
  '/assist/admin',
  '/assist/config',
  '/assist/logs',
  '/assist/drive/admin'
]

const allNavItems = [
  { path: '/assist', label: '文献列表' },
  { path: '/assist/upload', label: '上传' },
  { path: '/assist/drive', label: '网盘' },
  { path: '/assist/notes', label: '笔记' },
  { path: '/assist/tool/grep', label: '工具' },
  { path: '/assist/docs', label: '文档' },
  { path: '/assist/admin', label: '监控' },
  { path: '/assist/config', label: '配置' },
  { path: '/assist/logs', label: '日志' },
]

const navItems = computed(() => {
  if (tokenStore.role === 'admin') {
    return allNavItems
  }
  return allNavItems.filter(item => {
    if (adminOnlyPaths.includes(item.path)) return false
    if (item.path === '/assist/upload' && !tokenStore.canUpload) return false
    return true
  })
})
</script>