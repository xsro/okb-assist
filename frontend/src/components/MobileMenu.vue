<template>
  <div class="mobile-menu-overlay" @click="closeMenu">
    <div class="mobile-menu-panel" @click.stop>
      <div class="mobile-menu-header">
        <span class="logo">OKB-Assist</span>
        <button class="mobile-menu-close" @click="closeMenu" aria-label="关闭菜单">×</button>
      </div>
      <nav class="mobile-menu-items">
        <router-link
          v-for="item in navItems"
          :key="item.path"
          :to="item.path"
          class="mobile-menu-item"
          active-class="router-link-active"
          :class="{ 'router-link-active': isToolActive(item.path) || isLogsActive(item.path) }"
          @click="closeMenu"
        >
          {{ item.label }}
        </router-link>
      </nav>
      <div class="mobile-menu-footer">
        <button v-if="!tokenStore.isAuthenticated" class="btn" @click="goLogin">
          登录
        </button>
        <template v-else>
          <div class="mobile-token-status">
            <span class="token-indicator">●</span>
            <span class="token-role-label">{{ tokenStore.displayName || '已登录' }}</span>
            <span class="mobile-role">{{ tokenStore.roleLabel }}</span>
          </div>
          <div class="mobile-token-actions">
            <button class="btn btn-sm" @click="goAccount">账户</button>
            <button class="btn btn-sm btn-outline-danger" @click="logout">退出登录</button>
          </div>
        </template>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { inject, computed } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useTokenStore } from '@/stores/token'

const tokenStore = useTokenStore()
const router = useRouter()
const route = useRoute()

/** 工具页每个 tab 是 `/assist/tool/<tool>`：按前缀把「工具」标为 active */
function isToolActive(path: string): boolean {
  return path === '/assist/tool/grep' && route.path.startsWith('/assist/tool')
}

/** 日志页有两个子路径（backend / frontend），入口统一指向 /assist/logs，按前缀高亮 */
function isLogsActive(path: string): boolean {
  return path === '/assist/logs' && route.path.startsWith('/assist/logs')
}

const closeMenu = inject('closeMobileMenu') as (() => void) | undefined

const adminOnlyPaths = [
  '/assist/admin',
  '/assist/config',
  '/assist/duplicates',
  '/assist/point',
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
  { path: '/assist/duplicates', label: '去重' },
  { path: '/assist/point', label: '向量库' },
  { path: '/assist/logs', label: '日志' }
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

function goLogin() {
  closeMenu?.()
  router.push('/assist/login')
}

function goAccount() {
  closeMenu?.()
  router.push('/assist/account')
}

async function logout() {
  closeMenu?.()
  await tokenStore.logout()
  router.replace({ path: '/assist/login' })
}
</script>

<style scoped>
.mobile-menu-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.4);
  z-index: 90;
  animation: fadeOverlay 0.2s ease;
}

@keyframes fadeOverlay {
  from { opacity: 0; }
  to { opacity: 1; }
}

.mobile-menu-panel {
  position: fixed;
  top: 0;
  right: 0;
  bottom: 0;
  width: 280px;
  max-width: 80vw;
  background: #fff;
  z-index: 91;
  display: flex;
  flex-direction: column;
  animation: slideInPanel 0.25s ease;
  box-shadow: -4px 0 24px rgba(0, 0, 0, 0.15);
}

@keyframes slideInPanel {
  from { transform: translateX(100%); }
  to { transform: translateX(0); }
}

.mobile-menu-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 16px 20px;
  border-bottom: 1px solid var(--border);
  background: #fafafa;
}

.mobile-menu-header .logo {
  font-size: 18px;
  font-weight: 700;
  color: var(--text);
}

.mobile-menu-close {
  background: transparent;
  border: none;
  font-size: 28px;
  color: var(--text-secondary);
  cursor: pointer;
  padding: 4px 8px;
  min-width: 44px;
  min-height: 44px;
  border-radius: 6px;
  line-height: 1;
}

.mobile-menu-close:hover {
  background: var(--bg);
  color: var(--text);
}

.mobile-menu-items {
  flex: 1;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding: 8px 0;
}

.mobile-menu-item {
  display: flex;
  align-items: center;
  padding: 14px 20px;
  font-size: 16px;
  color: var(--text);
  border-bottom: 1px solid #f0f0f0;
  transition: background 0.15s;
  min-height: 48px;
}

.mobile-menu-item:hover {
  background: var(--bg);
}

.mobile-menu-item.router-link-active {
  background: #e3f2fd;
  color: var(--primary);
  font-weight: 600;
}

.mobile-menu-footer {
  padding: 16px 20px;
  border-top: 1px solid var(--border);
  background: #fafafa;
}

.mobile-menu-footer .btn {
  width: 100%;
}

.mobile-token-status {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  margin-bottom: 10px;
}

.token-indicator {
  color: var(--success);
  font-size: 12px;
}

.mobile-role {
  font-size: 12px;
  color: var(--text-secondary);
}

.token-role-label {
  font-size: 14px;
  color: var(--text);
  font-weight: 500;
}

.mobile-token-actions {
  display: flex;
  gap: 8px;
}

.mobile-token-actions .btn {
  flex: 1;
}
</style>