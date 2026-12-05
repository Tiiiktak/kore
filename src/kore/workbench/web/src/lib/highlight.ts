import hljs from 'highlight.js/lib/common'
import 'highlight.js/styles/github-dark.css'

const MAX_HIGHLIGHT_CHARS = 120_000

const LANG_ALIASES: Record<string, string> = {
  js: 'javascript',
  jsx: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  ts: 'typescript',
  tsx: 'typescript',
  py: 'python',
  python3: 'python',
  rb: 'ruby',
  rs: 'rust',
  sh: 'bash',
  shell: 'bash',
  zsh: 'bash',
  console: 'bash',
  yml: 'yaml',
  md: 'markdown',
  html: 'xml',
  htm: 'xml',
  svg: 'xml',
  vue: 'xml',
  svelte: 'xml',
  'c++': 'cpp',
  cc: 'cpp',
  cxx: 'cpp',
  hpp: 'cpp',
  h: 'c',
  kt: 'kotlin',
  toml: 'ini',
  conf: 'ini',
  cfg: 'ini',
  env: 'ini',
  dockerfile: 'dockerfile',
  docker: 'dockerfile',
  jsonc: 'json',
  jsonl: 'json',
  patch: 'diff',
}

export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

export function normalizeLang(lang?: string): string {
  if (!lang) return ''
  const clean = lang
    .trim()
    .toLowerCase()
    .replace(/^language-/, '')
    .split(/\s+/)[0]
  return LANG_ALIASES[clean] ?? clean
}

/**
 * Syntax-highlight a code snippet with highlight.js (common bundle).
 * Always returns safe HTML; falls back to HTML-escaped plain text for
 * unknown languages, omitted languages, or snippets larger than 120 KB.
 */
export function highlightCode(code: string, lang?: string): string {
  if (!code) return ''
  if (code.length > MAX_HIGHLIGHT_CHARS) return escapeHtml(code)
  const normalized = normalizeLang(lang)
  if (!normalized || normalized === 'text' || normalized === 'txt' || normalized === 'plaintext') {
    return escapeHtml(code)
  }
  try {
    if (hljs.getLanguage(normalized)) {
      return hljs.highlight(code, { language: normalized, ignoreIllegals: true }).value
    }
  } catch {
    /* fall through to escaped plain text */
  }
  return escapeHtml(code)
}
