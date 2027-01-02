import { test } from 'node:test'
import assert from 'node:assert/strict'
import { cleanMetadata, fieldText, metadataFields, setField } from '../src/utils/metadata.ts'

test('期刊、会议、章节共用载体，换成学位论文后保留历史卷期', () => {
  const meta = { type: 'journalArticle', container_title: 'Test', volume: '23' }
  const label = () => metadataFields(meta).find(f => f.key === 'container_title').label
  assert.equal(label(), '期刊名称')
  meta.type = 'conferencePaper'
  assert.equal(label(), '论文集名称')
  meta.type = 'bookSection'
  assert.equal(label(), '所属专著')
  meta.type = 'thesis'
  const keys = metadataFields(meta).map(f => f.key)
  assert.ok(keys.includes('volume') && keys.includes('university') && keys.includes('advisors'))
  assert.ok(!keys.includes('issue'))
  assert.equal(cleanMetadata(meta).volume, '23')
})

test('只修改指定会议字段，结构化作者、翻译和扩展字段原样保留', () => {
  const author = { given: 'John', family: 'Smith', affiliations: ['School'], orcid: '0000', extra: { enabled: true } }
  const meta = {
    schema_version: 1, type: 'conferencePaper', event: { name: 'A', note: 'B' }, authors: [author],
    i18n: { en: { journal: 'Proceedings' } }, unknown: ['x'], _search: { authors: 'legacy' }
  }
  const field = key => metadataFields(meta).find(f => f.key === key)
  setField(meta, field('event.name'), 'New')
  setField(meta, field('isbn'), 'one; two；three')
  const result = cleanMetadata(meta)
  assert.deepEqual(result.event, { name: 'New', note: 'B' })
  assert.deepEqual(result.isbn, ['one', 'two', 'three'])
  assert.equal(fieldText(result.authors), 'John Smith')
  assert.deepEqual(result.authors, [author])
  assert.deepEqual(result.unknown, ['x'])
  assert.deepEqual(result.i18n, meta.i18n)
  assert.ok(!('_search' in result))
  assert.ok('_search' in meta)
})

test('清空数字和列表字段只影响提交副本；未知结构不会被字符串化写回', () => {
  const meta = { type: 'thesis', year: '', page_count: 10, keywords: [], advisors: ['姓名'], custom: { keep: true } }
  const field = key => metadataFields(meta).find(f => f.key === key)
  setField(meta, field('page_count'), '12')
  assert.equal(meta.page_count, 12)
  setField(meta, field('page_count'), '')
  assert.equal(field('advisors').editable, false)
  setField(meta, field('advisors'), 'abc')
  assert.deepEqual(cleanMetadata(meta), { type: 'thesis', advisors: ['姓名'], custom: { keep: true } })
  assert.equal(meta.year, '')
})
