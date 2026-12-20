import type { ITheme, Terminal } from '@xterm/xterm';

export interface TermEventPayload {
  type: string;
  block_id?: string;
  exit_code?: number;
  cols?: number;
  rows?: number;
  title?: string;
  body?: string;
  message?: string;
  kind?: string;
  state?: string;
  progress?: number;
  record?: Record<string, unknown>;
  seq?: number;
  at?: number;
}

export interface StickyModifiers {
  ctrl: boolean;
  alt: boolean;
}

export const SEARCH_DECORATIONS = {
  matchBackground: '#66491F',
  matchOverviewRuler: '#F59E0B',
  activeMatchBackground: '#D77757',
  activeMatchColorOverviewRuler: '#D77757',
};

// Exact 1:1 match to original `kore-onyx` (Kore Soft Onyx Dark)
export const DARK_THEME: ITheme = {
  background: '#070708',
  foreground: '#eeffff',
  cursor: '#ffcb6b',
  cursorAccent: '#070708',
  selectionBackground: '#2f5d8a',
  selectionForeground: '#ffffff',
  black: '#111114',
  red: '#ff5370',
  green: '#c3e88d',
  yellow: '#ffcb6b',
  blue: '#82aaff',
  magenta: '#c792ea',
  cyan: '#89ddff',
  white: '#e4e4e7',
  brightBlack: '#52525b',
  brightRed: '#ff6e87',
  brightGreen: '#d1f0a3',
  brightYellow: '#ffd685',
  brightBlue: '#9ec0ff',
  brightMagenta: '#d6aaf2',
  brightCyan: '#a3e6ff',
  brightWhite: '#ffffff',
};

// Exact 1:1 match to original `merino-light` (Merino Light)
export const LIGHT_THEME: ITheme = {
  background: '#f6f4ef',
  foreground: '#1c1e1a',
  cursor: '#2c5e3b',
  cursorAccent: '#f6f4ef',
  selectionBackground: '#d8e3db',
  selectionForeground: '#000000',
  black: '#1c1e1a',
  red: '#b8322a',
  green: '#2d6a3e',
  yellow: '#946200',
  blue: '#1d5fa3',
  magenta: '#7c3f99',
  cyan: '#166e75',
  white: '#d6d6d0',
  brightBlack: '#63675f',
  brightRed: '#d13d34',
  brightGreen: '#39804d',
  brightYellow: '#ad7400',
  brightBlue: '#2772c2',
  brightMagenta: '#9450b5',
  brightCyan: '#1d858e',
  brightWhite: '#ffffff',
};

export function resolveTermTheme(mode: 'dark' | 'light'): ITheme {
  return mode === 'light' ? LIGHT_THEME : DARK_THEME;
}

export type TermCursorStyle = 'block' | 'bar' | 'underline';

export interface TermRenderPrefs {
  theme: 'dark' | 'light';
  fontSize: number;
  fontFamily: string;
  scrollback?: number;
  cursorStyle?: TermCursorStyle;
  mobileReflow: boolean;
}

export function normalizeScrollback(raw?: number | string | null): number {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' ? Number(raw) : NaN;
  if (!Number.isFinite(n)) return 10000;
  return Math.max(100, Math.min(100_000, Math.round(n)));
}

export function normalizeCursorStyle(raw?: string | null): TermCursorStyle {
  if (raw === 'bar' || raw === 'underline' || raw === 'block') return raw;
  return 'block';
}

export function applyTerminalPrefsToOptions(
  options: {
    theme?: ITheme;
    fontSize?: number;
    fontFamily?: string;
    scrollback?: number;
    cursorStyle?: TermCursorStyle;
  },
  prefs: TermRenderPrefs,
): { layoutChanged: boolean } {
  const scrollback = normalizeScrollback(prefs.scrollback);
  const cursorStyle = normalizeCursorStyle(prefs.cursorStyle);
  const layoutChanged =
    options.fontSize !== prefs.fontSize || options.fontFamily !== prefs.fontFamily;
  options.theme = resolveTermTheme(prefs.theme);
  options.fontSize = prefs.fontSize;
  options.fontFamily = prefs.fontFamily;
  options.scrollback = scrollback;
  options.cursorStyle = cursorStyle;
  return { layoutChanged };
}

/** Sync `--term-bg`, `--term-fg`, `--term-cursor`, and tone attributes on `:root`. */
export function syncTermCssVars(mode: 'dark' | 'light'): void {
  if (typeof document === 'undefined') return;
  const theme = resolveTermTheme(mode);
  const root = document.documentElement;
  if (theme.background) root.style.setProperty('--term-bg', theme.background);
  if (theme.foreground) root.style.setProperty('--term-fg', theme.foreground);
  if (theme.cursor) root.style.setProperty('--term-cursor', theme.cursor);
  root.style.setProperty(
    '--term-sheen',
    mode === 'light' ? 'rgba(20, 20, 28, 0.22)' : 'rgba(255, 255, 255, 0.28)',
  );
  root.setAttribute('data-term-tone', mode);
  root.setAttribute('data-term-appearance', mode);
}

const utf8Dec = new TextDecoder();

export function applyCtrlModifier(data: string): string {
  if (data.length !== 1) return data;
  const code = data.toUpperCase().charCodeAt(0);
  if (code >= 64 && code <= 95) return String.fromCharCode(code - 64);
  if (data === ' ') return '\x00';
  if (data === '?') return '\x7f';
  return data;
}

export function captureViewportPlain(term: Terminal): string {
  const buf = term.buffer.active;
  const start = buf.baseY;
  const lines: string[] = [];
  for (let i = 0; i < term.rows; i++) {
    const line = buf.getLine(start + i);
    lines.push(line ? line.translateToString(true) : '');
  }
  while (lines.length > 0 && lines[lines.length - 1] === '') lines.pop();
  return lines.join('\r\n');
}

export function decodeOsc52Text(data: string): string | null {
  const idx = data.indexOf(';');
  if (idx < 0) return null;
  const b64 = data.slice(idx + 1).trim();
  if (!b64 || b64 === '?') return null;
  try {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return utf8Dec.decode(bytes);
  } catch {
    return null;
  }
}
