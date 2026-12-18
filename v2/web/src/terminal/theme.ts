import type { ITheme, Terminal } from '@xterm/xterm';

export interface TermEventPayload {
  type: string;
  exit_code?: number;
  cols?: number;
  rows?: number;
  title?: string;
  seq?: number;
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

export const DARK_THEME: ITheme = {
  background: '#0B0C0F',
  foreground: '#E6E8EE',
  cursor: '#D77757',
  cursorAccent: '#0B0C0F',
  selectionBackground: 'rgba(215, 119, 87, 0.30)',
  selectionForeground: '#FFFFFF',
  black: '#181B22',
  red: '#F87171',
  green: '#34D399',
  yellow: '#FBBF24',
  blue: '#60A5FA',
  magenta: '#C084FC',
  cyan: '#22D3EE',
  white: '#D4D8E2',
  brightBlack: '#646B7A',
  brightRed: '#FCA5A5',
  brightGreen: '#6EE7B7',
  brightYellow: '#FDE68A',
  brightBlue: '#93C5FD',
  brightMagenta: '#D8B4FE',
  brightCyan: '#67E8F9',
  brightWhite: '#F8FAFC',
};

export const LIGHT_THEME: ITheme = {
  background: '#F7F7F5',
  foreground: '#1A1D23',
  cursor: '#C86545',
  cursorAccent: '#F7F7F5',
  selectionBackground: 'rgba(200, 101, 69, 0.24)',
  selectionForeground: '#111318',
  black: '#1A1D23',
  red: '#DC2626',
  green: '#059669',
  yellow: '#B45309',
  blue: '#2563EB',
  magenta: '#9333EA',
  cyan: '#0891B2',
  white: '#E5E7EB',
  brightBlack: '#6B7280',
  brightRed: '#EF4444',
  brightGreen: '#10B981',
  brightYellow: '#D97706',
  brightBlue: '#3B82F6',
  brightMagenta: '#A855F7',
  brightCyan: '#06B6D4',
  brightWhite: '#FFFFFF',
};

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
