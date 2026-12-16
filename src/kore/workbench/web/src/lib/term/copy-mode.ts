// REX-39: Client-side 0-RTT Vim Copy Mode state machine operating directly over xterm's
// active buffer (no server round-trip). Supports h/j/k/l, w/b/e, W/B/E, 0/^/$, H/M/L,
// ctrl+u/d/b/f, g/G, {/}, numeric counts, v/V/ctrl+v (char/line/block visual selection),
// o swap anchor, y yank, D yank to EOL, / and ? search + n/N, f/F/t/T + ;/,, and Esc exit.
import type { Terminal } from '@xterm/xterm'
import { copyText } from '@/lib/clipboard'

export type CopyVisualMode = 'normal' | 'visual-char' | 'visual-line' | 'visual-block'

export interface BufferPos {
  row: number // absolute line index in term.buffer.active (0 .. length - 1)
  col: number // 0 .. cols - 1
}

export interface CopyBlockRange {
  topRow: number
  botRow: number
  leftCol: number
  rightCol: number
}

export interface CopyModeState {
  active: boolean
  mode: CopyVisualMode
  cursor: BufferPos
  anchor: BufferPos | null
  blockRange: CopyBlockRange | null
  countBuffer: string
  pendingOp: '' | 'f' | 'F' | 't' | 'T'
  searchActive: boolean
  searchDir: 1 | -1
  searchQuery: string
  statusMessage: string
  totalLines: number
  viewportY: number
}

export interface CopyModeCallbacks {
  onChange: (state: CopyModeState) => void
  onYank?: (text: string) => void
  onExit?: () => void
}

function isWordChar(ch: string): boolean {
  return /[A-Za-z0-9_]/.test(ch)
}

function isSpace(ch: string): boolean {
  return ch === '' || ch === ' ' || ch === '\t'
}

function charClass(ch: string): 0 | 1 | 2 {
  if (isSpace(ch)) return 0
  if (isWordChar(ch)) return 1
  return 2
}

export class VimCopyModeController {
  private term: Terminal
  private cb: CopyModeCallbacks
  private active = false
  private mode: CopyVisualMode = 'normal'
  private cursor: BufferPos = { row: 0, col: 0 }
  private anchor: BufferPos | null = null
  private countBuffer = ''
  private pendingOp: '' | 'f' | 'F' | 't' | 'T' = ''
  private searchActive = false
  private searchDir: 1 | -1 = 1
  private searchQuery = ''
  private lastSearch: { query: string; dir: 1 | -1 } | null = null
  private lastFind: { kind: 'f' | 'F' | 't' | 'T'; ch: string } | null = null
  private statusMessage = ''

  constructor(term: Terminal, cb: CopyModeCallbacks) {
    this.term = term
    this.cb = cb
  }

  isActive(): boolean {
    return this.active
  }

  getBlockRange(): CopyBlockRange | null {
    if (!this.active || this.mode !== 'visual-block' || !this.anchor) return null
    return {
      topRow: Math.min(this.anchor.row, this.cursor.row),
      botRow: Math.max(this.anchor.row, this.cursor.row),
      leftCol: Math.min(this.anchor.col, this.cursor.col),
      rightCol: Math.max(this.anchor.col, this.cursor.col),
    }
  }

  getState(): CopyModeState {
    const buf = this.term.buffer.active
    return {
      active: this.active,
      mode: this.mode,
      cursor: { ...this.cursor },
      anchor: this.anchor ? { ...this.anchor } : null,
      blockRange: this.getBlockRange(),
      countBuffer: this.countBuffer,
      pendingOp: this.pendingOp,
      searchActive: this.searchActive,
      searchDir: this.searchDir,
      searchQuery: this.searchQuery,
      statusMessage: this.statusMessage,
      totalLines: buf.length,
      viewportY: buf.viewportY,
    }
  }

  enter(): void {
    const buf = this.term.buffer.active
    this.active = true
    this.mode = 'normal'
    this.anchor = null
    this.countBuffer = ''
    this.pendingOp = ''
    this.searchActive = false
    this.searchQuery = ''
    this.statusMessage = ''
    const startRow = Math.max(0, Math.min(buf.length - 1, buf.baseY + buf.cursorY))
    const startCol = Math.max(0, Math.min(this.term.cols - 1, buf.cursorX))
    this.cursor = { row: startRow, col: startCol }
    this.syncSelection()
    this.emit()
  }

  exit(): void {
    if (!this.active) return
    this.active = false
    this.mode = 'normal'
    this.anchor = null
    this.countBuffer = ''
    this.pendingOp = ''
    this.searchActive = false
    this.searchQuery = ''
    this.statusMessage = ''
    try {
      this.term.clearSelection()
    } catch {
      /* ignore */
    }
    this.emit()
    this.cb.onExit?.()
  }

  toggle(): boolean {
    if (this.active) {
      this.exit()
      return false
    }
    this.enter()
    return true
  }

  private emit(): void {
    this.cb.onChange(this.getState())
  }

  private lineText(row: number): string {
    const buf = this.term.buffer.active
    if (row < 0 || row >= buf.length) return ''
    return buf.getLine(row)?.translateToString(true) ?? ''
  }

  private clampCursor(): void {
    const buf = this.term.buffer.active
    const maxRow = Math.max(0, buf.length - 1)
    this.cursor.row = Math.max(0, Math.min(maxRow, this.cursor.row))
    const maxCol = Math.max(0, this.term.cols - 1)
    this.cursor.col = Math.max(0, Math.min(maxCol, this.cursor.col))
  }

  private ensureVisible(): void {
    const buf = this.term.buffer.active
    const top = buf.viewportY
    const bottom = top + this.term.rows - 1
    if (this.cursor.row < top) {
      this.term.scrollToLine(this.cursor.row)
    } else if (this.cursor.row > bottom) {
      this.term.scrollToLine(Math.max(0, this.cursor.row - this.term.rows + 1))
    }
  }

  private consumeCount(): number {
    const n = this.countBuffer ? parseInt(this.countBuffer, 10) : 1
    this.countBuffer = ''
    return Number.isFinite(n) && n > 0 ? Math.min(n, 10000) : 1
  }

  private orderedEndpoints(): [BufferPos, BufferPos] {
    const a = this.anchor ?? this.cursor
    const b = this.cursor
    if (a.row < b.row || (a.row === b.row && a.col <= b.col)) {
      return [a, b]
    }
    return [b, a]
  }

  private extractSelectionText(): string {
    const buf = this.term.buffer.active
    if (this.mode === 'normal' || !this.anchor) {
      return this.lineText(this.cursor.row)
    }
    const [start, end] = this.orderedEndpoints()

    if (this.mode === 'visual-line') {
      const lines: string[] = []
      for (let r = start.row; r <= end.row; r++) {
        lines.push(this.lineText(r))
      }
      return lines.join('\n')
    }

    if (this.mode === 'visual-block') {
      const topRow = Math.min(this.anchor.row, this.cursor.row)
      const botRow = Math.max(this.anchor.row, this.cursor.row)
      const leftCol = Math.min(this.anchor.col, this.cursor.col)
      const rightCol = Math.max(this.anchor.col, this.cursor.col)
      const lines: string[] = []
      for (let r = topRow; r <= botRow; r++) {
        // Use xterm cell-column slicing so wide/CJK glyphs preserve rectangular columns accurately
        const cellText = buf.getLine(r)?.translateToString(true, leftCol, rightCol + 1) ?? ''
        lines.push(cellText)
      }
      return lines.join('\n')
    }

    // visual-char
    if (start.row === end.row) {
      const line = buf.getLine(start.row)?.translateToString(false) ?? ''
      return line.slice(start.col, end.col + 1)
    }
    const parts: string[] = []
    for (let r = start.row; r <= end.row; r++) {
      const line = buf.getLine(r)?.translateToString(false) ?? ''
      if (r === start.row) {
        parts.push(line.slice(start.col).replace(/\s+$/, ''))
      } else if (r === end.row) {
        parts.push(line.slice(0, end.col + 1))
      } else {
        parts.push(line.replace(/\s+$/, ''))
      }
    }
    return parts.join('\n')
  }

  private syncSelection(): void {
    this.clampCursor()
    this.ensureVisible()
    try {
      if (this.mode === 'normal' || !this.anchor) {
        // Highlight the single cell under the copy cursor so the user always sees it clearly
        this.term.select(this.cursor.col, this.cursor.row, 1)
        return
      }
      if (this.mode === 'visual-line') {
        const top = Math.min(this.anchor.row, this.cursor.row)
        const bot = Math.max(this.anchor.row, this.cursor.row)
        this.term.selectLines(top, bot)
        return
      }
      if (this.mode === 'visual-block') {
        // True rectangular visual block is rendered via CopyBlockOverlay in TerminalView;
        // clear xterm's linear selection so middle lines aren't falsely highlighted full-width.
        this.term.clearSelection()
        return
      }
      // visual-char
      const [start, end] = this.orderedEndpoints()
      const len = (end.row - start.row) * this.term.cols + (end.col - start.col) + 1
      this.term.select(start.col, start.row, Math.max(1, len))
    } catch {
      /* ignore xterm selection bounds edge */
    }
  }

  private moveWordForward(bigWord: boolean): void {
    const buf = this.term.buffer.active
    let { row, col } = this.cursor
    let line = this.lineText(row)
    const classify = (ch: string) => (bigWord ? (isSpace(ch) ? 0 : 1) : charClass(ch))

    if (col < line.length) {
      const startCls = classify(line[col] || '')
      while (col < line.length && classify(line[col]) === startCls) col++
    }
    while (row < buf.length) {
      line = this.lineText(row)
      while (col < line.length && isSpace(line[col])) col++
      if (col < line.length) {
        this.cursor = { row, col }
        return
      }
      row++
      col = 0
    }
    this.cursor = { row: Math.max(0, buf.length - 1), col: Math.max(0, this.lineText(buf.length - 1).length - 1) }
  }

  private moveWordBackward(bigWord: boolean): void {
    let { row, col } = this.cursor
    const classify = (ch: string) => (bigWord ? (isSpace(ch) ? 0 : 1) : charClass(ch))

    const stepPrev = (): boolean => {
      if (col > 0) {
        col--
        return true
      }
      if (row > 0) {
        row--
        const len = this.lineText(row).length
        col = Math.max(0, len - 1)
        return true
      }
      return false
    }

    if (!stepPrev()) return
    while (isSpace(this.lineText(row)[col] || '')) {
      if (!stepPrev()) {
        this.cursor = { row: 0, col: 0 }
        return
      }
    }
    const targetCls = classify(this.lineText(row)[col] || '')
    while (col > 0 && classify(this.lineText(row)[col - 1] || '') === targetCls) {
      col--
    }
    this.cursor = { row, col }
  }

  private moveWordEnd(bigWord: boolean): void {
    const buf = this.term.buffer.active
    let { row, col } = this.cursor
    const classify = (ch: string) => (bigWord ? (isSpace(ch) ? 0 : 1) : charClass(ch))

    col++
    while (row < buf.length) {
      const line = this.lineText(row)
      while (col < line.length && isSpace(line[col])) col++
      if (col < line.length) {
        const cls = classify(line[col])
        while (col + 1 < line.length && classify(line[col + 1]) === cls) col++
        this.cursor = { row, col }
        return
      }
      row++
      col = 0
    }
    const last = Math.max(0, buf.length - 1)
    this.cursor = { row: last, col: Math.max(0, this.lineText(last).length - 1) }
  }

  private moveParagraph(dir: 1 | -1): void {
    const buf = this.term.buffer.active
    let row = this.cursor.row + dir
    const isBlank = (r: number) => this.lineText(r).trim().length === 0
    while (row > 0 && row < buf.length - 1 && isBlank(row)) row += dir
    while (row > 0 && row < buf.length - 1 && !isBlank(row)) row += dir
    this.cursor = { row: Math.max(0, Math.min(buf.length - 1, row)), col: 0 }
  }

  private findCharOnLine(kind: 'f' | 'F' | 't' | 'T', ch: string): boolean {
    const line = this.lineText(this.cursor.row)
    const forward = kind === 'f' || kind === 't'
    const till = kind === 't' || kind === 'T'
    if (forward) {
      const start = this.cursor.col + (till ? 2 : 1)
      const idx = line.indexOf(ch, start)
      if (idx < 0) return false
      this.cursor.col = till ? Math.max(0, idx - 1) : idx
      return true
    }
    const end = this.cursor.col - (till ? 2 : 1)
    if (end < 0) return false
    const idx = line.lastIndexOf(ch, end)
    if (idx < 0) return false
    this.cursor.col = till ? Math.min(this.term.cols - 1, idx + 1) : idx
    return true
  }

  private executeSearch(query: string, dir: 1 | -1): boolean {
    if (!query) return false
    const buf = this.term.buffer.active
    const total = buf.length
    if (total === 0) return false
    const needle = query.toLowerCase()

    for (let step = 0; step < total; step++) {
      const r = (this.cursor.row + dir * step + total) % total
      const line = this.lineText(r).toLowerCase()
      let foundCol = -1
      if (step === 0) {
        if (dir === 1) {
          foundCol = line.indexOf(needle, this.cursor.col + 1)
        } else if (this.cursor.col > 0) {
          foundCol = line.lastIndexOf(needle, this.cursor.col - 1)
        }
      } else {
        foundCol = dir === 1 ? line.indexOf(needle) : line.lastIndexOf(needle)
      }
      if (foundCol >= 0) {
        this.cursor = { row: r, col: foundCol }
        this.statusMessage = `${dir === 1 ? '/' : '?'}${query}`
        this.syncSelection()
        return true
      }
    }
    this.statusMessage = `Pattern not found: ${query}`
    return false
  }

  private yankText(text: string): void {
    void copyText(text)
    this.cb.onYank?.(text)
    this.exit()
  }

  // Returns true if the event was consumed by Vim Copy Mode.
  handleKeyEvent(ev: KeyboardEvent): boolean {
    if (!this.active) return false
    if (ev.type !== 'keydown') return true

    // Let Copy Mode toggle hotkey (⇧⌘C / Ctrl+Shift+C) bubble cleanly to App.tsx so it
    // toggles Copy Mode off exactly once without double-toggling.
    if (ev.shiftKey && (ev.metaKey || ev.ctrlKey) && !ev.altKey && ev.key.toLowerCase() === 'c') {
      return false
    }
    // Allow bare Cmd+C (without Shift) to yank selection and exit copy mode cleanly
    if (ev.metaKey && !ev.shiftKey && !ev.altKey && !ev.ctrlKey && ev.key.toLowerCase() === 'c') {
      ev.preventDefault()
      ev.stopPropagation()
      this.yankText(this.extractSelectionText())
      return true
    }
    // Let global meta shortcuts pass up to App.tsx (xterm is suppressed by terminal.ts)
    if (ev.metaKey) return false

    ev.preventDefault()
    ev.stopPropagation()

    // 1. Search prompt input mode
    if (this.searchActive) {
      if (ev.key === 'Escape') {
        this.searchActive = false
        this.searchQuery = ''
        this.statusMessage = ''
        this.emit()
        return true
      }
      if (ev.key === 'Enter') {
        const q = this.searchQuery
        const dir = this.searchDir
        this.searchActive = false
        if (q) {
          this.lastSearch = { query: q, dir }
          this.executeSearch(q, dir)
        }
        this.emit()
        return true
      }
      if (ev.key === 'Backspace') {
        this.searchQuery = this.searchQuery.slice(0, -1)
        this.emit()
        return true
      }
      if (ev.key.length === 1 && !ev.ctrlKey && !ev.altKey) {
        this.searchQuery += ev.key
        this.emit()
      }
      return true
    }

    // 2. Pending inline char find (f/F/t/T)
    if (this.pendingOp) {
      if (ev.key === 'Escape') {
        this.pendingOp = ''
        this.emit()
        return true
      }
      if (ev.key.length === 1 && !ev.ctrlKey && !ev.altKey) {
        const kind = this.pendingOp
        this.pendingOp = ''
        const count = this.consumeCount()
        this.lastFind = { kind, ch: ev.key }
        for (let i = 0; i < count; i++) {
          if (!this.findCharOnLine(kind, ev.key)) break
        }
        this.syncSelection()
        this.emit()
      }
      return true
    }

    const buf = this.term.buffer.active
    const key = ev.key

    // 3. Ctrl combinations
    if (ev.ctrlKey && !ev.altKey) {
      const k = key.toLowerCase()
      const half = Math.max(1, Math.floor(this.term.rows / 2))
      const page = Math.max(1, this.term.rows - 2)
      const count = this.consumeCount()
      if (k === 'u') {
        this.cursor.row -= half * count
      } else if (k === 'd') {
        this.cursor.row += half * count
      } else if (k === 'b') {
        this.cursor.row -= page * count
      } else if (k === 'f') {
        this.cursor.row += page * count
      } else if (k === 'v') {
        if (this.mode === 'visual-block') {
          this.mode = 'normal'
          this.anchor = null
        } else {
          if (!this.anchor) this.anchor = { ...this.cursor }
          this.mode = 'visual-block'
        }
      } else if (k === 'c' || k === '[') {
        this.exit()
        return true
      }
      this.syncSelection()
      this.emit()
      return true
    }

    // 4. Escape / q exit
    if (key === 'Escape') {
      if (this.mode !== 'normal') {
        this.mode = 'normal'
        this.anchor = null
        this.countBuffer = ''
        this.statusMessage = ''
        this.syncSelection()
        this.emit()
        return true
      }
      this.exit()
      return true
    }
    if (key === 'q') {
      this.exit()
      return true
    }

    // 5. Numeric count prefix
    if (/^[1-9]$/.test(key) || (key === '0' && this.countBuffer.length > 0)) {
      if (this.countBuffer.length < 4) {
        this.countBuffer += key
        this.emit()
      }
      return true
    }

    // 6. Search / inline find starters
    if (key === '/' || key === '?') {
      this.searchActive = true
      this.searchDir = key === '/' ? 1 : -1
      this.searchQuery = ''
      this.countBuffer = ''
      this.emit()
      return true
    }
    if (key === 'f' || key === 'F' || key === 't' || key === 'T') {
      this.pendingOp = key
      this.emit()
      return true
    }

    // 7. Visual mode toggles & anchor swap
    if (key === 'v') {
      if (this.mode === 'visual-char') {
        this.mode = 'normal'
        this.anchor = null
      } else {
        if (!this.anchor) this.anchor = { ...this.cursor }
        this.mode = 'visual-char'
      }
      this.countBuffer = ''
      this.syncSelection()
      this.emit()
      return true
    }
    if (key === 'V') {
      if (this.mode === 'visual-line') {
        this.mode = 'normal'
        this.anchor = null
      } else {
        if (!this.anchor) this.anchor = { ...this.cursor }
        this.mode = 'visual-line'
      }
      this.countBuffer = ''
      this.syncSelection()
      this.emit()
      return true
    }
    if (key === 'o' && this.mode !== 'normal' && this.anchor) {
      const tmp = this.anchor
      this.anchor = { ...this.cursor }
      this.cursor = tmp
      this.countBuffer = ''
      this.syncSelection()
      this.emit()
      return true
    }

    // 8. Yanking
    if (key === 'y' || (key === 'Enter' && this.mode !== 'normal')) {
      this.yankText(this.extractSelectionText())
      return true
    }
    if (key === 'D') {
      const line = this.lineText(this.cursor.row)
      this.yankText(line.slice(this.cursor.col))
      return true
    }

    // 9. Motions (all respect numeric count!)
    const hadCount = this.countBuffer.length > 0
    const count = this.consumeCount()
    this.statusMessage = ''

    switch (key) {
      case 'h':
      case 'ArrowLeft':
        this.cursor.col -= count
        break
      case 'l':
      case 'ArrowRight':
        this.cursor.col += count
        break
      case 'j':
      case 'ArrowDown':
        this.cursor.row += count
        break
      case 'k':
      case 'ArrowUp':
        this.cursor.row -= count
        break
      case '0':
        this.cursor.col = 0
        break
      case '^': {
        const line = this.lineText(this.cursor.row)
        const idx = line.search(/\S/)
        this.cursor.col = idx >= 0 ? idx : 0
        break
      }
      case '$': {
        const line = this.lineText(this.cursor.row)
        this.cursor.col = Math.max(0, line.length - 1)
        break
      }
      case 'w':
        for (let i = 0; i < count; i++) this.moveWordForward(false)
        break
      case 'W':
        for (let i = 0; i < count; i++) this.moveWordForward(true)
        break
      case 'b':
        for (let i = 0; i < count; i++) this.moveWordBackward(false)
        break
      case 'B':
        for (let i = 0; i < count; i++) this.moveWordBackward(true)
        break
      case 'e':
        for (let i = 0; i < count; i++) this.moveWordEnd(false)
        break
      case 'E':
        for (let i = 0; i < count; i++) this.moveWordEnd(true)
        break
      case 'H':
        this.cursor.row = buf.viewportY + Math.min(count - 1, this.term.rows - 1)
        break
      case 'M':
        this.cursor.row = buf.viewportY + Math.floor(this.term.rows / 2)
        break
      case 'L':
        this.cursor.row = Math.min(buf.length - 1, buf.viewportY + this.term.rows - 1 - Math.min(count - 1, this.term.rows - 1))
        break
      case 'g':
        this.cursor.row = hadCount ? Math.max(0, count - 1) : 0
        this.cursor.col = 0
        break
      case 'G':
        this.cursor.row = hadCount ? Math.min(buf.length - 1, Math.max(0, count - 1)) : Math.max(0, buf.length - 1)
        break
      case '{':
        for (let i = 0; i < count; i++) this.moveParagraph(-1)
        break
      case '}':
        for (let i = 0; i < count; i++) this.moveParagraph(1)
        break
      case 'n':
        if (this.lastSearch) {
          for (let i = 0; i < count; i++) {
            this.executeSearch(this.lastSearch.query, this.lastSearch.dir)
          }
        }
        break
      case 'N':
        if (this.lastSearch) {
          const opp: 1 | -1 = this.lastSearch.dir === 1 ? -1 : 1
          for (let i = 0; i < count; i++) {
            this.executeSearch(this.lastSearch.query, opp)
          }
        }
        break
      case ';':
        if (this.lastFind) {
          for (let i = 0; i < count; i++) {
            if (!this.findCharOnLine(this.lastFind.kind, this.lastFind.ch)) break
          }
        }
        break
      case ',':
        if (this.lastFind) {
          const flip: Record<'f' | 'F' | 't' | 'T', 'f' | 'F' | 't' | 'T'> = {
            f: 'F',
            F: 'f',
            t: 'T',
            T: 't',
          }
          const opp = flip[this.lastFind.kind]
          for (let i = 0; i < count; i++) {
            if (!this.findCharOnLine(opp, this.lastFind.ch)) break
          }
        }
        break
      default:
        return true
    }

    this.syncSelection()
    this.emit()
    return true
  }
}
