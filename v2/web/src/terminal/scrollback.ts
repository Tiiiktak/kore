import type { Terminal } from '@xterm/xterm';
import {
  MODE_ALT_SCREEN,
  buildViewportRestoreAnsi,
  type ScrollbackChunk,
  type ViewportSnapshot,
} from '@/core/wire';
import { koreWs } from '@/core/ws';

const SB_PAGE_SIZE = 250;
const SB_MAX_LINES = 2000;
const MAX_POST_SNAP_BYTES = 262144;
const dec = new TextDecoder();

/**
 * Manages lazy backward scrollback pagination (250 lines/page, capped at 2,000 lines)
 * and atomically prepends history into xterm without losing live output or scroll offset.
 */
export class ScrollbackPager {
  private lastVp: ViewportSnapshot | null = null;
  private totalLines = 0;
  private baseLine = 0;
  private epoch: number | undefined = undefined;
  private chunks = new Map<number, string[]>();
  private collected = 0;
  private fetching = false;
  private firstFlushed = false;
  private postSnapLive: Uint8Array[] = [];
  private postSnapBytes = 0;

  get snapshot(): ViewportSnapshot | null {
    return this.lastVp;
  }

  get scrollbackLines(): number {
    return this.totalLines;
  }

  reset(vp: ViewportSnapshot): void {
    this.lastVp = vp;
    this.totalLines = vp.scrollback_lines;
    this.baseLine = vp.scrollback_base_line ?? 0;
    this.epoch = vp.scrollback_epoch && vp.scrollback_epoch > 0 ? vp.scrollback_epoch : undefined;
    this.chunks.clear();
    this.collected = 0;
    this.fetching = false;
    this.firstFlushed = false;
    this.postSnapLive = [];
    this.postSnapBytes = 0;
  }

  startIfNeeded(subId: number): void {
    const vp = this.lastVp;
    if (!vp || subId <= 0) return;
    if (vp.scrollback_lines > 0 && (vp.mode_bits & MODE_ALT_SCREEN) === 0) {
      this.fetching = true;
      const tailBefore = this.epoch !== undefined ? this.baseLine + vp.scrollback_lines : vp.scrollback_lines;
      koreWs.requestScrollback(subId, tailBefore, SB_PAGE_SIZE, this.epoch);
    }
  }

  recordLiveDelta(payload: Uint8Array): void {
    if (!this.fetching) return;
    if (this.postSnapBytes + payload.byteLength <= MAX_POST_SNAP_BYTES) {
      this.postSnapLive.push(payload);
      this.postSnapBytes += payload.byteLength;
    } else {
      this.postSnapBytes = MAX_POST_SNAP_BYTES;
    }
  }

  onChunk(
    term: Terminal,
    subId: number,
    modeBits: number,
    payload: Uint8Array,
    isDisposed: () => boolean,
  ): void {
    if (!this.lastVp || (modeBits & MODE_ALT_SCREEN) !== 0) return;
    let chunk: ScrollbackChunk;
    try {
      chunk = JSON.parse(dec.decode(payload)) as ScrollbackChunk;
    } catch {
      return;
    }
    const chunkEpoch = chunk.epoch && chunk.epoch > 0 ? chunk.epoch : undefined;
    if (this.epoch !== undefined && chunkEpoch !== undefined) {
      // Ignore delayed Tier-3 chunks from an older epoch; abort pagination if server moved to a newer epoch.
      if (chunkEpoch < this.epoch) return;
      if (chunkEpoch > this.epoch) {
        this.fetching = false;
        this.chunks.clear();
        this.collected = 0;
        this.epoch = chunkEpoch;
        this.baseLine = chunk.base_line ?? 0;
        return;
      }
    }
    if (chunk.base_line !== undefined && chunk.base_line > this.baseLine) {
      this.baseLine = chunk.base_line;
    }
    if (!Array.isArray(chunk.lines) || chunk.lines.length === 0) {
      this.fetching = false;
      this.flushToTerminal(term, isDisposed);
      return;
    }
    this.totalLines = chunk.total_lines;
    if (!this.chunks.has(chunk.start_line)) {
      this.chunks.set(chunk.start_line, chunk.lines);
      this.collected += chunk.lines.length;
    }
    const done = chunk.start_line <= this.baseLine || this.collected >= SB_MAX_LINES;
    if (!this.firstFlushed) {
      this.firstFlushed = true;
      this.flushToTerminal(term, isDisposed);
    }
    if (done) {
      this.fetching = false;
      if (this.chunks.size > 1) this.flushToTerminal(term, isDisposed);
    } else {
      const count = Math.min(SB_PAGE_SIZE, SB_MAX_LINES - this.collected);
      koreWs.requestScrollback(subId, chunk.start_line, count, this.epoch);
    }
  }

  private flushToTerminal(term: Terminal, isDisposed: () => boolean): void {
    if (isDisposed() || !this.lastVp || this.chunks.size === 0) return;
    if (term.buffer.active.type === 'alternate' || this.postSnapBytes >= MAX_POST_SNAP_BYTES) return;
    const lines: string[] = [];
    for (const s of Array.from(this.chunks.keys()).sort((a, b) => a - b)) {
      const arr = this.chunks.get(s);
      if (arr) lines.push(...arr);
    }
    if (lines.length === 0) return;

    const buf = term.buffer.active;
    const distFromBottom = Math.max(0, buf.baseY - buf.viewportY);
    const padRows = '\r\n'.repeat(Math.max(0, term.rows - 1));
    const vpRestore = buildViewportRestoreAnsi(this.lastVp).replace(/\x1b\[3J/g, '');
    term.write(`\x1b[?2026h\x1b[?1049l\x1b[0m\x1b[3J\x1b[2J\x1b[H${lines.join('\r\n')}\r\n${padRows}${vpRestore}`);
    for (const delta of this.postSnapLive) term.write(delta);
    term.write('\x1b[?2026l', () => {
      if (isDisposed()) return;
      if (distFromBottom === 0) term.scrollToBottom();
      else term.scrollToLine(Math.max(0, term.buffer.active.baseY - distFromBottom));
    });
  }
}
