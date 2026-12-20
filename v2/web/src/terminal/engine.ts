import { Terminal, type IDisposable } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon, type ISearchOptions } from '@xterm/addon-search';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { WebglAddon } from '@xterm/addon-webgl';
import type { TermCacheEntry } from '@/core/types';
import { idb } from '@/core/idb';
import {
  FTYPE_TERM_DATA, FTYPE_TERM_EVENT, FTYPE_TERM_RESIZE, FTYPE_TERM_RESUME_ACK,
  FTYPE_TERM_SCROLLBACK, FTYPE_TERM_VIEWPORT, buildViewportRestoreAnsi,
  decodeViewportSnapshot, type DecodedFrame,
} from '@/core/wire';
import { koreWs } from '@/core/ws';
import { ScrollbackPager } from './scrollback';
import {
  DARK_THEME, LIGHT_THEME, SEARCH_DECORATIONS, applyCtrlModifier,
  applyTerminalPrefsToOptions, captureViewportPlain, decodeOsc52Text,
  normalizeCursorStyle, normalizeScrollback,
  type StickyModifiers, type TermEventPayload, type TermRenderPrefs,
} from './theme';

export type { StickyModifiers, TermEventPayload };

export interface EngineCallbacks {
  onOpenSearch?: () => void;
  onSelectionChange?: (hasSelection: boolean) => void;
  onSearchResults?: (index: number, count: number) => void;
  onEvent?: (ev: TermEventPayload) => void;
  onError?: (err: string | null) => void;
  onUserInput?: () => void;
  onModifiersConsumed?: () => void;
}

export interface EngineOptions {
  nodeIp: string;
  name: string;
  blockId?: string;
  paneId: string;
  mobile: boolean;
  visible: boolean;
  focused: boolean;
  prefs: TermRenderPrefs;
  callbacks?: EngineCallbacks;
}

const CACHE_THROTTLE_MS = 1500;
const IN_FLIGHT_BASE_MS = 25;
const IN_FLIGHT_MAX_MS = 250;
const enc = new TextEncoder();
const dec = new TextDecoder();

export class TerminalEngine {
  readonly term: Terminal;
  private readonly fitAddon = new FitAddon();
  private readonly searchAddon = new SearchAddon();
  private readonly pager = new ScrollbackPager();
  private webgl: WebglAddon | null = null;
  private container: HTMLElement | null = null;
  private ro: ResizeObserver | null = null;
  private disposables: IDisposable[] = [];

  private readonly nodeIp: string;
  private readonly name: string;
  private readonly blockId?: string;
  private readonly subKey: string;
  private readonly cacheKey: string;
  private readonly mobile: boolean;
  private readonly cb: EngineCallbacks;

  private subId = 0;
  private visible: boolean;
  private focused: boolean;
  private mobileReflow: boolean;
  private disposed = false;

  private lastSeq = 0;
  private pendingSeqReset = false;
  private modeBits = 0;
  private hasLivePaint = false;
  private dirtySinceSnap = false;
  private decodingViewport = false;
  private frameGen = 0;
  private pendingDecodeFrames: DecodedFrame[] = [];

  private nextClientSeq = 0;
  private inFlight: Array<{ seq: number; bytes: Uint8Array; retries: number }> = [];
  private retryTimers = new Map<number, ReturnType<typeof setTimeout>>();
  private stickyMods: StickyModifiers = { ctrl: false, alt: false };

  private resizeTimer: number | null = null;
  private cacheTimer: number | null = null;
  private lastSentGeom = { cols: 0, rows: 0 };

  constructor(opts: EngineOptions) {
    this.nodeIp = opts.nodeIp;
    this.name = opts.name;
    this.blockId = opts.blockId;
    this.subKey = `pane:${opts.paneId}:${opts.blockId || `${opts.nodeIp}/${opts.name}`}`;
    this.cacheKey = opts.blockId || `${opts.nodeIp}/${opts.name}`;
    this.mobile = opts.mobile;
    this.visible = opts.visible;
    this.focused = opts.focused;
    this.mobileReflow = opts.prefs.mobileReflow;
    this.cb = opts.callbacks ?? {};

    this.term = new Terminal({
      allowProposedApi: true,
      cursorBlink: true,
      cursorStyle: normalizeCursorStyle(opts.prefs.cursorStyle),
      scrollback: normalizeScrollback(opts.prefs.scrollback),
      fontSize: opts.prefs.fontSize,
      fontFamily: opts.prefs.fontFamily,
      theme: opts.prefs.theme === 'light' ? LIGHT_THEME : DARK_THEME,
      macOptionIsMeta: true,
      rightClickSelectsWord: true,
      drawBoldTextInBrightColors: true,
      smoothScrollDuration: 0,
    });
    this.term.loadAddon(this.fitAddon);
    this.term.loadAddon(this.searchAddon);
    this.term.loadAddon(new WebLinksAddon());
    this.term.loadAddon(new Unicode11Addon());
    this.term.unicode.activeVersion = '11';
  }

  mount(container: HTMLElement): void {
    if (this.disposed) return;
    this.container = container;
    this.term.open(container);
    this.tryEnableWebgl();
    this.wireTerminalEvents();
    container.addEventListener('pointerdown', this.onPointerDown);
    this.ro = new ResizeObserver(() => this.scheduleFit(this.focused ? 'take' : 'request'));
    this.ro.observe(container);
    void this.warmPaintFromCache();

    this.subId = koreWs.subscribe(this.subKey, this.nodeIp, this.name, {
      getSinceSeq: () => (this.hasLivePaint ? this.lastSeq : 0),
      onFrame: (f) => this.handleFrame(f),
      onInputAck: (seq) => {
        const t = this.retryTimers.get(seq);
        if (t !== undefined) {
          clearTimeout(t);
          this.retryTimers.delete(seq);
        }
        if (this.inFlight.length) this.inFlight = this.inFlight.filter((i) => i.seq !== seq);
      },
      onInputInFlight: (seq) => this.scheduleInFlightRetry(seq),
      onGeom: (cols, rows) => this.handleServerGeom(cols, rows),
      onError: (err) => this.cb.onError?.(err),
      onHelloReady: (restarted) => {
        if (restarted) {
          // Daemon rebooted: discard stale sequence cursor and pre-reboot queued inputs
          // BEFORE `sub` is sent so the server delivers a fresh authoritative viewport.
          this.lastSeq = 0;
          this.pendingSeqReset = true;
          this.clearInFlight();
        }
      },
      onReconnect: (restarted) => this.handleReconnect(restarted),
    }, this.blockId);

    if (this.focused && this.visible) koreWs.focusTerm(this.subKey);
    if (!this.visible) koreWs.pauseTerm(this.subKey);
    document.addEventListener('visibilitychange', this.onVisChange);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    document.removeEventListener('visibilitychange', this.onVisChange);
    if (this.resizeTimer !== null) window.clearTimeout(this.resizeTimer);
    if (this.cacheTimer !== null) window.clearTimeout(this.cacheTimer);
    this.clearInFlight();
    this.flushCacheNow();
    koreWs.unsubscribe(this.subKey);
    this.ro?.disconnect();
    this.container?.removeEventListener('pointerdown', this.onPointerDown);
    for (const d of this.disposables) d.dispose();
    this.disposables = [];
    try { this.webgl?.dispose(); } catch { /* ignore */ }
    this.webgl = null;
    this.term.dispose();
  }

  applyPrefs(prefs: TermRenderPrefs): void {
    if (this.disposed) return;
    const reflowChanged = this.mobileReflow !== prefs.mobileReflow;
    this.mobileReflow = prefs.mobileReflow;
    const { layoutChanged } = applyTerminalPrefsToOptions(this.term.options, prefs);
    if (layoutChanged || reflowChanged) this.scheduleFit(this.focused ? 'take' : 'request');
  }

  clearTerminalLocal(): void {
    if (this.disposed) return;
    this.term.clear();
  }

  resetTerminalLocal(): void {
    if (this.disposed) return;
    this.term.reset();
    this.lastSeq = 0;
    this.pendingSeqReset = true;
  }

  setFocused(focused: boolean): void {
    this.focused = focused;
    if (this.disposed || !focused) return;
    koreWs.focusTerm(this.subKey);
    if (this.visible) {
      this.term.focus();
      this.scheduleFit('take');
    }
  }

  setVisible(visible: boolean): void {
    if (this.disposed || this.visible === visible) return;
    this.visible = visible;
    if (!visible) {
      this.flushCacheNow();
      koreWs.pauseTerm(this.subKey);
    } else {
      koreWs.resumeTerm(this.subKey, this.lastSeq);
      if (this.focused) koreWs.focusTerm(this.subKey);
      this.scheduleFit(this.focused ? 'take' : 'request');
    }
  }

  setStickyModifiers(mods: StickyModifiers): void {
    this.stickyMods = { ...mods };
  }

  focus(): void {
    if (this.disposed) return;
    koreWs.focusTerm(this.subKey);
    this.term.focus();
  }

  sendText(text: string): void {
    if (!this.disposed && text) this.sendBytes(enc.encode(text));
  }

  pasteText(text: string): void {
    if (this.disposed || !text) return;
    this.sendText(this.term.modes.bracketedPasteMode ? `\x1b[200~${text}\x1b[201~` : text);
  }

  sendBytes(bytes: Uint8Array): void {
    if (this.disposed || bytes.length === 0) return;
    const seq = ++this.nextClientSeq;
    this.inFlight.push({ seq, bytes, retries: 0 });
    if (this.inFlight.length > 512) {
      const dropped = this.inFlight.shift();
      if (dropped) {
        const t = this.retryTimers.get(dropped.seq);
        if (t !== undefined) {
          clearTimeout(t);
          this.retryTimers.delete(dropped.seq);
        }
      }
    }
    if (this.subId > 0) koreWs.sendInput(this.subId, seq, bytes);
    this.cb.onUserInput?.();
  }

  private clearInFlight(): void {
    for (const t of this.retryTimers.values()) clearTimeout(t);
    this.retryTimers.clear();
    this.inFlight = [];
  }

  private scheduleInFlightRetry(seq: number): void {
    if (this.disposed || this.retryTimers.has(seq)) return;
    const item = this.inFlight.find((i) => i.seq === seq);
    if (!item) return;
    const delay = Math.min(IN_FLIGHT_MAX_MS, IN_FLIGHT_BASE_MS * Math.pow(2, Math.min(item.retries, 4)));
    item.retries += 1;
    const timer = setTimeout(() => {
      this.retryTimers.delete(seq);
      if (this.disposed || this.subId <= 0) return;
      const stillPending = this.inFlight.find((i) => i.seq === seq);
      if (stillPending) koreWs.sendInput(this.subId, stillPending.seq, stillPending.bytes);
    }, delay);
    this.retryTimers.set(seq, timer);
  }

  search(query: string, dir: 'next' | 'prev', opts?: ISearchOptions): boolean {
    if (this.disposed) return false;
    if (!query) { this.clearSearch(); return false; }
    const merged: ISearchOptions = { ...opts, decorations: SEARCH_DECORATIONS };
    return dir === 'prev'
      ? this.searchAddon.findPrevious(query, merged)
      : this.searchAddon.findNext(query, merged);
  }

  clearSearch(): void {
    if (this.disposed) return;
    this.searchAddon.clearDecorations();
    this.cb.onSearchResults?.(0, 0);
  }

  getSelection(): string { return this.disposed ? '' : this.term.getSelection(); }
  clearSelection(): void { if (!this.disposed) this.term.clearSelection(); }

  fit(lease: 'take' | 'request' = 'request'): void {
    if (this.disposed || !this.visible || !this.container) return;
    if (this.mobile && !this.mobileReflow) return;
    const rect = this.container.getBoundingClientRect();
    if (rect.width < 24 || rect.height < 24) return;
    const dims = this.fitAddon.proposeDimensions();
    if (!dims || dims.cols < 2 || dims.rows < 2) return;
    if (this.term.cols !== dims.cols || this.term.rows !== dims.rows) {
      this.term.resize(dims.cols, dims.rows);
    }
    const pw = Math.round(rect.width);
    const ph = Math.round(rect.height);
    if (this.subId > 0 && (this.lastSentGeom.cols !== dims.cols || this.lastSentGeom.rows !== dims.rows || lease === 'take')) {
      this.lastSentGeom = { cols: dims.cols, rows: dims.rows };
      koreWs.sendResize(this.subId, dims.cols, dims.rows, pw, ph);
    }
  }

  private tryEnableWebgl(): void {
    try {
      const probe = document.createElement('canvas');
      const ctx = probe.getContext('webgl2');
      if (!ctx) { this.webgl = null; return; }
      const dbg = ctx.getExtension('WEBGL_debug_renderer_info');
      const renderer = dbg ? String(ctx.getParameter(dbg.UNMASKED_RENDERER_WEBGL) || '') : '';
      if (/swiftshader|llvmpipe|software|basic render/i.test(renderer)) {
        this.webgl = null;
        return;
      }
      const gl = new WebglAddon();
      gl.onContextLoss(() => { try { gl.dispose(); } catch { /* ignore */ } this.webgl = null; });
      this.term.loadAddon(gl);
      this.webgl = gl;
    } catch { this.webgl = null; }
  }

  private wireTerminalEvents(): void {
    this.term.attachCustomKeyEventHandler((ev) => {
      if (ev.isComposing || ev.keyCode === 229 || ev.type !== 'keydown') return true;
      const k = ev.key.toLowerCase();
      if ((ev.metaKey || ev.ctrlKey) && !ev.altKey && k === 'f') {
        ev.preventDefault();
        this.cb.onOpenSearch?.();
        return false;
      }
      if ((ev.metaKey && k === 'c') || (ev.ctrlKey && ev.shiftKey && k === 'c')) {
        if (this.term.hasSelection()) {
          void navigator.clipboard?.writeText(this.term.getSelection()).catch(() => {});
          return false;
        }
        if (ev.ctrlKey && ev.shiftKey) return false;
      }
      if ((ev.metaKey || ev.ctrlKey) && !ev.altKey && k === 'k') return false;
      if ((ev.metaKey || ev.ctrlKey) && ev.shiftKey && k === 'p') return false;
      if (ev.metaKey && !ev.altKey && (k === '\\' || k === 'b' || k === 'd' || k === 'w' || k === 't' || k === '[' || k === ']')) return false;
      if (ev.metaKey && ev.shiftKey && (ev.key === 'Enter' || k === 'z' || k === '[' || k === ']')) return false;
      if ((ev.metaKey || ev.ctrlKey) && ev.altKey && (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight' || ev.key === 'ArrowUp' || ev.key === 'ArrowDown')) return false;
      if (ev.altKey && !ev.metaKey && !ev.ctrlKey && (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight')) return false;
      return true;
    });

    this.disposables.push(
      this.term.onData((raw) => {
        let out = raw;
        if (this.stickyMods.ctrl || this.stickyMods.alt) {
          if (this.stickyMods.ctrl) out = applyCtrlModifier(out);
          if (this.stickyMods.alt) out = `\x1b${out}`;
          this.stickyMods = { ctrl: false, alt: false };
          this.cb.onModifiersConsumed?.();
        }
        this.sendText(out);
      }),
      this.term.onBinary((raw) => {
        const bytes = new Uint8Array(raw.length);
        for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i) & 0xff;
        this.sendBytes(bytes);
      }),
      this.term.onSelectionChange(() => this.cb.onSelectionChange?.(this.term.hasSelection())),
      this.searchAddon.onDidChangeResults((r) => this.cb.onSearchResults?.(r.resultIndex, r.resultCount)),
      this.term.parser.registerOscHandler(52, (data) => {
        const txt = decodeOsc52Text(data);
        if (txt !== null) void navigator.clipboard?.writeText(txt).catch(() => {});
        return txt !== null;
      }),
    );
  }

  private onPointerDown = (): void => { if (!this.disposed) koreWs.focusTerm(this.subKey); };
  private onVisChange = (): void => { if (document.hidden) this.flushCacheNow(); };

  private async warmPaintFromCache(): Promise<void> {
    try {
      const e = await idb.getTermCache(this.cacheKey);
      if (!e || this.disposed || this.hasLivePaint) return;
      if (e.cols >= 2 && e.rows >= 2) this.term.resize(e.cols, e.rows);
      this.modeBits = e.modeBits;
      this.term.write(buildViewportRestoreAnsi({
        cursor: { x: e.cx, y: e.cy, visible: true },
        mode_bits: e.modeBits,
        viewport_ansi: e.viewportAnsi,
      }));
    } catch { /* ignore */ }
  }

  private handleFrame(frame: DecodedFrame): void {
    if (this.disposed) return;
    if (frame.ftype === FTYPE_TERM_VIEWPORT) void this.handleViewportFrame(frame);
    else if (frame.ftype === FTYPE_TERM_DATA) {
      if (this.decodingViewport) this.pendingDecodeFrames.push(frame);
      else this.applyLiveData(frame);
    } else if (frame.ftype === FTYPE_TERM_RESUME_ACK) this.handleResumeAck(frame);
    else if (frame.ftype === FTYPE_TERM_SCROLLBACK) {
      this.pager.onChunk(this.term, this.subId, this.modeBits, frame.payload, () => this.disposed);
    } else if (frame.ftype === FTYPE_TERM_RESIZE) {
      try {
        const sz = JSON.parse(dec.decode(frame.payload)) as { cols?: number; rows?: number };
        if (sz.cols && sz.rows) this.handleServerGeom(sz.cols, sz.rows);
      } catch { /* ignore */ }
    } else if (frame.ftype === FTYPE_TERM_EVENT) {
      try {
        const ev = JSON.parse(dec.decode(frame.payload)) as TermEventPayload;
        if (ev && ev.type === 'seq_gap') {
          this.pendingSeqReset = true;
          this.lastSeq = 0;
        }
        this.cb.onEvent?.(ev);
      } catch { /* ignore */ }
    }
  }

  private async handleViewportFrame(frame: DecodedFrame): Promise<void> {
    const gen = ++this.frameGen;
    this.decodingViewport = true;
    this.pendingDecodeFrames = [];
    const vp = await decodeViewportSnapshot(frame.payload);
    if (this.disposed || gen !== this.frameGen) return;
    if (!vp) {
      this.decodingViewport = false;
      return;
    }

    this.hasLivePaint = true;
    const clearScrollback = this.pendingSeqReset;
    if (this.pendingSeqReset) {
      this.lastSeq = vp.seq;
      this.pendingSeqReset = false;
    } else {
      this.lastSeq = Math.max(this.lastSeq, vp.seq);
    }
    this.modeBits = vp.mode_bits;
    this.dirtySinceSnap = false;
    this.pager.reset(vp);
    this.cb.onError?.(null);

    if (vp.size.cols >= 2 && vp.size.rows >= 2) this.term.resize(vp.size.cols, vp.size.rows);

    const restoreAnsi = (clearScrollback ? '\x1b[3J' : '') + buildViewportRestoreAnsi(vp);
    // Keep `decodingViewport = true` until `term.write` finishes so live frames
    // arriving asynchronously are queued and applied strictly in order afterwards.
    this.term.write(restoreAnsi, () => {
      if (this.disposed || gen !== this.frameGen) return;
      this.decodingViewport = false;
      const queued = this.pendingDecodeFrames;
      this.pendingDecodeFrames = [];
      for (const q of queued) if (q.seq > this.lastSeq || q.seq === 0) this.applyLiveData(q);
      this.term.refresh(0, Math.max(0, this.term.rows - 1));
      this.fit(this.focused ? 'take' : 'request');
      this.scheduleCacheSave();
      this.pager.startIfNeeded(this.subId);
    });
  }

  private applyLiveData(frame: DecodedFrame): void {
    if (frame.seq > 0) {
      if (frame.seq <= this.lastSeq) return;
      this.lastSeq = frame.seq;
    }
    this.hasLivePaint = true;
    this.dirtySinceSnap = true;
    this.pager.recordLiveDelta(frame.payload);
    this.term.write(frame.payload);
    this.scheduleCacheSave();
  }

  private handleResumeAck(frame: DecodedFrame): void {
    try {
      const ack = JSON.parse(dec.decode(frame.payload)) as {
        cols?: number;
        rows?: number;
        seq?: number;
        delta_bytes?: number;
      };
      // Only advance `lastSeq` immediately when no `TERM_DATA` delta frame follows
      // (`delta_bytes === 0`). For non-empty deltas, `emit_attach_payload` sends a
      // `TERM_DATA` frame with the exact same `frame.seq`, which advances `lastSeq`
      // inside `applyLiveData` once applied.
      if (ack.delta_bytes === 0) {
        const resumeSeq = frame.seq > 0 ? frame.seq : (typeof ack.seq === 'number' ? ack.seq : 0);
        if (resumeSeq > 0) this.lastSeq = Math.max(this.lastSeq, resumeSeq);
      }
      if (ack.cols && ack.rows && ack.cols >= 2 && ack.rows >= 2 && (this.term.cols !== ack.cols || this.term.rows !== ack.rows)) {
        this.term.resize(ack.cols, ack.rows);
      }
      this.hasLivePaint = true;
      this.cb.onError?.(null);
    } catch { /* ignore */ }
  }

  private handleServerGeom(cols: number, rows: number): void {
    if (!this.disposed && this.mobile && !this.mobileReflow && cols >= 2 && rows >= 2) {
      if (this.term.cols !== cols || this.term.rows !== rows) this.term.resize(cols, rows);
    }
  }

  private handleReconnect(restarted: boolean): void {
    if (this.disposed) return;
    if (this.focused && this.visible) koreWs.focusTerm(this.subKey);
    if (!this.visible) koreWs.pauseTerm(this.subKey);
    if (restarted) {
      this.clearInFlight();
      return;
    }
    for (const item of this.inFlight) koreWs.sendInput(this.subId, item.seq, item.bytes);
  }

  private scheduleFit(lease: 'take' | 'request'): void {
    if (this.resizeTimer !== null) window.clearTimeout(this.resizeTimer);
    this.resizeTimer = window.setTimeout(() => { this.resizeTimer = null; this.fit(lease); }, 60);
  }

  private scheduleCacheSave(): void {
    if (this.cacheTimer !== null) return;
    this.cacheTimer = window.setTimeout(() => { this.cacheTimer = null; this.flushCacheNow(); }, CACHE_THROTTLE_MS);
  }

  private flushCacheNow(): void {
    if (!this.hasLivePaint) return;
    const buf = this.term.buffer.active;
    const snap = this.pager.snapshot;
    const entry: TermCacheEntry = {
      key: this.cacheKey,
      cols: this.term.cols,
      rows: this.term.rows,
      cx: buf.cursorX,
      cy: buf.cursorY,
      modeBits: this.modeBits,
      viewportAnsi: !this.dirtySinceSnap && snap ? snap.viewport_ansi : captureViewportPlain(this.term),
      scrollbackLines: this.pager.scrollbackLines,
      updatedAt: Date.now(),
    };
    void idb.putTermCache(entry).catch(() => {});
  }
}
