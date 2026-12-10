/** 笔记 API（Markdown 笔记，权限见 `types/notes.ts`） */
import { apiDelete, apiGet, apiPost, apiPut } from '@/api/client'
import type { Note, NotePayload, NotesListResponse } from '@/types/notes'

/**
 * 笔记列表（所有登录用户可见全部笔记）
 * @param mine 只看自己创建的
 * @param q 关键词（标题/正文，后端做 LIKE 转义）
 */
export function listNotes(
  params: { q?: string; mine?: boolean; limit?: number; offset?: number } = {}
): Promise<NotesListResponse> {
  return apiGet<NotesListResponse>('/assist/api/notes', {
    q: params.q || undefined,
    mine: params.mine ? 1 : undefined,
    limit: params.limit,
    offset: params.offset
  })
}

/** 读取单篇笔记（含正文） */
export function getNote(id: number): Promise<Note> {
  return apiGet<Note>(`/assist/api/notes/${id}`)
}

/** 新建笔记（创建者 = 当前登录用户） */
export function createNote(payload: NotePayload): Promise<Note> {
  return apiPost<Note>('/assist/api/notes', payload)
}

/** 保存笔记（不带 base_updated_at 表示强制覆盖，忽略并发冲突） */
export function updateNote(id: number, payload: NotePayload): Promise<Note> {
  return apiPut<Note>(`/assist/api/notes/${id}`, payload)
}

/** 删除笔记（创建者或管理员） */
export function deleteNote(id: number): Promise<{ ok: boolean; id: number }> {
  return apiDelete(`/assist/api/notes/${id}`)
}
