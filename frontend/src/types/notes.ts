/**
 * 笔记类型。
 *
 * 权限判定一律以服务端下发的 `can_edit` / `can_delete` / `mine` 为准
 * （后端 `routers/notes.rs` 是唯一真相），前端只负责展示与按钮禁用。
 */

/** 编辑权限：不可编辑 / 仅创建者可编辑 / 所有人可编辑 */
export type NotePermission = 'readonly' | 'owner' | 'all'

/** 权限下拉框选项（服务端 `GET /assist/api/notes` 下发，前端不另写词表） */
export interface NotePermissionOption {
  value: NotePermission
  label: string
  desc: string
}

/** 列表项（不含正文，只有摘要） */
export interface NoteMeta {
  id: number
  title: string
  /** 正文开头的摘要（纯文本，最多约 240 字） */
  excerpt: string
  /** 正文字符数 */
  content_chars: number
  owner_name: string
  /** 最后一次修改的人 */
  updated_by: string
  permission: NotePermission
  permission_label: string
  created_at: string
  updated_at: string
  /** 是否我创建的 */
  mine: boolean
  can_edit: boolean
  can_delete: boolean
  can_change_permission: boolean
  can_change_visibility: boolean
  visibility: 'shared' | 'private'
  revision: number
  tags: string[]
  favorite: boolean
}

/** 详情（含正文） */
export interface Note extends NoteMeta {
  content: string
}

export interface NotesListResponse {
  count: number
  total: number
  limit: number
  offset: number
  notes: NoteMeta[]
  personal: boolean
  tags: string[]
  permissions: NotePermissionOption[]
}

/** 新建 / 保存请求体（字段缺省 = 不修改） */
export interface NotePayload {
  title?: string
  content?: string
  permission?: NotePermission
  visibility?: NoteMeta['visibility']
  tags?: string[]
  base_revision?: number
  /** 乐观并发：上次读取到的 updated_at，不一致时服务端返回 409 */
  base_updated_at?: string
}
