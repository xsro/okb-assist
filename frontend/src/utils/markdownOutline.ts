/**
 * Markdown 标题大纲（笔记侧栏「大纲」、用户文档页右侧目录共用）
 *
 * 只做「源码级」扫描：跳过围栏代码块（``` / ~~~）与 ATX 标题以外的内容，
 * 返回带**行号**的标题列表（行号 1-based，与源文件行严格对应，供跳转使用）。
 *
 * 不做 setext 标题（`标题` + `===`）、HTML 标题的识别 —— marked 会渲染它们，
 * 但没有行号就无法可靠跳转，调用方按「文字匹配 + 序号兜底」处理。
 */

export interface MarkdownHeading {
  /** 层级 1–6 */
  level: number
  /** 去掉行内标记（链接 / 代码 / 加粗）后的标题文字 */
  text: string
  /** 1-based 行号 */
  line: number
}

/** 去掉标题里的行内 Markdown 标记，只留下可读文字 */
export function stripInlineMarkdown(text: string): string {
  return text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/\*\*(.+?)\*\*/g, '$1')
    .replace(/\*(.+?)\*/g, '$1')
    // 不要动 `_`：工具名大多是 `get_document_info` 这种下划线命名，当强调语法会被删掉
    .replace(/\s+/g, ' ')
    .trim()
}

/** 按行扫描标题（`maxLevel` 默认 6，文档站传 4 与它只渲染 h1–h4 一致） */
export function extractMarkdownHeadings(md: string, maxLevel = 6): MarkdownHeading[] {
  const out: MarkdownHeading[] = []
  const lines = md.split('\n')
  let fence: { marker: string; len: number } | null = null

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    const mark = /^\s{0,3}(`{3,}|~{3,})/.exec(line)
    if (fence) {
      // 闭合围栏：同字符、长度不短于开启、后面没有 info string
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
      continue
    }
    const m = /^(#{1,6})\s+(.*)$/.exec(line)
    if (!m) continue
    const level = m[1].length
    if (level > maxLevel) continue
    const text = stripInlineMarkdown(m[2])
    if (!text) continue
    out.push({ level, text, line: i + 1 })
  }
  return out
}
