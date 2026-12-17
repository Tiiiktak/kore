// REX-40: 41 curated terminal themes (including merino-dark / merino-light / kore-onyx),
// Ghostty & .itermcolors XML importer, WCAG auto minimum-contrast adjuster,
// and Force Theme Palette ANSI remapper.
import type { ITheme } from '@xterm/xterm'
import { readJsonStorage, readStringStorage, writeJsonStorage } from '@/lib/storage'

export interface TerminalPalette {
  background: string
  foreground: string
  cursor: string
  cursorAccent: string
  selectionBackground: string
  selectionForeground: string
  black: string
  red: string
  green: string
  yellow: string
  blue: string
  magenta: string
  cyan: string
  white: string
  brightBlack: string
  brightRed: string
  brightGreen: string
  brightYellow: string
  brightBlue: string
  brightMagenta: string
  brightCyan: string
  brightWhite: string
}

export interface TerminalThemeMeta {
  id: string
  name: string
  appearance: 'dark' | 'light'
  custom?: boolean
  palette: TerminalPalette
}

const CUSTOM_THEMES_KEY = 'kore.term.customThemes'
const MAX_CUSTOM_THEMES = 32

type CompactThemeDef = [
  id: string,
  name: string,
  appearance: 'dark' | 'light',
  bg: string,
  fg: string,
  cursor: string,
  selBg: string,
  ansi: readonly [
    string, string, string, string, string, string, string, string,
    string, string, string, string, string, string, string, string,
  ],
]

// 41 curated built-in terminal themes (merino-dark, merino-light, kore-onyx + 38 iconic developer themes)
const BUILTIN_DEFS: readonly CompactThemeDef[] = [
  [
    'merino-dark', 'Merino Dark', 'dark', '#10120f', '#e7e7e4', '#e0c078', '#2f3a32',
    ['#191b17', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#d4d4cf',
     '#52574f', '#f07f88', '#aed48e', '#f2cf8d', '#7cc0ff', '#d68fee', '#6ec9d4', '#f5f5f2'],
  ],
  [
    'merino-light', 'Merino Light', 'light', '#f6f4ef', '#1c1e1a', '#2c5e3b', '#d8e3db',
    ['#1c1e1a', '#b8322a', '#2d6a3e', '#946200', '#1d5fa3', '#7c3f99', '#166e75', '#d6d6d0',
     '#63675f', '#d13d34', '#39804d', '#ad7400', '#2772c2', '#9450b5', '#1d858e', '#ffffff'],
  ],
  [
    'kore-onyx', 'Kore Soft Onyx', 'dark', '#070708', '#eeffff', '#ffcb6b', '#2f5d8a',
    ['#111114', '#ff5370', '#c3e88d', '#ffcb6b', '#82aaff', '#c792ea', '#89ddff', '#e4e4e7',
     '#52525b', '#ff6e87', '#d1f0a3', '#ffd685', '#9ec0ff', '#d6aaf2', '#a3e6ff', '#ffffff'],
  ],
  [
    'tokyo-night', 'Tokyo Night', 'dark', '#1a1b26', '#c0caf5', '#c0caf5', '#33467c',
    ['#15161e', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#a9b1d6',
     '#414868', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#c0caf5'],
  ],
  [
    'tokyo-night-storm', 'Tokyo Night Storm', 'dark', '#24283b', '#c0caf5', '#c0caf5', '#364a82',
    ['#1d202f', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#a9b1d6',
     '#414868', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#c0caf5'],
  ],
  [
    'tokyo-night-day', 'Tokyo Night Day', 'light', '#e1e2e7', '#3760bf', '#3760bf', '#b7c1e3',
    ['#b4b5b9', '#f52a65', '#587539', '#8c6c3e', '#2e7de9', '#9854f1', '#007197', '#6172b0',
     '#a1a6c5', '#f52a65', '#587539', '#8c6c3e', '#2e7de9', '#9854f1', '#007197', '#3760bf'],
  ],
  [
    'catppuccin-mocha', 'Catppuccin Mocha', 'dark', '#1e1e2e', '#cdd6f4', '#f5e0dc', '#45475a',
    ['#45475a', '#f38ba8', '#a6e3a1', '#f9e2af', '#89b4fa', '#f5c2e7', '#94e2d5', '#bac2de',
     '#585b70', '#f38ba8', '#a6e3a1', '#f9e2af', '#89b4fa', '#f5c2e7', '#94e2d5', '#a6adc8'],
  ],
  [
    'catppuccin-macchiato', 'Catppuccin Macchiato', 'dark', '#24273a', '#cad3f5', '#f4dbd6', '#494d64',
    ['#494d64', '#ed8796', '#a6da95', '#eed49f', '#8aadf4', '#f5bde6', '#8bd5ca', '#b8c0e0',
     '#5b6078', '#ed8796', '#a6da95', '#eed49f', '#8aadf4', '#f5bde6', '#8bd5ca', '#a5adcb'],
  ],
  [
    'catppuccin-frappe', 'Catppuccin Frappe', 'dark', '#303446', '#c6d0f5', '#f2d5cf', '#51576d',
    ['#51576d', '#e78284', '#a6d189', '#e5c890', '#8caaee', '#f4b8e4', '#81c8be', '#b5bfe2',
     '#626880', '#e78284', '#a6d189', '#e5c890', '#8caaee', '#f4b8e4', '#81c8be', '#a5adce'],
  ],
  [
    'catppuccin-latte', 'Catppuccin Latte', 'light', '#eff1f5', '#4c4f69', '#b55644', '#acb0be',
    ['#5c5f77', '#d20f39', '#40a02b', '#df8e1d', '#1e66f5', '#ea76cb', '#179299', '#acb0be',
     '#6c6f85', '#d20f39', '#40a02b', '#df8e1d', '#1e66f5', '#ea76cb', '#179299', '#bcc0cc'],
  ],
  [
    'dracula', 'Dracula', 'dark', '#282a36', '#f8f8f2', '#f8f8f2', '#44475a',
    ['#21222c', '#ff5555', '#50fa7b', '#f1fa8c', '#bd93f9', '#ff79c6', '#8be9fd', '#f8f8f2',
     '#6272a4', '#ff6e6e', '#69ff94', '#ffffa5', '#d6acff', '#ff92df', '#a4ffff', '#ffffff'],
  ],
  [
    'nord', 'Nord', 'dark', '#2e3440', '#d8dee9', '#d8dee9', '#434c5e',
    ['#3b4252', '#bf616a', '#a3be8c', '#ebcb8b', '#81a1c1', '#b48ead', '#88c0d0', '#e5e9f0',
     '#4c566a', '#bf616a', '#a3be8c', '#ebcb8b', '#81a1c1', '#b48ead', '#8fbcbb', '#eceff4'],
  ],
  [
    'nord-light', 'Nord Light', 'light', '#eceff4', '#2e3440', '#5e81ac', '#d8dee9',
    ['#3b4252', '#bf616a', '#688951', '#b08532', '#5e81ac', '#9a6892', '#4c8b9c', '#d8dee9',
     '#4c566a', '#d06f79', '#779e5d', '#c6983d', '#6d94c4', '#b48ead', '#5da1b3', '#e5e9f0'],
  ],
  [
    'gruvbox-dark', 'Gruvbox Dark', 'dark', '#282828', '#ebdbb2', '#ebdbb2', '#504945',
    ['#282828', '#cc241d', '#98971a', '#d79921', '#458588', '#b16286', '#689d6a', '#a89984',
     '#928374', '#fb4934', '#b8bb26', '#fabd2f', '#83a598', '#d3869b', '#8ec07c', '#ebdbb2'],
  ],
  [
    'gruvbox-light', 'Gruvbox Light', 'light', '#fbf1c7', '#3c3836', '#3c3836', '#d5c4a1',
    ['#fbf1c7', '#cc241d', '#98971a', '#d79921', '#458588', '#b16286', '#689d6a', '#7c6f64',
     '#928374', '#9d0006', '#79740e', '#b57614', '#076678', '#8f3f71', '#427b58', '#3c3836'],
  ],
  [
    'one-dark', 'One Dark', 'dark', '#282c34', '#abb2bf', '#528bff', '#3e4451',
    ['#282c34', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#abb2bf',
     '#5c6370', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#ffffff'],
  ],
  [
    'one-light', 'One Light', 'light', '#fafafa', '#383a42', '#526eff', '#e5e5e6',
    ['#383a42', '#e45649', '#50a14f', '#c18401', '#4078f2', '#a626a4', '#0184bc', '#a0a1a7',
     '#696c77', '#e45649', '#50a14f', '#c18401', '#4078f2', '#a626a4', '#0184bc', '#fafafa'],
  ],
  [
    'solarized-dark', 'Solarized Dark', 'dark', '#002b36', '#839496', '#93a1a1', '#073642',
    ['#073642', '#dc322f', '#859900', '#b58900', '#268bd2', '#d33682', '#2aa198', '#eee8d5',
     '#002b36', '#cb4b16', '#586e75', '#657b83', '#839496', '#6c71c4', '#93a1a1', '#fdf6e3'],
  ],
  [
    'solarized-light', 'Solarized Light', 'light', '#fdf6e3', '#657b83', '#586e75', '#eee8d5',
    ['#073642', '#dc322f', '#859900', '#b58900', '#268bd2', '#d33682', '#2aa198', '#eee8d5',
     '#002b36', '#cb4b16', '#586e75', '#657b83', '#839496', '#6c71c4', '#93a1a1', '#fdf6e3'],
  ],
  [
    'rose-pine', 'Rose Pine', 'dark', '#191724', '#e0def4', '#908caa', '#2a283e',
    ['#26233a', '#eb6f92', '#31748f', '#f6c177', '#9ccfd8', '#c4a7e7', '#ebbcba', '#e0def4',
     '#6e6a86', '#eb6f92', '#31748f', '#f6c177', '#9ccfd8', '#c4a7e7', '#ebbcba', '#e0def4'],
  ],
  [
    'rose-pine-moon', 'Rose Pine Moon', 'dark', '#232136', '#e0def4', '#908caa', '#393552',
    ['#393552', '#eb6f92', '#3e8fb0', '#f6c177', '#9ccfd8', '#c4a7e7', '#ea9a97', '#e0def4',
     '#6e6a86', '#eb6f92', '#3e8fb0', '#f6c177', '#9ccfd8', '#c4a7e7', '#ea9a97', '#e0def4'],
  ],
  [
    'rose-pine-dawn', 'Rose Pine Dawn', 'light', '#faf4ed', '#575279', '#797593', '#dfdad9',
    ['#f2e9e1', '#b4637a', '#286983', '#ea9d34', '#56949f', '#907aa9', '#d7827e', '#575279',
     '#9893a5', '#b4637a', '#286983', '#ea9d34', '#56949f', '#907aa9', '#d7827e', '#575279'],
  ],
  [
    'kanagawa-wave', 'Kanagawa Wave', 'dark', '#1f1f28', '#dcd7ba', '#c8c093', '#2d4f67',
    ['#090618', '#c34043', '#76946a', '#c0a36e', '#7e9cd8', '#957fb8', '#6a9589', '#c8c093',
     '#727169', '#e82424', '#98bb6c', '#e6c384', '#7fb4ca', '#938aa9', '#7aa89f', '#dcd7ba'],
  ],
  [
    'kanagawa-dragon', 'Kanagawa Dragon', 'dark', '#181616', '#c5c9c5', '#c8c093', '#2d4f67',
    ['#0d0c0c', '#c4746e', '#8a9a7b', '#c4b28a', '#8ba4b0', '#a292a3', '#8ea4a2', '#c8c093',
     '#a6a69c', '#e46876', '#87a987', '#e6c384', '#7fb4ca', '#938aa9', '#7aa89f', '#c5c9c5'],
  ],
  [
    'kanagawa-lotus', 'Kanagawa Lotus', 'light', '#f2ecbc', '#545464', '#43436c', '#c7d7e0',
    ['#1f1f28', '#c84053', '#6f894e', '#77713f', '#4d699b', '#b35b79', '#597b75', '#545464',
     '#8a8980', '#d7474b', '#6e915f', '#836f4a', '#6693bf', '#624c83', '#5e857a', '#43436c'],
  ],
  [
    'everforest-dark', 'Everforest Dark', 'dark', '#2d353b', '#d3c6aa', '#d3c6aa', '#475258',
    ['#475258', '#e67e80', '#a7c080', '#dbbc7f', '#7fbbb3', '#d699b6', '#83c092', '#d3c6aa',
     '#56635f', '#e67e80', '#a7c080', '#dbbc7f', '#7fbbb3', '#d699b6', '#83c092', '#d3c6aa'],
  ],
  [
    'everforest-light', 'Everforest Light', 'light', '#fdf6e3', '#5c6a72', '#5c6a72', '#eaedc8',
    ['#5c6a72', '#f85552', '#8da101', '#dfa000', '#3a94c5', '#df69ba', '#35a77c', '#dfddc8',
     '#829181', '#f85552', '#8da101', '#dfa000', '#3a94c5', '#df69ba', '#35a77c', '#5c6a72'],
  ],
  [
    'ayu-dark', 'Ayu Dark', 'dark', '#0b0e14', '#bfbdb6', '#e6b450', '#1b3a5b',
    ['#1e232b', '#ea6c73', '#7fd962', '#f9af4f', '#53bdfa', '#cda1fa', '#90e1c6', '#c7c7c7',
     '#686868', '#f07178', '#aad94c', '#ffb454', '#59c2ff', '#d2a6ff', '#95e6cb', '#ffffff'],
  ],
  [
    'ayu-mirage', 'Ayu Mirage', 'dark', '#1f2430', '#cccac2', '#ffcc66', '#33415e',
    ['#191e2a', '#ed8274', '#a6cc70', '#fad07b', '#6dcbfa', '#cfbafa', '#90e1c6', '#c7c7c7',
     '#686868', '#f28779', '#bae67e', '#ffd580', '#73d0ff', '#d4bfff', '#95e6cb', '#ffffff'],
  ],
  [
    'ayu-light', 'Ayu Light', 'light', '#fafafa', '#5c6166', '#cc6600', '#d1e4f4',
    ['#000000', '#f07171', '#86b300', '#f2ae49', '#399ee6', '#a37acc', '#4cbf99', '#c7c7c7',
     '#686868', '#f51818', '#6cbf00', '#e69d00', '#2b88d8', '#8d5ec2', '#2aa889', '#5c6166'],
  ],
  [
    'monokai-pro', 'Monokai Pro', 'dark', '#2d2a2e', '#fcfcfa', '#fcfcfa', '#5b595c',
    ['#403e41', '#ff6188', '#a9dc76', '#ffd866', '#fc9867', '#ab9df2', '#78dce8', '#fcfcfa',
     '#727072', '#ff6188', '#a9dc76', '#ffd866', '#fc9867', '#ab9df2', '#78dce8', '#fcfcfa'],
  ],
  [
    'material-ocean', 'Material Ocean', 'dark', '#0f111a', '#8f93a2', '#ffcc00', '#1f2233',
    ['#546e7a', '#ff5370', '#c3e88d', '#ffcb6b', '#82aaff', '#c792ea', '#89ddff', '#ffffff',
     '#546e7a', '#ff5370', '#c3e88d', '#ffcb6b', '#82aaff', '#c792ea', '#89ddff', '#ffffff'],
  ],
  [
    'night-owl', 'Night Owl', 'dark', '#011627', '#d6deeb', '#80a4c2', '#1d3b53',
    ['#011627', '#ef5350', '#22da6e', '#addb67', '#82aaff', '#c792ea', '#21c7a8', '#ffffff',
     '#575656', '#ef5350', '#22da6e', '#ffeb95', '#82aaff', '#c792ea', '#7fdbca', '#ffffff'],
  ],
  [
    'vesper', 'Vesper', 'dark', '#101010', '#ffffff', '#ffc799', '#2b2b2b',
    ['#101010', '#f5a191', '#90b99f', '#e6b99d', '#aca1cf', '#e29eca', '#ea83a5', '#a0a0a0',
     '#7e7e7e', '#ff8080', '#99ffe4', '#ffc799', '#b9aeda', '#ecaad6', '#f591b2', '#ffffff'],
  ],
  [
    'poimandres', 'Poimandres', 'dark', '#1b1e28', '#a6accd', '#a6accd', '#303340',
    ['#1b1e28', '#d0679d', '#5de4c7', '#fffac2', '#89ddff', '#fcc5e9', '#add7ff', '#ffffff',
     '#a6accd', '#d0679d', '#5de4c7', '#fffac2', '#add7ff', '#fcc5e9', '#89ddff', '#ffffff'],
  ],
  [
    'flexoki-dark', 'Flexoki Dark', 'dark', '#100f0f', '#cecdc3', '#cecdc3', '#282726',
    ['#1c1b1a', '#d14d41', '#879a39', '#d0a215', '#4385be', '#8b7ec8', '#3aa99f', '#cecdc3',
     '#575653', '#af3029', '#66800b', '#ad8301', '#205ea6', '#5e409d', '#24837b', '#fffcf0'],
  ],
  [
    'flexoki-light', 'Flexoki Light', 'light', '#fffcf0', '#100f0f', '#100f0f', '#e6e4d9',
    ['#100f0f', '#af3029', '#66800b', '#ad8301', '#205ea6', '#5e409d', '#24837b', '#e6e4d9',
     '#6f6e69', '#d14d41', '#879a39', '#d0a215', '#4385be', '#8b7ec8', '#3aa99f', '#fffcf0'],
  ],
  [
    'github-dark', 'GitHub Dark', 'dark', '#0d1117', '#c9d1d9', '#58a6ff', '#264f78',
    ['#484f58', '#ff7b72', '#3fb950', '#d29922', '#58a6ff', '#bc8cff', '#39c5cf', '#b1bac4',
     '#6e7681', '#ffa198', '#56d364', '#e3b341', '#79c0ff', '#d2a8ff', '#56d4dd', '#f0f6fc'],
  ],
  [
    'github-light', 'GitHub Light', 'light', '#ffffff', '#24292f', '#0969da', '#cce5ff',
    ['#24292f', '#cf222e', '#116329', '#4d2d00', '#0969da', '#8250df', '#1b7c83', '#6e7781',
     '#57606a', '#a40e26', '#1a7f37', '#633c01', '#218bff', '#a475f9', '#3192aa', '#8c959f'],
  ],
  [
    'alabaster', 'Alabaster', 'light', '#f7f7f7', '#000000', '#007acc', '#bfdbfe',
    ['#000000', '#aa3731', '#448c27', '#cb9000', '#325cc0', '#7a3e9d', '#0083b2', '#bbbbbb',
     '#777777', '#f05050', '#60cb00', '#ffbc5d', '#007acc', '#e64ce6', '#00aacb', '#ffffff'],
  ],
  [
    'zenburn', 'Zenburn', 'dark', '#3f3f3f', '#dcdccc', '#dcdccc', '#5f5f5f',
    ['#3f3f3f', '#cc9393', '#7f9f7f', '#e3ceab', '#dfaf8f', '#dc8cc3', '#8cd0d3', '#dcdccc',
     '#709080', '#dca3a3', '#c3bf9f', '#f0dfaf', '#94bff3', '#ec93d3', '#93e0e3', '#ffffff'],
  ],
]

function buildPalette(def: CompactThemeDef): TerminalPalette {
  const [, , appearance, bg, fg, cursor, selBg, a] = def
  return {
    background: bg,
    foreground: fg,
    cursor,
    cursorAccent: bg,
    selectionBackground: selBg,
    selectionForeground: appearance === 'dark' ? '#ffffff' : '#000000',
    black: a[0],
    red: a[1],
    green: a[2],
    yellow: a[3],
    blue: a[4],
    magenta: a[5],
    cyan: a[6],
    white: a[7],
    brightBlack: a[8],
    brightRed: a[9],
    brightGreen: a[10],
    brightYellow: a[11],
    brightBlue: a[12],
    brightMagenta: a[13],
    brightCyan: a[14],
    brightWhite: a[15],
  }
}

export const BUILTIN_THEMES: readonly TerminalThemeMeta[] = BUILTIN_DEFS.map((def) => ({
  id: def[0],
  name: def[1],
  appearance: def[2],
  palette: buildPalette(def),
}))

const customThemeListeners = new Set<() => void>()

export function onCustomThemesChange(fn: () => void): () => void {
  customThemeListeners.add(fn)
  return () => customThemeListeners.delete(fn)
}

function emitCustomThemesChange(): void {
  for (const fn of customThemeListeners) {
    try {
      fn()
    } catch {
      /* ignore listener throw */
    }
  }
}

const ANSI_KEYS = [
  'black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white',
  'brightBlack', 'brightRed', 'brightGreen', 'brightYellow', 'brightBlue',
  'brightMagenta', 'brightCyan', 'brightWhite',
] as const

function normalizeStoredTheme(raw: unknown): TerminalThemeMeta | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Record<string, unknown>
  if (typeof r.id !== 'string' || typeof r.name !== 'string') return null

  if (r.palette && typeof r.palette === 'object' && !Array.isArray(r.palette)) {
    const pal = r.palette as Partial<TerminalPalette>
    const bg = typeof pal.background === 'string' && parseHexColor(pal.background) ? pal.background : '#10120f'
    const appearance: 'dark' | 'light' =
      r.appearance === 'light' || r.appearance === 'dark'
        ? r.appearance
        : relativeLuminance(bg) > 0.45
          ? 'light'
          : 'dark'
    const base = BUILTIN_THEMES.find((t) => t.id === (appearance === 'light' ? 'merino-light' : 'merino-dark')) || BUILTIN_THEMES[0]
    return {
      id: r.id,
      name: r.name,
      appearance,
      custom: true,
      palette: { ...base.palette, ...pal, background: bg },
    }
  }

  // Backward-compatibility migration for legacy rex-term-bridge custom themes ({ bg, fg, accent, mode, palette?: string[] })
  if (typeof r.bg === 'string' && parseHexColor(r.bg)) {
    const appearance: 'dark' | 'light' =
      r.mode === 'light' || r.mode === 'dark'
        ? r.mode
        : relativeLuminance(r.bg) > 0.45
          ? 'light'
          : 'dark'
    const base = BUILTIN_THEMES.find((t) => t.id === (appearance === 'light' ? 'merino-light' : 'merino-dark')) || BUILTIN_THEMES[0]
    const pal: TerminalPalette = {
      ...base.palette,
      background: r.bg,
      foreground: typeof r.fg === 'string' && parseHexColor(r.fg) ? r.fg : base.palette.foreground,
      cursor: typeof r.accent === 'string' && parseHexColor(r.accent) ? r.accent : base.palette.cursor,
      cursorAccent: r.bg,
    }
    if (Array.isArray(r.palette)) {
      for (let i = 0; i < Math.min(16, r.palette.length); i++) {
        const c = r.palette[i]
        if (typeof c === 'string' && parseHexColor(c)) {
          pal[ANSI_KEYS[i]] = c
        }
      }
    }
    return {
      id: r.id,
      name: r.name,
      appearance,
      custom: true,
      palette: pal,
    }
  }

  return null
}

export function getCustomThemes(): TerminalThemeMeta[] {
  const parsed = readJsonStorage<unknown[]>(CUSTOM_THEMES_KEY, [])
  if (!Array.isArray(parsed)) return []
  const out: TerminalThemeMeta[] = []
  for (const item of parsed) {
    const normalized = normalizeStoredTheme(item)
    if (normalized) out.push(normalized)
  }
  return out
}

function saveCustomThemesList(list: TerminalThemeMeta[]): void {
  writeJsonStorage(CUSTOM_THEMES_KEY, list.slice(0, MAX_CUSTOM_THEMES))
  emitCustomThemesChange()
}

export function saveCustomTheme(theme: TerminalThemeMeta): TerminalThemeMeta {
  const entry: TerminalThemeMeta = {
    ...theme,
    custom: true,
  }
  const existing = getCustomThemes().filter((t) => t.id !== entry.id)
  saveCustomThemesList([entry, ...existing])
  return entry
}

export function listThemes(): TerminalThemeMeta[] {
  return [...BUILTIN_THEMES, ...getCustomThemes()]
}

export function listAllThemes(): TerminalThemeMeta[] {
  return listThemes()
}

export function deleteCustomTheme(id: string): boolean {
  const existing = getCustomThemes()
  const next = existing.filter((t) => t.id !== id)
  if (next.length === existing.length) return false
  saveCustomThemesList(next)
  return true
}

export function resolveEffectiveThemeId(
  id?: string,
  resolvedMode?: 'light' | 'dark',
): string {
  const mode = resolvedMode ?? detectResolvedAppearance()
  if (!id || id === 'auto') {
    return mode === 'light' ? 'merino-light' : 'kore-onyx'
  }
  const all = listThemes()
  if (all.some((t) => t.id === id)) return id
  return mode === 'light' ? 'merino-light' : 'merino-dark'
}

export function getThemeById(
  id: string,
  resolvedMode?: 'light' | 'dark',
): TerminalThemeMeta {
  const mode = resolvedMode ?? detectResolvedAppearance()
  const effectiveId = resolveEffectiveThemeId(id, mode)
  const all = listThemes()
  return (
    all.find((t) => t.id === effectiveId) ||
    BUILTIN_THEMES.find((t) => t.id === (mode === 'light' ? 'merino-light' : 'merino-dark')) ||
    BUILTIN_THEMES[0]
  )
}

export function resolveTheme(
  id?: string,
  resolvedMode?: 'light' | 'dark',
): TerminalThemeMeta {
  return getThemeById(id || 'auto', resolvedMode)
}

export function resolveTerminalSurface(
  themeId?: string,
  resolvedMode?: 'light' | 'dark',
): { bg: string; fg: string; cursor: string; appearance: 'light' | 'dark' } {
  const effectiveId = themeId ?? readStringStorage('kore.term.themeId') ?? 'auto'
  const meta = getThemeById(effectiveId, resolvedMode)
  return {
    bg: meta.palette.background,
    fg: meta.palette.foreground,
    cursor: meta.palette.cursor,
    appearance: meta.appearance,
  }
}

// --- Color & WCAG 2.1 Minimum Contrast Math ----------------------------------------------

interface Rgb {
  r: number
  g: number
  b: number
}

export function parseHexColor(hex: string): Rgb | null {
  const s = hex.trim().replace(/^#/, '')
  if (/^[0-9a-fA-F]{3}$/.test(s)) {
    return {
      r: parseInt(s[0] + s[0], 16),
      g: parseInt(s[1] + s[1], 16),
      b: parseInt(s[2] + s[2], 16),
    }
  }
  if (/^[0-9a-fA-F]{6}$/.test(s)) {
    return {
      r: parseInt(s.slice(0, 2), 16),
      g: parseInt(s.slice(2, 4), 16),
      b: parseInt(s.slice(4, 6), 16),
    }
  }
  return null
}

function rgbToHex({ r, g, b }: Rgb): string {
  const clamp = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, '0')
  return `#${clamp(r)}${clamp(g)}${clamp(b)}`
}

function linearChannel(c: number): number {
  const s = c / 255
  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
}

export function relativeLuminance(hex: string): number {
  const rgb = parseHexColor(hex)
  if (!rgb) return 0
  return 0.2126 * linearChannel(rgb.r) + 0.7152 * linearChannel(rgb.g) + 0.0722 * linearChannel(rgb.b)
}

export function contrastRatio(hexA: string, hexB: string): number {
  const l1 = relativeLuminance(hexA)
  const l2 = relativeLuminance(hexB)
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

export function adjustColorForContrast(fgHex: string, bgHex: string, minRatio: number): string {
  if (minRatio <= 1) return fgHex
  const fg = parseHexColor(fgHex)
  const bg = parseHexColor(bgHex)
  if (!fg || !bg) return fgHex
  if (contrastRatio(fgHex, bgHex) >= minRatio) return fgHex

  const bgLum = relativeLuminance(bgHex)
  const target: Rgb = bgLum < 0.5 ? { r: 255, g: 255, b: 255 } : { r: 0, g: 0, b: 0 }

  let lo = 0
  let hi = 1
  let best = rgbToHex(target)
  for (let i = 0; i < 12; i++) {
    const mid = (lo + hi) / 2
    const cand = rgbToHex({
      r: fg.r + (target.r - fg.r) * mid,
      g: fg.g + (target.g - fg.g) * mid,
      b: fg.b + (target.b - fg.b) * mid,
    })
    if (contrastRatio(cand, bgHex) >= minRatio) {
      best = cand
      hi = mid
    } else {
      lo = mid
    }
  }
  return best
}

export function resolveXtermTheme(
  themeId: string,
  opts: {
    resolvedMode?: 'light' | 'dark'
    minContrast?: number
    termBgOverride?: string | null
  } = {},
): { meta: TerminalThemeMeta; xtermTheme: ITheme } {
  const resolvedMode = opts.resolvedMode ?? 'dark'
  const minContrast = opts.minContrast ?? 4.5
  const meta = getThemeById(themeId, resolvedMode)
  const p = { ...meta.palette }
  // Only allow termBgOverride when its polarity matches the resolved theme's appearance,
  // so a dark CSS `--term-bg` can NEVER corrupt Light Mode `auto` (`merino-light`).
  if (themeId === 'auto' && opts.termBgOverride && parseHexColor(opts.termBgOverride)) {
    const overrideIsLight = relativeLuminance(opts.termBgOverride) > 0.45
    if (overrideIsLight === (meta.appearance === 'light')) {
      p.background = opts.termBgOverride
      p.cursorAccent = opts.termBgOverride
    }
  }

  const bg = p.background
  const adjusted: TerminalPalette = {
    ...p,
    foreground: adjustColorForContrast(p.foreground, bg, minContrast),
    cursor: adjustColorForContrast(p.cursor, bg, Math.max(3.2, Math.min(minContrast, 4.5))),
    cursorAccent: bg,
    black: adjustColorForContrast(p.black, bg, Math.min(minContrast, 2.5)),
    red: adjustColorForContrast(p.red, bg, minContrast),
    green: adjustColorForContrast(p.green, bg, minContrast),
    yellow: adjustColorForContrast(p.yellow, bg, minContrast),
    blue: adjustColorForContrast(p.blue, bg, minContrast),
    magenta: adjustColorForContrast(p.magenta, bg, minContrast),
    cyan: adjustColorForContrast(p.cyan, bg, minContrast),
    white: adjustColorForContrast(p.white, bg, minContrast),
    brightBlack: adjustColorForContrast(p.brightBlack, bg, Math.min(minContrast, 3.0)),
    brightRed: adjustColorForContrast(p.brightRed, bg, minContrast),
    brightGreen: adjustColorForContrast(p.brightGreen, bg, minContrast),
    brightYellow: adjustColorForContrast(p.brightYellow, bg, minContrast),
    brightBlue: adjustColorForContrast(p.brightBlue, bg, minContrast),
    brightMagenta: adjustColorForContrast(p.brightMagenta, bg, minContrast),
    brightCyan: adjustColorForContrast(p.brightCyan, bg, minContrast),
    brightWhite: adjustColorForContrast(p.brightWhite, bg, minContrast),
  }

  return { meta, xtermTheme: adjusted }
}

function detectResolvedAppearance(): 'light' | 'dark' {
  try {
    if (typeof document !== 'undefined') {
      return document.documentElement.classList.contains('dark') ? 'dark' : 'light'
    }
    const stored = readStringStorage('kore.theme')
    if (stored === 'dark' || stored === 'light') return stored
    if (typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches) {
      return 'dark'
    }
  } catch {
    /* ignore */
  }
  return 'dark'
}

export function syncTermCssVarsFromTheme(
  themeId?: string,
  resolvedMode?: 'light' | 'dark',
  minContrast?: number,
): TerminalThemeMeta {
  const effectiveId = themeId || readStringStorage('kore.term.themeId') || 'auto'
  let effectiveContrast = minContrast
  if (effectiveContrast === undefined) {
    const raw = readStringStorage('kore.term.minContrast')
    const parsed = raw !== null ? parseFloat(raw) : 4.5
    effectiveContrast = Number.isFinite(parsed) ? Math.max(1, Math.min(21, parsed)) : 4.5
  }
  const effectiveMode = resolvedMode ?? detectResolvedAppearance()
  const { meta, xtermTheme } = resolveXtermTheme(effectiveId, {
    resolvedMode: effectiveMode,
    minContrast: effectiveContrast,
  })
  const bg = xtermTheme.background || meta.palette.background
  const fg = xtermTheme.foreground || meta.palette.foreground
  const cursor = xtermTheme.cursor || meta.palette.cursor
  const tone: 'light' | 'dark' = relativeLuminance(bg) > 0.45 ? 'light' : 'dark'

  if (typeof document !== 'undefined') {
    const root = document.documentElement
    root.style.setProperty('--term-bg', bg)
    root.style.setProperty('--term-fg', fg)
    root.style.setProperty('--term-cursor', cursor)
    root.style.setProperty(
      '--term-sheen',
      tone === 'light' ? 'rgba(20, 20, 28, 0.22)' : 'rgba(255, 255, 255, 0.28)',
    )
    root.setAttribute('data-term-tone', tone)
    root.setAttribute('data-term-appearance', tone)
  }
  return meta
}

// --- Force Theme Palette ANSI Remapper (REX-40) ------------------------------------------

function xterm256ToRgb(n: number): Rgb {
  if (n < 16) {
    const basic: Rgb[] = [
      { r: 0, g: 0, b: 0 }, { r: 128, g: 0, b: 0 }, { r: 0, g: 128, b: 0 }, { r: 128, g: 128, b: 0 },
      { r: 0, g: 0, b: 128 }, { r: 128, g: 0, b: 128 }, { r: 0, g: 128, b: 128 }, { r: 192, g: 192, b: 192 },
      { r: 128, g: 128, b: 128 }, { r: 255, g: 0, b: 0 }, { r: 0, g: 255, b: 0 }, { r: 255, g: 255, b: 0 },
      { r: 0, g: 0, b: 255 }, { r: 255, g: 0, b: 255 }, { r: 0, g: 255, b: 255 }, { r: 255, g: 255, b: 255 },
    ]
    return basic[n] ?? basic[0]
  }
  if (n >= 232) {
    const v = 8 + (n - 232) * 10
    return { r: v, g: v, b: v }
  }
  const idx = n - 16
  const levels = [0, 95, 135, 175, 215, 255]
  return {
    r: levels[Math.floor(idx / 36) % 6],
    g: levels[Math.floor(idx / 6) % 6],
    b: levels[idx % 6],
  }
}

function nearestPaletteIndex(rgb: Rgb, paletteRgbs: Rgb[]): number {
  let bestIdx = 7
  let bestDist = Infinity
  for (let i = 0; i < paletteRgbs.length; i++) {
    const p = paletteRgbs[i]
    // Redmean perceptual weighting
    const rMean = (rgb.r + p.r) / 2
    const dr = rgb.r - p.r
    const dg = rgb.g - p.g
    const db = rgb.b - p.b
    const dist = (2 + rMean / 256) * dr * dr + 4 * dg * dg + (2 + (255 - rMean) / 256) * db * db
    if (dist < bestDist) {
      bestDist = dist
      bestIdx = i
    }
  }
  return bestIdx
}

const SGR_RE = new RegExp(String.fromCharCode(0x1b) + '\\[([0-9;:]*)m', 'g')

// Rewrites SGR 256-color (38;5;N / 48;5;N / 38:5:N / 48:5:N) and truecolor
// (38;2;R;G;B / 48;2;R;G;B / 38:2::R:G:B / 38:2:R:G:B / 48:2::R:G:B) into
// the active theme's 16-color palette with contrast enforcement.
export function remapAnsiToThemePalette(text: string, theme: TerminalThemeMeta): string {
  if (!text.includes('\x1b[')) return text
  const paletteRgbs = ANSI_KEYS.map((k) => parseHexColor(theme.palette[k]) ?? { r: 128, g: 128, b: 128 })
  const encodeIdx = (isFg: boolean, idx: number) =>
    String((isFg ? (idx < 8 ? 30 : 90) : idx < 8 ? 40 : 100) + (idx % 8))

  return text.replace(SGR_RE, (full, paramsStr: string) => {
    if (!paramsStr.includes('38') && !paramsStr.includes('48')) return full
    const tokens = paramsStr.split(';')
    const out: string[] = []
    let i = 0
    while (i < tokens.length) {
      const code = tokens[i]
      // ISO-8613-6 colon-separated subparameters: 38:5:N, 38:2:R:G:B, 38:2:<cs>:R:G:B (e.g. 38:2::R:G:B)
      if (code.includes(':')) {
        const sub = code.split(':')
        if (sub[0] === '38' || sub[0] === '48') {
          const isFg = sub[0] === '38'
          const mode = sub[1]
          if (mode === '5' && sub.length >= 3) {
            const n = parseInt(sub[2], 10)
            if (Number.isFinite(n) && n >= 0 && n <= 255) {
              const idx = n < 16 ? n : nearestPaletteIndex(xterm256ToRgb(n), paletteRgbs)
              out.push(encodeIdx(isFg, idx))
              i += 1
              continue
            }
          } else if (mode === '2' && sub.length >= 5) {
            // 38:2::R:G:B (length >= 6, index 2 is optional colorspace id) or 38:2:R:G:B (length === 5)
            const offset = sub.length >= 6 ? 3 : 2
            const r = parseInt(sub[offset], 10)
            const g = parseInt(sub[offset + 1], 10)
            const b = parseInt(sub[offset + 2], 10)
            if (Number.isFinite(r) && Number.isFinite(g) && Number.isFinite(b)) {
              const idx = nearestPaletteIndex({ r, g, b }, paletteRgbs)
              out.push(encodeIdx(isFg, idx))
              i += 1
              continue
            }
          }
        }
      }
      if ((code === '38' || code === '48') && i + 1 < tokens.length) {
        const isFg = code === '38'
        const mode = tokens[i + 1]
        if (mode === '5' && i + 2 < tokens.length) {
          const n = parseInt(tokens[i + 2], 10)
          if (Number.isFinite(n) && n >= 0 && n <= 255) {
            const idx = n < 16 ? n : nearestPaletteIndex(xterm256ToRgb(n), paletteRgbs)
            out.push(encodeIdx(isFg, idx))
            i += 3
            continue
          }
        } else if (mode === '2') {
          // Handle both 38;2;R;G;B and 38;2;;R;G;B (empty colorspace slot)
          const hasEmptyCs = tokens[i + 2] === '' && i + 5 < tokens.length
          const off = hasEmptyCs ? i + 3 : i + 2
          const step = hasEmptyCs ? 6 : 5
          if (off + 2 < tokens.length) {
            const r = parseInt(tokens[off], 10)
            const g = parseInt(tokens[off + 1], 10)
            const b = parseInt(tokens[off + 2], 10)
            if (Number.isFinite(r) && Number.isFinite(g) && Number.isFinite(b)) {
              const idx = nearestPaletteIndex({ r, g, b }, paletteRgbs)
              out.push(encodeIdx(isFg, idx))
              i += step
              continue
            }
          }
        }
      }
      out.push(code)
      i += 1
    }
    return `\x1b[${out.join(';')}m`
  })
}

// --- Native Theme Importers: Ghostty & .itermcolors (REX-40) -----------------------------

function normalizeHex(raw: string): string | null {
  const s = raw.trim().replace(/^['"]|['"]$/g, '')
  const hex = s.startsWith('#') ? s : '#' + s
  return parseHexColor(hex) ? hex.toLowerCase() : null
}

function finalizeParsedTheme(
  parsed: { name: string; palette: Partial<TerminalPalette> },
  fallbackLabel: string,
  customName?: string,
): TerminalThemeMeta {
  const bg = parsed.palette.background || '#10120f'
  const appearance: 'dark' | 'light' = relativeLuminance(bg) > 0.45 ? 'light' : 'dark'
  const base = getThemeById(appearance === 'light' ? 'merino-light' : 'merino-dark', appearance)
  const palette: TerminalPalette = {
    ...base.palette,
    ...parsed.palette,
  }
  const name = (customName || parsed.name || fallbackLabel).trim()
  const slug =
    'custom-' +
    (name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .slice(0, 32) || 'theme') +
    '-' +
    Date.now().toString(36).slice(-4)

  return {
    id: slug,
    name,
    appearance,
    custom: true,
    palette,
  }
}

export function parseGhosttyTheme(
  raw: string,
  customName?: string,
): TerminalThemeMeta | null {
  const out: Partial<TerminalPalette> = {}
  let name = ''
  let foundAny = false

  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim()
    if (!trimmed || trimmed.startsWith('#')) continue
    const eq = trimmed.indexOf('=')
    if (eq <= 0) continue
    const key = trimmed.slice(0, eq).trim().toLowerCase()
    const val = trimmed.slice(eq + 1).trim()
    if (key === 'name' || key === 'theme') {
      name = val.replace(/^['"]|['"]$/g, '')
    } else if (key === 'background') {
      const h = normalizeHex(val)
      if (h) {
        out.background = h
        foundAny = true
      }
    } else if (key === 'foreground') {
      const h = normalizeHex(val)
      if (h) {
        out.foreground = h
        foundAny = true
      }
    } else if (key === 'cursor-color') {
      const h = normalizeHex(val)
      if (h) {
        out.cursor = h
        foundAny = true
      }
    } else if (key === 'cursor-text') {
      const h = normalizeHex(val)
      if (h) {
        out.cursorAccent = h
        foundAny = true
      }
    } else if (key === 'selection-background') {
      const h = normalizeHex(val)
      if (h) {
        out.selectionBackground = h
        foundAny = true
      }
    } else if (key === 'selection-foreground') {
      const h = normalizeHex(val)
      if (h) {
        out.selectionForeground = h
        foundAny = true
      }
    } else if (key === 'palette') {
      const peq = val.indexOf('=')
      if (peq > 0) {
        const idx = parseInt(val.slice(0, peq).trim(), 10)
        const h = normalizeHex(val.slice(peq + 1))
        if (idx >= 0 && idx < 16 && h) {
          out[ANSI_KEYS[idx]] = h
          foundAny = true
        }
      }
    }
  }
  if (!foundAny) return null
  return finalizeParsedTheme({ name, palette: out }, 'Imported (ghostty)', customName)
}

export function parseItermColors(
  raw: string,
  customName?: string,
): TerminalThemeMeta | null {
  const out: Partial<TerminalPalette> = {}
  const keyMap: Record<string, keyof TerminalPalette> = {
    'Background Color': 'background',
    'Foreground Color': 'foreground',
    'Cursor Color': 'cursor',
    'Cursor Text Color': 'cursorAccent',
    'Selection Color': 'selectionBackground',
    'Selected Text Color': 'selectionForeground',
    'Ansi 0 Color': 'black',
    'Ansi 1 Color': 'red',
    'Ansi 2 Color': 'green',
    'Ansi 3 Color': 'yellow',
    'Ansi 4 Color': 'blue',
    'Ansi 5 Color': 'magenta',
    'Ansi 6 Color': 'cyan',
    'Ansi 7 Color': 'white',
    'Ansi 8 Color': 'brightBlack',
    'Ansi 9 Color': 'brightRed',
    'Ansi 10 Color': 'brightGreen',
    'Ansi 11 Color': 'brightYellow',
    'Ansi 12 Color': 'brightBlue',
    'Ansi 13 Color': 'brightMagenta',
    'Ansi 14 Color': 'brightCyan',
    'Ansi 15 Color': 'brightWhite',
  }

  const extractRgb = (dictHtml: string): string | null => {
    const readComp = (label: string): number | null => {
      const m = dictHtml.match(
        new RegExp(`<key>${label} Component</key>\\s*<real>([^<]+)</real>`, 'i'),
      )
      if (!m) return null
      const f = parseFloat(m[1])
      return Number.isFinite(f) ? Math.max(0, Math.min(255, Math.round(f * 255))) : null
    }
    const r = readComp('Red')
    const g = readComp('Green')
    const b = readComp('Blue')
    if (r === null || g === null || b === null) return null
    return rgbToHex({ r, g, b })
  }

  // Regex extraction works cleanly in both browser and non-DOM test runtimes
  const entryRe = /<key>([^<]+)<\/key>\s*<dict>([\s\S]*?)<\/dict>/gi
  let match: RegExpExecArray | null
  let foundAny = false
  while ((match = entryRe.exec(raw)) !== null) {
    const key = match[1].trim()
    const target = keyMap[key]
    if (!target) continue
    const hex = extractRgb(match[2])
    if (hex) {
      out[target] = hex
      foundAny = true
    }
  }
  if (!foundAny) return null
  return finalizeParsedTheme({ name: '', palette: out }, 'Imported (itermcolors)', customName)
}

export function importThemeText(
  raw: string,
  format: 'ghostty' | 'itermcolors',
  customName?: string,
): TerminalThemeMeta {
  const parsed =
    format === 'itermcolors'
      ? parseItermColors(raw, customName)
      : parseGhosttyTheme(raw, customName)
  const entry =
    parsed ??
    finalizeParsedTheme({ name: '', palette: {} }, `Imported (${format})`, customName)
  return saveCustomTheme(entry)
}
