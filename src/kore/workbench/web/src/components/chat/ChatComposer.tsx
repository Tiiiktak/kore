import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
} from 'react'
import {
  Archive,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  ClipboardList,
  File as FileIcon,
  Folder,
  Image as ImageIcon,
  ImagePlus,
  ListPlus,
  Loader2,
  Lock,
  MessageSquareQuote,
  Minimize2,
  Paperclip,
  PencilLine,
  Plus,
  RotateCcw,
  SendHorizontal,
  Shield,
  ShieldAlert,
  Sparkles,
  Square,
  Terminal,
  Trash2,
  X,
  Zap,
} from 'lucide-react'
import { toast } from 'sonner'
import { useVisualViewport } from '@/hooks/useVisualViewport'
import { isCoarseTouchDevice } from '@/lib/term/mobile-display'
import { apiGet, kFsSearch, kFsWrite, TOKEN, type FsSearchItem } from '@/lib/api'
import type {
  InteractionMode,
  ProviderCapabilities,
  RuntimeMode,
} from '@/lib/contracts.generated'
import type {
  BackgroundTaskEvent,
  ChatAttachmentPayload,
  ChatModelInfo,
  ChatPromptScreen,
  QueuedMessageItem,
  SubagentSummary,
  TaskListEvent,
} from '@/lib/chat/events'
import {
  clearComposerContexts,
  pushDraftStash,
  recordPromptHistory,
  removeComposerContext,
  removeDraftStash,
  restoreDraftStash,
  useComposerBridge,
  type ComposerContextChip,
} from '@/lib/chat/composer-bridge'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import { Hint } from '@/components/Hint'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { useProviderCapabilities } from '@/lib/runtime/client-runtime'
import { TaskListCard } from './TaskListCard'
import { SubagentDock } from './SubagentDock'
import { QueuedRunsDock } from './QueuedRunsDock'

const FALLBACK_SLASH_COMMANDS: Array<{ cmd: string; desc: string; instant?: boolean }> = [
  { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
  { cmd: '/clear', desc: '清空对话上下文', instant: true },
  { cmd: '/status', desc: '查看会话与模型状态', instant: true },
  { cmd: '/model', desc: '查看或切换当前模型', instant: false },
  { cmd: '/help', desc: '查看可用斜杠命令', instant: true },
]

interface PendingAttachment {
  id: string
  name: string
  size: number
  mimeType: string
  isImage: boolean
  previewUrl?: string
  remotePath?: string
  uploading: boolean
  error?: string
}

const RUNTIME_MODE_META: Record<RuntimeMode, { label: string; desc: string }> = {
  'approval-required': {
    label: '需审批',
    desc: '执行命令与修改文件前逐项确认',
  },
  'auto-accept-edits': {
    label: '自动编辑',
    desc: '自动批准文件编辑，命令执行仍需确认',
  },
  auto: {
    label: '自动',
    desc: '常规工作区操作自动执行，异常时暂停确认',
  },
  'full-access': {
    label: '完全访问',
    desc: '跳过审批与沙箱限制，直接执行所有操作',
  },
}

const EFFORT_LABELS: Record<string, string> = {
  minimal: '极简',
  low: '低',
  medium: '中',
  high: '高',
  xhigh: '极高',
  max: '最高',
}

const SERVICE_TIER_LABELS: Record<string, string> = {
  fast: 'Fast',
  flex: 'Flex',
}

interface FsListEntry {
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
  size: number
}

const UPLOAD_CHUNK = 49152
const MAX_TEXTAREA_HEIGHT = 260

function base64FromBytes(u8: Uint8Array): string {
  let s = ''
  const CH = 0x8000
  for (let i = 0; i < u8.length; i += CH) {
    s += String.fromCharCode(...u8.subarray(i, Math.min(i + CH, u8.length)))
  }
  return btoa(s)
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / (1024 * 1024)).toFixed(1)} MB`
}

function sanitizeUploadName(raw: string): string {
  const cleaned = raw.replace(/[^a-zA-Z0-9._\-\u4e00-\u9fa5]/g, '_').replace(/_+/g, '_')
  return cleaned.slice(0, 80) || 'file'
}

function fmtPermissionMode(raw?: string): string {
  if (!raw) return ''
  const low = raw.toLowerCase().replace(/_/g, '-')
  if (low === 'plan') return '规划模式'
  if (low === 'approval-required' || low === 'default' || low === 'suggest') return '需审批'
  if (low === 'auto-accept-edits' || low === 'acceptedits' || low === 'auto-edit') return '自动编辑'
  if (low === 'auto') return '自动'
  if (low === 'full-access' || low === 'bypasspermissions' || low === 'yolo' || low === 'full-auto') {
    return '完全访问'
  }
  return raw
}

/** Razor-sharp slash-command glyph matching Kore Soft Onyx stroke weight */
function SlashCommandSvg({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 16 16" fill="none" className={className} aria-hidden="true">
      <rect
        x="2"
        y="2"
        width="12"
        height="12"
        rx="3.25"
        stroke="currentColor"
        strokeWidth="1.25"
        strokeOpacity="0.82"
      />
      <path
        d="M9.75 4.75L6.25 11.25"
        stroke="currentColor"
        strokeWidth="1.45"
        strokeLinecap="round"
      />
    </svg>
  )
}

export interface ChatComposerProps {
  sessionKey?: string
  nodeIp?: string
  cwd?: string
  draft: string
  onDraftChange: (text: string) => void
  onSend: (text: string, attachments?: ChatAttachmentPayload[]) => void
  onEnqueue?: (text: string) => void
  onSteer?: (text: string) => void
  onCancel?: () => void
  onSwitchToTerminal?: () => void
  writable: boolean
  busy: boolean
  waiting?: boolean
  sending: boolean
  cancelling?: boolean
  placeholder?: string
  className?: string
  // Compose-time context metadata (model & execution mode)
  provider?: string
  runtime?: string
  providerCaps?: ProviderCapabilities
  providerLabel?: string
  model?: string
  effort?: string
  serviceTier?: string
  permissionMode?: string
  runtimeMode?: RuntimeMode | ''
  interactionMode?: InteractionMode
  availableModels?: ChatModelInfo[]
  availableModes?: string[]
  onSetRuntimeMode?: (mode: RuntimeMode) => void | Promise<unknown>
  onSetInteractionMode?: (mode: InteractionMode) => void | Promise<unknown>
  onSetModel?: (opts: { model?: string; effort?: string; service_tier?: string }) => void | Promise<unknown>
  onCompact?: (instructions?: string) => void | Promise<unknown>
  compacting?: boolean
  // Server-persisted follow-up queue
  queuedItems?: QueuedMessageItem[]
  queueBusyId?: string | null
  onSteerQueuedItem?: (itemId: string) => void
  onEditQueuedItem?: (itemId: string, text: string) => void
  onMoveQueuedItem?: (itemId: string, dir: 'up' | 'down') => void
  onDeleteQueuedItem?: (itemId: string) => void
  onClearQueue?: () => void
  // Docked runtime strips
  subagents?: SubagentSummary[]
  activeBackgroundTasks?: BackgroundTaskEvent[]
  latestTaskList?: TaskListEvent | null
  onOpenSubagent?: (agentId: string) => void
  // Docked promptScreen (tmux interactive options)
  promptScreen?: ChatPromptScreen | null
  promptSubmitting?: boolean
  onPromptOption?: (decision: string, optionId: string) => void
  // Docked terminalDraft (unsent tmux input)
  terminalDraft?: string
  draftActionBusy?: 'send' | 'pull' | 'clear' | null
  onSendTerminalDraft?: () => void
  onPullTerminalDraft?: () => void
  onClearTerminalDraft?: () => void
}

export function ChatComposer({
  sessionKey = '',
  nodeIp = '',
  cwd = '',
  draft,
  onDraftChange,
  onSend,
  onEnqueue,
  onSteer,
  onCancel,
  onSwitchToTerminal,
  writable,
  busy,
  waiting = false,
  sending,
  cancelling = false,
  placeholder,
  className,
  provider = '',
  runtime = '',
  providerCaps: propProviderCaps,
  providerLabel,
  model,
  effort = '',
  serviceTier = '',
  permissionMode,
  runtimeMode = '',
  interactionMode = 'default',
  availableModels = [],
  onSetRuntimeMode,
  onSetInteractionMode,
  onSetModel,
  onCompact,
  compacting = false,
  queuedItems = [],
  queueBusyId = null,
  onSteerQueuedItem,
  onEditQueuedItem,
  onMoveQueuedItem,
  onDeleteQueuedItem,
  onClearQueue,
  subagents = [],
  activeBackgroundTasks = [],
  latestTaskList = null,
  onOpenSubagent,
  promptScreen,
  promptSubmitting = false,
  onPromptOption,
  terminalDraft,
  draftActionBusy = null,
  onSendTerminalDraft,
  onPullTerminalDraft,
  onClearTerminalDraft,
}: ChatComposerProps) {
  const taRef = useRef<HTMLTextAreaElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const composingRef = useRef(false)
  const { keyboardOpen: mobileKbOpen } = useVisualViewport()
  const [isTouchMobile, setIsTouchMobile] = useState<boolean>(() => isCoarseTouchDevice())
  useEffect(() => {
    try {
      const mq = window.matchMedia('(pointer: coarse)')
      const sync = () => setIsTouchMobile(isCoarseTouchDevice())
      mq.addEventListener('change', sync)
      return () => mq.removeEventListener('change', sync)
    } catch {
      return undefined
    }
  }, [])
  const [slashPopoverOpen, setSlashPopoverOpen] = useState(false)
  const [slashIndex, setSlashIndex] = useState(0)
  const [modelPopoverOpen, setModelPopoverOpen] = useState(false)
  const [customModelInput, setCustomModelInput] = useState('')
  const [modePopoverOpen, setModePopoverOpen] = useState(false)

  // Composer 2.0: cross-pane context chips (quote / terminal), draft stash, prompt history
  const bridgeKey = sessionKey || `${nodeIp}/${cwd}`
  const { chips: contextChips, focusSeq, stash, history } = useComposerBridge(bridgeKey)
  const [stashPopoverOpen, setStashPopoverOpen] = useState(false)
  const [historyIdx, setHistoryIdx] = useState(-1)
  const savedBeforeHistoryRef = useRef('')

  // Inline `@` workspace file mention autocomplete state
  const [cursorPos, setCursorPos] = useState(0)
  const [atItems, setAtItems] = useState<FsSearchItem[]>([])
  const [atLoading, setAtLoading] = useState(false)
  const [atIndex, setAtIndex] = useState(0)
  const [atDismissedStart, setAtDismissedStart] = useState<number | null>(null)

  // Focus textarea when a quote or terminal selection is pushed from another pane
  const lastFocusSeqRef = useRef(focusSeq)
  useEffect(() => {
    if (focusSeq > lastFocusSeqRef.current) {
      lastFocusSeqRef.current = focusSeq
      requestAnimationFrame(() => {
        const el = taRef.current
        if (el) {
          el.focus()
          el.setSelectionRange(el.value.length, el.value.length)
        }
      })
    }
  }, [focusSeq])

  // Attachments (images / media / local files uploaded to <cwd>/.kore-uploads/)
  const [attachments, setAttachments] = useState<PendingAttachment[]>([])
  const attachmentsRef = useRef<PendingAttachment[]>(attachments)
  useEffect(() => {
    attachmentsRef.current = attachments
  }, [attachments])
  const [dragActive, setDragActive] = useState(false)

  // Unified `+` Add Context popover (local upload + `@` project file mention)
  const [addMenuOpen, setAddMenuOpen] = useState(false)
  const [filePickerDir, setFilePickerDir] = useState('')
  const [filePickerQuery, setFilePickerQuery] = useState('')
  const [filePickerEntries, setFilePickerEntries] = useState<FsListEntry[]>([])
  const [filePickerLoading, setFilePickerLoading] = useState(false)

  const fallbackCaps = useProviderCapabilities(provider)
  const providerCaps = propProviderCaps ?? fallbackCaps
  const slashCommands = useMemo(
    () => (providerCaps.slash_commands.length > 0 ? providerCaps.slash_commands : FALLBACK_SLASH_COMMANDS),
    [providerCaps.slash_commands],
  )

  const modelChoices = useMemo<ChatModelInfo[]>(() => {
    const seen = new Set<string>()
    const out: ChatModelInfo[] = []
    const push = (item: ChatModelInfo) => {
      const id = item.id.trim()
      if (!id || seen.has(id)) return
      seen.add(id)
      out.push({ ...item, id })
    }
    if (model) push({ id: model, label: model })
    for (const m of availableModels) push(m)
    for (const id of providerCaps.default_models || []) push({ id, label: id })
    return out
  }, [model, availableModels, providerCaps.default_models])

  // P2-3: Revoke latest attachment blob URLs on unmount via ref (avoid stale empty closure)
  useEffect(() => {
    return () => {
      for (const a of attachmentsRef.current) {
        if (a.previewUrl) URL.revokeObjectURL(a.previewUrl)
      }
    }
  }, [])

  const hasProjectCwd = Boolean(nodeIp && cwd && cwd.startsWith('/'))
  const canAttach = Boolean(writable && TOKEN && hasProjectCwd)

  const uploadAttachedFiles = useCallback(
    async (files: File[]) => {
      if (!files.length) return
      if (!canAttach) {
        toast.error('当前会话缺少工作目录或写权限，暂无法上传附件')
        return
      }
      const cleanCwd = cwd.replace(/\/+$/, '')
      const uploadDir = `${cleanCwd}/.kore-uploads`
      try {
        await kFsWrite('mkdir', { node_ip: nodeIp, path: uploadDir })
      } catch {
        /* directory may already exist */
      }

      for (const file of files) {
        const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`
        const isImg =
          file.type.startsWith('image/') ||
          /\.(png|jpe?g|gif|webp|svg|bmp|avif)$/i.test(file.name)
        const previewUrl = isImg ? URL.createObjectURL(file) : undefined
        const safeName = `${Date.now().toString(36)}-${sanitizeUploadName(
          file.name || (isImg ? 'pasted.png' : 'attachment'),
        )}`
        const remotePath = `${uploadDir}/${safeName}`

        setAttachments((prev) => [
          ...prev,
          {
            id,
            name: file.name || safeName,
            size: file.size,
            mimeType: file.type || (isImg ? 'image/png' : 'application/octet-stream'),
            isImage: isImg,
            previewUrl,
            uploading: true,
          },
        ])

        try {
          const buf = new Uint8Array(await file.arrayBuffer())
          if (buf.length === 0) {
            await kFsWrite('upload', { node_ip: nodeIp, path: remotePath, data_b64: '', append: false })
          } else {
            let off = 0
            let first = true
            while (off < buf.length) {
              const slice = buf.subarray(off, Math.min(off + UPLOAD_CHUNK, buf.length))
              await kFsWrite('upload', {
                node_ip: nodeIp,
                path: remotePath,
                data_b64: base64FromBytes(slice),
                append: !first,
              })
              off += slice.length
              first = false
            }
          }
          setAttachments((prev) =>
            prev.map((a) => (a.id === id ? { ...a, remotePath, uploading: false } : a)),
          )
        } catch (err) {
          const msg = (err as Error).message || '上传失败'
          setAttachments((prev) =>
            prev.map((a) => (a.id === id ? { ...a, uploading: false, error: msg } : a)),
          )
          toast.error('附件上传失败', { description: `${file.name}: ${msg}` })
        }
      }
    },
    [canAttach, cwd, nodeIp],
  )

  const removeAttachment = (id: string) => {
    setAttachments((prev) => {
      const target = prev.find((a) => a.id === id)
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl)
      return prev.filter((a) => a.id !== id)
    })
  }

  const loadPickerDir = useCallback(
    async (dirPath: string) => {
      if (!nodeIp || !dirPath) return
      setFilePickerLoading(true)
      try {
        const res = await apiGet<{ ok: boolean; entries?: FsListEntry[] }>(
          `/api/v2/fs/list?node_ip=${encodeURIComponent(nodeIp)}&path=${encodeURIComponent(dirPath)}`,
        )
        setFilePickerEntries(res.ok && Array.isArray(res.entries) ? res.entries : [])
      } catch {
        setFilePickerEntries([])
      } finally {
        setFilePickerLoading(false)
      }
    },
    [nodeIp],
  )

  useEffect(() => {
    if (!addMenuOpen || !hasProjectCwd) return
    const dir = filePickerDir || cwd
    if (!filePickerDir) setFilePickerDir(cwd)
    void loadPickerDir(dir)
  }, [addMenuOpen, filePickerDir, cwd, hasProjectCwd, loadPickerDir])

  const insertFileMention = (fullPath: string) => {
    const cleanCwd = cwd.replace(/\/+$/, '')
    const rel =
      cleanCwd && fullPath.startsWith(cleanCwd + '/')
        ? fullPath.slice(cleanCwd.length + 1)
        : fullPath
    const prefixSpace = draft.length > 0 && !/\s$/.test(draft) ? ' ' : ''
    const next = `${draft}${prefixSpace}@${rel} `
    onDraftChange(next)
    setAddMenuOpen(false)
    setFilePickerQuery('')
    requestAnimationFrame(() => {
      const el = taRef.current
      if (el) {
        el.focus()
        el.setSelectionRange(next.length, next.length)
      }
    })
  }

  const filteredPickerEntries = useMemo(() => {
    const q = filePickerQuery.trim().toLowerCase()
    if (!q) return filePickerEntries
    return filePickerEntries.filter((e) => e.name.toLowerCase().includes(q))
  }, [filePickerEntries, filePickerQuery])

  const handlePaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const items = Array.from(e.clipboardData?.items || [])
    const files: File[] = []
    for (const item of items) {
      if (item.kind === 'file') {
        const f = item.getAsFile()
        if (f) files.push(f)
      }
    }
    if (files.length > 0) {
      e.preventDefault()
      void uploadAttachedFiles(files)
    }
  }

  const handleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!canAttach) return
    if (Array.from(e.dataTransfer.types || []).includes('Files')) {
      e.preventDefault()
      if (!dragActive) setDragActive(true)
    }
  }

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    if (!canAttach) return
    const files = Array.from(e.dataTransfer.files || [])
    if (files.length > 0) {
      e.preventDefault()
      setDragActive(false)
      void uploadAttachedFiles(files)
    } else {
      setDragActive(false)
    }
  }

  useEffect(() => {
    const el = taRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(MAX_TEXTAREA_HEIGHT, Math.max(44, el.scrollHeight))}px`
  }, [draft])

  // Inline `@` workspace file mention detection at current cursor position
  const activeAtMention = useMemo(() => {
    if (!writable || !hasProjectCwd) return null
    const pos = Math.min(cursorPos, draft.length)
    const before = draft.slice(0, pos)
    const m = before.match(/(?:^|\s)@([^\s@]{0,80})$/)
    if (!m) return null
    const atStart = pos - m[1].length - 1
    if (atDismissedStart === atStart) return null
    return { start: atStart, end: pos, query: m[1] }
  }, [writable, hasProjectCwd, cursorPos, draft, atDismissedStart])

  const atQuery = activeAtMention ? activeAtMention.query : null

  useEffect(() => {
    if (atQuery === null || !nodeIp || !cwd) {
      setAtItems([])
      setAtLoading(false)
      return
    }
    let alive = true
    setAtLoading(true)
    const timer = setTimeout(() => {
      void kFsSearch(nodeIp, cwd, atQuery, 20)
        .then((res) => {
          if (!alive) return
          setAtItems(res.ok && Array.isArray(res.items) ? res.items : [])
          setAtIndex(0)
        })
        .catch(() => {
          if (alive) setAtItems([])
        })
        .finally(() => {
          if (alive) setAtLoading(false)
        })
    }, 110)
    return () => {
      alive = false
      clearTimeout(timer)
    }
  }, [atQuery, nodeIp, cwd])

  const inlineAtOpen = Boolean(activeAtMention && (atLoading || atItems.length > 0))
  const clampedAtIdx = atItems.length > 0 ? Math.min(atIndex, atItems.length - 1) : 0

  const applyAtMention = (item: FsSearchItem) => {
    if (!activeAtMention) return
    const suffix = item.kind === 'dir' ? '/' : ' '
    const replacement = `@${item.rel}${suffix}`
    const next = draft.slice(0, activeAtMention.start) + replacement + draft.slice(activeAtMention.end)
    const nextPos = activeAtMention.start + replacement.length
    onDraftChange(next)
    setCursorPos(nextPos)
    setAtIndex(0)
    if (item.kind !== 'dir') {
      setAtItems([])
    }
    requestAnimationFrame(() => {
      const el = taRef.current
      if (el) {
        el.focus()
        el.setSelectionRange(nextPos, nextPos)
      }
    })
  }

  // Inline slash completion when typing `/` at start of draft (single token, no newline)
  const inlineSlashQuery = useMemo(() => {
    if (!draft.startsWith('/') || draft.includes('\n') || draft.includes(' ')) return null
    return draft.toLowerCase()
  }, [draft])

  const filteredSlashCommands = useMemo(() => {
    if (!inlineSlashQuery) return slashCommands
    return slashCommands.filter((c) => c.cmd.startsWith(inlineSlashQuery))
  }, [inlineSlashQuery, slashCommands])

  const inlineSlashOpen =
    writable && inlineSlashQuery !== null && filteredSlashCommands.length > 0

  const clampedSlashIdx =
    filteredSlashCommands.length > 0 ? Math.min(slashIndex, filteredSlashCommands.length - 1) : 0

  const applySlashCommand = (cmd: string, runImmediately = false) => {
    setSlashPopoverOpen(false)
    setSlashIndex(0)
    if (cmd === '/compact' && runImmediately && providerCaps.supports_compact && onCompact && writable) {
      void onCompact()
      return
    }
    if (runImmediately && writable && !sending) {
      onSend(cmd)
      return
    }
    onDraftChange(cmd + (cmd === '/model' ? ' ' : ''))
    requestAnimationFrame(() => {
      const el = taRef.current
      if (el) {
        el.focus()
        el.setSelectionRange(el.value.length, el.value.length)
      }
    })
  }

  const readyAttachments = attachments.filter((a) => !a.uploading && !a.error && a.remotePath)
  const uploadingAny = attachments.some((a) => a.uploading)

  const formatContextChipsPrefix = (chips: ComposerContextChip[]): string => {
    if (chips.length === 0) return ''
    return chips
      .map((chip) => {
        if (chip.kind === 'terminal') {
          const header = chip.source ? `[终端选区 · ${chip.source}]` : `[${chip.label}]`
          return `${header}\n\`\`\`\n${chip.text}\n\`\`\``
        }
        const quoted = chip.text
          .split('\n')
          .map((line) => `> ${line}`)
          .join('\n')
        return `[引用回复]\n${quoted}`
      })
      .join('\n\n')
  }

  const buildSubmissionPayload = (
    forStructuredSend: boolean,
  ): { text: string; attachments: ChatAttachmentPayload[] } | null => {
    const trimmed = draft.trim()
    if (
      (!trimmed && readyAttachments.length === 0 && contextChips.length === 0) ||
      !writable ||
      sending ||
      uploadingAny
    ) {
      return null
    }
    setSlashPopoverOpen(false)
    setAtItems([])
    setHistoryIdx(-1)
    const parts: string[] = []
    const ctxPrefix = formatContextChipsPrefix(contextChips)
    if (ctxPrefix) parts.push(ctxPrefix)

    const structuredAttachments: ChatAttachmentPayload[] = readyAttachments
      .filter((a) => Boolean(a.remotePath))
      .map((a) => ({
        type: a.isImage ? 'image' : 'file',
        path: a.remotePath!,
        name: a.name,
        mime_type: a.mimeType,
        size: a.size,
      }))

    if (readyAttachments.length > 0) {
      const useStructuredOnly =
        forStructuredSend && providerCaps.supports_attachments && runtime === 'structured'
      if (!useStructuredOnly) {
        const refs = readyAttachments
          .map((a) => (a.isImage ? `[图片附件: ${a.remotePath}]` : `[文件附件: ${a.remotePath}]`))
          .join('\n')
        parts.push(trimmed || ctxPrefix ? refs : `请查看以下附件：\n${refs}`)
      }
      for (const a of attachments) {
        if (a.previewUrl) URL.revokeObjectURL(a.previewUrl)
      }
      setAttachments([])
    }
    if (trimmed) parts.push(trimmed)
    if (contextChips.length > 0) clearComposerContexts(bridgeKey)
    if (trimmed) recordPromptHistory(bridgeKey, trimmed)
    return {
      text: parts.join('\n\n'),
      attachments: structuredAttachments,
    }
  }

  const submit = (mode: 'auto' | 'steer' = 'auto') => {
    const trimmed = draft.trim()
    if (
      mode === 'auto' &&
      !busy &&
      readyAttachments.length === 0 &&
      contextChips.length === 0 &&
      providerCaps.supports_compact &&
      onCompact &&
      /^\/compact(?:\s+(.*))?$/i.test(trimmed)
    ) {
      const m = trimmed.match(/^\/compact(?:\s+(.*))?$/i)
      onDraftChange('')
      void onCompact(m?.[1]?.trim() || undefined)
      return
    }
    const willSendDirectly = !(busy && mode === 'auto' && onEnqueue) && !(busy && mode === 'steer' && onSteer)
    const payload = buildSubmissionPayload(willSendDirectly)
    if (!payload) return
    if (busy && mode === 'auto' && onEnqueue) {
      onDraftChange('')
      onEnqueue(payload.text)
      return
    }
    if (busy && mode === 'steer' && onSteer) {
      onDraftChange('')
      onSteer(payload.text)
      return
    }
    onSend(payload.text, payload.attachments.length > 0 ? payload.attachments : undefined)
  }

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (composingRef.current || e.nativeEvent.isComposing || e.keyCode === 229) {
      return
    }

    if (inlineAtOpen && atItems.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setAtIndex((i) => (i + 1) % atItems.length)
        return
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault()
        setAtIndex((i) => (i - 1 + atItems.length) % atItems.length)
        return
      }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        e.preventDefault()
        const picked = atItems[clampedAtIdx]
        if (picked) applyAtMention(picked)
        return
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        if (activeAtMention) setAtDismissedStart(activeAtMention.start)
        setAtItems([])
        return
      }
    }

    if (inlineSlashOpen) {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setSlashIndex((i) => (i + 1) % filteredSlashCommands.length)
        return
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault()
        setSlashIndex((i) => (i - 1 + filteredSlashCommands.length) % filteredSlashCommands.length)
        return
      }
      if (e.key === 'Tab') {
        e.preventDefault()
        const picked = filteredSlashCommands[clampedSlashIdx]
        if (picked) applySlashCommand(picked.cmd, false)
        return
      }
      if (e.key === 'Enter' && !e.shiftKey) {
        const picked = filteredSlashCommands[clampedSlashIdx]
        if (picked && draft.trim().toLowerCase() !== picked.cmd) {
          e.preventDefault()
          applySlashCommand(picked.cmd, false)
          return
        }
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        onDraftChange('')
        return
      }
    }

    // Prompt history recall with Up/Down when input is empty or cycling history
    if (e.key === 'ArrowUp' && !e.shiftKey && !e.metaKey && !e.ctrlKey && history.length > 0) {
      const el = taRef.current
      const atTop = !el || (el.selectionStart === 0 && el.selectionEnd === 0)
      if ((draft.length === 0 || historyIdx >= 0) && atTop) {
        e.preventDefault()
        if (historyIdx === -1) savedBeforeHistoryRef.current = draft
        const nextIdx = Math.min(history.length - 1, historyIdx + 1)
        setHistoryIdx(nextIdx)
        onDraftChange(history[nextIdx] || '')
        return
      }
    }
    if (e.key === 'ArrowDown' && !e.shiftKey && !e.metaKey && !e.ctrlKey && historyIdx >= 0) {
      const el = taRef.current
      const atEnd = !el || el.selectionStart === draft.length
      if (atEnd) {
        e.preventDefault()
        const nextIdx = historyIdx - 1
        setHistoryIdx(nextIdx)
        onDraftChange(nextIdx < 0 ? savedBeforeHistoryRef.current : history[nextIdx] || '')
        return
      }
    }

    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault()
      submit('steer')
      return
    }
    if (e.key === 'Enter' && !e.shiftKey) {
      // Touch devices have no Shift+Enter on soft keyboards: bare Enter inserts newline,
      // and users tap the Send button (or Cmd/Ctrl+Enter on hardware keyboard) to submit.
      if (isTouchMobile) return
      e.preventDefault()
      submit('auto')
    }
  }

  const effectivePlaceholder = useMemo(() => {
    if (placeholder) return placeholder
    if (busy) {
      return isTouchMobile
        ? '运行中… 输入并点右侧发送加入队列，@ 引用文件'
        : '运行中… Enter 加入队列，⌘Enter 立即插话，@ 引用文件'
    }
    if (waiting) return '等待确认…'
    if (providerLabel) return `向 ${providerLabel} 发送消息… (@ 引用文件，/ 快捷命令)`
    return isTouchMobile
      ? '输入消息… 回车换行，点右侧按钮发送，@ 引用文件'
      : '输入消息… Enter 发送，@ 引用文件，Shift+Enter 换行'
  }, [placeholder, busy, waiting, providerLabel, isTouchMobile])

  const hasTmuxPrompt = Boolean(
    promptScreen && ((promptScreen.opts && promptScreen.opts.length > 0) || promptScreen.setup),
  )

  const trimmedTerminalDraft = (terminalDraft || '').trim()
  const showTerminalDraft = trimmedTerminalDraft.length > 0 && !busy
  const terminalDraftPreview = useMemo(() => {
    const singleLine = trimmedTerminalDraft.replace(/\s+/g, ' ')
    return singleLine.length > 64 ? `${singleLine.slice(0, 64)}…` : singleLine
  }, [trimmedTerminalDraft])

  const canSend =
    (draft.trim().length > 0 || readyAttachments.length > 0 || contextChips.length > 0) &&
    !sending &&
    !uploadingAny
  const supportedRuntimeModes = providerCaps.supported_runtime_modes || []
  const showModelSelector = Boolean(providerCaps.supports_model_switch && onSetModel)
  const showRuntimeModeSelector = Boolean(
    providerCaps.supports_permissions && supportedRuntimeModes.length > 0 && onSetRuntimeMode,
  )
  const showPlanToggle = Boolean(providerCaps.supports_plan_mode && onSetInteractionMode)
  const permLabel = runtimeMode
    ? RUNTIME_MODE_META[runtimeMode]?.label || runtimeMode
    : fmtPermissionMode(permissionMode)
  const hasContextChips = Boolean(
    showModelSelector || showRuntimeModeSelector || showPlanToggle || model || permLabel,
  )
  const isPlanMode = interactionMode === 'plan'

  return (
    <div
      className={cn(
        'relative shrink-0 bg-gradient-to-t from-chat-canvas via-chat-canvas/95 to-transparent px-3 pt-2 sm:px-6',
        className,
      )}
      style={{
        paddingBottom: mobileKbOpen ? '6px' : 'max(14px, env(safe-area-inset-bottom, 0px))',
      }}
    >
      <div className="@container mx-auto flex w-full max-w-[46rem] flex-col gap-2">
        {/* Docked Server-Persisted Follow-up Queue */}
        {queuedItems.length > 0 &&
          onSteerQueuedItem &&
          onEditQueuedItem &&
          onMoveQueuedItem &&
          onDeleteQueuedItem &&
          onClearQueue && (
            <QueuedRunsDock
              items={queuedItems}
              writable={writable}
              busyActionId={queueBusyId}
              onSteerItem={onSteerQueuedItem}
              onEditItem={onEditQueuedItem}
              onMoveItem={onMoveQueuedItem}
              onDeleteItem={onDeleteQueuedItem}
              onClearAll={onClearQueue}
            />
          )}

        {/* Docked Subagents / Workers & Task Checklist strips */}
        {onOpenSubagent && (subagents.length > 0 || activeBackgroundTasks.length > 0) && (
          <SubagentDock
            subagents={subagents}
            activeBackgroundTasks={activeBackgroundTasks}
            onOpenSubagent={onOpenSubagent}
          />
        )}
        {latestTaskList && latestTaskList.tasks.length > 0 && (
          <TaskListCard event={latestTaskList} presentation="composer" />
        )}

        {/* Docked live tmux interactive prompt */}
        {hasTmuxPrompt && promptScreen && onPromptOption && (
          <div className="rounded-2xl border border-[var(--warn)]/30 bg-[var(--warn-bg)]/50 px-3.5 py-2.5">
            <div className="flex items-start gap-2">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-[var(--warn)]" />
              <div className="min-w-0 flex-1">
                <div className="text-[13px] font-medium text-chat-foreground-strong">
                  {promptScreen.question ||
                    (promptScreen.setup ? '终端需要交互确认' : '终端等待选择')}
                </div>
                {promptScreen.detail && (
                  <pre className="scrollbar-sleek mt-1.5 max-h-36 overflow-auto rounded-xl border border-chat-code-border bg-chat-code-surface px-2.5 py-2 font-mono text-[11.5px] leading-[1.5] whitespace-pre-wrap break-words text-chat-foreground">
                    {promptScreen.detail}
                  </pre>
                )}
                <div className="mt-2 flex flex-wrap items-center gap-1.5">
                  {promptScreen.opts?.map((opt, idx) => (
                    <Button
                      key={`${opt.n}:${opt.label}`}
                      type="button"
                      size="sm"
                      variant={idx === 0 ? 'default' : 'outline'}
                      disabled={!writable || promptSubmitting}
                      onClick={() => onPromptOption('allow', opt.n)}
                      className={cn(
                        'h-7 gap-1.5 text-xs',
                        idx === 0 && 'bg-foreground text-background hover:bg-foreground/90',
                      )}
                    >
                      {promptSubmitting && <Loader2 className="size-3 animate-spin" />}
                      <span className="font-mono opacity-75">{opt.n}</span>
                      <span>{opt.label}</span>
                    </Button>
                  ))}
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!writable || promptSubmitting}
                    onClick={() => onPromptOption('deny', 'Escape')}
                    className="h-7 font-mono text-xs"
                  >
                    Esc
                  </Button>
                  {onSwitchToTerminal && (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={onSwitchToTerminal}
                      className="ml-auto h-7 gap-1 px-2 text-xs text-chat-foreground-faint hover:text-chat-foreground"
                    >
                      <Terminal className="size-3.5" />
                      切到终端
                    </Button>
                  )}
                </div>
                {!writable && (
                  <p className="mt-1.5 text-[11px] text-chat-foreground-faint">
                    当前会话为只读模式，无法直接操作终端选项。
                  </p>
                )}
              </div>
            </div>
          </div>
        )}

        {/* Docked single-row terminal draft pill strip */}
        {showTerminalDraft && (
          <div className="flex items-center gap-2 rounded-2xl border border-chat-composer-border bg-chat-composer-surface/85 px-3.5 py-1.5 text-xs">
            <span className="min-w-0 flex-1 truncate text-chat-foreground-faint">
              <span>终端未发送: </span>
              <span className="font-mono text-chat-foreground" title={trimmedTerminalDraft}>
                {terminalDraftPreview}
              </span>
            </span>
            <div className="flex shrink-0 items-center gap-1">
              {onSendTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onSendTerminalDraft}
                  className="inline-flex h-6 items-center gap-1 rounded-full bg-foreground px-2.5 text-[11px] font-medium text-background transition-opacity hover:opacity-90 disabled:opacity-45"
                >
                  {draftActionBusy === 'send' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <SendHorizontal className="size-3" />
                  )}
                  发送
                </button>
              )}
              {onPullTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onPullTerminalDraft}
                  className="inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground disabled:opacity-45"
                >
                  {draftActionBusy === 'pull' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <PencilLine className="size-3" />
                  )}
                  拿回
                </button>
              )}
              {onClearTerminalDraft && (
                <button
                  type="button"
                  disabled={!writable || draftActionBusy !== null}
                  onClick={onClearTerminalDraft}
                  aria-label="清空终端草稿"
                  title="清空终端草稿"
                  className="flex size-6 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-accent hover:text-destructive disabled:opacity-45"
                >
                  {draftActionBusy === 'clear' ? (
                    <Loader2 className="size-3 animate-spin" />
                  ) : (
                    <Trash2 className="size-3" />
                  )}
                </button>
              )}
            </div>
          </div>
        )}

        {/* Floating composer card (or sleek read-only bar) */}
        {!writable ? (
          <div className="flex items-center justify-between gap-2 rounded-full border border-chat-composer-border bg-chat-composer-surface px-4 py-2 text-[13px] text-chat-foreground-faint shadow-xs">
            <div className="flex min-w-0 items-center gap-2">
              <Lock className="size-3.5 shrink-0 opacity-75" />
              <span className="truncate">当前会话为只读模式</span>
            </div>
            {onSwitchToTerminal && (
              <button
                type="button"
                onClick={onSwitchToTerminal}
                className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full px-3 text-xs font-medium text-chat-foreground transition-colors hover:bg-accent"
              >
                <Terminal className="size-3.5" />
                <span>查看终端</span>
              </button>
            )}
          </div>
        ) : (
          <div className="relative">
            {/* Inline `@` workspace file autocomplete menu */}
            {inlineAtOpen && (
              <div className="absolute right-0 bottom-full left-0 z-20 mb-2 overflow-hidden rounded-[14px] border border-border/80 bg-popover/96 p-1.5 shadow-[0_14px_38px_-12px_rgba(0,0,0,0.45)] backdrop-blur-md dark:border-white/[0.1]">
                <div className="flex items-center justify-between px-2.5 py-1 text-[11px] text-muted-foreground">
                  <span>引用工作区文件 (@)</span>
                  <span className="font-mono text-[10px] opacity-75">↑↓ 选择 · Tab/Enter 确认</span>
                </div>
                {atLoading && atItems.length === 0 ? (
                  <div className="flex items-center gap-1.5 px-2.5 py-3 text-xs text-muted-foreground">
                    <Loader2 className="size-3.5 animate-spin" />
                    <span>检索工作区文件…</span>
                  </div>
                ) : (
                  <div className="scrollbar-sleek max-h-56 overflow-y-auto">
                    {atItems.map((item, idx) => (
                      <button
                        key={item.rel}
                        type="button"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => applyAtMention(item)}
                        className={cn(
                          'flex w-full items-center gap-2 rounded-[9px] px-2.5 py-1.5 text-left text-xs transition-colors',
                          idx === clampedAtIdx
                            ? 'bg-accent text-accent-foreground'
                            : 'text-popover-foreground hover:bg-accent/60',
                        )}
                      >
                        {item.kind === 'dir' ? (
                          <Folder className="size-3.5 shrink-0 text-sky-400" />
                        ) : (
                          <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
                        )}
                        <span className="min-w-0 flex-1 truncate font-mono">{item.rel}</span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}

            {/* Inline `/` autocomplete menu */}
            {inlineSlashOpen && (
              <div className="absolute right-0 bottom-full left-0 z-20 mb-2 overflow-hidden rounded-[14px] border border-border/80 bg-popover/96 p-1.5 shadow-[0_14px_38px_-12px_rgba(0,0,0,0.45)] backdrop-blur-md dark:border-white/[0.1]">
                {filteredSlashCommands.map((item, idx) => (
                  <div
                    key={item.cmd}
                    className={cn(
                      'flex items-center justify-between gap-2 rounded-[9px] px-2.5 py-1.5 text-xs transition-colors',
                      idx === clampedSlashIdx
                        ? 'bg-accent text-accent-foreground'
                        : 'text-popover-foreground hover:bg-accent/60',
                    )}
                  >
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => applySlashCommand(item.cmd, false)}
                      className="flex min-w-0 flex-1 items-center gap-2 text-left"
                    >
                      <span className="font-mono font-medium text-foreground">{item.cmd}</span>
                      <span className="truncate text-muted-foreground">{item.desc}</span>
                    </button>
                    {item.instant && (
                      <button
                        type="button"
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => applySlashCommand(item.cmd, true)}
                        className="shrink-0 rounded-full px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-background hover:text-foreground"
                      >
                        运行
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}

            <div
              className="agy-composer-frame relative"
              onDragOver={handleDragOver}
              onDragLeave={(e) => {
                if (e.currentTarget === e.target) setDragActive(false)
              }}
              onDrop={handleDrop}
            >
              {dragActive && (
                <div className="pointer-events-none absolute inset-1 z-20 flex items-center justify-center gap-2 rounded-[18px] border border-dashed border-[var(--brand)] bg-background/85 text-xs font-medium text-foreground backdrop-blur-xs">
                  <Paperclip className="size-4 text-[var(--brand)]" />
                  <span>松开添加文件或图片到对话</span>
                </div>
              )}
              <div className="agy-composer-card flex flex-col">
                {/* Context chips strip (quoted replies & terminal selections) */}
                {contextChips.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5 px-3.5 pt-3">
                    {contextChips.map((chip) => {
                      const snippet = chip.text.replace(/\s+/g, ' ').trim()
                      return (
                        <div
                          key={chip.id}
                          title={chip.text}
                          className="flex max-w-[280px] items-center gap-1.5 rounded-xl border border-border/70 bg-foreground/[0.04] px-2.5 py-1 text-[11.5px] text-foreground dark:border-white/[0.09] dark:bg-white/[0.05]"
                        >
                          {chip.kind === 'terminal' ? (
                            <Terminal className="size-3.5 shrink-0 text-emerald-500" />
                          ) : (
                            <MessageSquareQuote className="size-3.5 shrink-0 text-[var(--brand)]" />
                          )}
                          <span className="shrink-0 font-medium">{chip.label}</span>
                          <span className="min-w-0 flex-1 truncate text-muted-foreground">
                            {snippet}
                          </span>
                          <button
                            type="button"
                            onClick={() => removeComposerContext(bridgeKey, chip.id)}
                            aria-label={`移除 ${chip.label}`}
                            className="flex size-4.5 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground"
                          >
                            <X className="size-3" />
                          </button>
                        </div>
                      )
                    })}
                  </div>
                )}

                {/* Attached files / media preview strip */}
                {attachments.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5 px-3.5 pt-3">
                    {attachments.map((att) => (
                      <div
                        key={att.id}
                        className={cn(
                          'flex max-w-[220px] items-center gap-2 rounded-xl border px-2 py-1.5 text-[11.5px]',
                          att.error
                            ? 'border-destructive/40 bg-destructive/5 text-destructive'
                            : 'border-border/70 bg-foreground/[0.035] text-foreground dark:border-white/[0.08] dark:bg-white/[0.04]',
                        )}
                        title={att.error || att.remotePath || att.name}
                      >
                        {att.previewUrl ? (
                          <img
                            src={att.previewUrl}
                            alt={att.name}
                            className="size-7 shrink-0 rounded-lg object-cover"
                          />
                        ) : att.isImage ? (
                          <ImageIcon className="size-3.5 shrink-0 text-rose-400" />
                        ) : (
                          <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
                        )}
                        <div className="min-w-0 flex-1">
                          <div className="truncate font-medium leading-tight">{att.name}</div>
                          <div className="text-muted-foreground text-[10px] leading-tight">
                            {att.uploading
                              ? '上传中…'
                              : att.error
                                ? '上传失败'
                                : fmtBytes(att.size)}
                          </div>
                        </div>
                        {att.uploading ? (
                          <Loader2 className="size-3 shrink-0 animate-spin text-muted-foreground" />
                        ) : (
                          <button
                            type="button"
                            onClick={() => removeAttachment(att.id)}
                            aria-label={`移除 ${att.name}`}
                            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-5 shrink-0 items-center justify-center rounded-full transition-colors"
                          >
                            <X className="size-3" />
                          </button>
                        )}
                      </div>
                    ))}
                  </div>
                )}

                <textarea
                  ref={taRef}
                  rows={1}
                  value={draft}
                  onChange={(e) => {
                    onDraftChange(e.target.value)
                    setCursorPos(e.target.selectionStart ?? e.target.value.length)
                    setSlashIndex(0)
                    setAtDismissedStart(null)
                    if (historyIdx >= 0) setHistoryIdx(-1)
                  }}
                  onClick={(e) => setCursorPos(e.currentTarget.selectionStart ?? draft.length)}
                  onKeyUp={(e) => setCursorPos(e.currentTarget.selectionStart ?? draft.length)}
                  onKeyDown={handleKeyDown}
                  onPaste={handlePaste}
                  onCompositionStart={() => {
                    composingRef.current = true
                  }}
                  onCompositionEnd={() => {
                    composingRef.current = false
                  }}
                  enterKeyHint={isTouchMobile ? 'enter' : 'send'}
                  placeholder={effectivePlaceholder}
                  aria-label="对话输入框"
                  className="scrollbar-sleek block max-h-40 min-h-[46px] w-full resize-none bg-transparent px-4 pt-3.5 pb-1 text-[16px] leading-relaxed text-chat-foreground-strong placeholder:text-chat-foreground-faint/75 outline-none sm:text-[14.5px]"
                />
                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  hidden
                  onChange={(e) => {
                    const files = Array.from(e.target.files || [])
                    e.target.value = ''
                    if (files.length) void uploadAttachedFiles(files)
                  }}
                />

                {/* Minimal modern composer toolbar: [+] [/] | Model · Mode .......... [↑ / ■] */}
                <div className="flex items-center justify-between gap-2 px-2.5 pb-2.5 pt-1">
                  <div className="flex min-w-0 items-center gap-1">
                    {/* Unified `+` Add Context button (Upload file/media + @ Project file mention) */}
                    {(canAttach || hasProjectCwd) && (
                      <Popover
                        open={addMenuOpen}
                        onOpenChange={(open) => {
                          setAddMenuOpen(open)
                          if (open && hasProjectCwd) {
                            setFilePickerDir(cwd)
                            setFilePickerQuery('')
                          }
                        }}
                      >
                        <Hint label="添加附件或文件">
                          <PopoverTrigger asChild>
                            <button
                              type="button"
                              aria-label="添加附件或引用文件"
                              className="flex size-8 shrink-0 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-foreground/[0.07] hover:text-chat-foreground"
                            >
                              <Plus className="size-[17px]" strokeWidth={1.9} />
                            </button>
                          </PopoverTrigger>
                        </Hint>
                        <PopoverContent side="top" align="start" sideOffset={10} className="w-72 p-1.5">
                          {canAttach && (
                            <button
                              type="button"
                              onClick={() => {
                                setAddMenuOpen(false)
                                fileInputRef.current?.click()
                              }}
                              className="flex w-full items-center gap-2.5 rounded-[10px] px-2.5 py-2 text-left text-[12.5px] font-medium text-foreground transition-colors hover:bg-accent"
                            >
                              <span className="flex size-6 shrink-0 items-center justify-center rounded-full bg-foreground/[0.06] text-foreground/85">
                                <ImagePlus className="size-3.5" />
                              </span>
                              <span className="min-w-0 flex-1">上传图片或文件</span>
                              <span className="shrink-0 font-mono text-[10px] text-muted-foreground/75">
                                ⌘V / 拖拽
                              </span>
                            </button>
                          )}

                          {hasProjectCwd && (
                            <>
                              {canAttach && (
                                <div className="my-1.5 h-px bg-border/60 dark:bg-white/[0.08]" />
                              )}
                              <div className="flex items-center gap-1.5 px-2 pt-0.5 pb-1">
                                <input
                                  value={filePickerQuery}
                                  onChange={(e) => setFilePickerQuery(e.target.value)}
                                  placeholder="引用项目文件 (@)…"
                                  className="h-7 min-w-0 flex-1 rounded-lg bg-foreground/[0.04] px-2 text-xs text-foreground placeholder:text-muted-foreground/75 outline-none dark:bg-white/[0.05]"
                                />
                                {filePickerDir && filePickerDir !== cwd && (
                                  <button
                                    type="button"
                                    onClick={() => {
                                      const parent = filePickerDir.slice(
                                        0,
                                        filePickerDir.lastIndexOf('/'),
                                      )
                                      setFilePickerDir(parent.length >= cwd.length ? parent : cwd)
                                    }}
                                    className="shrink-0 rounded-full px-2 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                                  >
                                    上级
                                  </button>
                                )}
                              </div>
                              <div className="scrollbar-sleek max-h-52 overflow-y-auto px-0.5 pb-0.5">
                                {filePickerLoading ? (
                                  <div className="flex items-center justify-center gap-1.5 py-5 text-xs text-muted-foreground">
                                    <Loader2 className="size-3.5 animate-spin" />
                                    <span>读取中…</span>
                                  </div>
                                ) : filteredPickerEntries.length === 0 ? (
                                  <div className="py-5 text-center text-xs text-muted-foreground">
                                    无匹配文件
                                  </div>
                                ) : (
                                  filteredPickerEntries.slice(0, 60).map((entry) => {
                                    const full =
                                      (filePickerDir || cwd).replace(/\/+$/, '') + '/' + entry.name
                                    return (
                                      <button
                                        key={entry.name}
                                        type="button"
                                        onClick={() => {
                                          if (entry.kind === 'dir') {
                                            setFilePickerDir(full)
                                            setFilePickerQuery('')
                                          } else {
                                            insertFileMention(full)
                                          }
                                        }}
                                        className="flex w-full items-center gap-2 rounded-[9px] px-2 py-1.5 text-left text-xs transition-colors hover:bg-accent"
                                      >
                                        {entry.kind === 'dir' ? (
                                          <Folder className="size-3.5 shrink-0 text-sky-400" />
                                        ) : (
                                          <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
                                        )}
                                        <span className="min-w-0 flex-1 truncate font-mono">
                                          {entry.name}
                                        </span>
                                        {entry.kind === 'dir' && (
                                          <ChevronRight className="size-3 shrink-0 text-muted-foreground/60" />
                                        )}
                                      </button>
                                    )
                                  })
                                )}
                              </div>
                            </>
                          )}
                        </PopoverContent>
                      </Popover>
                    )}

                    {/* Semantically accurate `/` Slash Command button */}
                    <Popover open={slashPopoverOpen} onOpenChange={setSlashPopoverOpen}>
                      <Hint label="快捷命令" shortcut="/">
                        <PopoverTrigger asChild>
                          <button
                            type="button"
                            aria-label="斜杠命令"
                            className="flex size-8 shrink-0 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-foreground/[0.07] hover:text-chat-foreground"
                          >
                            <SlashCommandSvg className="size-[16px]" />
                          </button>
                        </PopoverTrigger>
                      </Hint>
                      <PopoverContent side="top" align="start" sideOffset={10} className="w-64 p-1.5">
                        <div className="flex items-center justify-between gap-2 px-2.5 py-1">
                          <span className="text-[11px] font-medium text-muted-foreground">
                            {providerCaps.label ? `${providerCaps.label} 快捷命令` : '快捷命令'}
                          </span>
                          {providerCaps.supports_compact && onCompact && (
                            <button
                              type="button"
                              disabled={compacting || !writable}
                              onClick={() => {
                                setSlashPopoverOpen(false)
                                void onCompact()
                              }}
                              className="inline-flex items-center gap-1 rounded-full bg-foreground/[0.06] px-2 py-0.5 text-[10.5px] font-medium text-foreground transition-colors hover:bg-foreground/[0.12] disabled:opacity-50"
                            >
                              {compacting ? (
                                <Loader2 className="size-2.5 animate-spin" />
                              ) : (
                                <Minimize2 className="size-2.5" />
                              )}
                              <span>压缩</span>
                            </button>
                          )}
                        </div>
                        <div className="flex flex-col gap-0.5">
                          {slashCommands.map((item) => (
                            <div
                              key={item.cmd}
                              className="flex items-center justify-between gap-2 rounded-[9px] px-2.5 py-1.5 text-xs transition-colors hover:bg-accent"
                            >
                              <button
                                type="button"
                                onClick={() => applySlashCommand(item.cmd, false)}
                                className="flex min-w-0 flex-1 flex-col text-left"
                              >
                                <span className="font-mono font-medium text-foreground">
                                  {item.cmd}
                                </span>
                                <span className="truncate text-[11px] text-muted-foreground">
                                  {item.desc}
                                </span>
                              </button>
                              {item.instant && (
                                <button
                                  type="button"
                                  onClick={() => applySlashCommand(item.cmd, true)}
                                  className="shrink-0 rounded-full px-2 py-0.5 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-background hover:text-foreground"
                                >
                                  运行
                                </button>
                              )}
                            </div>
                          ))}
                        </div>
                      </PopoverContent>
                    </Popover>

                    {/* Subtle Draft Stash button (visible only when draft or stash is non-empty) */}
                    {(draft.trim().length > 0 || contextChips.length > 0 || stash.length > 0) && (
                      <Popover open={stashPopoverOpen} onOpenChange={setStashPopoverOpen}>
                        <Hint label={stash.length > 0 ? `草稿箱 (${stash.length})` : '暂存草稿'}>
                          <PopoverTrigger asChild>
                            <button
                              type="button"
                              aria-label="草稿暂存箱"
                              className="relative flex size-8 shrink-0 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-foreground/[0.07] hover:text-chat-foreground"
                            >
                              <Archive className="size-[15px]" strokeWidth={1.85} />
                              {stash.length > 0 && (
                                <span className="absolute top-1 right-1 flex size-3.5 items-center justify-center rounded-full bg-foreground text-[9px] font-semibold text-background">
                                  {stash.length}
                                </span>
                              )}
                            </button>
                          </PopoverTrigger>
                        </Hint>
                        <PopoverContent side="top" align="start" sideOffset={10} className="w-72 p-1.5">
                          <div className="flex items-center justify-between px-2 py-1">
                            <span className="text-[11px] font-medium text-muted-foreground">
                              草稿暂存箱
                            </span>
                            {(draft.trim().length > 0 || contextChips.length > 0) && (
                              <button
                                type="button"
                                onClick={() => {
                                  pushDraftStash(bridgeKey, draft, contextChips)
                                  onDraftChange('')
                                  clearComposerContexts(bridgeKey)
                                  toast.success('已暂存当前草稿')
                                }}
                                className="rounded-full bg-foreground px-2 py-0.5 text-[11px] font-medium text-background hover:opacity-90"
                              >
                                暂存当前
                              </button>
                            )}
                          </div>
                          {stash.length === 0 ? (
                            <div className="px-2 py-4 text-center text-xs text-muted-foreground">
                              点击右上角「暂存当前」可先收起草稿，随时恢复
                            </div>
                          ) : (
                            <div className="scrollbar-sleek mt-1 flex max-h-52 flex-col gap-1 overflow-y-auto">
                              {stash.map((item) => (
                                <div
                                  key={item.id}
                                  className="flex items-center gap-1.5 rounded-[9px] px-2 py-1.5 text-xs transition-colors hover:bg-accent"
                                >
                                  <button
                                    type="button"
                                    onClick={() => {
                                      const res = restoreDraftStash(bridgeKey, item.id)
                                      if (res) {
                                        onDraftChange(res.text)
                                        setStashPopoverOpen(false)
                                      }
                                    }}
                                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                                  >
                                    <RotateCcw className="size-3 shrink-0 text-muted-foreground" />
                                    <span className="truncate text-foreground">
                                      {item.text.replace(/\s+/g, ' ').trim() ||
                                        `(${item.chips.length} 条引用)`}
                                    </span>
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => removeDraftStash(bridgeKey, item.id)}
                                    aria-label="删除暂存草稿"
                                    className="flex size-5 shrink-0 items-center justify-center rounded-full text-muted-foreground hover:bg-background hover:text-destructive"
                                  >
                                    <Trash2 className="size-3" />
                                  </button>
                                </div>
                              ))}
                            </div>
                          )}
                        </PopoverContent>
                      </Popover>
                    )}

                    {/* Interactive Model/Effort, Permission/Runtime Mode & Plan Mode pills */}
                    {hasContextChips && (
                      <>
                        <span className="mx-0.5 h-3.5 w-px shrink-0 bg-border/60" aria-hidden />

                        {showModelSelector ? (
                          <Popover
                            open={modelPopoverOpen}
                            onOpenChange={(open) => {
                              setModelPopoverOpen(open)
                              if (!open) setCustomModelInput('')
                            }}
                          >
                            <Hint label="切换模型与思考深度">
                              <PopoverTrigger asChild>
                                <button
                                  type="button"
                                  data-composer-model-trigger=""
                                  className="inline-flex h-7 max-w-[185px] shrink-0 items-center gap-1 rounded-full px-2.5 font-mono text-[11.5px] text-chat-foreground-faint transition-colors hover:bg-foreground/[0.06] hover:text-chat-foreground"
                                >
                                  <Sparkles className="size-3 shrink-0 opacity-65" />
                                  <span className="truncate">{model || '模型'}</span>
                                  {providerCaps.supports_effort && effort && (
                                    <span className="hidden shrink-0 rounded-full bg-foreground/[0.07] px-1.5 py-0.2 text-[10px] font-sans text-chat-foreground-faint @[460px]:inline">
                                      {EFFORT_LABELS[effort] || effort}
                                    </span>
                                  )}
                                  <ChevronDown className="size-3 shrink-0 opacity-50" />
                                </button>
                              </PopoverTrigger>
                            </Hint>
                            <PopoverContent side="top" align="start" sideOffset={10} className="w-68 p-2">
                              <div className="px-1.5 pb-1 text-[11px] font-medium text-muted-foreground">
                                选择模型
                              </div>
                              {modelChoices.length > 0 && (
                                <div className="scrollbar-sleek flex max-h-44 flex-col gap-0.5 overflow-y-auto">
                                  {modelChoices.map((choice) => {
                                    const active = choice.id === model
                                    return (
                                      <button
                                        key={choice.id}
                                        type="button"
                                        onClick={() => {
                                          void onSetModel?.({ model: choice.id })
                                          setModelPopoverOpen(false)
                                        }}
                                        className={cn(
                                          'flex w-full items-center gap-2 rounded-[9px] px-2 py-1.5 text-left text-xs transition-colors',
                                          active
                                            ? 'bg-accent font-medium text-foreground'
                                            : 'text-popover-foreground hover:bg-accent/60',
                                        )}
                                      >
                                        <span className="min-w-0 flex-1 truncate font-mono">
                                          {choice.label || choice.id}
                                        </span>
                                        {active && <Check className="size-3.5 shrink-0 text-foreground" />}
                                      </button>
                                    )
                                  })}
                                </div>
                              )}
                              <form
                                className="mt-1.5 flex items-center gap-1"
                                onSubmit={(e) => {
                                  e.preventDefault()
                                  const next = customModelInput.trim()
                                  if (!next) return
                                  void onSetModel?.({ model: next })
                                  setCustomModelInput('')
                                  setModelPopoverOpen(false)
                                }}
                              >
                                <input
                                  value={customModelInput}
                                  onChange={(e) => setCustomModelInput(e.target.value)}
                                  placeholder="自定义模型名…"
                                  className="h-7 min-w-0 flex-1 rounded-lg bg-foreground/[0.04] px-2 font-mono text-[11.5px] text-foreground placeholder:text-muted-foreground/75 outline-none dark:bg-white/[0.05]"
                                />
                                <button
                                  type="submit"
                                  disabled={!customModelInput.trim()}
                                  className="h-7 shrink-0 rounded-lg bg-foreground px-2.5 text-[11px] font-medium text-background transition-opacity hover:opacity-90 disabled:opacity-35"
                                >
                                  应用
                                </button>
                              </form>

                              {providerCaps.supports_effort &&
                                providerCaps.reasoning_efforts.length > 0 && (
                                  <div className="mt-2 border-t border-border/60 pt-2">
                                    <div className="px-1 pb-1 text-[11px] font-medium text-muted-foreground">
                                      思考深度
                                    </div>
                                    <div className="flex flex-wrap gap-1">
                                      {providerCaps.reasoning_efforts.map((level) => {
                                        const active = effort === level
                                        return (
                                          <button
                                            key={level}
                                            type="button"
                                            onClick={() => void onSetModel?.({ effort: level })}
                                            className={cn(
                                              'h-6.5 rounded-full px-2.5 text-[11px] transition-colors',
                                              active
                                                ? 'bg-foreground font-medium text-background'
                                                : 'bg-foreground/[0.05] text-muted-foreground hover:bg-foreground/[0.1] hover:text-foreground',
                                            )}
                                          >
                                            {EFFORT_LABELS[level] || level}
                                          </button>
                                        )
                                      })}
                                    </div>
                                  </div>
                                )}

                              {providerCaps.service_tiers.length > 0 && (
                                <div className="mt-2 border-t border-border/60 pt-2">
                                  <div className="px-1 pb-1 text-[11px] font-medium text-muted-foreground">
                                    服务档位
                                  </div>
                                  <div className="flex flex-wrap gap-1">
                                    {providerCaps.service_tiers.map((tier) => {
                                      const active = serviceTier === tier
                                      return (
                                        <button
                                          key={tier}
                                          type="button"
                                          onClick={() => void onSetModel?.({ service_tier: tier })}
                                          className={cn(
                                            'h-6.5 rounded-full px-2.5 text-[11px] transition-colors',
                                            active
                                              ? 'bg-foreground font-medium text-background'
                                              : 'bg-foreground/[0.05] text-muted-foreground hover:bg-foreground/[0.1] hover:text-foreground',
                                          )}
                                        >
                                          {SERVICE_TIER_LABELS[tier] || tier}
                                        </button>
                                      )
                                    })}
                                  </div>
                                </div>
                              )}
                            </PopoverContent>
                          </Popover>
                        ) : model ? (
                          <Hint label="切换模型">
                            <button
                              type="button"
                              onClick={() => applySlashCommand('/model', false)}
                              className="inline-flex h-7 max-w-[180px] shrink-0 items-center gap-1 rounded-full px-2.5 font-mono text-[11.5px] text-chat-foreground-faint transition-colors hover:bg-foreground/[0.06] hover:text-chat-foreground"
                            >
                              <Sparkles className="size-3 shrink-0 opacity-65" />
                              <span className="truncate">{model}</span>
                              <ChevronDown className="size-3 shrink-0 opacity-50" />
                            </button>
                          </Hint>
                        ) : null}

                        {showRuntimeModeSelector ? (
                          <Popover open={modePopoverOpen} onOpenChange={setModePopoverOpen}>
                            <Hint label="权限与执行模式">
                              <PopoverTrigger asChild>
                                <button
                                  type="button"
                                  data-composer-runtime-mode-trigger=""
                                  className={cn(
                                    'inline-flex h-7 max-w-32 shrink-0 items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors',
                                    runtimeMode === 'full-access'
                                      ? 'bg-[var(--warn-bg)]/80 text-[var(--warn)] hover:bg-[var(--warn-bg)]'
                                      : 'bg-foreground/[0.045] text-chat-foreground-faint hover:bg-foreground/[0.08] hover:text-chat-foreground dark:bg-white/[0.055]',
                                  )}
                                >
                                  <Shield className="size-3 shrink-0 opacity-75" />
                                  <span className="truncate">{permLabel || '权限'}</span>
                                  <ChevronDown className="size-3 shrink-0 opacity-50" />
                                </button>
                              </PopoverTrigger>
                            </Hint>
                            <PopoverContent side="top" align="start" sideOffset={10} className="w-60 p-1.5">
                              <div className="px-2 py-1 text-[11px] font-medium text-muted-foreground">
                                执行权限模式
                              </div>
                              <div className="flex flex-col gap-0.5">
                                {supportedRuntimeModes.map((m) => {
                                  const meta = RUNTIME_MODE_META[m]
                                  const active = runtimeMode === m
                                  return (
                                    <button
                                      key={m}
                                      type="button"
                                      onClick={() => {
                                        void onSetRuntimeMode?.(m)
                                        setModePopoverOpen(false)
                                      }}
                                      className={cn(
                                        'flex w-full items-start gap-2 rounded-[9px] px-2 py-1.5 text-left transition-colors',
                                        active
                                          ? 'bg-accent text-foreground'
                                          : 'text-popover-foreground hover:bg-accent/60',
                                      )}
                                    >
                                      <span className="min-w-0 flex-1">
                                        <span className="block text-xs font-medium">
                                          {meta?.label || m}
                                        </span>
                                        {meta?.desc && (
                                          <span className="mt-0.5 block text-[10.5px] leading-snug text-muted-foreground">
                                            {meta.desc}
                                          </span>
                                        )}
                                      </span>
                                      {active && (
                                        <Check className="mt-0.5 size-3.5 shrink-0 text-foreground" />
                                      )}
                                    </button>
                                  )
                                })}
                              </div>
                            </PopoverContent>
                          </Popover>
                        ) : permLabel ? (
                          <span
                            className="hidden h-7 max-w-32 shrink-0 items-center gap-1 truncate rounded-full bg-foreground/[0.045] px-2.5 text-[11px] font-medium text-chat-foreground-faint @[460px]:inline-flex dark:bg-white/[0.055]"
                            title={`权限模式: ${permissionMode}`}
                          >
                            <Shield className="size-3 shrink-0 opacity-65" />
                            <span className="truncate">{permLabel}</span>
                          </span>
                        ) : null}

                        {showPlanToggle && (
                          <Hint label={isPlanMode ? '退出规划模式' : '切换到规划模式'}>
                            <button
                              type="button"
                              aria-pressed={isPlanMode}
                              data-composer-plan-toggle=""
                              onClick={() =>
                                void onSetInteractionMode?.(isPlanMode ? 'default' : 'plan')
                              }
                              className={cn(
                                'inline-flex h-7 shrink-0 items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors',
                                isPlanMode
                                  ? 'border border-[var(--brand)]/40 bg-[var(--brand)]/14 text-[var(--brand)]'
                                  : 'text-chat-foreground-faint hover:bg-foreground/[0.06] hover:text-chat-foreground',
                              )}
                            >
                              <ClipboardList className="size-3 shrink-0" />
                              <span className="hidden @[400px]:inline">规划</span>
                            </button>
                          </Hint>
                        )}
                      </>
                    )}
                  </div>

                  {/* Right: ONLY primary Send / Stop circular action */}
                  <div className="flex shrink-0 items-center gap-1.5">
                    {busy && onCancel && !canSend ? (
                      <Hint label="停止生成">
                        <button
                          type="button"
                          onClick={onCancel}
                          disabled={cancelling}
                          aria-label="停止当前轮次"
                          className="flex size-8 items-center justify-center rounded-full bg-foreground text-background transition-all hover:opacity-85 active:scale-[0.96] disabled:opacity-50"
                        >
                          {cancelling ? (
                            <Loader2 className="size-4 animate-spin" />
                          ) : (
                            <Square className="size-3 fill-current" />
                          )}
                        </button>
                      </Hint>
                    ) : (
                      <>
                        {busy && onCancel && (
                          <Hint label="停止生成">
                            <button
                              type="button"
                              onClick={onCancel}
                              disabled={cancelling}
                              aria-label="停止当前轮次"
                              className="flex size-8 items-center justify-center rounded-full border border-border/80 text-chat-foreground transition-colors hover:bg-accent disabled:opacity-50"
                            >
                              {cancelling ? (
                                <Loader2 className="size-3.5 animate-spin" />
                              ) : (
                                <Square className="size-3 fill-current" />
                              )}
                            </button>
                          </Hint>
                        )}
                        {busy && canSend && onSteer && (
                          <Hint label="立即插话发送" shortcut="⌘↵">
                            <button
                              type="button"
                              onClick={() => submit('steer')}
                              disabled={!canSend}
                              aria-label="立即插话发送"
                              className="flex size-8 items-center justify-center rounded-full border border-border/80 text-chat-foreground transition-colors hover:bg-accent disabled:opacity-30"
                            >
                              <Zap className="size-3.5" strokeWidth={2} />
                            </button>
                          </Hint>
                        )}
                        <Hint
                          label={busy && onEnqueue ? '加入待发送队列' : '发送消息'}
                          shortcut="Enter"
                        >
                          <button
                            type="button"
                            onClick={() => submit('auto')}
                            disabled={!canSend}
                            aria-label={busy && onEnqueue ? '加入队列' : '发送消息'}
                            className="flex size-8 items-center justify-center rounded-full bg-foreground text-background transition-all hover:opacity-90 active:scale-[0.96] disabled:cursor-not-allowed disabled:opacity-25"
                          >
                            {sending ? (
                              <Loader2 className="size-4 animate-spin" />
                            ) : busy && onEnqueue ? (
                              <ListPlus className="size-4" strokeWidth={2.1} />
                            ) : (
                              <ArrowUp className="size-4.5" strokeWidth={2.25} />
                            )}
                          </button>
                        </Hint>
                      </>
                    )}
                  </div>
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  )
}
