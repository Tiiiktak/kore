// Naming / grouping / icon helpers ported verbatim-in-spirit from the old board so the
// overview shows identical labels, colors, and ordering.
import type { Labels, NodeInfo, Session } from './types'

export const STATE_LABEL: Record<string, string> = {
  busy: '运行中',
  waiting: '需要你',
  done: '刚完成',
  idle: '空闲',
  tmux_only: 'Claude 未运行',
  error: '异常',
  dead: '已断开',
}
export const stateLabel = (st: string) => STATE_LABEL[st] || st || ''

export function sessionStopConfirmText(runtime?: string): string {
  switch ((runtime || '').toLowerCase()) {
    case 'structured':
      return '关闭原生对话会话（终止当前会话进程），不可撤销。'
    case 'native-pty':
      return '终止 Native PTY 终端会话及进程，不可撤销。'
    default:
      return '终止整个 tmux 会话（含其中所有窗口和进程），不可撤销。'
  }
}

// Compare two kore version strings ("v0.5.3" / "0.5.3"). Returns true iff a < b numerically.
// A non-semver string (dev build, "?", missing) is treated as not-older so it never nags.
export function versionLt(a?: string, b?: string): boolean {
  const parse = (v?: string) => {
    const m = /^v?(\d+)\.(\d+)\.(\d+)/.exec((v || '').trim())
    return m ? [+m[1], +m[2], +m[3]] : null
  }
  const pa = parse(a)
  const pb = parse(b)
  if (!pa || !pb) return false
  for (let i = 0; i < 3; i++) if (pa[i] !== pb[i]) return pa[i] < pb[i]
  return false
}

export const stripPrefix = (name: string, prefix: string) =>
  prefix && name.startsWith(prefix) ? name.slice(prefix.length) : name

export const sessKey = (s: Pick<Session, 'node_ip' | 'name'>) => s.node_ip + '/' + s.name

// FNV-1a 32-bit — stable color-from-string (identical to the old board's kHash).
function hash(str: string): number {
  let h = 0x811c9dc5
  for (const c of String(str)) {
    h ^= c.codePointAt(0)!
    h = Math.imul(h, 0x01000193) >>> 0
  }
  return h >>> 0
}

const ICON_BGS = [
  '#e5534b', '#f0883e', '#c69026', '#2da44e', '#1f9ead', '#3b82f6',
  '#6366f1', '#8b5cf6', '#c026d3', '#ec4899', '#64748b',
]
export const sessIconBg = (name: string, prefix: string) =>
  ICON_BGS[hash(stripPrefix(name, prefix)) % ICON_BGS.length]

const NODE_SELF = '#d77757'
const NODE_COLORS = ['#0969da', '#8250df', '#1a7f37', '#bf3989', '#0e7c86', '#9a6700', '#cf222e']
export function nodeColor(ip: string, self: boolean): string {
  if (self) return NODE_SELF
  let h = 0
  for (const c of String(ip)) h = (h * 31 + c.charCodeAt(0)) >>> 0
  return NODE_COLORS[h % NODE_COLORS.length]
}

export interface NodeView {
  ip: string
  self: boolean
  hostname: string
  color: string
  agentStarted?: number
}

export function buildNodes(nodes: NodeInfo[]): Record<string, NodeView> {
  const out: Record<string, NodeView> = {}
  for (const n of nodes)
    out[n.node_ip] = {
      ip: n.node_ip,
      self: !!n.self,
      hostname: n.hostname || '',
      color: nodeColor(n.node_ip, !!n.self),
      agentStarted: n.agent_started,
    }
  return out
}

export const emptyLabels: Labels = { nodes: {}, sessions: {} }

const RUNTIME_WRAPPER_BINS = new Set([
  'node',
  'nodejs',
  'python',
  'python3',
  'sh',
  'bash',
  'zsh',
  'fish',
  'dash',
  'env',
  'nohup',
  'timeout',
  'stdbuf',
])

const AGENT_FRIENDLY_LABELS: Record<string, string> = {
  claude: 'Claude',
  'claude-code': 'Claude',
  codex: 'Codex',
  ducx: 'Codex',
  openai: 'Codex',
  agy: 'AGY',
  antigravity: 'AGY',
  opencode: 'OpenCode',
  kiro: 'Kiro',
  gemini: 'Gemini',
  aider: 'Aider',
  cursor: 'Cursor',
  copilot: 'Copilot',
  acp: 'ACP',
}

/** Prefer live_cwd (from /proc + OSC 7 / tmux pane_current_path), falling back to create-time cwd or '~'. */
export function effectiveSessionCwd(s?: Pick<Session, 'live_cwd' | 'cwd'> | null): string {
  const raw = (s?.live_cwd || s?.cwd || '').trim()
  if (!raw || raw === '~') return '~'
  if (raw === '/') return '/'
  return raw.replace(/\/+$/, '') || '/'
}

/** Prefer live detected_provider from SessionBinder over static launch provider. */
export function effectiveSessionProvider(
  s?: Pick<Session, 'detected_provider' | 'provider'> | null,
): string {
  const raw = (s?.detected_provider || s?.provider || 'shell').trim().toLowerCase()
  return raw || 'shell'
}

/** Clean a raw command string like `shell (pty)`, `/usr/bin/zsh`, `-bash` into a concise process name. */
export function cleanForegroundProcess(raw?: string | null): string {
  const trimmed = (raw || '').trim()
  if (!trimmed) return ''
  // Strip legacy `(pty)` suffix from older nodes
  const withoutParen = trimmed.replace(/\s*\(pty\)\s*$/i, '').trim()
  const firstToken = withoutParen.split(/\s+/)[0] || withoutParen
  return firstToken.slice(firstToken.lastIndexOf('/') + 1).replace(/^-+/, '')
}

/**
 * Resolve the single most recognizable program token for Official SVG `<ProgramIcon>`.
 * - When an AI agent is actively running inside the terminal, prefer the specific agent binary
 *   (e.g. `opencode`, `ducx`, `claude`, `agy`) over generic wrappers (`node`, `sh`).
 * - When in a plain shell, prefer live `fg_process` (e.g. `nvim`, `pytest`, `zsh`, `bash`).
 */
export function effectiveSessionProgram(
  s?: Pick<Session, 'detected_provider' | 'provider' | 'fg_process' | 'command'> | null,
  activityApp?: string | null,
): string {
  const prov = effectiveSessionProvider(s)
  const fg = cleanForegroundProcess(s?.fg_process || s?.command)
  const app = cleanForegroundProcess(activityApp)
  if (prov && prov !== 'shell') {
    if (fg && !RUNTIME_WRAPPER_BINS.has(fg.toLowerCase()) && fg.toLowerCase() !== 'shell') {
      return fg
    }
    if (app && !RUNTIME_WRAPPER_BINS.has(app.toLowerCase())) {
      return app
    }
    return prov
  }
  return fg || app || 'shell'
}

function cwdBasename(cwd: string): string {
  if (!cwd || cwd === '~') return '~'
  if (cwd === '/') return '/'
  const parts = cwd.split('/').filter(Boolean)
  return parts[parts.length - 1] || cwd
}

function truncatePromptTitle(raw?: string | null, maxChars = 48): string {
  if (!raw) return ''
  const oneLine = raw.replace(/\s+/g, ' ').trim()
  if (!oneLine) return ''
  // Prefer the first sentence when short and readable
  const sentence = oneLine.split(/(?<=[。！？.!?])\s+/)[0] || oneLine
  const chosen = sentence.length >= 6 && sentence.length <= maxChars ? sentence : oneLine
  if (chosen.length <= maxChars) return chosen
  return chosen.slice(0, Math.max(1, maxChars - 1)).trimEnd() + '…'
}

/**
 * Human-first display title cascade (NEVER exposes internal `kore-main` / `t-a1b2c3d4` IDs as primary label):
 * 1. Explicit user rename (`customLabel`)
 * 2. LLM / provider-native generated title (`generated_title`, when `title_source !== 'cwd'`)
 * 3. First user prompt sent to the bound Agent (`first_prompt`)
 * 4. Live directory basename + active foreground process/agent (e.g. `kore · zsh`, `kore · Claude`, `kore · nvim`)
 */
export function sessionDisplayTitle(
  s: Pick<
    Session,
    | 'name'
    | 'live_cwd'
    | 'cwd'
    | 'detected_provider'
    | 'provider'
    | 'fg_process'
    | 'command'
    | 'first_prompt'
    | 'generated_title'
    | 'title_source'
  >,
  customLabel?: string | null,
): string {
  const custom = (customLabel || '').trim()
  if (custom) return custom

  const gen = (s.generated_title || '').trim()
  if (gen && s.title_source !== 'cwd') return gen

  const prompt = truncatePromptTitle(s.first_prompt)
  if (prompt) return prompt

  const dir = cwdBasename(effectiveSessionCwd(s))
  const prov = effectiveSessionProvider(s)
  const fg = cleanForegroundProcess(s.fg_process || s.command)
  let procLabel = ''
  if (prov !== 'shell') {
    const fgLower = fg.toLowerCase()
    if (fg && !RUNTIME_WRAPPER_BINS.has(fgLower) && fgLower !== 'shell') {
      procLabel = AGENT_FRIENDLY_LABELS[fgLower] || fg
    } else {
      procLabel = AGENT_FRIENDLY_LABELS[prov] || prov
    }
  } else {
    procLabel = fg && fg.toLowerCase() !== 'shell' ? fg : 'shell'
  }

  if (dir && procLabel && dir.toLowerCase() !== procLabel.toLowerCase()) {
    return `${dir} · ${procLabel}`
  }
  return dir || procLabel || '终端'
}

/** Concise human-first live status badge for sidebar line 2 & overview cards. */
export function sessionLiveStatusLabel(
  s: Pick<Session, 'detected_provider' | 'provider' | 'fg_process' | 'command' | 'state'>,
  displayState?: string,
): string {
  const prov = effectiveSessionProvider(s)
  const st = displayState || s.state
  if (prov !== 'shell') {
    const fg = cleanForegroundProcess(s.fg_process || s.command)
    const fgLower = fg.toLowerCase()
    const agent =
      (fg && !RUNTIME_WRAPPER_BINS.has(fgLower) && AGENT_FRIENDLY_LABELS[fgLower]) ||
      AGENT_FRIENDLY_LABELS[prov] ||
      prov
    switch (st) {
      case 'busy':
        return `${agent} · 思考中`
      case 'waiting':
        return `${agent} · 等待确认`
      case 'done':
        return `${agent} · 刚完成`
      case 'error':
        return `${agent} · 异常`
      case 'dead':
        return `${agent} · 已断开`
      default:
        return `${agent} · 就绪`
    }
  }
  const fg = cleanForegroundProcess(s.fg_process || s.command)
  return fg && fg.toLowerCase() !== 'shell' ? fg : 'shell'
}

/** Whether a non-structured session can seamlessly toggle between `[对话 | 终端]`. */
export function sessionSupportsChatToggle(
  s?: Pick<
    Session,
    'runtime' | 'has_transcript' | 'bound_session_id' | 'chat_capable' | 'detected_provider' | 'provider'
  > | null,
  fallbackProvider?: string,
): boolean {
  if (s?.runtime === 'structured') return false
  if (s?.has_transcript || s?.bound_session_id || s?.chat_capable) return true
  const prov = s ? effectiveSessionProvider(s) : (fallbackProvider || 'shell').trim().toLowerCase()
  return Boolean(prov && prov !== 'shell')
}

export function sessName(s: Session, labels: Labels, _prefix?: string): string {
  return sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
}

export function nodeName(ip: string, nodes: Record<string, NodeView>, labels: Labels): string {
  const n = nodes[ip]
  const host = (n?.hostname || '').split('.')[0]
  return labels.nodes[ip]?.name || (n?.self ? '本机' : host || ip)
}

export function nodeOrder(ip: string, nodes: Record<string, NodeView>): string {
  const n = nodes[ip]
  return (n?.self ? '0' : '1') + (n?.hostname || ip)
}

// The pixel "kore" logo: quadrant-block glyphs decomposed into sub-pixels → SVG rects,
// exactly as the old board built KORE_LOGO_SVG (so the icon is byte-for-byte the same mark).
const LOGO_ROWS = [' ▐▛███▜▌', '▝▜█████▛▘', '  ▘▘ ▝▝']
export interface LogoGeom {
  viewBox: string
  rects: Array<{ x: number; y: number; w: number; h: number }>
}
export const LOGO: LogoGeom = (() => {
  const Q: Record<string, number> = {
    '▘': 8, '▝': 4, '▀': 12, '▖': 2, '▌': 10, '▞': 6, '▛': 14, '▗': 1,
    '▚': 9, '▐': 5, '▜': 13, '▄': 3, '▙': 11, '▟': 7, '█': 15,
  }
  const px: Array<[number, number]> = []
  LOGO_ROWS.forEach((row, ry) =>
    [...row].forEach((ch, cx) => {
      const b = Q[ch] || 0
      ;([[8, 0, 0], [4, 1, 0], [2, 0, 1], [1, 1, 1]] as const).forEach(([bit, dx, dy]) => {
        if (b & bit) px.push([cx * 2 + dx, ry * 2 + dy])
      })
    }),
  )
  const xs = px.map((p) => p[0])
  const ys = px.map((p) => p[1])
  const x0 = Math.min(...xs)
  const y0 = Math.min(...ys)
  const w = Math.max(...xs) - x0 + 1
  const h = Math.max(...ys) - y0 + 1
  const PH = 1.4
  const rects = px.map(([x, y]) => ({
    x: x - x0,
    y: +((y - y0) * PH).toFixed(2),
    w: 1.02,
    h: +(PH + 0.02).toFixed(2),
  }))
  return { viewBox: `0 0 ${w} ${+(h * PH).toFixed(2)}`, rects }
})()
