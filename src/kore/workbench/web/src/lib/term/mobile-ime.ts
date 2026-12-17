// iOS Safari & Android Gboard / CJK IME Hardening Bridge for xterm.js:
// - Hardens `.xterm-helper-textarea` (`autocorrect`, `autocapitalize="none"`, `autocomplete="off"`,
//   `spellcheck="false"`, `enterkeyhint="send"`, `font-size: 16px` preventing iOS auto-zoom)
// - Intercepts `beforeinput` `deleteContentBackward` on empty helper textarea so Android/iOS
//   Backspace NEVER gets swallowed
// - Guards `compositionstart` / `compositionend` against Gboard / Sogou / Baidu CJK double-char commits
// - Manages REX `openKeyboardManually` lock so tapping `.xterm` on touch NEVER pops the OS keyboard
//   unless explicitly summoned via `focusDirectKeyboard()` or user disables manual-keyboard mode
// - Single source of truth for tri-state `off | armed | locked` Ctrl & Alt modifiers (P0-3)
//   and true `.xterm-helper-textarea` focus/unlock state (`directKeyboardActive`, P1-6)
// - Formats Bracketed Paste (`\x1b[200~...\x1b[201~`) payloads safely when `?2004` is enabled
import type {
  MobileKeyboardPrefs,
  ModifierState,
  TerminalModifierStates,
} from './mobile-display'

export interface StickyModifiers {
  ctrl: boolean
  alt: boolean
}

export interface MobileImeBridgeOptions {
  textarea: HTMLTextAreaElement | null
  isMobileEnv: () => boolean
  getPrefs: () => MobileKeyboardPrefs
  onDirectInput: (data: string) => void
  onModifiersChange?: (next: TerminalModifierStates) => void
  onDirectKeyboardChange?: (active: boolean) => void
  onStickyModifiersCleared?: (next: StickyModifiers) => void
}

const COMMIT_DEDUP_WINDOW_MS = 45
const BACKSPACE_DEDUP_WINDOW_MS = 35

function normalizeModifierState(v: boolean | ModifierState): ModifierState {
  if (v === 'locked' || v === 'armed' || v === 'off') return v
  return v ? 'armed' : 'off'
}

export function applyCtrlModifier(data: string): string {
  if (!data) return data
  const cp = data.codePointAt(0)
  if (cp === undefined) return data
  let cc = -1
  if (cp >= 97 && cp <= 122) cc = cp - 96 // a-z -> 0x01..0x1a
  else if (cp >= 64 && cp <= 95) cc = cp - 64 // @, A-Z, [ \ ] ^ _ -> 0x00..0x1f
  else if (cp === 63) cc = 127 // ? -> DEL
  return cc >= 0 ? String.fromCharCode(cc) + data.slice(1) : data
}

export function applyAltModifier(data: string): string {
  if (!data) return data
  if (data.startsWith('\x1b')) return data
  return '\x1b' + data
}

function isProtocolSequence(data: string): boolean {
  if (data === '\x1b[I' || data === '\x1b[O') return true
  if (data.startsWith('\x1b[<') || data.startsWith('\x1b[M')) return true
  return false
}

export function formatBracketedPastePayload(
  text: string,
  bracketedPasteEnabled: boolean,
): { payload: string; usedBracketedPaste: boolean } {
  if (!text) return { payload: '', usedBracketedPaste: false }
  const normalized = text.replace(/\r\n/g, '\n')
  const needsBracketing = bracketedPasteEnabled && (normalized.includes('\n') || normalized.length > 1)
  if (!needsBracketing) {
    return { payload: normalized, usedBracketedPaste: false }
  }
  // Strip any embedded EBP marker so untrusted text cannot prematurely close bracketed paste
  const safeBody = normalized.split('\x1b[201~').join('')
  return {
    payload: `\x1b[200~${safeBody}\x1b[201~`,
    usedBracketedPaste: true,
  }
}

export class MobileImeBridge {
  private readonly opts: MobileImeBridgeOptions
  private readonly ta: HTMLTextAreaElement | null
  private composing = false
  private lastCommittedText = ''
  private lastCommitTs = 0
  private commitConsumedOnce = false
  private lastKeydownBackspaceTs = 0
  private directKeyboardUnlocked = false
  private directKeyboardFocused = false
  private lastReportedDirectKb = false
  private modifiers: TerminalModifierStates = { ctrl: 'off', alt: 'off' }
  private disposed = false

  constructor(opts: MobileImeBridgeOptions) {
    this.opts = opts
    this.ta = opts.textarea
    if (this.ta) {
      this.applyAttributes()
      this.ta.addEventListener('beforeinput', this.onBeforeInput)
      this.ta.addEventListener('keydown', this.onKeyDown)
      this.ta.addEventListener('compositionstart', this.onCompositionStart)
      this.ta.addEventListener('compositionend', this.onCompositionEnd)
      this.ta.addEventListener('focus', this.onFocus)
      this.ta.addEventListener('blur', this.onBlur)
    }
  }

  private notifyDirectKeyboardIfChanged(): void {
    const active = this.isDirectKeyboardActive()
    if (active !== this.lastReportedDirectKb) {
      this.lastReportedDirectKb = active
      this.opts.onDirectKeyboardChange?.(active)
    }
  }

  public isDirectKeyboardActive(): boolean {
    if (this.disposed || !this.ta) return false
    if (!this.directKeyboardFocused) return false
    if (this.opts.isMobileEnv() && this.opts.getPrefs().openKeyboardManually && !this.directKeyboardUnlocked) {
      return false
    }
    return true
  }

  public applyAttributes(): void {
    const ta = this.ta
    if (!ta) return
    const prefs = this.opts.getPrefs()
    const mobile = this.opts.isMobileEnv()

    ta.setAttribute('autocapitalize', 'none')
    ta.setAttribute('autocomplete', 'off')
    ta.setAttribute('autocorrect', prefs.autocorrect ? 'on' : 'off')
    ta.setAttribute('spellcheck', prefs.autocorrect ? 'true' : 'false')
    ta.setAttribute('enterkeyhint', 'send')
    ta.setAttribute('data-gramm', 'false')
    ta.setAttribute('data-smartpunctuation', 'false')

    if (mobile) {
      // Prevent iOS Safari auto-zoom whenever `.xterm-helper-textarea` receives focus
      ta.style.fontSize = '16px'
      const manualLocked = prefs.openKeyboardManually && !this.directKeyboardUnlocked
      ta.readOnly = manualLocked
      ta.setAttribute('inputmode', manualLocked ? 'none' : 'text')
    } else {
      this.directKeyboardUnlocked = false
      ta.readOnly = false
      ta.setAttribute('inputmode', 'text')
    }
    this.notifyDirectKeyboardIfChanged()
  }

  public focusDirectKeyboard(): void {
    const ta = this.ta
    if (!ta || this.disposed) return
    this.directKeyboardUnlocked = true
    this.applyAttributes()
    try {
      ta.focus({ preventScroll: true })
    } catch {
      try {
        ta.focus()
      } catch {
        /* ignore */
      }
    }
    if (typeof document === 'undefined' || document.activeElement === ta) {
      this.directKeyboardFocused = true
    }
    this.notifyDirectKeyboardIfChanged()
  }

  public blurDirectKeyboard(): void {
    const ta = this.ta
    if (!ta || this.disposed) return
    this.directKeyboardUnlocked = false
    this.directKeyboardFocused = false
    try {
      ta.blur()
    } catch {
      /* ignore */
    }
    this.applyAttributes()
    this.notifyDirectKeyboardIfChanged()
  }

  public shouldBlockImplicitFocus(): boolean {
    if (!this.opts.isMobileEnv()) return false
    return this.opts.getPrefs().openKeyboardManually && !this.directKeyboardUnlocked
  }

  public isComposing(): boolean {
    return this.composing
  }

  public setModifierState(key: 'ctrl' | 'alt', state: ModifierState): void {
    const clean = normalizeModifierState(state)
    if (this.modifiers[key] === clean) return
    this.modifiers = { ...this.modifiers, [key]: clean }
    this.opts.onModifiersChange?.({ ...this.modifiers })
  }

  public setModifiers(mods: { ctrl: boolean | ModifierState; alt: boolean | ModifierState }): void {
    const nextCtrl = normalizeModifierState(mods.ctrl)
    const nextAlt = normalizeModifierState(mods.alt)
    if (this.modifiers.ctrl === nextCtrl && this.modifiers.alt === nextAlt) return
    this.modifiers = { ctrl: nextCtrl, alt: nextAlt }
    this.opts.onModifiersChange?.({ ...this.modifiers })
  }

  public setStickyModifiers(
    mods: { ctrl: boolean | ModifierState; alt: boolean | ModifierState },
  ): void {
    this.setModifiers(mods)
  }

  public getModifiers(): TerminalModifierStates {
    return { ...this.modifiers }
  }

  public getStickyModifiers(): StickyModifiers {
    return {
      ctrl: this.modifiers.ctrl !== 'off',
      alt: this.modifiers.alt !== 'off',
    }
  }

  // Transform outgoing keystrokes when Ctrl / Alt modifiers are armed or locked
  // (applies uniformly to BOTH toolbar keys AND OS keyboard keys).
  // P0-3: ONLY clears 'armed' -> 'off' while preserving 'locked'!
  public transformOutgoing(data: string): string {
    if (!data || (this.modifiers.ctrl === 'off' && this.modifiers.alt === 'off')) return data
    if (isProtocolSequence(data)) return data

    let out = data
    if (this.modifiers.ctrl !== 'off') {
      out = applyCtrlModifier(out)
    }
    if (this.modifiers.alt !== 'off') {
      out = applyAltModifier(out)
    }

    const nextCtrl: ModifierState = this.modifiers.ctrl === 'armed' ? 'off' : this.modifiers.ctrl
    const nextAlt: ModifierState = this.modifiers.alt === 'armed' ? 'off' : this.modifiers.alt
    if (nextCtrl !== this.modifiers.ctrl || nextAlt !== this.modifiers.alt) {
      this.modifiers = { ctrl: nextCtrl, alt: nextAlt }
      this.opts.onModifiersChange?.({ ...this.modifiers })
      this.opts.onStickyModifiersCleared?.({
        ctrl: nextCtrl !== 'off',
        alt: nextAlt !== 'off',
      })
    }
    return out
  }

  // Guards against Gboard / Sogou / Baidu CJK double-character commits (`xterm#3600/#6289/#6320`).
  public shouldSuppressDuplicateData(data: string): boolean {
    if (!data || !this.lastCommittedText) return false
    const elapsed = performance.now() - this.lastCommitTs
    if (elapsed > COMMIT_DEDUP_WINDOW_MS) {
      this.lastCommittedText = ''
      this.commitConsumedOnce = false
      return false
    }
    if (data !== this.lastCommittedText) return false
    if (!this.commitConsumedOnce) {
      this.commitConsumedOnce = true
      return false
    }
    // Second identical emission within 45ms of compositionend -> drop duplicate!
    this.lastCommittedText = ''
    this.commitConsumedOnce = false
    return true
  }

  private readonly onKeyDown = (ev: KeyboardEvent): void => {
    if (ev.key === 'Backspace' && !ev.isComposing && ev.keyCode !== 229) {
      this.lastKeydownBackspaceTs = performance.now()
    }
  }

  private readonly onBeforeInput = (ev: InputEvent): void => {
    if (this.disposed || !this.ta) return
    if (ev.isComposing || this.composing) return

    // Empty-textarea Backspace rescue for Android Gboard / Samsung / Baidu / iOS keyboards
    if (ev.inputType === 'deleteContentBackward' && this.ta.value.length === 0) {
      const sinceKeydown = performance.now() - this.lastKeydownBackspaceTs
      if (sinceKeydown > BACKSPACE_DEDUP_WINDOW_MS) {
        ev.preventDefault()
        this.opts.onDirectInput('\x7f')
      }
    }
  }

  private readonly onCompositionStart = (): void => {
    this.composing = true
    this.lastCommittedText = ''
    this.commitConsumedOnce = false
  }

  private readonly onCompositionEnd = (ev: CompositionEvent): void => {
    this.composing = false
    const committed = typeof ev.data === 'string' ? ev.data : ''
    if (committed) {
      this.lastCommittedText = committed
      this.lastCommitTs = performance.now()
      this.commitConsumedOnce = false
    }
  }

  private readonly onFocus = (): void => {
    if (this.disposed) return
    if (this.shouldBlockImplicitFocus()) return
    this.directKeyboardFocused = true
    this.notifyDirectKeyboardIfChanged()
  }

  private readonly onBlur = (): void => {
    if (this.disposed) return
    this.directKeyboardFocused = false
    if (this.opts.isMobileEnv() && this.opts.getPrefs().openKeyboardManually) {
      this.directKeyboardUnlocked = false
      this.applyAttributes()
    } else {
      this.notifyDirectKeyboardIfChanged()
    }
  }

  public dispose(): void {
    if (this.disposed) return
    this.disposed = true
    if (this.ta) {
      this.ta.removeEventListener('beforeinput', this.onBeforeInput)
      this.ta.removeEventListener('keydown', this.onKeyDown)
      this.ta.removeEventListener('compositionstart', this.onCompositionStart)
      this.ta.removeEventListener('compositionend', this.onCompositionEnd)
      this.ta.removeEventListener('focus', this.onFocus)
      this.ta.removeEventListener('blur', this.onBlur)
    }
  }
}
