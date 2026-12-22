import { createRouter, createWebHistory } from 'vue-router'
import { useTokenStore } from '@/stores/token'

/** 工具 tab 的合法 key（与 ToolsView 的 tabs 一致；旧的 `?tab=` 重定向也用它） */
const TOOL_KEYS = ['grep', 'semantic', 'doi', 'chat', 'formula', 'mcp']

const routes = [
  {
    path: '/',
    redirect: '/assist'
  },
  {
    path: '/assist/login',
    name: 'login',
    component: () => import('@/views/LoginView.vue'),
    meta: { title: '登录', public: true }
  },
  {
    path: '/assist/account',
    name: 'account',
    component: () => import('@/views/AccountView.vue'),
    meta: { title: '账户' }
  },
  {
    // 用户管理已并入「配置」页的 tab；保留旧路径做重定向（书签/文档链接兼容）
    path: '/assist/users',
    redirect: (to) => ({ path: '/assist/config', query: { ...to.query, tab: 'users' } })
  },
  {
    // MCP 配置引导已并入「工具」页的 MCP 配置 tab；保留旧路径做重定向（书签/文档链接兼容）
    path: '/assist/mcp-setup',
    redirect: { name: 'tool', params: { tool: 'mcp' } }
  },
  {
    path: '/assist',
    name: 'home',
    component: () => import('@/views/HomeView.vue'),
    meta: { title: '文献列表' }
  },
  {
    path: '/assist/detail/:id',
    name: 'detail',
    component: () => import('@/views/DetailView.vue'),
    // 访客可读：未登录时也放行，页面自带登录提示；
    // 后端仅在 `system.json` 的 `public_detail_enabled = true` 时提供公开信息。
    meta: { title: '文档详情', allowGuest: true }
  },
  {
    // 旧 DOI 短链 `/assist/doi/<doi>` → 新地址 `/assist/tool/doi/<doi>`；
    // 不带 DOI 的 `/assist/doi/` → 工具页的「DOI 查询」tab
    path: '/assist/doi/:doi(.*)?',
    redirect: (to) => {
      const raw = to.params.doi
      const value = String(Array.isArray(raw) ? raw[0] : raw || '')
      return value
        ? { name: 'doiResolve', params: { doi: value } }
        : { name: 'tool', params: { tool: 'doi' } }
    }
  },
  {
    // DOI 短链：/assist/tool/doi/10.1038/s41586-020-2649-2 → 查库拿到 id 后替换成详情页。
    // `(.+)` 必须非空 —— 不带 DOI 的 `/assist/tool/doi` 留给工具页的「DOI 查询」tab；
    // DOI 必然带 `/`，整段余量才算一个 DOI（同时兼容 `%2F` 写法）。
    path: '/assist/tool/doi/:doi(.+)',
    name: 'doiResolve',
    component: () => import('@/views/DoiResolveView.vue'),
    meta: { title: 'DOI 查询', allowGuest: true }
  },
  {
    // 工具页：每个工具一个路径 `/assist/tool/<tool>`（取代原来的 `/assist/tools?tab=<tool>`）
    path: '/assist/tool',
    redirect: { name: 'tool', params: { tool: 'grep' } }
  },
  {
    path: '/assist/tool/:tool',
    name: 'tool',
    component: () => import('@/views/ToolsView.vue'),
    meta: { title: '工具面板' }
  },
  {
    path: '/assist/upload',
    name: 'upload',
    component: () => import('@/views/UploadView.vue'),
    meta: { title: '上传文献' }
  },
  {
    path: '/assist/drive',
    name: 'drive',
    component: () => import('@/views/DriveView.vue'),
    meta: { title: '网盘' }
  },
  {
    path: '/assist/drive/admin',
    name: 'driveAdmin',
    component: () => import('@/views/DriveAdminView.vue'),
    meta: { title: '网盘管理', requiresAdmin: true }
  },
  {
    // 打开某篇笔记时地址栏带 id（`/assist/notes/12`，列表态 `/assist/notes`），
    // 便于刷新 / 收藏 / 把链接发给别人；`\d+` 限定只收数字，其余路径不匹配本路由
    path: '/assist/notes/:id(\\d+)?',
    name: 'notes',
    component: () => import('@/views/NotesView.vue'),
    meta: { title: '笔记' }
  },
  {
    path: '/assist/docs/:slug?',
    name: 'docs',
    component: () => import('@/views/DocsView.vue'),
    // 使用文档阅读页（`frontend/public/docs/` 下的 Markdown），需登录
    meta: { title: '使用文档' }
  },
  {
    // 旧工具页地址 `/assist/tools?tab=<tool>` → `/assist/tool/<tool>`（书签/文档链接兼容）
    path: '/assist/tools',
    redirect: (to) => {
      const tab = typeof to.query.tab === 'string' ? to.query.tab : ''
      // query: {} 显式清空，不然 `?tab=` 会跟着带到新地址上
      return { name: 'tool', params: { tool: TOOL_KEYS.includes(tab) ? tab : 'grep' }, query: {} }
    }
  },
  {
    // 问答已并入「工具」页的问答 tab；保留旧路径做重定向（书签/文档链接兼容）
    path: '/assist/chat',
    redirect: { name: 'tool', params: { tool: 'chat' } }
  },
  {
    path: '/assist/admin',
    name: 'admin',
    component: () => import('@/views/AdminView.vue'),
    meta: { title: '监控面板', requiresAdmin: true }
  },
  {
    path: '/assist/config',
    name: 'config',
    component: () => import('@/views/ConfigView.vue'),
    meta: { title: '服务配置', requiresAdmin: true }
  },
  {
    path: '/assist/doc/:id',
    name: 'docManage',
    component: () => import('@/views/DocManageView.vue'),
    meta: { title: '文档管理' }
  },
  {
    path: '/assist/markdown/:id',
    name: 'markdown',
    component: () => import('@/views/MarkdownView.vue'),
    meta: { title: 'Markdown 查看', requiresViewMarkdown: true }
  },
  {
    path: '/assist/markdown/:id/edit',
    name: 'markdownEdit',
    component: () => import('@/views/MarkdownEditView.vue'),
    meta: { title: 'Markdown 编辑', requiresAdmin: true, bare: true }
  },
  {
    path: '/assist/duplicates',
    name: 'duplicates',
    component: () => import('@/views/DuplicatesView.vue'),
    meta: { title: '去重', requiresAdmin: true }
  },
  {
    path: '/assist/point',
    name: 'point',
    component: () => import('@/views/PointView.vue'),
    meta: { title: '向量库管理', requiresAdmin: true }
  },
  {
    // 日志页拆成两个子页面：后端日志（管理员）/ 前端日志（所有登录用户，内容仅存浏览器本地）
    path: '/assist/logs',
    redirect: { name: 'logsBackend' }
  },
  {
    path: '/assist/logs/backend',
    name: 'logsBackend',
    component: () => import('@/views/LogViewer.vue'),
    meta: { title: '后端日志', requiresAdmin: true }
  },
  {
    path: '/assist/logs/frontend',
    name: 'logsFrontend',
    component: () => import('@/views/FrontendLogView.vue'),
    meta: { title: '前端日志' }
  }
]

const router = createRouter({
  history: createWebHistory(),
  routes
})

// 路由守卫：登录态检查 + 权限检查 + 设置页面标题
router.beforeEach(async (to, _from, next) => {
  const title = (to.meta?.title as string) || 'OKB-Assist'
  document.title = `${title} - OKB-Assist`

  const store = useTokenStore()

  // 公开路由（登录页）
  if (to.meta?.public === true) {
    next()
    return
  }

  // 刷新页面：本地区有 token 但还没有角色 → 先恢复会话
  if (!store.role && store.token) {
    await store.restore()
  }

  // 未认证 → 访客可读的页面（如文献详情）放行，其余去登录页
  if (!store.role) {
    if (to.meta?.allowGuest === true) {
      next()
      return
    }
    next({ path: '/assist/login', query: { redirect: to.fullPath } })
    return
  }

  // requiresAdmin: 仅 admin 可访问；非管理员访问后端日志时转到前端日志页
  if (to.meta.requiresAdmin && store.role !== 'admin') {
    if (to.name === 'logsBackend') {
      next({ name: 'logsFrontend' })
      return
    }
    next('/assist')
    return
  }

  // 上传页面：admin 或 view-upload 可访问
  if (to.name === 'upload' && store.role !== 'admin' && store.role !== 'view-upload') {
    next('/assist')
    return
  }

  // `/assist/tool/<未知工具>` → 回默认工具（不让页面空着）
  if (to.name === 'tool' && !TOOL_KEYS.includes(String(to.params.tool))) {
    next({ name: 'tool', params: { tool: 'grep' } })
    return
  }

  next()
})

export default router