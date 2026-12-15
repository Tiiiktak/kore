// One WebSocket multiplexing every terminal's (read-only) byte stream, ported from the old
// board's kWS. Each frame carries an `id` naming which terminal it belongs to. Reads only:
// the client sends sub/unsub; the server attaches a `tmux -C attach -r`. Writes go through
// kPost (Bearer + confirm), never here. Auth = ?token= on the /ws URL (proxied to the board).
import { TOKEN } from '@/lib/api'
import { BASE } from '@/lib/base'

export interface KwsHandlers {
  prime?: (m: any) => void
  hello?: (m: any) => void
  geom?: (m: any) => void
  out?: (m: any) => void
  err?: (m: any) => void
  end?: (m: any) => void
  _down?: () => void
  _up?: () => void
  node_ip?: string
  name?: string
  window?: number // optional tmux window index (undefined = the session's active window)
  pane?: number // optional tmux pane index within window (undefined = that window's active pane)
}

export interface KwsChatHandlers {
  pane?: string
  offset?: number
  inode?: number
  after_seq?: number
  getCursor?: () => { offset: number; inode: number; after_seq: number }
  chat_event?: (m: any) => void
  chat_delta?: (m: any) => void
  chat_err?: (m: any) => void
  chat_end?: () => void
  _up?: () => void
  _down?: () => void
  node_ip?: string
  name?: string
}

export interface KwsControlHandlers {
  getAfterSeq?: () => number
  onFrame?: (frame: any) => void
  _up?: () => void
  _down?: () => void
}

const CHAT_FRAMES = new Set(['chat_event', 'chat_delta', 'chat_err', 'chat_end'])
const CONTROL_FRAMES = new Set([
  'hello',
  'roster_snapshot',
  'roster_update',
  'projection_update',
  'queue_update',
  'command_receipt',
  'capabilities',
])

function makeKws() {
  let ws: WebSocket | null = null
  let connected = false
  let backoff = 500
  let timer: ReturnType<typeof setTimeout> | null = null
  const subs = new Map<string, KwsHandlers>()
  const chatSubs = new Map<string, KwsChatHandlers>()
  const controlSubs = new Map<string, KwsControlHandlers>()

  const wsUrl = () =>
    (location.protocol === 'https:' ? 'wss:' : 'ws:') +
    '//' +
    location.host +
    BASE +
    '/ws' +
    (TOKEN ? '?token=' + encodeURIComponent(TOKEN) : '')

  function connect() {
    if (ws) return
    let sock: WebSocket
    try {
      sock = new WebSocket(wsUrl())
    } catch {
      schedule()
      return
    }
    ws = sock
    sock.onopen = () => {
      if (ws !== sock) return
      connected = true
      backoff = 500
      for (const [id, h] of subs) {
        rawsend({ t: 'sub', id, node_ip: h.node_ip, name: h.name, window: h.window, pane: h.pane })
        h._up?.()
      }
      for (const [id, h] of chatSubs) {
        const cur = h.getCursor?.()
        rawsend({
          t: 'chat_sub',
          id,
          node_ip: h.node_ip,
          name: h.name,
          pane: h.pane,
          offset: cur?.offset ?? h.offset ?? 0,
          inode: cur?.inode ?? h.inode ?? 0,
          after_seq: cur?.after_seq ?? h.after_seq ?? 0,
        })
        h._up?.()
      }
      if (controlSubs.size > 0) {
        let minSeq = 0
        for (const [, ch] of controlSubs) {
          const s = ch.getAfterSeq?.() ?? 0
          if (s > 0 && (minSeq === 0 || s < minSeq)) minSeq = s
        }
        rawsend({ t: 'roster_sub', after_seq: minSeq })
        for (const [, ch] of controlSubs) ch._up?.()
      }
    }
    sock.onmessage = (ev) => {
      let m: any
      try {
        m = JSON.parse(ev.data)
      } catch {
        return
      }
      if (!m) return
      if (CONTROL_FRAMES.has(m.t) && typeof m.id !== 'string') {
        for (const [, ch] of controlSubs) {
          try {
            ch.onFrame?.(m)
          } catch {
            /* ignore handler throw */
          }
        }
        return
      }
      if (typeof m.id !== 'string') return
      if (CHAT_FRAMES.has(m.t)) {
        const ch = chatSubs.get(m.id)
        const fn = ch && (ch as any)[m.t]
        if (typeof fn === 'function') {
          try {
            fn(m)
          } catch {
            /* ignore handler throw */
          }
        }
        return
      }
      const h = subs.get(m.id)
      const fn = h && (h as any)[m.t]
      if (typeof fn === 'function') {
        try {
          fn(m)
        } catch {
          /* ignore handler throw */
        }
      }
    }
    const dropped = () => {
      if (ws !== sock) return
      ws = null
      connected = false
      for (const [, h] of subs) h._down?.()
      for (const [, h] of chatSubs) h._down?.()
      for (const [, ch] of controlSubs) ch._down?.()
      schedule()
    }
    sock.onclose = dropped
    sock.onerror = dropped
  }

  function schedule() {
    if (timer || (!subs.size && !chatSubs.size && !controlSubs.size)) return
    timer = setTimeout(() => {
      timer = null
      connect()
    }, backoff)
    backoff = Math.min(backoff * 2, 8000)
  }

  function closeIfIdle() {
    if (subs.size || chatSubs.size || controlSubs.size) return
    if (timer) {
      clearTimeout(timer)
      timer = null
    }
    if (ws) {
      const sock = ws
      ws = null
      connected = false
      try {
        sock.close()
      } catch {
        /* ignore */
      }
    }
  }

  function rawsend(obj: unknown): boolean {
    if (ws && connected) {
      try {
        ws.send(JSON.stringify(obj))
        return true
      } catch {
        /* fallthrough */
      }
    }
    return false
  }

  return {
    connected: () => connected,
    sub(id: string, node_ip: string, name: string, handlers: KwsHandlers) {
      handlers.node_ip = node_ip
      handlers.name = name
      subs.set(id, handlers)
      connect()
      rawsend({ t: 'sub', id, node_ip, name, window: handlers.window, pane: handlers.pane })
    },
    unsub(id: string) {
      if (subs.delete(id)) rawsend({ t: 'unsub', id })
      closeIfIdle()
    },
    subChat(id: string, nodeIp: string, name: string, handlers: KwsChatHandlers) {
      handlers.node_ip = nodeIp
      handlers.name = name
      chatSubs.set(id, handlers)
      connect()
      const cur = handlers.getCursor?.()
      rawsend({
        t: 'chat_sub',
        id,
        node_ip: nodeIp,
        name,
        pane: handlers.pane,
        offset: cur?.offset ?? handlers.offset ?? 0,
        inode: cur?.inode ?? handlers.inode ?? 0,
        after_seq: cur?.after_seq ?? handlers.after_seq ?? 0,
      })
    },
    unsubChat(id: string) {
      if (chatSubs.delete(id)) rawsend({ t: 'chat_unsub', id })
      closeIfIdle()
    },
    subControl(id: string, handlers: KwsControlHandlers) {
      const wasEmpty = controlSubs.size === 0
      controlSubs.set(id, handlers)
      connect()
      if (connected && wasEmpty) {
        rawsend({ t: 'roster_sub', after_seq: handlers.getAfterSeq?.() ?? 0 })
        handlers._up?.()
      } else if (connected) {
        handlers._up?.()
      }
    },
    unsubControl(id: string) {
      if (controlSubs.delete(id) && controlSubs.size === 0) {
        rawsend({ t: 'roster_unsub' })
      }
      closeIfIdle()
    },
  }
}

export const kws = makeKws()
