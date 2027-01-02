import type { Creator, Metadata } from '../types/document'

/** 仅影响展示与推荐字段；改变类型不改变已保存的数据。 */
export function containerLabel(type?: string | null) {
  switch (type) {
    case 'journalArticle': return '期刊名称'
    case 'conferencePaper': return '论文集名称'
    case 'bookSection': return '所属专著'
    case 'webpage': return '网站名称'
    default: return '所属出版物'
  }
}

const labels = {
  container_title: '所属出版物', publisher: '出版商', publisher_place: '出版地',
  published: '出版日期', volume: '卷号', issue: '期号', pages: '页码', article_number: '文章编号',
  issn: 'ISSN', isbn: 'ISBN', edition: '版次', chapter: '章节', editors: '编者', translators: '译者', page_count: '总页数',
  'event.name': '会议名称', 'event.acronym': '会议简称', 'event.location': '举办地点',
  'event.start_date': '会议开始日期', 'event.end_date': '会议结束日期',
  university: '学位授予单位', department: '院系', degree: '学位', discipline: '学科', advisors: '导师', place: '地点',
  repository: '预印本平台', arxiv_id: 'arXiv 编号', version: '版本', categories: '学科分类',
  institution: '机构', report_number: '报告编号', inventors: '发明人', assignees: '专利权人',
  patent_number: '专利号', application_number: '申请号', country: '国家或地区',
  filing_date: '申请日', publication_date: '公开日', accessed: '访问日期'
}

type Key = keyof typeof labels
const journal: Key[] = ['container_title', 'volume', 'issue', 'pages', 'article_number', 'publisher', 'issn']
const conference: Key[] = ['event.name', 'event.acronym', 'event.location', 'event.start_date', 'event.end_date']
const recommended: Record<string, Key[]> = {
  journalArticle: journal,
  conferencePaper: ['container_title', ...conference, 'publisher', 'pages', 'isbn'],
  thesis: ['university', 'department', 'degree', 'discipline', 'advisors', 'place', 'page_count'],
  book: ['publisher', 'publisher_place', 'edition', 'editors', 'translators', 'isbn', 'page_count'],
  bookSection: ['container_title', 'chapter', 'pages', 'editors', 'publisher', 'publisher_place', 'edition', 'isbn'],
  report: ['institution', 'report_number', 'place', 'publisher', 'page_count'],
  preprint: ['repository', 'arxiv_id', 'version', 'categories'],
  patent: ['inventors', 'assignees', 'patent_number', 'application_number', 'country', 'filing_date', 'publication_date'],
  review: journal,
  webpage: ['container_title', 'publisher', 'accessed'],
  presentation: [...conference, 'institution'],
  manuscript: ['institution', 'place'],
  document: ['container_title', 'publisher', 'institution']
}

export function nameOf(person: Creator) {
  return person.name || [person.given, person.family].filter(Boolean).join(' ')
}

export function fieldText(value: unknown): string {
  if (Array.isArray(value)) return value.map(fieldText).join('; ')
  if (value && typeof value === 'object') return nameOf(value as Creator) || JSON.stringify(value)
  return String(value ?? '')
}

export function parseList(value: string) {
  return value.split(/[;；\n]/).map(s => s.trim()).filter(Boolean)
}

function fieldValue(meta: Metadata, key: Key) {
  return key.startsWith('event.') ? meta.event?.[key.slice(6)] : meta[key]
}

export function metadataFields(meta: Metadata) {
  const type = meta.type || ''
  const keys = new Set<Key>(Object.hasOwn(recommended, type) ? recommended[type] : recommended.document)
  keys.add('published')
  // 非推荐字段也显示，包含临时清空、尚未保存的输入框，防止切换类型后误删。
  for (const key of Object.keys(labels) as Key[]) {
    if (fieldValue(meta, key) != null) keys.add(key)
  }
  return [...keys].map(key => {
    const value = fieldValue(meta, key)
    const label = key === 'container_title' ? containerLabel(type) : labels[key]
    const kind = ['editors', 'translators', 'advisors', 'inventors'].includes(key) ? 'creators'
      : ['issn', 'isbn', 'categories', 'assignees'].includes(key) ? 'list'
      : key === 'page_count' ? 'number' : 'text'
    // 不把暂不支持的嵌套结构隐式转换成字符串。
    let editable = true
    if (key.startsWith('event.') && meta.event != null && (typeof meta.event !== 'object' || Array.isArray(meta.event))) {
      editable = false
    } else if (value != null) {
      if (kind === 'creators') editable = Array.isArray(value) && value.every(v => v && typeof v === 'object' && !Array.isArray(v))
      else if (kind === 'list') editable = Array.isArray(value) && value.every(v => typeof v === 'string')
      else editable = typeof value === 'string' || typeof value === 'number'
    }
    return { key, label, kind, editable, text: fieldText(value) }
  })
}

/** 仅在用户实际改值时修改草稿，会议对象中未知的同级键始终保留。 */
export function setField(meta: Metadata, field: ReturnType<typeof metadataFields>[number], text: string) {
  const key: string = field.key
  const { kind } = field
  if (!field.editable) return
  if (key.startsWith('event.')) {
    meta.event = { ...meta.event, [key.slice(6)]: text }
  } else {
    meta[key] = kind === 'list' ? parseList(text) : kind === 'number' && text ? Number(text) : text
  }
}

/** 在副本上清空明确编辑为空的推荐字段，不裁剪未知属性。 */
export function cleanMetadata(draft: Metadata): Metadata {
  const result: Metadata = JSON.parse(JSON.stringify(draft))
  delete result._search
  for (const key of ['year', 'doi', 'type', 'url', 'title', 'category', 'language', 'abstract', 'authors', 'keywords', ...Object.keys(labels)]) {
    const event = key.startsWith('event.')
    const record = event ? result.event : result
    const name = event ? key.slice(6) : key
    const value = record?.[name]
    if (record && ((typeof value === 'string' && !value.trim()) || (Array.isArray(value) && !value.length))) delete record[name]
  }
  if (result.event && !Object.keys(result.event).length) delete result.event
  return result
}
