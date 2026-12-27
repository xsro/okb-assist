// 只缓存独立的离线提示页，不缓存 SPA、API、凭证或文献/网盘文件。
// 修改离线页时同步更新版本号，旧页面仍可使用其对应版本的缓存。
const CACHE_PREFIX = `okb-assist-offline:${self.registration.scope}:`
const CACHE_NAME = `${CACHE_PREFIX}v1`
const OFFLINE_URL = new URL('pwa/offline.html', self.registration.scope).href
const SCOPE = new URL(self.registration.scope)
const NON_PAGE_SECTIONS = new Set(['api', 'mcp', 'uploads', 'file', 'assets', 'openapi', 'pwa'])

self.addEventListener('install', (event) => {
  event.waitUntil((async () => {
    const cache = await caches.open(CACHE_NAME)
    await cache.add(new Request(OFFLINE_URL, { cache: 'reload', credentials: 'omit' }))
  })())
})

self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    const keys = await caches.keys()
    await Promise.all(keys
      .filter((key) => key.startsWith(CACHE_PREFIX) && key !== CACHE_NAME)
      .map((key) => caches.delete(key)))
    await self.clients.claim()
  })())
})

self.addEventListener('fetch', (event) => {
  const { request } = event
  if (request.method !== 'GET' || request.mode !== 'navigate') return
  const url = new URL(request.url)
  if (url.origin !== SCOPE.origin || !url.pathname.startsWith(SCOPE.pathname)) return
  const route = url.pathname.slice(SCOPE.pathname.length)
  if (NON_PAGE_SECTIONS.has(route.split('/')[0]) || /^docs\/[^/]+\.md$/i.test(route)) return

  // 在线时保留服务端响应（包括 401 / 404），仅在网络请求失败时显示提示。
  event.respondWith(fetch(request).catch(async () => {
    const cache = await caches.open(CACHE_NAME)
    return (await cache.match(OFFLINE_URL)) ?? Response.error()
  }))
})
