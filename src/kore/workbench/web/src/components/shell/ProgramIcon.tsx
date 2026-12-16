// REX-42: Curated ~180 CLI / Agent / Dev / Cloud / DB / Shell / TUI program icons & color tokens
// plus deterministic SVG ProgressPie helper for Activity Mode & Sidebar indicators.

import type { CSSProperties } from 'react'
import { cn } from '@/lib/utils'

export interface ProgramBadgeMeta {
  glyph: string
  color: string
  lightColor: string
  bg: string
  lightBg: string
  label: string
}

// Compact registry of ~180 developer, agent, shell, database, cloud, container, and build tools.
// Tuple: [glyph (1-2 chars), accentColor, displayLabel]
type RawEntry = [string, string, string]

const PROGRAM_REGISTRY: Record<string, RawEntry> = {
  // Coding Agents & AI CLIs
  claude: ['C', '#e0a080', 'Claude Code'],
  'claude-code': ['C', '#e0a080', 'Claude Code'],
  codex: ['Cx', '#10b981', 'Codex'],
  ducx: ['Cx', '#10b981', 'Codex'],
  agy: ['Ag', '#a855f7', 'Antigravity'],
  antigravity: ['Ag', '#a855f7', 'Antigravity'],
  opencode: ['Oc', '#38bdf8', 'OpenCode'],
  pi: ['π', '#f472b6', 'Pi'],
  aider: ['Ai', '#22c55e', 'Aider'],
  cursor: ['Cu', '#60a5fa', 'Cursor'],
  copilot: ['Cp', '#818cf8', 'Copilot'],
  gemini: ['Gm', '#4285f4', 'Gemini'],
  amp: ['Am', '#f97316', 'Amp'],
  goose: ['Gs', '#facc15', 'Goose'],
  kiro: ['Kr', '#c084fc', 'Kiro'],
  ollama: ['Ol', '#e5e7eb', 'Ollama'],
  vllm: ['vL', '#38bdf8', 'vLLM'],
  llm: ['Lm', '#a78bfa', 'LLM'],
  mcp: ['Mc', '#fb923c', 'MCP'],
  acp: ['Ac', '#c084fc', 'ACP Agent'],

  // Shells & Multiplexers
  bash: ['$', '#4ade80', 'Bash'],
  zsh: ['%', '#a3e635', 'Zsh'],
  fish: ['><', '#38bdf8', 'Fish'],
  sh: ['$', '#94a3b8', 'sh'],
  dash: ['$', '#94a3b8', 'Dash'],
  ksh: ['$', '#94a3b8', 'ksh'],
  tcsh: ['%', '#94a3b8', 'tcsh'],
  nu: ['nu', '#22c55e', 'Nushell'],
  nushell: ['nu', '#22c55e', 'Nushell'],
  pwsh: ['PS', '#3b82f6', 'PowerShell'],
  powershell: ['PS', '#3b82f6', 'PowerShell'],
  cmd: ['>_', '#60a5fa', 'CMD'],
  shell: ['>_', '#94a3b8', 'Shell'],
  terminal: ['>_', '#94a3b8', 'Terminal'],
  tmux: ['tm', '#22c55e', 'tmux'],
  zellij: ['zj', '#f97316', 'Zellij'],
  screen: ['sc', '#84cc16', 'GNU Screen'],
  mosh: ['mo', '#eab308', 'Mosh'],
  starship: ['★', '#f43f5e', 'Starship'],

  // Editors & Pagers
  vim: ['Vi', '#22c55e', 'Vim'],
  vi: ['Vi', '#22c55e', 'Vi'],
  nvim: ['Nv', '#34d399', 'Neovim'],
  neovim: ['Nv', '#34d399', 'Neovim'],
  hx: ['Hx', '#a78bfa', 'Helix'],
  helix: ['Hx', '#a78bfa', 'Helix'],
  emacs: ['Em', '#a855f7', 'Emacs'],
  nano: ['Na', '#60a5fa', 'Nano'],
  micro: ['μ', '#38bdf8', 'Micro'],
  kak: ['Kk', '#f59e0b', 'Kakoune'],
  zed: ['Zd', '#3b82f6', 'Zed'],
  code: ['VS', '#38bdf8', 'VS Code'],
  less: ['Le', '#94a3b8', 'less'],
  more: ['Mo', '#94a3b8', 'more'],
  bat: ['Bt', '#f59e0b', 'bat'],
  delta: ['Δ', '#38bdf8', 'delta'],
  diff: ['±', '#fbbf24', 'diff'],

  // VCS & Forges
  git: ['Gt', '#f97316', 'Git'],
  lazygit: ['Lg', '#fb923c', 'LazyGit'],
  tig: ['Tg', '#f97316', 'tig'],
  gh: ['GH', '#e2e8f0', 'GitHub CLI'],
  glab: ['GL', '#fb923c', 'GitLab CLI'],
  jj: ['jj', '#38bdf8', 'Jujutsu'],
  hg: ['Hg', '#94a3b8', 'Mercurial'],
  svn: ['Sv', '#60a5fa', 'Subversion'],
  precommit: ['Pc', '#f59e0b', 'pre-commit'],

  // JavaScript / TypeScript / Web
  node: ['Js', '#4ade80', 'Node.js'],
  nodejs: ['Js', '#4ade80', 'Node.js'],
  npm: ['np', '#ef4444', 'npm'],
  npx: ['nx', '#ef4444', 'npx'],
  pnpm: ['pn', '#f59e0b', 'pnpm'],
  yarn: ['Yn', '#38bdf8', 'Yarn'],
  bun: ['Bn', '#fde047', 'Bun'],
  deno: ['Dn', '#e5e7eb', 'Deno'],
  ts: ['TS', '#3b82f6', 'TypeScript'],
  tsc: ['TS', '#3b82f6', 'tsc'],
  tsx: ['Tx', '#60a5fa', 'tsx'],
  vite: ['Vi', '#a855f7', 'Vite'],
  vitest: ['Vt', '#84cc16', 'Vitest'],
  jest: ['Jt', '#f43f5e', 'Jest'],
  playwright: ['Pw', '#22c55e', 'Playwright'],
  cypress: ['Cy', '#34d399', 'Cypress'],
  next: ['Nx', '#f8fafc', 'Next.js'],
  nuxt: ['Nu', '#34d399', 'Nuxt'],
  astro: ['As', '#f97316', 'Astro'],
  svelte: ['Sv', '#ff3e00', 'Svelte'],
  webpack: ['Wp', '#38bdf8', 'Webpack'],
  esbuild: ['Es', '#facc15', 'esbuild'],
  rollup: ['Ru', '#ef4444', 'Rollup'],
  turbo: ['Tb', '#ec4899', 'Turborepo'],
  biome: ['Bm', '#60a5fa', 'Biome'],
  eslint: ['El', '#818cf8', 'ESLint'],
  oxlint: ['Ox', '#f59e0b', 'Oxlint'],
  prettier: ['Pr', '#f472b6', 'Prettier'],
  storybook: ['Sb', '#ec4899', 'Storybook'],
  wrangler: ['Wr', '#f97316', 'Wrangler'],
  vercel: ['▲', '#f8fafc', 'Vercel'],
  netlify: ['Nl', '#2dd4bf', 'Netlify'],

  // Python & ML
  python: ['Py', '#facc15', 'Python'],
  python3: ['Py', '#facc15', 'Python 3'],
  ipython: ['iP', '#38bdf8', 'IPython'],
  jupyter: ['Jp', '#f97316', 'Jupyter'],
  pip: ['pp', '#60a5fa', 'pip'],
  pip3: ['pp', '#60a5fa', 'pip'],
  uv: ['uv', '#c084fc', 'uv'],
  poetry: ['Po', '#60a5fa', 'Poetry'],
  conda: ['Co', '#22c55e', 'Conda'],
  mamba: ['Mb', '#10b981', 'Mamba'],
  pytest: ['Pt', '#38bdf8', 'pytest'],
  ruff: ['Rf', '#a855f7', 'Ruff'],
  mypy: ['My', '#3b82f6', 'mypy'],
  black: ['Bl', '#e5e7eb', 'Black'],
  uvicorn: ['Uv', '#ec4899', 'Uvicorn'],
  gunicorn: ['Gu', '#22c55e', 'Gunicorn'],
  fastapi: ['Fa', '#14b8a6', 'FastAPI'],
  django: ['Dj', '#16a34a', 'Django'],
  flask: ['Fl', '#e2e8f0', 'Flask'],
  celery: ['Ce', '#84cc16', 'Celery'],
  torchrun: ['Tr', '#f97316', 'PyTorch'],
  pytorch: ['Pt', '#f97316', 'PyTorch'],
  paddle: ['Pd', '#3b82f6', 'PaddlePaddle'],
  tensorboard: ['Tb', '#f97316', 'TensorBoard'],
  wandb: ['Wb', '#facc15', 'W&B'],

  // Systems Languages (Rust / Go / C / C++ / Zig / JVM / Ruby / PHP / Elixir / .NET)
  cargo: ['Cr', '#fb923c', 'Cargo'],
  rustc: ['Rs', '#f97316', 'rustc'],
  rustup: ['Ru', '#fb923c', 'rustup'],
  go: ['Go', '#38bdf8', 'Go'],
  gofmt: ['Go', '#38bdf8', 'gofmt'],
  air: ['Ai', '#38bdf8', 'Air'],
  zig: ['Zg', '#f59e0b', 'Zig'],
  gcc: ['C', '#60a5fa', 'GCC'],
  'g++': ['C+', '#60a5fa', 'G++'],
  clang: ['Cl', '#38bdf8', 'Clang'],
  cmake: ['Cm', '#ef4444', 'CMake'],
  make: ['Mk', '#eab308', 'Make'],
  ninja: ['Nj', '#94a3b8', 'Ninja'],
  bazel: ['Bz', '#4ade80', 'Bazel'],
  buck2: ['B2', '#60a5fa', 'Buck2'],
  just: ['Js', '#f59e0b', 'just'],
  gdb: ['Gd', '#a78bfa', 'GDB'],
  lldb: ['Ll', '#818cf8', 'LLDB'],
  java: ['Jv', '#f97316', 'Java'],
  javac: ['Jv', '#f97316', 'javac'],
  mvn: ['Mv', '#ef4444', 'Maven'],
  gradle: ['Gr', '#2dd4bf', 'Gradle'],
  kotlin: ['Kt', '#a855f7', 'Kotlin'],
  scala: ['Sc', '#ef4444', 'Scala'],
  sbt: ['Sb', '#60a5fa', 'sbt'],
  swift: ['Sw', '#f97316', 'Swift'],
  ruby: ['Rb', '#ef4444', 'Ruby'],
  rails: ['Rl', '#ef4444', 'Rails'],
  bundle: ['Bd', '#f43f5e', 'Bundler'],
  php: ['Ph', '#818cf8', 'PHP'],
  composer: ['Cp', '#a855f7', 'Composer'],
  elixir: ['Ex', '#a855f7', 'Elixir'],
  mix: ['Mx', '#c084fc', 'Mix'],
  iex: ['Ex', '#a855f7', 'IEx'],
  erl: ['Er', '#f43f5e', 'Erlang'],
  dotnet: ['.N', '#818cf8', '.NET'],
  lua: ['Lu', '#3b82f6', 'Lua'],
  perl: ['Pl', '#38bdf8', 'Perl'],
  r: ['R', '#3b82f6', 'R'],
  julia: ['Jl', '#a855f7', 'Julia'],
  ghc: ['Hs', '#818cf8', 'Haskell'],
  stack: ['Hs', '#818cf8', 'Stack'],
  ocaml: ['Ml', '#f97316', 'OCaml'],

  // Containers, Kubernetes, Cloud & Infra
  docker: ['Dk', '#38bdf8', 'Docker'],
  'docker-compose': ['Dc', '#38bdf8', 'Docker Compose'],
  podman: ['Pm', '#a855f7', 'Podman'],
  nerdctl: ['Nc', '#60a5fa', 'nerdctl'],
  kubectl: ['K8', '#3b82f6', 'kubectl'],
  k9s: ['K9', '#38bdf8', 'k9s'],
  helm: ['Hm', '#60a5fa', 'Helm'],
  stern: ['St', '#38bdf8', 'stern'],
  minikube: ['Mk', '#3b82f6', 'Minikube'],
  kind: ['Kd', '#60a5fa', 'kind'],
  terraform: ['Tf', '#a855f7', 'Terraform'],
  tofu: ['Tf', '#facc15', 'OpenTofu'],
  pulumi: ['Pu', '#ec4899', 'Pulumi'],
  vagrant: ['Vg', '#38bdf8', 'Vagrant'],
  packer: ['Pk', '#38bdf8', 'Packer'],
  vault: ['Vt', '#facc15', 'Vault'],
  nomad: ['Nm', '#34d399', 'Nomad'],
  consul: ['Cs', '#ec4899', 'Consul'],
  ansible: ['An', '#ef4444', 'Ansible'],
  nix: ['Nx', '#60a5fa', 'Nix'],
  'nix-shell': ['Nx', '#60a5fa', 'Nix Shell'],
  brew: ['Br', '#f59e0b', 'Homebrew'],
  apt: ['Ap', '#f97316', 'APT'],
  dnf: ['Dn', '#3b82f6', 'DNF'],
  pacman: ['Pc', '#38bdf8', 'Pacman'],
  aws: ['AW', '#f59e0b', 'AWS CLI'],
  gcloud: ['GC', '#4285f4', 'gcloud'],
  az: ['Az', '#38bdf8', 'Azure CLI'],
  flyctl: ['Fl', '#a855f7', 'Fly.io'],
  railway: ['Rw', '#c084fc', 'Railway'],
  supabase: ['Sb', '#34d399', 'Supabase'],
  stripe: ['St', '#818cf8', 'Stripe'],

  // Databases & Caches
  psql: ['Pg', '#3b82f6', 'PostgreSQL'],
  postgres: ['Pg', '#3b82f6', 'PostgreSQL'],
  pgcli: ['Pg', '#38bdf8', 'pgcli'],
  mysql: ['My', '#f59e0b', 'MySQL'],
  mariadb: ['Ma', '#38bdf8', 'MariaDB'],
  sqlite: ['Sq', '#60a5fa', 'SQLite'],
  sqlite3: ['Sq', '#60a5fa', 'SQLite'],
  'redis-cli': ['Rd', '#ef4444', 'Redis'],
  redis: ['Rd', '#ef4444', 'Redis'],
  mongosh: ['Mg', '#22c55e', 'MongoDB'],
  mongo: ['Mg', '#22c55e', 'MongoDB'],
  duckdb: ['Dk', '#facc15', 'DuckDB'],
  clickhouse: ['Ch', '#facc15', 'ClickHouse'],
  prisma: ['Pr', '#2dd4bf', 'Prisma'],
  drizzle: ['Dz', '#a3e635', 'Drizzle'],

  // Networking, Monitoring & CLI Utilities
  ssh: ['SH', '#34d399', 'SSH'],
  scp: ['SC', '#34d399', 'SCP'],
  rsync: ['RS', '#2dd4bf', 'rsync'],
  tailscale: ['TS', '#94a3b8', 'Tailscale'],
  nginx: ['Ng', '#22c55e', 'Nginx'],
  caddy: ['Cd', '#38bdf8', 'Caddy'],
  cloudflared: ['CF', '#f97316', 'Cloudflared'],
  ngrok: ['Nk', '#818cf8', 'ngrok'],
  curl: ['Cu', '#38bdf8', 'curl'],
  wget: ['Wg', '#60a5fa', 'wget'],
  http: ['Ht', '#34d399', 'HTTPie'],
  xh: ['Xh', '#34d399', 'xh'],
  grpcurl: ['gR', '#2dd4bf', 'grpcurl'],
  jq: ['jq', '#eab308', 'jq'],
  yq: ['yq', '#eab308', 'yq'],
  fzf: ['fz', '#f472b6', 'fzf'],
  rg: ['rg', '#f97316', 'ripgrep'],
  fd: ['fd', '#fb923c', 'fd'],
  eza: ['ez', '#34d399', 'eza'],
  lsd: ['ls', '#38bdf8', 'lsd'],
  yazi: ['Yz', '#facc15', 'Yazi'],
  ranger: ['Rn', '#a3e635', 'Ranger'],
  lf: ['lf', '#60a5fa', 'lf'],
  mc: ['MC', '#38bdf8', 'Midnight Commander'],
  htop: ['ht', '#22c55e', 'htop'],
  btop: ['bt', '#ec4899', 'btop'],
  top: ['tp', '#94a3b8', 'top'],
  nvtop: ['nv', '#84cc16', 'nvtop'],
  'nvidia-smi': ['NV', '#84cc16', 'NVIDIA SMI'],
  watch: ['Wt', '#f59e0b', 'watch'],
  tail: ['Tl', '#94a3b8', 'tail'],
  journalctl: ['Jn', '#60a5fa', 'journalctl'],
  systemctl: ['Sy', '#38bdf8', 'systemctl'],
  man: ['Mn', '#94a3b8', 'man'],
  ffmpeg: ['FF', '#22c55e', 'FFmpeg'],
  magick: ['Im', '#60a5fa', 'ImageMagick'],
  pandoc: ['Pd', '#a78bfa', 'Pandoc'],
  kore: ['K', '#e0a080', 'Kore'],
}

export const PROGRAM_ICON_COUNT = Object.keys(PROGRAM_REGISTRY).length

const LIGHT_SURFACE_LUM = 0.807 // #e6e8ec (sidebar active / tinted badge worst-case light bg)
const DARK_SURFACE_LUM = 0.015 // #1f1f24 (sidebar active dark bg)
const lightInkCache = new Map<string, string>()
const darkInkCache = new Map<string, string>()

function parseHexRgb(hex: string): [number, number, number] | null {
  const s = hex.trim().replace(/^#/, '')
  if (s.length === 3) {
    return [
      parseInt(s[0] + s[0], 16),
      parseInt(s[1] + s[1], 16),
      parseInt(s[2] + s[2], 16),
    ]
  }
  if (s.length === 6) {
    return [
      parseInt(s.slice(0, 2), 16),
      parseInt(s.slice(2, 4), 16),
      parseInt(s.slice(4, 6), 16),
    ]
  }
  return null
}

function toHexRgb(r: number, g: number, b: number): string {
  const c = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, '0')
  return `#${c(r)}${c(g)}${c(b)}`
}

function rgbLuminance(r: number, g: number, b: number): number {
  const lin = (v: number) => {
    const s = v / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

function wcagContrast(l1: number, l2: number): number {
  const hi = Math.max(l1, l2)
  const lo = Math.min(l1, l2)
  return (hi + 0.05) / (lo + 0.05)
}

/** Auto-darken pale/white accents for Light Mode so 100% of icons pass >= 4.5:1 on #f3f4f6 & #e6e8ec. */
export function resolveLightProgramInk(hex: string): string {
  const cached = lightInkCache.get(hex)
  if (cached) return cached
  const rgb = parseHexRgb(hex)
  if (!rgb) return '#3f3f46'
  const [r, g, b] = rgb
  if (wcagContrast(rgbLuminance(r, g, b), LIGHT_SURFACE_LUM) >= 4.5) {
    lightInkCache.set(hex, hex)
    return hex
  }
  // Binary search highest scale factor t in [0, 1] whose darkened RGB meets 4.5:1 against #e6e8ec
  let lo = 0
  let hi = 1
  for (let i = 0; i < 16; i++) {
    const mid = (lo + hi) / 2
    const lum = rgbLuminance(r * mid, g * mid, b * mid)
    if (wcagContrast(lum, LIGHT_SURFACE_LUM) >= 4.5) {
      lo = mid
    } else {
      hi = mid
    }
  }
  const out = toHexRgb(r * lo, g * lo, b * lo)
  lightInkCache.set(hex, out)
  return out
}

/** Ensure Dark Mode accents pass >= 4.5:1 on #111114 / #1f1f24 sidebar. */
function resolveDarkProgramInk(hex: string): string {
  const cached = darkInkCache.get(hex)
  if (cached) return cached
  const rgb = parseHexRgb(hex)
  if (!rgb) return '#cbd5e1'
  const [r, g, b] = rgb
  if (wcagContrast(rgbLuminance(r, g, b), DARK_SURFACE_LUM) >= 4.5) {
    darkInkCache.set(hex, hex)
    return hex
  }
  let lo = 0
  let hi = 1
  for (let i = 0; i < 16; i++) {
    const mid = (lo + hi) / 2
    const lum = rgbLuminance(r + (255 - r) * mid, g + (255 - g) * mid, b + (255 - b) * mid)
    if (wcagContrast(lum, DARK_SURFACE_LUM) >= 4.5) {
      hi = mid
    } else {
      lo = mid
    }
  }
  const out = toHexRgb(r + (255 - r) * hi, g + (255 - g) * hi, b + (255 - b) * hi)
  darkInkCache.set(hex, out)
  return out
}

function makeBadgeMeta(glyph: string, rawColor: string, label: string): ProgramBadgeMeta {
  const color = resolveDarkProgramInk(rawColor)
  const lightColor = resolveLightProgramInk(rawColor)
  return {
    glyph,
    color,
    lightColor,
    bg: `color-mix(in srgb, ${color} 16%, transparent)`,
    lightBg: `color-mix(in srgb, ${lightColor} 12%, transparent)`,
    label,
  }
}

export function resolveProgramMeta(program?: string | null): ProgramBadgeMeta {
  const raw = (program || '').trim()
  if (!raw) {
    return makeBadgeMeta('>_', '#94a3b8', 'Terminal')
  }
  // Extract binary basename from full paths/args and strip leading '-' from login shells (-zsh, -bash, -fish)
  const token = raw.split(/\s+/)[0] || raw
  const base = token.slice(token.lastIndexOf('/') + 1).replace(/^-+/, '').toLowerCase()
  const hit = PROGRAM_REGISTRY[base] || PROGRAM_REGISTRY[base.replace(/\d+(\.\d+)?$/, '')]
  if (hit) {
    return makeBadgeMeta(hit[0], hit[1], hit[2])
  }
  // Deterministic soft-onyx fallback badge from program name
  const glyph = base.slice(0, 2).replace(/[^a-z0-9]/gi, '').toUpperCase() || '>_'
  return makeBadgeMeta(glyph, '#94a3b8', base || 'Terminal')
}

export function ProgramIcon({
  program,
  size = 'sm',
  colored = true,
  className,
}: {
  program?: string | null
  size?: 'xs' | 'sm' | 'md'
  colored?: boolean
  className?: string
}) {
  const meta = resolveProgramMeta(program)
  const dims =
    size === 'xs'
      ? 'size-4 text-[8.5px] rounded-[5px]'
      : size === 'md'
        ? 'size-6 text-[10.5px] rounded-[7px]'
        : 'size-[18px] text-[9px] rounded-[5px]'

  const style = colored
    ? ({
        '--prog-ink-dark': meta.color,
        '--prog-ink-light': meta.lightColor,
        '--prog-bg-dark': meta.bg,
        '--prog-bg-light': meta.lightBg,
      } as CSSProperties)
    : undefined

  return (
    <span
      title={meta.label}
      aria-hidden="true"
      style={style}
      className={cn(
        'inline-flex shrink-0 items-center justify-center font-mono font-semibold leading-none tracking-tighter select-none',
        dims,
        colored
          ? 'kore-prog-icon'
          : 'bg-foreground/[0.07] text-muted-foreground ring-1 ring-foreground/[0.08]',
        className,
      )}
    >
      {meta.glyph}
    </span>
  )
}

/** Deterministic SVG Progress Pie (0..100) for OSC 7501 working/blocked progress. */
export function ProgressPie({
  progress,
  size = 14,
  color = 'var(--st-busy)',
  className,
}: {
  progress: number
  size?: number
  color?: string
  className?: string
}) {
  const pct = Math.max(0, Math.min(100, Math.round(progress)))
  const r = 5
  const c = 2 * Math.PI * r
  const offset = c * (1 - pct / 100)
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 14 14"
      className={cn('shrink-0', className)}
      aria-label={`进度 ${pct}%`}
      role="img"
    >
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        strokeOpacity="0.18"
        strokeWidth="2.2"
      />
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke={color}
        strokeWidth="2.2"
        strokeDasharray={c}
        strokeDashoffset={offset}
        strokeLinecap="round"
        transform="rotate(-90 7 7)"
      />
    </svg>
  )
}
