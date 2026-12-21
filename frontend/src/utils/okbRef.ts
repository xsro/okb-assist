/**
 * 笔记里的「文献引用简写」：`OKB#123` / `OKB #123` → `[OKB#123](https://<当前站点>/assist/detail/123)`
 *
 * 只在**渲染前**对 Markdown 源码做一次转换（不写回笔记正文），且只在笔记页的「OKB#id 链接」
 * 开关打开时生效。转换时跳过：
 * - 围栏代码块（``` / ~~~，逐行跟踪开关状态）
 * - 行内代码（`…`，等长反引号配对）
 * - 已有的 Markdown 链接 / 图片（`[文字](地址)`、`![alt](src)`、`[文字][ref]`）
 * - 自动链接与 HTML 标签（`<https://…>`、`<a …>`）
 *
 * 语法：`OKB` + **最多一个空格** + `#` + 数字（`#` 与数字之间不能有空格）。
 * 链接文字保持原文（有空格就带空格）。只认大写 `OKB`（小写 `okb` 是普通单词，避免误伤）；
 * 前后必须是边界，`xOKB#1` / `OKB#1a` 不动。
 */

const REF_RE = /OKB ?#(\d+)/y

/**
 * 文献详情页地址：**绝对 URL**（带当前站点 origin）—— 笔记内容复制到别处、
 * 或在 markdown 里导出时，链接仍然能点开；本地开发就是 `http://127.0.0.1:5001/...`。
 * 站内点击由 `NotesView` 拦成 SPA 跳转（同源且以 `/assist/` 开头）。
 */
export function okbRefHref(id: string): string {
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  return `${origin}/assist/detail/${id}`
}

/** 把正文里的 `OKB #123` 普通文本转成 Markdown 链接 */
export function linkifyOkbRefs(source: string, ids?: Set<string>): string {
  if (!source || !source.includes('OKB')) return source
  const lines = source.split('\n')
  const out: string[] = []
  /** 当前所在的围栏代码块（marker = ` 或 ~，len = 反引号/波浪号个数） */
  let fence: { marker: string; len: number } | null = null

  for (const line of lines) {
    const mark = /^\s{0,3}(`{3,}|~{3,})/.exec(line)
    if (fence) {
      out.push(line)
      if (
        mark &&
        mark[1][0] === fence.marker &&
        mark[1].length >= fence.len &&
        line.trim().slice(mark[1].length).trim() === ''
      ) {
        fence = null
      }
      continue
    }
    if (mark) {
      fence = { marker: mark[1][0], len: mark[1].length }
      out.push(line)
      continue
    }
    out.push(linkifyLine(line, ids))
  }
  return out.join('\n')
}

/** 在一行内做转换（代码块已由调用方剔除） */
function linkifyLine(text: string, ids?: Set<string>): string {
  if (!text.includes('OKB')) return text
  const n = text.length
  let out = ''
  let i = 0

  while (i < n) {
    const ch = text[i]

    // 行内代码：`…`（闭合串必须等长）
    if (ch === '`') {
      const run = /^`+/.exec(text.slice(i))![0]
      const close = findRun(text, i + run.length, run)
      if (close === -1) {
        out += run
        i += run.length
        continue
      }
      out += text.slice(i, close + run.length)
      i = close + run.length
      continue
    }

    // 图片 / 链接：整段原样保留（里面的 OKB #id 不再转换）
    if (ch === '!' && text[i + 1] === '[') {
      const end = skipLinkOrImage(text, i + 1)
      out += end === -1 ? ch : text.slice(i, end)
      i = end === -1 ? i + 1 : end
      continue
    }
    if (ch === '[') {
      const end = skipLinkOrImage(text, i)
      out += end === -1 ? ch : text.slice(i, end)
      i = end === -1 ? i + 1 : end
      continue
    }

    // 自动链接 / HTML 标签：<…>
    if (ch === '<') {
      const gt = text.indexOf('>', i + 1)
      if (gt > i) {
        const inner = text.slice(i + 1, gt)
        if (/^[/!?]?[A-Za-z]/.test(inner) || inner.includes('://') || inner.includes('@')) {
          out += text.slice(i, gt + 1)
          i = gt + 1
          continue
        }
      }
      out += ch
      i += 1
      continue
    }

    // OKB #123
    if (ch === 'O' && text.startsWith('OKB', i) && isBoundaryBefore(text, i)) {
      REF_RE.lastIndex = i
      const m = REF_RE.exec(text)
      if (m) {
        const end = m.index + m[0].length
        const next = text[end]
        if (next === undefined || !/[A-Za-z0-9_]/.test(next)) {
          ids?.add(m[1])
          out += `[${m[0]}](${okbRefHref(m[1])})`
          i = end
          continue
        }
      }
    }

    out += ch
    i += 1
  }
  return out
}

/** 前后边界：`xOKB #1` 不算 */
function isBoundaryBefore(text: string, i: number): boolean {
  return i === 0 || !/[A-Za-z0-9_]/.test(text[i - 1])
}

/** 找与 `run` 等长、且没被更长反引号串吞掉的下一个位置 */
function findRun(text: string, from: number, run: string): number {
  let idx = from
  for (;;) {
    const found = text.indexOf(run, idx)
    if (found === -1) return -1
    const before = text[found - 1]
    const after = text[found + run.length]
    if (before !== '`' && after !== '`') return found
    idx = found + 1
  }
}

/**
 * 从 `[` 开始尝试跳过一段链接 / 图片语法，返回结束位置（开区间）；
 * 不是链接（后面既没有 `(` 也没有 `[`）时返回 -1。
 */
function skipLinkOrImage(text: string, start: number): number {
  let depth = 0
  let closeBracket = -1
  for (let i = start; i < text.length; i++) {
    const c = text[i]
    if (c === '\\') {
      i++
      continue
    }
    if (c === '[') depth++
    else if (c === ']') {
      depth--
      if (depth === 0) {
        closeBracket = i
        break
      }
    }
  }
  if (closeBracket === -1) return -1

  const next = text[closeBracket + 1]
  if (next === '(') {
    let d = 0
    for (let j = closeBracket + 1; j < text.length; j++) {
      const c = text[j]
      if (c === '\\') {
        j++
        continue
      }
      if (c === '(') d++
      else if (c === ')') {
        d--
        if (d === 0) return j + 1
      }
    }
    return -1
  }
  if (next === '[') {
    const end = text.indexOf(']', closeBracket + 2)
    return end === -1 ? -1 : end + 1
  }
  return -1
}
