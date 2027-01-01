/**
 * 把 Axios / API 错误整理成带请求上下文的可读信息。
 *
 * 默认的 `error.message` 只有 `Request failed with status code 400`，前端日志里看不出
 * 是哪个接口、什么参数、服务端返回了什么。这里在响应拦截器里统一补充：
 *   `POST /assist/api/xxx · HTTP 400 · 服务端 detail`
 * 并做敏感查询参数脱敏（`token` / `key` / `password` 等一律写成 `***`）。
 */

export interface ApiErrorContext {
  method: string
  url: string
  status?: number
  statusText?: string
  code?: string
  /** 服务端返回的 detail / message / error（或响应体摘要） */
  detail: string
  /** 拼好的完整错误信息（含方法、URL、状态码与详情） */
  message: string
}

interface ApiErrorLike {
  message?: string
  code?: string
  isAxiosError?: boolean
  __okbApiError?: ApiErrorContext
  config?: {
    baseURL?: string
    url?: string
    method?: string
    params?: unknown
  }
  response?: {
    status?: number
    statusText?: string
    data?: unknown
  }
}

const SENSITIVE_PARAMS = new Set([
  'token',
  'access_token',
  'key',
  'password',
  'new_password',
  'old_password',
  'secret'
])

function clip(text: string, max = 1000): string {
  const trimmed = text.trim()
  return trimmed.length > max ? `${trimmed.slice(0, max)}…` : trimmed
}

function redactUrl(url: string): string {
  // 覆盖形如 `?token=...` / `&key=...` 的查询参数（Drive 下载链接会带 token）
  return url.replace(
    /([?&](?:token|access_token|key|password|new_password|old_password|secret)=)[^&#]*/gi,
    '$1***'
  )
}

function buildUrl(config: ApiErrorLike['config']): string {
  const base = `${config?.baseURL || ''}${config?.url || ''}`
  if (!base) return ''
  const params = config?.params
  if (!params) return redactUrl(base)
  if (typeof params === 'string') {
    return redactUrl(`${base}${base.includes('?') ? '&' : '?'}${params}`)
  }
  if (typeof params !== 'object' || Array.isArray(params)) return redactUrl(base)
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(params as Record<string, unknown>)) {
    if (value === undefined || value === null || value === '') continue
    if (SENSITIVE_PARAMS.has(key.toLowerCase())) {
      search.append(key, '***')
      continue
    }
    if (typeof value === 'object') {
      try {
        search.append(key, JSON.stringify(value))
      } catch {
        search.append(key, String(value))
      }
    } else {
      search.append(key, String(value))
    }
  }
  const query = search.toString()
  if (!query) return redactUrl(base)
  return redactUrl(`${base}${base.includes('?') ? '&' : '?'}${query}`)
}

/** 从响应体里提取最有用的错误详情（兼容 `{detail}` / `{message}` / `{error}` / 字符串） */
export function extractApiErrorDetail(data: unknown): string {
  if (data === undefined || data === null) return ''
  if (typeof data === 'string') return clip(data)
  if (typeof data !== 'object') return clip(String(data))
  const obj = data as Record<string, unknown>
  for (const key of ['detail', 'message', 'error']) {
    const value = obj[key]
    if (typeof value === 'string' && value.trim()) return clip(value)
    if (value && typeof value === 'object') {
      const nested = value as Record<string, unknown>
      for (const nestedKey of ['message', 'detail', 'error']) {
        const nestedValue = nested[nestedKey]
        if (typeof nestedValue === 'string' && nestedValue.trim()) {
          return clip(nestedValue)
        }
      }
    }
  }
  try {
    const text = JSON.stringify(data)
    return text && text !== '{}' ? clip(text) : ''
  } catch {
    return ''
  }
}

function buildApiErrorContext(error: ApiErrorLike): ApiErrorContext {
  const config = error.config
  const response = error.response
  const method = (config?.method || 'get').toUpperCase()
  const url = buildUrl(config) || '(unknown url)'
  const status = response?.status
  const statusText = response?.statusText
  const code = typeof error.code === 'string' ? error.code : undefined
  const serverDetail = extractApiErrorDetail(response?.data)
  const original = typeof error.message === 'string' ? error.message.trim() : ''
  const genericMessage = /^Request failed with status code \d+$/i.test(original)
  const detail = serverDetail || (original && !genericMessage ? original : '')

  const parts: string[] = [`${method} ${url}`]
  if (status !== undefined) {
    parts.push(statusText ? `HTTP ${status} ${statusText}` : `HTTP ${status}`)
  } else if (code) {
    parts.push(code)
  } else if (original) {
    parts.push(original)
  }
  if (detail && detail !== parts[parts.length - 1]) {
    parts.push(detail)
  }
  const message = parts.join(' · ')

  return { method, url, status, statusText, code, detail, message }
}

/** 给 Axios 错误补上可读 message 与结构化上下文；非 Axios 错误原样返回 */
export function enrichApiError(error: unknown): unknown {
  if (!error || typeof error !== 'object') return error
  const e = error as ApiErrorLike
  if (!e.config && !e.response && !e.isAxiosError) return error
  const context = buildApiErrorContext(e)
  e.__okbApiError = context
  // 保留 Error 实例，只改写 message（之前的调用方仍按原样 catch / reject）
  try {
    e.message = context.message
  } catch {
    /* message 只读时忽略，仍有 __okbApiError */
  }
  return error
}

/** 取错误上下文；未经过拦截器 enrich 的 Axios 形态错误也会现场推导 */
export function getApiErrorContext(error: unknown): ApiErrorContext | null {
  if (!error || typeof error !== 'object') return null
  const e = error as ApiErrorLike
  if (e.__okbApiError) return e.__okbApiError
  if (e.config || e.response || e.isAxiosError) {
    return buildApiErrorContext(e)
  }
  return null
}

/** 统一取错误文案：接口错误带「方法 + URL + 状态码 + 服务端详情」，否则回退到 fallback */
export function apiErrorMessage(error: unknown, fallback = '请求失败'): string {
  const context = getApiErrorContext(error)
  if (context?.message) return context.message
  if (error && typeof error === 'object') {
    const message = (error as { message?: unknown }).message
    if (typeof message === 'string' && message.trim()) return message.trim()
  }
  return fallback
}
