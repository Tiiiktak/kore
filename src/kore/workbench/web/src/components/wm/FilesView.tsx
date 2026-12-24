import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { Tree, type NodeRendererProps, type TreeApi } from 'react-arborist'
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ClipboardCopy,
  Code2,
  Copy,
  Download,
  Edit3,
  Eye,
  EyeOff,
  File as FileIcon,
  FileCode,
  FileJson,
  FilePlus,
  FileText,
  Folder,
  FolderOpen,
  FolderPlus,
  Image as ImageIcon,
  Loader2,
  PanelLeftClose,
  PanelLeftOpen,
  Pencil,
  RotateCw,
  Save,
  Search,
  Terminal as TerminalIcon,
  Trash2,
  Upload,
  WrapText,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react'
import hljs from 'highlight.js/lib/common'
import { toast } from 'sonner'
import { MarkdownMessage } from '@/components/common/MarkdownMessage'
import { Hint } from '@/components/Hint'
import { Button } from '@/components/ui/button'
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from '@/components/ui/context-menu'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { apiGet, kFsReadB, kFsWrite, TOKEN } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { baseName } from '@/lib/kore'

interface Entry {
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
  size: number
  mtime: number
  target?: string
  broken?: boolean
}

interface FNode extends Entry {
  id: string
  path: string
  children?: FNode[]
}

interface ListResp {
  ok: boolean
  path: string
  entries: Entry[]
  truncated: boolean
  error?: string
}

interface ReadResp {
  ok: boolean
  text: string
  binary: boolean
  truncated: boolean
  size: number
  mtime: number
  error?: string
}

const UPLOAD_CHUNK = 49152
const READB_CHUNK = 1024 * 1024
const TREE_WIDTH_KEY = 'kore.files.treeWidth'

function loadTreeWidth(): number {
  try {
    const raw = Number(localStorage.getItem(TREE_WIDTH_KEY))
    if (Number.isFinite(raw) && raw >= 170 && raw <= 460) return raw
  } catch {
    /* ignore */
  }
  return 248
}

function fmtSize(n: number): string {
  if (!(n >= 0)) return ''
  if (n < 1024) return n + ' B'
  const u = ['KB', 'MB', 'GB', 'TB']
  let i = -1
  do {
    n /= 1024
    i++
  } while (n >= 1024 && i < u.length - 1)
  return (n < 10 ? n.toFixed(1) : Math.round(n)) + ' ' + u[i]
}

function fmtAge(t: number, nowSec: number): string {
  if (!t) return ''
  const s = Math.max(0, nowSec - t)
  if (s < 60) return '刚刚'
  if (s < 3600) return Math.floor(s / 60) + ' 分钟前'
  if (s < 86400) return Math.floor(s / 3600) + ' 小时前'
  if (s < 86400 * 30) return Math.floor(s / 86400) + ' 天前'
  const d = new Date(t * 1000)
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

const IMG_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'ico', 'avif'])
const IMG_MIME: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  svg: 'image/svg+xml',
  bmp: 'image/bmp',
  ico: 'image/x-icon',
  avif: 'image/avif',
}
const MD_EXT = new Set(['md', 'mdx', 'markdown'])
const JSON_EXT = new Set(['json', 'jsonc', 'yaml', 'yml', 'toml'])
const SHELL_EXT = new Set(['sh', 'bash', 'zsh', 'fish'])
const CODE_EXT = new Set([
  'js', 'jsx', 'mjs', 'cjs', 'ts', 'tsx', 'py', 'go', 'rs', 'c', 'h', 'cpp', 'cc', 'hpp', 'java',
  'rb', 'php', 'css', 'scss', 'less', 'html', 'xml', 'vue', 'svelte', 'ini', 'sql', 'lua', 'kt',
  'swift', 'r', 'pl', 'dockerfile',
])
const TEXT_EXT = new Set(['txt', 'log', 'cfg', 'conf', 'env', 'lock', 'gitignore', 'csv'])
const LANG: Record<string, string> = {
  js: 'javascript', jsx: 'javascript', mjs: 'javascript', cjs: 'javascript', ts: 'typescript',
  tsx: 'typescript', py: 'python', go: 'go', rs: 'rust', c: 'c', h: 'c', cpp: 'cpp', cc: 'cpp',
  hpp: 'cpp', java: 'java', rb: 'ruby', php: 'php', sh: 'bash', bash: 'bash', zsh: 'bash',
  css: 'css', scss: 'scss', less: 'less', html: 'xml', xml: 'xml', vue: 'xml', svelte: 'xml',
  json: 'json', jsonc: 'json', yml: 'yaml', yaml: 'yaml', toml: 'ini', ini: 'ini', cfg: 'ini',
  conf: 'ini', sql: 'sql', lua: 'lua', kt: 'kotlin', swift: 'swift', md: 'markdown',
  mdx: 'markdown', markdown: 'markdown',
}

// Theme-adaptive highlight.js token palette (crisp in BOTH light & dark Onyx themes)
const CODE_SYNTAX_CLASSES = cn(
  '[&_.hljs-comment]:text-[#6e7781] dark:[&_.hljs-comment]:text-[#8b949e] [&_.hljs-comment]:italic',
  '[&_.hljs-quote]:text-[#6e7781] dark:[&_.hljs-quote]:text-[#8b949e]',
  '[&_.hljs-keyword]:text-[#cf222e] dark:[&_.hljs-keyword]:text-[#ff7b72]',
  '[&_.hljs-selector-tag]:text-[#cf222e] dark:[&_.hljs-selector-tag]:text-[#ff7b72]',
  '[&_.hljs-doctag]:text-[#cf222e] dark:[&_.hljs-doctag]:text-[#ff7b72]',
  '[&_.hljs-template-tag]:text-[#cf222e] dark:[&_.hljs-template-tag]:text-[#ff7b72]',
  '[&_.hljs-template-variable]:text-[#cf222e] dark:[&_.hljs-template-variable]:text-[#ff7b72]',
  '[&_.hljs-type]:text-[#cf222e] dark:[&_.hljs-type]:text-[#ff7b72]',
  '[&_.hljs-title]:text-[#8250df] dark:[&_.hljs-title]:text-[#d2a8ff]',
  '[&_.hljs-section]:text-[#0550ae] dark:[&_.hljs-section]:text-[#79c0ff] [&_.hljs-section]:font-semibold',
  '[&_.hljs-attr]:text-[#0550ae] dark:[&_.hljs-attr]:text-[#79c0ff]',
  '[&_.hljs-attribute]:text-[#0550ae] dark:[&_.hljs-attribute]:text-[#79c0ff]',
  '[&_.hljs-literal]:text-[#0550ae] dark:[&_.hljs-literal]:text-[#79c0ff]',
  '[&_.hljs-meta]:text-[#0550ae] dark:[&_.hljs-meta]:text-[#79c0ff]',
  '[&_.hljs-number]:text-[#0550ae] dark:[&_.hljs-number]:text-[#79c0ff]',
  '[&_.hljs-operator]:text-[#0550ae] dark:[&_.hljs-operator]:text-[#79c0ff]',
  '[&_.hljs-variable]:text-[#953800] dark:[&_.hljs-variable]:text-[#ffa657]',
  '[&_.hljs-string]:text-[#0a3069] dark:[&_.hljs-string]:text-[#a5d6ff]',
  '[&_.hljs-regexp]:text-[#0a3069] dark:[&_.hljs-regexp]:text-[#a5d6ff]',
  '[&_.hljs-built_in]:text-[#953800] dark:[&_.hljs-built_in]:text-[#ffa657]',
  '[&_.hljs-symbol]:text-[#953800] dark:[&_.hljs-symbol]:text-[#ffa657]',
  '[&_.hljs-name]:text-[#116329] dark:[&_.hljs-name]:text-[#7ee787]',
  '[&_.hljs-selector-id]:text-[#116329] dark:[&_.hljs-selector-id]:text-[#7ee787]',
  '[&_.hljs-selector-class]:text-[#116329] dark:[&_.hljs-selector-class]:text-[#7ee787]',
  '[&_.hljs-addition]:text-[#116329] dark:[&_.hljs-addition]:text-[#aff5b4] [&_.hljs-addition]:bg-[#dafbe1] dark:[&_.hljs-addition]:bg-[#033a16]/60',
  '[&_.hljs-deletion]:text-[#82071e] dark:[&_.hljs-deletion]:text-[#ffdcd7] [&_.hljs-deletion]:bg-[#ffebe9] dark:[&_.hljs-deletion]:bg-[#67060c]/60',
)

function extOf(name: string): string {
  const i = name.lastIndexOf('.')
  return i > 0 ? name.slice(i + 1).toLowerCase() : ''
}
const isImage = (name: string) => IMG_EXT.has(extOf(name))
const isMarkdown = (name: string) => MD_EXT.has(extOf(name))

function NodeTypeIcon({ node, open }: { node: FNode; open: boolean }) {
  if (node.kind === 'dir') {
    const cls = 'size-3.5 shrink-0 text-sky-500/85 dark:text-sky-400/85'
    return open ? <FolderOpen className={cls} /> : <Folder className={cls} />
  }
  const e = extOf(node.name)
  if (IMG_EXT.has(e)) return <ImageIcon className="size-3.5 shrink-0 text-rose-500/85 dark:text-rose-400/85" />
  if (MD_EXT.has(e)) return <FileText className="size-3.5 shrink-0 text-violet-500/85 dark:text-violet-400/85" />
  if (JSON_EXT.has(e)) return <FileJson className="size-3.5 shrink-0 text-emerald-500/85 dark:text-emerald-400/85" />
  if (SHELL_EXT.has(e)) return <TerminalIcon className="size-3.5 shrink-0 text-emerald-500/85 dark:text-emerald-400/85" />
  if (e === 'ts' || e === 'tsx') return <FileCode className="size-3.5 shrink-0 text-blue-500/85 dark:text-blue-400/85" />
  if (e === 'js' || e === 'jsx' || e === 'mjs') return <FileCode className="size-3.5 shrink-0 text-amber-500/85 dark:text-amber-400/85" />
  if (e === 'py') return <FileCode className="size-3.5 shrink-0 text-sky-500/85 dark:text-sky-300/85" />
  if (CODE_EXT.has(e)) return <FileCode className="size-3.5 shrink-0 text-muted-foreground/80" />
  if (TEXT_EXT.has(e)) return <FileText className="size-3.5 shrink-0 text-muted-foreground/75" />
  return <FileIcon className="size-3.5 shrink-0 text-muted-foreground/65" />
}

function highlight(text: string, name: string): string | null {
  if (text.length > 140_000) return null
  try {
    const lang = LANG[extOf(name)]
    if (lang && hljs.getLanguage(lang)) {
      return hljs.highlight(text, { language: lang, ignoreIllegals: true }).value
    }
    return hljs.highlightAuto(text).value
  } catch {
    return null
  }
}

const noTrail = (p: string) => p.replace(/\/+$/, '') || '/'
const join = (dir: string, name: string) => (dir === '/' ? '' : noTrail(dir)) + '/' + name

function base64FromBytes(u8: Uint8Array): string {
  let s = ''
  const CH = 0x8000
  for (let i = 0; i < u8.length; i += CH) {
    s += String.fromCharCode(...u8.subarray(i, Math.min(i + CH, u8.length)))
  }
  return btoa(s)
}

function bytesFromBase64(b64: string): Uint8Array {
  const bin = atob(b64)
  const u8 = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i)
  return u8
}

function setChildren(tree: FNode[], path: string, kids: FNode[]): FNode[] {
  return tree.map((n) => {
    if (n.path === path) return { ...n, children: kids }
    if (n.kind === 'dir' && n.children && path.startsWith(n.path + '/')) {
      return { ...n, children: setChildren(n.children, path, kids) }
    }
    return n
  })
}

function relativeTo(path: string, base: string): string {
  if (path === base) return baseName(base) || base
  if (path.startsWith(base + '/')) return path.slice(base.length + 1)
  return path
}

interface RowActions {
  nowSec: number
  base: string
  openFile: (n: FNode) => void
  onRename: (n: FNode) => void
  onDelete: (n: FNode) => void
  onDownload: (n: FNode) => void
  onNewFolder: (parentDir: string) => void
  onNewFile: (parentDir: string) => void
  onCopyPath: (path: string, label?: string) => void
}
const RowCtx = createContext<RowActions | null>(null)

export function FilesView({
  nodeIp,
  root,
  path,
  selectedFile,
  mobile = false,
  onSelectFile,
}: {
  winId: string
  nodeIp: string
  root: string
  path: string
  nodeName?: string
  selectedFile?: string
  mobile?: boolean
  onSelectFile?: (filePath: string) => void
}) {
  const base = noTrail(path || root)
  const [tree, setTree] = useState<FNode[]>([])
  const [err, setErr] = useState('')
  const [loadingRoot, setLoadingRoot] = useState(true)
  const [filter, setFilter] = useState('')
  const [showHidden, setShowHidden] = useState(false)
  const [treeOpen, setTreeOpen] = useState(true)
  const [treeWidth, setTreeWidth] = useState(loadTreeWidth)

  const [sel, setSel] = useState<FNode | null>(null)
  const [preview, setPreview] = useState<ReadResp | null>(null)
  const [previewing, setPreviewing] = useState(false)
  const [imgUrl, setImgUrl] = useState<string | null>(null)
  const [imgMeta, setImgMeta] = useState<{ w: number; h: number } | null>(null)
  const [imgZoom, setImgZoom] = useState<'fit' | number>('fit')

  // Viewer / Editor controls
  const [mdMode, setMdMode] = useState<'preview' | 'source'>('preview')
  const [wrapLines, setWrapLines] = useState(false)
  const [copiedContent, setCopiedContent] = useState(false)
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState('')
  const [saving, setSaving] = useState(false)

  const loadingRef = useRef<Set<string>>(new Set())
  const treeRef = useRef<TreeApi<FNode> | null>(null)
  const leftRef = useRef<HTMLDivElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const imgUrlRef = useRef<string | null>(null)
  const [box, setBox] = useState({ w: 0, h: 0 })
  const [dragOver, setDragOver] = useState(false)
  const [nowSec, setNowSec] = useState(() => Date.now() / 1000)

  // Write dialogs / progress
  const [renameFor, setRenameFor] = useState<FNode | null>(null)
  const [renameVal, setRenameVal] = useState('')
  const [delFor, setDelFor] = useState<FNode | null>(null)
  const [delCount, setDelCount] = useState<number | null>(null)
  const [busy, setBusy] = useState(false)
  const [newFolderIn, setNewFolderIn] = useState<string | null>(null)
  const [newFolderVal, setNewFolderVal] = useState('')
  const [newFileIn, setNewFileIn] = useState<string | null>(null)
  const [newFileVal, setNewFileVal] = useState('')
  const [upload, setUpload] = useState<{
    name: string
    done: number
    total: number
    nth: number
    of: number
  } | null>(null)

  const q = (p: string) =>
    '/api/v2/fs/' + p + (p.includes('?') ? '&' : '?') + 'node_ip=' + encodeURIComponent(nodeIp)

  const parentOf = (path: string) => {
    if (path === base) return base
    const p = path.slice(0, path.lastIndexOf('/'))
    return p.length >= base.length ? p : base
  }

  const toNodes = (entries: Entry[], parent: string): FNode[] =>
    (entries || []).map((e) => ({ ...e, id: join(parent, e.name), path: join(parent, e.name) }))

  const fetchDir = useCallback(
    async (path: string, hiddenFlag = showHidden) => {
      if (loadingRef.current.has(path)) return
      loadingRef.current.add(path)
      try {
        const qs = 'list?path=' + encodeURIComponent(path) + (hiddenFlag ? '&hidden=1' : '')
        const d = await apiGet<ListResp>(q(qs))
        setNowSec(Date.now() / 1000)
        const kids = d.ok ? toNodes(d.entries, path) : []
        if (path === base) {
          setErr(d.ok ? '' : d.error || '读取失败')
          setTree(kids)
        } else {
          setTree((prev) => setChildren(prev, path, kids))
        }
      } catch (e) {
        if (path === base) setErr((e as Error).message)
      } finally {
        loadingRef.current.delete(path)
        if (path === base) setLoadingRoot(false)
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [nodeIp, base, showHidden],
  )

  const reload = useCallback(
    async (dir: string) => {
      loadingRef.current.delete(dir)
      await fetchDir(dir, showHidden)
    },
    [fetchDir, showHidden],
  )

  useEffect(() => {
    loadingRef.current.clear()
    setLoadingRoot(true)
    void fetchDir(base, showHidden)
  }, [fetchDir, base, showHidden])

  useEffect(() => {
    const el = leftRef.current
    if (!el) return
    const ro = new ResizeObserver(() => {
      setBox({ w: el.clientWidth, h: el.clientHeight })
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [treeOpen])

  useEffect(
    () => () => {
      if (imgUrlRef.current) URL.revokeObjectURL(imgUrlRef.current)
    },
    [],
  )

  const setImg = (url: string | null) => {
    if (imgUrlRef.current) URL.revokeObjectURL(imgUrlRef.current)
    imgUrlRef.current = url
    setImgUrl(url)
    setImgMeta(null)
    setImgZoom('fit')
  }

  const onToggle = (id: string) => {
    const n = treeRef.current?.get(id)
    if (n && n.data.kind === 'dir' && n.data.children === undefined) void fetchDir(id, showHidden)
  }

  const fetchBytes = async (
    path: string,
    onProgress?: (done: number, total: number) => void,
  ): Promise<Uint8Array[]> => {
    const parts: Uint8Array[] = []
    let offset = 0
    for (;;) {
      const r = await kFsReadB(nodeIp, path, offset, READB_CHUNK)
      if (!r.ok) throw new Error(r.error || '读取失败')
      parts.push(bytesFromBase64(r.data))
      offset += r.len
      onProgress?.(offset, r.size)
      if (r.eof || r.len === 0) break
    }
    return parts
  }

  const openFile = async (n: FNode, tail = false) => {
    setSel(n)
    if (n.path && n.path !== selectedFile) {
      onSelectFile?.(n.path)
    }
    setPreview(null)
    setImg(null)
    setEditing(false)
    setDraft('')
    setMdMode(isMarkdown(n.name) ? 'preview' : 'source')
    setPreviewing(true)
    try {
      if (isImage(n.name)) {
        let totalBytes = n.size
        const parts = await fetchBytes(n.path, (_done, total) => {
          if (total > 0) totalBytes = total
        })
        const blob = new Blob(parts as BlobPart[], {
          type: IMG_MIME[extOf(n.name)] || 'application/octet-stream',
        })
        setImg(URL.createObjectURL(blob))
        if (!n.size && totalBytes > 0) {
          setSel((prev) => (prev && prev.path === n.path ? { ...prev, size: totalBytes } : prev))
        }
        setPreview({
          ok: true,
          binary: true,
          text: '',
          truncated: false,
          size: totalBytes,
          mtime: n.mtime,
        })
      } else {
        const d = await apiGet<ReadResp>(
          q('read?path=' + encodeURIComponent(n.path) + (tail ? '&tail=2000' : '')),
        )
        setPreview(d)
        if (d.ok && (!n.size || !n.mtime) && (d.size || d.mtime)) {
          setSel((prev) =>
            prev && prev.path === n.path
              ? { ...prev, size: d.size || prev.size, mtime: d.mtime || prev.mtime }
              : prev,
          )
        }
      }
    } catch (x) {
      setPreview({ ok: false, error: (x as Error).message } as ReadResp)
    } finally {
      setPreviewing(false)
    }
  }

  const openFileRef = useRef(openFile)
  useEffect(() => {
    openFileRef.current = openFile
  })

  const prevNodeIpRef = useRef(nodeIp)
  const prevBaseRef = useRef(base)
  const prevSelectedPropRef = useRef(selectedFile)
  useEffect(() => {
    const nodeIpChanged = prevNodeIpRef.current !== nodeIp
    const baseChanged = prevBaseRef.current !== base
    const selectedCleared = Boolean(prevSelectedPropRef.current) && !selectedFile
    prevNodeIpRef.current = nodeIp
    prevBaseRef.current = base
    prevSelectedPropRef.current = selectedFile
    if (((nodeIpChanged || baseChanged) && !selectedFile) || selectedCleared) {
      setSel(null)
      setPreview(null)
      setImg(null)
      setEditing(false)
      setDraft('')
    }
  }, [nodeIp, base, selectedFile])

  useEffect(() => {
    if (!selectedFile) return
    const targetPath = noTrail(selectedFile)
    const existing = treeRef.current?.get(targetPath)?.data
    if (existing && existing.kind === 'dir') return
    const node: FNode = existing ?? {
      id: targetPath,
      path: targetPath,
      name: baseName(targetPath),
      kind: 'file',
      size: 0,
      mtime: 0,
    }
    void openFileRef.current(node)
  }, [selectedFile, nodeIp])

  const refresh = () => {
    loadingRef.current.clear()
    setLoadingRoot(true)
    void fetchDir(base, showHidden)
    if (sel) void openFile(sel)
  }

  const writeTextFile = async (path: string, content: string) => {
    const buf = new TextEncoder().encode(content)
    if (buf.length === 0) {
      await kFsWrite('upload', { node_ip: nodeIp, path, data_b64: '', append: false })
      return buf.length
    }
    let off = 0
    let first = true
    while (off < buf.length) {
      const slice = buf.subarray(off, Math.min(off + UPLOAD_CHUNK, buf.length))
      await kFsWrite('upload', {
        node_ip: nodeIp,
        path,
        data_b64: base64FromBytes(slice),
        append: !first,
      })
      off += slice.length
      first = false
    }
    return buf.length
  }

  const doSaveDraft = async () => {
    if (!sel || saving) return
    setSaving(true)
    try {
      const byteLen = await writeTextFile(sel.path, draft)
      const now = Date.now() / 1000
      setPreview({
        ok: true,
        text: draft,
        binary: false,
        truncated: false,
        size: byteLen,
        mtime: now,
      })
      setSel((prev) => (prev ? { ...prev, size: byteLen, mtime: now } : prev))
      setEditing(false)
      toast.success('已保存', { description: sel.name })
      void reload(parentOf(sel.path))
    } catch (e) {
      toast.error('保存失败', { description: (e as Error).message })
    } finally {
      setSaving(false)
    }
  }

  const doRename = async () => {
    if (!renameFor) return
    const name = renameVal.trim()
    if (!name || name.includes('/')) {
      toast.error('名字不能为空或含「/」')
      return
    }
    const dir = parentOf(renameFor.path)
    const dst = join(dir, name)
    setBusy(true)
    try {
      await kFsWrite('rename', { node_ip: nodeIp, path: renameFor.path, dst })
      setRenameFor(null)
      toast('已重命名', { description: name })
      if (sel?.path === renameFor.path) {
        setSel(null)
        setPreview(null)
        setImg(null)
        setEditing(false)
      }
      await reload(dir)
    } catch (e) {
      toast.error('重命名失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const askDelete = (n: FNode) => {
    setDelFor(n)
    setDelCount(null)
    if (n.kind === 'dir') {
      apiGet<ListResp>(q('list?path=' + encodeURIComponent(n.path) + '&hidden=1'))
        .then((d) => setDelCount(d.ok ? d.entries.length : 0))
        .catch(() => setDelCount(0))
    }
  }

  const doDelete = async () => {
    if (!delFor) return
    const dir = parentOf(delFor.path)
    setBusy(true)
    try {
      await kFsWrite('delete', { node_ip: nodeIp, path: delFor.path })
      toast('已删除', { description: delFor.name })
      if (sel?.path === delFor.path) {
        setSel(null)
        setPreview(null)
        setImg(null)
        setEditing(false)
      }
      setDelFor(null)
      await reload(dir)
    } catch (e) {
      toast.error('删除失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const doNewFolder = async () => {
    if (newFolderIn === null) return
    const name = newFolderVal.trim()
    if (!name || name.includes('/')) {
      toast.error('名字不能为空或含「/」')
      return
    }
    const dir = newFolderIn
    setBusy(true)
    try {
      await kFsWrite('mkdir', { node_ip: nodeIp, path: join(dir, name) })
      setNewFolderIn(null)
      setNewFolderVal('')
      toast('已新建文件夹', { description: name })
      await reload(dir)
      if (dir !== base) treeRef.current?.open(dir)
    } catch (e) {
      toast.error('新建失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const doNewFile = async () => {
    if (newFileIn === null) return
    const name = newFileVal.trim()
    if (!name || name.includes('/')) {
      toast.error('文件名不能为空或含「/」')
      return
    }
    const dir = newFileIn
    const filePath = join(dir, name)
    setBusy(true)
    try {
      await writeTextFile(filePath, '')
      setNewFileIn(null)
      setNewFileVal('')
      toast('已新建文件', { description: name })
      await reload(dir)
      if (dir !== base) treeRef.current?.open(dir)
      const created: FNode = {
        id: filePath,
        path: filePath,
        name,
        kind: 'file',
        size: 0,
        mtime: Date.now() / 1000,
      }
      await openFile(created)
      setEditing(true)
      setDraft('')
    } catch (e) {
      toast.error('新建失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  const onDownload = async (n: FNode) => {
    const t = toast.loading('下载中…', { description: n.name })
    try {
      const parts = await fetchBytes(n.path, (done, total) =>
        toast.loading(`下载中 ${fmtSize(done)}${total ? ' / ' + fmtSize(total) : ''}`, {
          id: t,
          description: n.name,
        }),
      )
      const blob = new Blob(parts as BlobPart[], { type: 'application/octet-stream' })
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      a.download = n.name
      document.body.appendChild(a)
      a.click()
      a.remove()
      setTimeout(() => URL.revokeObjectURL(url), 10_000)
      toast.success('已下载', { id: t, description: n.name })
    } catch (e) {
      toast.error('下载失败', { id: t, description: (e as Error).message })
    }
  }

  const uploadFiles = async (files: File[], destDir: string) => {
    for (let fi = 0; fi < files.length; fi++) {
      const file = files[fi]
      const path = join(destDir, file.name)
      const buf = new Uint8Array(await file.arrayBuffer())
      const total = buf.length
      setUpload({ name: file.name, done: 0, total, nth: fi + 1, of: files.length })
      try {
        if (total === 0) {
          await kFsWrite('upload', { node_ip: nodeIp, path, data_b64: '', append: false })
        } else {
          let off = 0
          let first = true
          while (off < total) {
            const slice = buf.subarray(off, Math.min(off + UPLOAD_CHUNK, total))
            await kFsWrite('upload', {
              node_ip: nodeIp,
              path,
              data_b64: base64FromBytes(slice),
              append: !first,
            })
            off += slice.length
            first = false
            setUpload({ name: file.name, done: off, total, nth: fi + 1, of: files.length })
          }
        }
        toast.success('已上传', { description: file.name })
      } catch (e) {
        toast.error('上传失败', { description: `${file.name}：${(e as Error).message}` })
        break
      }
    }
    setUpload(null)
    await reload(destDir)
  }

  const onPickFiles = (e: React.ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(e.target.files || [])
    e.target.value = ''
    if (files.length) void uploadFiles(files, base)
  }

  const onDrop = (e: React.DragEvent) => {
    e.preventDefault()
    setDragOver(false)
    const files = Array.from(e.dataTransfer.files || [])
    if (files.length) void uploadFiles(files, base)
  }

  const onCopyPath = (path: string, label = '已复制路径') => {
    void copyText(path).then((ok) => {
      if (ok) toast(label, { description: path })
    })
  }

  const startResizeTree = (e: React.PointerEvent) => {
    if (e.button !== 0) return
    e.preventDefault()
    const startX = e.clientX
    const startW = treeWidth
    const move = (ev: PointerEvent) => {
      const next = Math.max(170, Math.min(460, Math.round(startW + (ev.clientX - startX))))
      setTreeWidth(next)
    }
    const up = () => {
      window.removeEventListener('pointermove', move)
      window.removeEventListener('pointerup', up)
      window.removeEventListener('pointercancel', up)
      try {
        localStorage.setItem(TREE_WIDTH_KEY, String(treeWidth))
      } catch {
        /* ignore */
      }
    }
    window.addEventListener('pointermove', move)
    window.addEventListener('pointerup', up)
    window.addEventListener('pointercancel', up)
  }

  const actions: RowActions = {
    nowSec,
    base,
    openFile: (n) => void openFile(n),
    onRename: (n) => {
      setRenameFor(n)
      setRenameVal(n.name)
    },
    onDelete: askDelete,
    onDownload: (n) => void onDownload(n),
    onNewFolder: (dir) => {
      setNewFolderIn(dir)
      setNewFolderVal('')
    },
    onNewFile: (dir) => {
      setNewFileIn(dir)
      setNewFileVal('')
    },
    onCopyPath,
  }

  const rootStats = useMemo(() => {
    let dirs = 0
    let files = 0
    for (const n of tree) {
      if (n.kind === 'dir') dirs++
      else files++
    }
    return { dirs, files }
  }, [tree])

  const highlighted = useMemo(
    () => (preview?.ok && !preview.binary ? highlight(preview.text, sel?.name || '') : null),
    [preview, sel?.name],
  )
  const lineCount = preview?.ok && !preview.binary ? preview.text.split('\n').length : 0
  const canToken = !!TOKEN
  const isTextPreview = Boolean(preview?.ok && !preview.binary)
  const canEdit = Boolean(canToken && isTextPreview && !preview?.truncated && sel)
  const isDirty = editing && preview?.ok && draft !== preview.text
  const showMdPreview = Boolean(sel && isMarkdown(sel.name) && mdMode === 'preview' && !editing)
  const relSegments = sel ? relativeTo(sel.path, base).split('/') : []

  return (
    <RowCtx.Provider value={actions}>
      <div
        data-files-view=""
        className="bg-chat-canvas absolute inset-0 flex min-w-0 flex-col select-none"
      >
        {upload && (
          <div className="border-b border-border/50 bg-foreground/[0.03] text-muted-foreground flex shrink-0 items-center gap-2 px-3 py-1.5 text-[11px]">
            <Loader2 className="size-3.5 animate-spin text-[var(--brand)]" />
            <span className="min-w-0 flex-1 truncate">
              上传 {upload.of > 1 ? `(${upload.nth}/${upload.of}) ` : ''}
              {upload.name} · {fmtSize(upload.done)}
              {upload.total ? ' / ' + fmtSize(upload.total) : ''}
            </span>
            <span className="bg-foreground/10 h-1.5 w-24 shrink-0 overflow-hidden rounded-full">
              <span
                className="block h-full rounded-full transition-all"
                style={{
                  width: upload.total
                    ? `${Math.round((upload.done / upload.total) * 100)}%`
                    : '100%',
                  background: 'var(--brand)',
                }}
              />
            </span>
          </div>
        )}

        <div className="flex min-h-0 flex-1">
          {/* Left: Resizable & Collapsible Explorer Tree */}
          {(mobile ? !sel : treeOpen) && (
            <div
              style={mobile ? undefined : { width: treeWidth }}
              className={cn(
                'relative flex shrink-0 flex-col border-r border-border/50 bg-foreground/[0.012]',
                mobile && 'min-w-0 flex-1 border-r-0',
              )}
            >
              {/* Compact explorer toolbar */}
              <div className="flex h-9 shrink-0 items-center gap-1 border-b border-border/50 px-2">
                <div className="bg-foreground/[0.04] focus-within:bg-foreground/[0.065] focus-within:ring-border flex h-6.5 min-w-0 flex-1 items-center gap-1.5 rounded-md px-2 ring-1 ring-transparent transition-colors">
                  <Search className="text-muted-foreground/55 size-3 shrink-0" />
                  <input
                    value={filter}
                    onChange={(e) => setFilter(e.target.value)}
                    placeholder="过滤文件…"
                    aria-label="过滤文件名"
                    className="text-foreground placeholder:text-muted-foreground/55 min-w-0 flex-1 bg-transparent text-[12px] outline-none"
                  />
                  {filter && (
                    <button
                      type="button"
                      onClick={() => setFilter('')}
                      aria-label="清除过滤"
                      className="text-muted-foreground hover:text-foreground"
                    >
                      <X className="size-3" />
                    </button>
                  )}
                </div>

                <Hint label={showHidden ? '隐藏点文件' : '显示隐藏文件'} side="bottom">
                  <button
                    type="button"
                    onClick={() => setShowHidden((v) => !v)}
                    aria-label="切换隐藏文件"
                    aria-pressed={showHidden}
                    className={cn(
                      'flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors',
                      showHidden
                        ? 'bg-foreground/[0.1] text-foreground'
                        : 'text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground',
                    )}
                  >
                    {showHidden ? <Eye className="size-3.5" /> : <EyeOff className="size-3.5" />}
                  </button>
                </Hint>

                <Hint label="新建文件" side="bottom">
                  <button
                    type="button"
                    onClick={() => actions.onNewFile(base)}
                    aria-label="新建文件"
                    disabled={!canToken}
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors disabled:opacity-40"
                  >
                    <FilePlus className="size-3.5" />
                  </button>
                </Hint>

                <Hint label="新建文件夹" side="bottom">
                  <button
                    type="button"
                    onClick={() => actions.onNewFolder(base)}
                    aria-label="新建文件夹"
                    disabled={!canToken}
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors disabled:opacity-40"
                  >
                    <FolderPlus className="size-3.5" />
                  </button>
                </Hint>

                <Hint label="上传文件" side="bottom">
                  <button
                    type="button"
                    onClick={() => fileInputRef.current?.click()}
                    aria-label="上传文件"
                    disabled={!canToken}
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors disabled:opacity-40"
                  >
                    <Upload className="size-3.5" />
                  </button>
                </Hint>

                <Hint label="刷新" side="bottom">
                  <button
                    type="button"
                    onClick={refresh}
                    aria-label="刷新"
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors"
                  >
                    <RotateCw className={cn('size-3.5', loadingRoot && 'animate-spin')} />
                  </button>
                </Hint>
                <input ref={fileInputRef} type="file" multiple hidden onChange={onPickFiles} />
              </div>

              {/* Tree viewport with drag-and-drop upload */}
              <div
                ref={leftRef}
                onDragOver={(e) => {
                  e.preventDefault()
                  if (!dragOver) setDragOver(true)
                }}
                onDragLeave={(e) => {
                  if (e.currentTarget === e.target) setDragOver(false)
                }}
                onDrop={onDrop}
                className="relative min-h-0 flex-1 overflow-hidden"
              >
                {dragOver && (
                  <div className="bg-background/85 text-foreground pointer-events-none absolute inset-2 z-10 flex flex-col items-center justify-center gap-1.5 rounded-xl border border-dashed border-[var(--brand)] text-xs font-medium backdrop-blur-xs">
                    <Upload className="size-4 text-[var(--brand)]" />
                    <span>松开上传到 {baseName(base) || base}</span>
                  </div>
                )}
                {err && <div className="text-muted-foreground p-6 text-center text-xs">{err}</div>}
                {!err && loadingRoot && (
                  <div className="text-muted-foreground flex items-center justify-center gap-1.5 p-6 text-xs">
                    <Loader2 className="size-3.5 animate-spin" />
                    <span>读取目录…</span>
                  </div>
                )}
                {!err && !loadingRoot && tree.length === 0 && (
                  <div className="text-muted-foreground p-6 text-center text-xs">空目录</div>
                )}
                {!err && !loadingRoot && tree.length > 0 && box.w > 0 && box.h > 0 && (
                  <Tree<FNode>
                    ref={treeRef}
                    data={tree}
                    idAccessor="path"
                    childrenAccessor={(d) => (d.kind === 'dir' ? (d.children ?? []) : null)}
                    openByDefault={false}
                    width={box.w}
                    height={box.h}
                    indent={14}
                    rowHeight={27}
                    padding={6}
                    searchTerm={filter}
                    disableDrag
                    disableEdit
                    disableMultiSelection
                    onToggle={onToggle}
                    onActivate={(n) => {
                      if (n.data.kind === 'dir') n.toggle()
                      else if (!n.data.broken) void openFile(n.data)
                    }}
                  >
                    {Row}
                  </Tree>
                )}
              </div>

              {/* Tree resize handle */}
              {!mobile && (
                <div
                  role="separator"
                  aria-orientation="vertical"
                  onPointerDown={startResizeTree}
                  onDoubleClick={() => setTreeWidth(248)}
                  title="拖拽调整目录栏宽度 · 双击还原"
                  className="hover:bg-[var(--brand)]/50 absolute top-0 -right-[2px] bottom-0 z-20 w-[5px] cursor-col-resize transition-colors"
                />
              )}
            </div>
          )}

          {/* Right: File Preview / Markdown Renderer / Inline Quick Editor */}
          <div className={cn('flex min-w-0 flex-1 flex-col', mobile && !sel && 'hidden')}>
            {/* Preview Header Bar */}
            <div className="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-border/50 px-2.5">
              <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden">
                {mobile ? (
                  <button
                    type="button"
                    onClick={() => {
                      setSel(null)
                      setPreview(null)
                      setImg(null)
                      setEditing(false)
                    }}
                    aria-label="返回文件树"
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground -ml-1 flex size-7 shrink-0 items-center justify-center rounded-md"
                  >
                    <ChevronLeft className="size-4" />
                  </button>
                ) : (
                  <Hint label={treeOpen ? '折叠文件树' : '展开文件树'} side="bottom">
                    <button
                      type="button"
                      onClick={() => setTreeOpen((v) => !v)}
                      aria-label={treeOpen ? '折叠文件树' : '展开文件树'}
                      className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 shrink-0 items-center justify-center rounded-md transition-colors"
                    >
                      {treeOpen ? (
                        <PanelLeftClose className="size-3.5" />
                      ) : (
                        <PanelLeftOpen className="size-3.5" />
                      )}
                    </button>
                  </Hint>
                )}

                {sel ? (
                  <div className="flex min-w-0 flex-1 items-center gap-1 overflow-hidden text-[12px]">
                    <div
                      className="flex min-w-0 items-center gap-1 truncate font-mono"
                      title={sel.path}
                    >
                      {relSegments.map((seg, idx) => {
                        const isLast = idx === relSegments.length - 1
                        return (
                          <span key={idx} className="inline-flex min-w-0 items-center gap-1">
                            {idx > 0 && <span className="text-muted-foreground/35">/</span>}
                            <span
                              className={cn(
                                'truncate',
                                isLast
                                  ? 'text-foreground font-medium'
                                  : 'text-muted-foreground/70 hidden sm:inline',
                              )}
                            >
                              {seg}
                            </span>
                          </span>
                        )
                      })}
                    </div>
                    {isDirty && (
                      <span
                        className="size-1.5 shrink-0 rounded-full bg-amber-400"
                        title="有未保存改动"
                      />
                    )}
                    <span className="text-muted-foreground/55 ml-1.5 hidden shrink-0 font-mono text-[11px] tabular-nums md:inline">
                      {fmtSize(sel.size)}
                      {isTextPreview ? ` · ${lineCount} 行` : ''}
                      {imgMeta ? ` · ${imgMeta.w}×${imgMeta.h}` : ''}
                      {sel.mtime ? ` · ${fmtAge(sel.mtime, nowSec)}` : ''}
                    </span>
                  </div>
                ) : (
                  <span className="text-muted-foreground/70 truncate font-mono text-[12px]" title={base}>
                    {base}
                  </span>
                )}
              </div>

              {/* Right actions */}
              {sel && (
                <div className="flex shrink-0 items-center gap-1">
                  {/* Markdown rendered vs source pill */}
                  {isMarkdown(sel.name) && isTextPreview && !editing && (
                    <div
                      role="group"
                      aria-label="Markdown 视图模式"
                      className="inline-flex h-6 items-center rounded-full bg-foreground/[0.055] p-[2px] ring-1 ring-foreground/[0.06]"
                    >
                      <button
                        type="button"
                        onClick={() => setMdMode('preview')}
                        className={cn(
                          'inline-flex h-5 items-center gap-1 rounded-full px-2 text-[11px] font-medium transition-colors',
                          mdMode === 'preview'
                            ? 'bg-background text-foreground shadow-2xs dark:bg-white/[0.12]'
                            : 'text-muted-foreground hover:text-foreground',
                        )}
                      >
                        <Eye className="size-3" />
                        <span>预览</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => setMdMode('source')}
                        className={cn(
                          'inline-flex h-5 items-center gap-1 rounded-full px-2 text-[11px] font-medium transition-colors',
                          mdMode === 'source'
                            ? 'bg-background text-foreground shadow-2xs dark:bg-white/[0.12]'
                            : 'text-muted-foreground hover:text-foreground',
                        )}
                      >
                        <Code2 className="size-3" />
                        <span>源码</span>
                      </button>
                    </div>
                  )}

                  {/* Image zoom controls */}
                  {imgUrl && (
                    <div className="flex items-center gap-0.5 rounded-md bg-foreground/[0.04] px-1 py-0.5 text-[11px] font-mono text-muted-foreground">
                      <button
                        type="button"
                        aria-label="缩小"
                        onClick={() =>
                          setImgZoom((z) => Math.max(25, (z === 'fit' ? 100 : z) - 25))
                        }
                        className="hover:text-foreground flex size-5 items-center justify-center rounded"
                      >
                        <ZoomOut className="size-3" />
                      </button>
                      <button
                        type="button"
                        onClick={() => setImgZoom('fit')}
                        className="hover:text-foreground px-1 text-[10.5px] tabular-nums"
                        title="适应窗口"
                      >
                        {imgZoom === 'fit' ? '适应' : `${imgZoom}%`}
                      </button>
                      <button
                        type="button"
                        aria-label="放大"
                        onClick={() =>
                          setImgZoom((z) => Math.min(300, (z === 'fit' ? 100 : z) + 25))
                        }
                        className="hover:text-foreground flex size-5 items-center justify-center rounded"
                      >
                        <ZoomIn className="size-3" />
                      </button>
                    </div>
                  )}

                  {/* Inline quick-edit / save controls */}
                  {editing ? (
                    <>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={() => void doSaveDraft()}
                        className="bg-foreground text-background hover:opacity-90 inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11.5px] font-medium transition-opacity disabled:opacity-50"
                      >
                        {saving ? (
                          <Loader2 className="size-3 animate-spin" />
                        ) : (
                          <Save className="size-3" />
                        )}
                        <span>保存</span>
                      </button>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={() => {
                          setEditing(false)
                          setDraft('')
                        }}
                        className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground inline-flex h-6 items-center rounded-md px-2 text-[11.5px] transition-colors"
                      >
                        取消
                      </button>
                    </>
                  ) : (
                    canEdit && (
                      <Hint label="编辑" shortcut="⌘S" side="bottom">
                        <button
                          type="button"
                          onClick={() => {
                            setDraft(preview?.text ?? '')
                            setEditing(true)
                          }}
                          aria-label="编辑文件"
                          className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11.5px] transition-colors"
                        >
                          <Edit3 className="size-3" />
                          <span className="hidden sm:inline">编辑</span>
                        </button>
                      </Hint>
                    )
                  )}

                  {/* Wrap toggle */}
                  {isTextPreview && !showMdPreview && !editing && (
                    <Hint label={wrapLines ? '取消自动换行' : '自动换行'} side="bottom">
                      <button
                        type="button"
                        onClick={() => setWrapLines((v) => !v)}
                        aria-label="自动换行"
                        aria-pressed={wrapLines}
                        className={cn(
                          'flex size-6.5 items-center justify-center rounded-md transition-colors',
                          wrapLines
                            ? 'bg-foreground/[0.1] text-foreground'
                            : 'text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground',
                        )}
                      >
                        <WrapText className="size-3.5" />
                      </button>
                    </Hint>
                  )}

                  {/* Copy content */}
                  {isTextPreview && !editing && (
                    <Hint label="复制内容" side="bottom">
                      <button
                        type="button"
                        onClick={() => {
                          void copyText(preview?.text ?? '').then((ok) => {
                            if (ok) {
                              setCopiedContent(true)
                              setTimeout(() => setCopiedContent(false), 1500)
                            }
                          })
                        }}
                        aria-label="复制内容"
                        className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 items-center justify-center rounded-md transition-colors"
                      >
                        {copiedContent ? (
                          <Check className="size-3.5 text-emerald-500" />
                        ) : (
                          <Copy className="size-3.5" />
                        )}
                      </button>
                    </Hint>
                  )}

                  {/* Copy path */}
                  <Hint label="复制路径" side="bottom">
                    <button
                      type="button"
                      onClick={() => onCopyPath(sel.path)}
                      aria-label="复制路径"
                      className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 items-center justify-center rounded-md transition-colors"
                    >
                      <ClipboardCopy className="size-3.5" />
                    </button>
                  </Hint>

                  {/* Download */}
                  <Hint label="下载" side="bottom">
                    <button
                      type="button"
                      onClick={() => void onDownload(sel)}
                      aria-label="下载"
                      className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground flex size-6.5 items-center justify-center rounded-md transition-colors"
                    >
                      <Download className="size-3.5" />
                    </button>
                  </Hint>
                </div>
              )}
            </div>

            {/* Preview Body */}
            {!sel ? (
              <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-4 p-8 text-center">
                <div className="bg-foreground/[0.04] text-muted-foreground/75 flex size-12 items-center justify-center rounded-2xl border border-border/60">
                  <FolderOpen className="size-5" />
                </div>
                <div className="flex flex-col gap-1">
                  <div className="text-foreground/90 text-[14px] font-medium">
                    {baseName(base) || base}
                  </div>
                  <div className="text-muted-foreground text-[12px]">
                    {rootStats.dirs} 个文件夹 · {rootStats.files} 个文件 · 选择文件以预览或在线编辑
                  </div>
                </div>
                <div className="flex flex-wrap items-center justify-center gap-2">
                  {canToken && (
                    <>
                      <button
                        type="button"
                        onClick={() => actions.onNewFile(base)}
                        className="bg-foreground/[0.05] hover:bg-foreground/[0.09] text-foreground border-border/60 inline-flex h-8 items-center gap-1.5 rounded-lg border px-3 text-xs font-medium transition-colors"
                      >
                        <FilePlus className="size-3.5" />
                        <span>新建文件</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => fileInputRef.current?.click()}
                        className="bg-foreground/[0.05] hover:bg-foreground/[0.09] text-foreground border-border/60 inline-flex h-8 items-center gap-1.5 rounded-lg border px-3 text-xs font-medium transition-colors"
                      >
                        <Upload className="size-3.5" />
                        <span>上传文件</span>
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    onClick={() => setShowHidden((v) => !v)}
                    className="text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground border-border/50 inline-flex h-8 items-center gap-1.5 rounded-lg border px-3 text-xs transition-colors"
                  >
                    {showHidden ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
                    <span>{showHidden ? '隐藏点文件' : '显示隐藏文件'}</span>
                  </button>
                </div>
              </div>
            ) : (
              <div className="relative min-h-0 flex-1 overflow-hidden select-text">
                {previewing && (
                  <div className="text-muted-foreground absolute inset-0 flex items-center justify-center gap-1.5 text-xs">
                    <Loader2 className="size-4 animate-spin" />
                    <span>读取中…</span>
                  </div>
                )}

                {preview && !preview.ok && (
                  <div className="flex h-full items-center justify-center p-6 text-center">
                    <div className="text-muted-foreground text-xs">无法读取：{preview.error}</div>
                  </div>
                )}

                {preview?.ok && imgUrl && (
                  <div
                    className="flex h-full items-center justify-center overflow-auto p-6"
                    style={{
                      backgroundImage:
                        'radial-gradient(circle, color-mix(in srgb, currentColor 9%, transparent) 1px, transparent 1px)',
                      backgroundSize: '16px 16px',
                    }}
                  >
                    <img
                      src={imgUrl}
                      alt={sel.name}
                      onLoad={(e) =>
                        setImgMeta({
                          w: e.currentTarget.naturalWidth,
                          h: e.currentTarget.naturalHeight,
                        })
                      }
                      style={
                        imgZoom === 'fit'
                          ? undefined
                          : { width: `${imgZoom}%`, maxWidth: 'none', maxHeight: 'none' }
                      }
                      className={cn(
                        'rounded-lg shadow-sm',
                        imgZoom === 'fit' && 'max-h-full max-w-full object-contain',
                      )}
                    />
                  </div>
                )}

                {preview?.ok && !imgUrl && preview.binary && (
                  <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
                    <div className="bg-foreground/[0.04] text-muted-foreground flex size-11 items-center justify-center rounded-xl border border-border/60">
                      <FileIcon className="size-5" />
                    </div>
                    <div className="text-muted-foreground text-xs">
                      二进制文件（{fmtSize(preview.size)}），不支持文本预览
                    </div>
                    <Button size="sm" variant="outline" onClick={() => void onDownload(sel)}>
                      <Download className="mr-1.5 size-3.5" /> 下载文件
                    </Button>
                  </div>
                )}

                {isTextPreview && editing && (
                  <textarea
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                        e.preventDefault()
                        void doSaveDraft()
                      } else if (e.key === 'Tab') {
                        e.preventDefault()
                        const el = e.currentTarget
                        const start = el.selectionStart
                        const end = el.selectionEnd
                        const next = draft.slice(0, start) + '  ' + draft.slice(end)
                        setDraft(next)
                        requestAnimationFrame(() => {
                          el.selectionStart = el.selectionEnd = start + 2
                        })
                      }
                    }}
                    spellCheck={false}
                    autoFocus
                    className="bg-chat-canvas text-foreground h-full w-full resize-none p-4 font-mono text-[12.5px] leading-[1.65] outline-none"
                  />
                )}

                {isTextPreview && !editing && showMdPreview && (
                  <div className="h-full overflow-y-auto px-6 py-5">
                    <div className="mx-auto max-w-[780px]">
                      <MarkdownMessage content={preview?.text ?? ''} />
                    </div>
                  </div>
                )}

                {isTextPreview && !editing && !showMdPreview && (
                  <div className="flex h-full flex-col">
                    {preview?.truncated && (
                      <div className="border-b border-border/50 bg-foreground/[0.03] text-muted-foreground flex shrink-0 items-center justify-between px-3 py-1.5 text-[11.5px]">
                        <span>文件较大，仅展示前段内容</span>
                        <button
                          type="button"
                          className="text-[var(--brand)] font-medium hover:underline"
                          onClick={() => void openFile(sel, true)}
                        >
                          查看末尾 2000 行
                        </button>
                      </div>
                    )}
                    <div className="min-h-0 flex-1 overflow-auto">
                      <div
                        className={cn(
                          'flex font-mono text-[12.5px] leading-[1.65]',
                          !wrapLines && 'min-w-max',
                        )}
                      >
                        <pre className="text-muted-foreground/40 border-border/45 shrink-0 select-none border-r px-3 py-3 text-right tabular-nums">
                          {Array.from({ length: lineCount }, (_, i) => i + 1).join('\n')}
                        </pre>
                        {highlighted !== null ? (
                          <pre
                            className={cn(
                              'hljs text-foreground/92 flex-1 bg-transparent px-4 py-3',
                              CODE_SYNTAX_CLASSES,
                              wrapLines ? '!whitespace-pre-wrap break-words' : '!whitespace-pre',
                            )}
                          >
                            <code dangerouslySetInnerHTML={{ __html: highlighted }} />
                          </pre>
                        ) : (
                          <pre
                            className={cn(
                              'text-foreground/92 flex-1 px-4 py-3',
                              wrapLines ? 'whitespace-pre-wrap break-words' : 'whitespace-pre',
                            )}
                          >
                            {preview?.text}
                          </pre>
                        )}
                      </div>
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Rename Dialog */}
      <Dialog open={!!renameFor} onOpenChange={(v) => !v && setRenameFor(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>重命名</DialogTitle>
            <DialogDescription className="line-clamp-2 break-all font-mono text-[11px]" title={renameFor?.path}>
              {renameFor?.path}
            </DialogDescription>
          </DialogHeader>
          <Input
            value={renameVal}
            onChange={(e) => setRenameVal(e.target.value)}
            autoFocus
            onKeyDown={(e) => e.key === 'Enter' && void doRename()}
          />
          <DialogFooter>
            <Button variant="ghost" onClick={() => setRenameFor(null)}>
              取消
            </Button>
            <Button onClick={() => void doRename()} disabled={busy}>
              重命名
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* New Folder Dialog */}
      <Dialog open={newFolderIn !== null} onOpenChange={(v) => !v && setNewFolderIn(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>新建文件夹</DialogTitle>
            <DialogDescription className="line-clamp-2 break-all font-mono text-[11px]" title={newFolderIn || undefined}>
              在 {newFolderIn} 下
            </DialogDescription>
          </DialogHeader>
          <Input
            value={newFolderVal}
            onChange={(e) => setNewFolderVal(e.target.value)}
            placeholder="文件夹名"
            autoFocus
            onKeyDown={(e) => e.key === 'Enter' && void doNewFolder()}
          />
          <DialogFooter>
            <Button variant="ghost" onClick={() => setNewFolderIn(null)}>
              取消
            </Button>
            <Button onClick={() => void doNewFolder()} disabled={busy}>
              新建
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* New File Dialog */}
      <Dialog open={newFileIn !== null} onOpenChange={(v) => !v && setNewFileIn(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>新建文件</DialogTitle>
            <DialogDescription className="line-clamp-2 break-all font-mono text-[11px]" title={newFileIn || undefined}>
              在 {newFileIn} 下
            </DialogDescription>
          </DialogHeader>
          <Input
            value={newFileVal}
            onChange={(e) => setNewFileVal(e.target.value)}
            placeholder="例如 notes.md 或 script.py"
            autoFocus
            onKeyDown={(e) => e.key === 'Enter' && void doNewFile()}
          />
          <DialogFooter>
            <Button variant="ghost" onClick={() => setNewFileIn(null)}>
              取消
            </Button>
            <Button onClick={() => void doNewFile()} disabled={busy}>
              新建并编辑
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Delete Confirm Dialog */}
      <Dialog open={!!delFor} onOpenChange={(v) => !v && setDelFor(null)}>
        <DialogContent className="sm:max-w-[420px]">
          <DialogHeader>
            <DialogTitle>删除{delFor?.kind === 'dir' ? '文件夹' : '文件'}？</DialogTitle>
            <DialogDescription className="line-clamp-2 break-all font-mono text-[11px]" title={delFor?.path}>
              {delFor?.path}
            </DialogDescription>
          </DialogHeader>
          <div className="bg-destructive/10 text-destructive rounded-xl px-3.5 py-2.5 text-xs break-words">
            硬删除，不进回收站，无法恢复。
            {delFor?.kind === 'dir' &&
              (delCount === null
                ? ' 正在统计…'
                : delCount > 0
                  ? ` 这个文件夹含 ${delCount} 项，会一并删除。`
                  : ' 空文件夹。')}
          </div>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setDelFor(null)}>
              取消
            </Button>
            <Button variant="destructive" onClick={() => void doDelete()} disabled={busy}>
              确认删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </RowCtx.Provider>
  )
}

function Row({ node, style }: NodeRendererProps<FNode>) {
  const d = node.data
  const dir = d.kind === 'dir'
  const actions = useContext(RowCtx)
  const fresh = !dir && !!d.mtime && actions != null && actions.nowSec - d.mtime < 300
  const rel = actions ? relativeTo(d.path, actions.base) : d.name

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          style={style}
          title={d.path + (d.target ? ' → ' + d.target : '')}
          className={cn(
            'flex h-[27px] w-full min-w-0 cursor-pointer items-center gap-1.5 overflow-hidden rounded-[6px] pr-2 text-[12.5px] transition-colors',
            node.isSelected
              ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
              : 'text-foreground/80 hover:bg-[var(--onyx-selected)]/60 hover:text-foreground',
            d.broken && 'text-muted-foreground line-through',
          )}
        >
          <span className="text-muted-foreground/60 flex size-3.5 shrink-0 items-center justify-center">
            {dir &&
              (node.isOpen ? (
                <ChevronDown className="size-3" />
              ) : (
                <ChevronRight className="size-3" />
              ))}
          </span>
          <NodeTypeIcon node={d} open={node.isOpen} />
          <span className="min-w-0 flex-1 truncate pr-1">{d.name}</span>
          {fresh && (
            <span
              className="size-1.5 shrink-0 rounded-full"
              style={{ background: 'var(--brand)' }}
              title="刚刚修改"
            />
          )}
          {!dir && (
            <span className="text-muted-foreground/55 shrink-0 font-mono text-[10.5px] tabular-nums">
              {fmtSize(d.size)}
            </span>
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="w-44">
        {dir && (
          <>
            <ContextMenuItem onSelect={() => actions?.onNewFile(d.path)}>
              <FilePlus className="size-3.5" /> 新建文件
            </ContextMenuItem>
            <ContextMenuItem onSelect={() => actions?.onNewFolder(d.path)}>
              <FolderPlus className="size-3.5" /> 新建子文件夹
            </ContextMenuItem>
            <ContextMenuSeparator />
          </>
        )}
        <ContextMenuItem onSelect={() => actions?.onCopyPath(rel, '已复制相对路径')}>
          <Copy className="size-3.5" /> 复制相对路径
        </ContextMenuItem>
        <ContextMenuItem onSelect={() => actions?.onCopyPath(d.path, '已复制绝对路径')}>
          <ClipboardCopy className="size-3.5" /> 复制绝对路径
        </ContextMenuItem>
        {!dir && !d.broken && (
          <ContextMenuItem onSelect={() => actions?.onDownload(d)}>
            <Download className="size-3.5" /> 下载
          </ContextMenuItem>
        )}
        <ContextMenuSeparator />
        <ContextMenuItem onSelect={() => actions?.onRename(d)}>
          <Pencil className="size-3.5" /> 重命名
        </ContextMenuItem>
        <ContextMenuItem variant="destructive" onSelect={() => actions?.onDelete(d)}>
          <Trash2 className="size-3.5" /> 删除
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  )
}
