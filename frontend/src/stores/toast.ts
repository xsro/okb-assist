import { defineStore } from 'pinia'
import { ref } from 'vue'

export type ToastType = 'success' | 'error' | 'info'

export interface ToastItem {
  id: number
  message: string
  type: ToastType
  remaining: number  // 倒计时剩余秒数
  duration: number   // 总时长（秒）
}

/** 前端日志条目：记录每一次弹窗消息，只保存在浏览器本地 */
export interface FrontendLogEntry {
  id: number
  message: string
  type: ToastType
  timestamp: string
}

/** localStorage 键：前端日志只在前端存储，不上传后端 */
export const FRONTEND_LOGS_STORAGE_KEY = 'okb_frontend_logs'
/** 前端日志最多保留的条数（超出后丢弃最旧的） */
export const FRONTEND_LOGS_MAX = 500

function loadFrontendLogs(): FrontendLogEntry[] {
  try {
    const raw = localStorage.getItem(FRONTEND_LOGS_STORAGE_KEY)
    if (!raw) return []
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return []
    const items = parsed
      .filter((item): item is Record<string, unknown> => !!item && typeof item === 'object')
      .map((item) => ({
        id: typeof item.id === 'number' ? item.id : 0,
        message: typeof item.message === 'string' ? item.message : String(item.message ?? ''),
        type: item.type === 'success' || item.type === 'error' || item.type === 'info'
          ? item.type
          : 'info',
        timestamp: typeof item.timestamp === 'string'
          ? item.timestamp
          : new Date().toISOString()
      }))
    return items.slice(-FRONTEND_LOGS_MAX)
  } catch {
    return []
  }
}

export const useToastStore = defineStore('toast', () => {
  /** 当前正在显示的唯一弹窗（新消息会替换旧弹窗） */
  const current = ref<ToastItem | null>(null)
  /** 所有弹窗消息的历史记录（仅前端本地存储） */
  const logs = ref<FrontendLogEntry[]>(loadFrontendLogs())

  // 保证刷新页面后新条目的 id 也不会和已保存的重复
  let nextId = logs.value.reduce((max, item) => Math.max(max, item.id), 0)
  let timer: ReturnType<typeof setInterval> | null = null

  function persistLogs() {
    try {
      localStorage.setItem(FRONTEND_LOGS_STORAGE_KEY, JSON.stringify(logs.value))
    } catch {
      /* localStorage 不可用 / 配额已满时忽略，不影响弹窗展示 */
    }
  }

  function clearTimer() {
    if (timer) {
      clearInterval(timer)
      timer = null
    }
  }

  function add(message: string, type: ToastType = 'info', duration: number = 10) {
    const id = ++nextId
    const seconds = Math.max(1, duration)

    // 记录到前端日志（新消息追加到最后，超出上限丢弃最旧的）
    logs.value.push({ id, message, type, timestamp: new Date().toISOString() })
    if (logs.value.length > FRONTEND_LOGS_MAX) {
      logs.value.splice(0, logs.value.length - FRONTEND_LOGS_MAX)
    }
    persistLogs()

    // 同一时刻只显示一个小弹窗：新消息直接覆盖旧弹窗并重置倒计时
    clearTimer()
    current.value = { id, message, type, remaining: seconds, duration: seconds }

    timer = setInterval(() => {
      if (!current.value || current.value.id !== id) {
        clearTimer()
        return
      }
      current.value.remaining -= 1
      if (current.value.remaining <= 0) {
        dismiss()
      }
    }, 1000)
  }

  /** 关闭当前弹窗（不影响已记录的前端日志） */
  function dismiss() {
    clearTimer()
    current.value = null
  }

  /** 兼容旧调用：按 id 关闭（当前弹窗匹配时才生效） */
  function remove(id: number) {
    if (current.value?.id === id) dismiss()
  }

  /** 删除一条前端日志 */
  function removeLog(id: number) {
    logs.value = logs.value.filter((item) => item.id !== id)
    persistLogs()
  }

  /** 清空所有前端日志 */
  function clearLogs() {
    logs.value = []
    persistLogs()
  }

  return { current, logs, add, dismiss, remove, removeLog, clearLogs }
})
