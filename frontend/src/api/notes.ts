/** 笔记 API（Markdown 笔记，权限见 `types/notes.ts`） */
import { apiDelete, apiGet, apiPost, apiPut } from '@/api/client'
import type { Note, NotePayload, NotesListResponse } from '@/types/notes'

/**
 * 笔记列表（仅当前用户可见范围）
 * @param mine 只看自己创建的
 * @param q 关键词（标题/正文，后端做 LIKE 转义）
 */
export function listNotes(
  params: {
    q?: string; mine?: boolean; limit?: number; offset?: number
    tag?: string; favorite?: boolean; visibility?: 'shared' | 'private'; backlink?: number
  } = {}
): Promise<NotesListResponse> {
  return apiGet<NotesListResponse>('/assist/api/notes', {
    q: params.q || undefined,
    mine: params.mine ? 1 : undefined,
    tag: params.tag || undefined,
    visibility: params.visibility,
    favorite: params.favorite ? 1 : undefined,
    backlink: params.backlink,
    limit: params.limit,
    offset: params.offset
  })
}

/** 仅返回可见笔记的标题与首次提及附近的原文。 */
export function getDocumentMentions(docId: number) {
  return apiGet<{ notes: Pick<Note, 'id' | 'title' | 'visibility' | 'excerpt'>[] }>(
    `/assist/api/notes/mentions/${docId}`
  )
}

/** 读取单篇笔记（含正文） */
export function getNote(id: number): Promise<Note> {
  return apiGet<Note>(`/assist/api/notes/${id}`)
}

/** 新建笔记（创建者 = 当前登录用户） */
export function createNote(payload: NotePayload): Promise<Note> {
  return apiPost<Note>('/assist/api/notes', payload)
}

export function setFavorite(id: number, favorite: boolean) {
  return apiPut<{ favorite: boolean }>(`/assist/api/notes/${id}/favorite`, { favorite })
}

/** 保存笔记，通常携带 base_revision */
export function updateNote(id: number, payload: NotePayload): Promise<Note> {
  return apiPut<Note>(`/assist/api/notes/${id}`, payload)
}

/** 删除笔记（创建者或管理员） */
export function deleteNote(id: number): Promise<{ ok: boolean; id: number }> {
  return apiDelete(`/assist/api/notes/${id}`)
}
