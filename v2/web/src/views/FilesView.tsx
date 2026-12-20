import { useCallback, useEffect, useRef, useState } from 'react'
import {
  ArrowUp, Check, ChevronRight, Eye, EyeOff, File as FileIcon, Folder, FolderPlus,
  Link2, Loader2, Pencil, RefreshCw, Search, Terminal, Trash2, Upload, X,
} from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { appStore } from '@/core/store'
import type { FsEntry } from '@/core/types'
import { cn } from '@/core/utils'
import { FilePreviewPane, type PreviewData } from '@/views/FilePreviewPane'
import { bytesToBase64, errMsg, formatBytes, formatRelTime, joinRemotePath } from '@/views/viewUtils'

interface FsRoot { label: string; path: string }
interface FsSearchItem { path: string; rel: string; name: string; kind: string }
const UPLOAD_CHUNK = 256 * 1024

export function FilesView({
  nodeIp,
  initialPath,
  initialSelectedFile,
}: {
  nodeIp: string
  initialPath: string
  initialSelectedFile?: string
}) {
  const [roots, setRoots] = useState<FsRoot[]>([])
  const [currentPath, setCurrentPath] = useState(initialPath || '~')
  const [entries, setEntries] = useState<FsEntry[]>([])
  const [showHidden, setShowHidden] = useState(false)
  const [loadingDir, setLoadingDir] = useState(false)
  const [dirError, setDirError] = useState<string | null>(null)
  const [searchQ, setSearchQ] = useState('')
  const [searchHits, setSearchHits] = useState<FsSearchItem[]>([])
  const [searching, setSearching] = useState(false)
  const [selectedPath, setSelectedPath] = useState<string | null>(initialSelectedFile ?? null)
  const [preview, setPreview] = useState<PreviewData | null>(null)
  const [loadingFile, setLoadingFile] = useState(false)
  const [mkdirOpen, setMkdirOpen] = useState(false)
  const [mkdirName, setMkdirName] = useState('')
  const [renameTarget, setRenameTarget] = useState<FsEntry | null>(null)
  const [renameVal, setRenameVal] = useState('')
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null)
  const [uploadProgress, setUploadProgress] = useState<string | null>(null)
  const fileInputRef = useRef<HTMLInputElement | null>(null)
  const qNode = nodeIp ? `node_ip=${encodeURIComponent(nodeIp)}` : ''

  const loadDir = useCallback(
    async (targetPath: string, hidden = showHidden) => {
      setLoadingDir(true)
      setDirError(null)
      try {
        const qs = [qNode, `path=${encodeURIComponent(targetPath || '~')}`, hidden ? 'hidden=1' : ''].filter(Boolean).join('&')
        const res = await apiGet<{ ok: boolean; path?: string; entries?: FsEntry[]; error?: string }>(`/api/v2/fs/list?${qs}`)
        if (!res.ok) throw new Error(res.error || '读取目录失败')
        setCurrentPath(res.path || targetPath)
        setEntries(res.entries ?? [])
      } catch (e) { setDirError(errMsg(e)) } finally { setLoadingDir(false) }
    },
    [qNode, showHidden],
  )

  const loadPreview = useCallback(async (filePath: string) => {
    setSelectedPath(filePath)
    setLoadingFile(true)
    try {
      const qs = [qNode, `path=${encodeURIComponent(filePath)}`].filter(Boolean).join('&')
      const res = await apiGet<{
        ok: boolean; path?: string; content?: string; text?: string
        binary?: boolean; truncated?: boolean; size?: number; mtime?: number; error?: string
      }>(`/api/v2/fs/read?${qs}`)
      if (!res.ok) throw new Error(res.error || '读取文件失败')
      setPreview({
        path: res.path || filePath,
        content: res.content ?? res.text ?? '',
        binary: Boolean(res.binary),
        truncated: Boolean(res.truncated),
        size: res.size ?? 0,
        mtime: res.mtime ?? 0,
      })
    } catch (e) { toast.error(errMsg(e)); setPreview(null) } finally { setLoadingFile(false) }
  }, [qNode])

  useEffect(() => {
    let active = true
    apiGet<{ ok: boolean; roots?: FsRoot[] }>(`/api/v2/fs/roots${qNode ? `?${qNode}` : ''}`)
      .then((res) => active && res.ok && setRoots(res.roots ?? []))
      .catch(() => {})
    void loadDir(initialPath || '~', showHidden)
    if (initialSelectedFile) void loadPreview(initialSelectedFile)
    return () => { active = false }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeIp])

  useEffect(() => {
    const q = searchQ.trim()
    if (!q) { setSearchHits([]); setSearching(false); return }
    let cancelled = false
    const t = window.setTimeout(async () => {
      setSearching(true)
      try {
        const qs = [qNode, `root=${encodeURIComponent(currentPath)}`, `q=${encodeURIComponent(q)}`, 'limit=30'].filter(Boolean).join('&')
        const res = await apiGet<{ ok: boolean; items?: FsSearchItem[] }>(`/api/v2/fs/search?${qs}`)
        if (!cancelled && res.ok) setSearchHits(res.items ?? [])
      } catch { if (!cancelled) setSearchHits([]) } finally { if (!cancelled) setSearching(false) }
    }, 240)
    return () => { cancelled = true; window.clearTimeout(t) }
  }, [searchQ, currentPath, qNode])

  async function handleMkdir() {
    const name = mkdirName.trim()
    if (!name) return
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/fs/mkdir', { node_ip: nodeIp, path: joinRemotePath(currentPath, name) })
      if (!res.ok) throw new Error(res.error || '创建目录失败')
      toast.success(`已创建目录 ${name}`)
      setMkdirName(''); setMkdirOpen(false)
      void loadDir(currentPath)
    } catch (e) { toast.error(errMsg(e)) }
  }

  async function handleRename() {
    if (!renameTarget) return
    const next = renameVal.trim()
    if (!next || next === renameTarget.name) { setRenameTarget(null); return }
    try {
      const src = joinRemotePath(currentPath, renameTarget.name)
      const dst = joinRemotePath(currentPath, next)
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/fs/rename', { node_ip: nodeIp, path: src, dst })
      if (!res.ok) throw new Error(res.error || '重命名失败')
      toast.success('重命名成功')
      setRenameTarget(null)
      if (selectedPath === src) setSelectedPath(dst)
      void loadDir(currentPath)
    } catch (e) { toast.error(errMsg(e)) }
  }

  async function handleDelete(entryPath: string) {
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/fs/delete', { node_ip: nodeIp, path: entryPath })
      if (!res.ok) throw new Error(res.error || '删除失败')
      toast.success('已删除')
      setDeleteTarget(null)
      if (selectedPath === entryPath) { setSelectedPath(null); setPreview(null) }
      void loadDir(currentPath)
    } catch (e) { toast.error(errMsg(e)) }
  }

  async function handleUploadFiles(files: FileList | null) {
    if (!files?.length) return
    try {
      for (let i = 0; i < files.length; i += 1) {
        const file = files[i]
        const buf = new Uint8Array(await file.arrayBuffer())
        const remote = joinRemotePath(currentPath, file.name)
        const total = Math.max(1, buf.length)
        for (let offset = 0; offset < buf.length || offset === 0; offset += UPLOAD_CHUNK) {
          const slice = buf.subarray(offset, offset + UPLOAD_CHUNK)
          setUploadProgress(`上传 ${file.name} (${i + 1}/${files.length}) · ${Math.min(100, Math.round(((offset + slice.length) / total) * 100))}%`)
          const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/fs/upload', {
            node_ip: nodeIp, path: remote, data_b64: bytesToBase64(slice), offset,
          })
          if (!res.ok) throw new Error(res.error || '上传失败')
          if (buf.length === 0) break
        }
      }
      toast.success(`已上传 ${files.length} 个文件`)
      void loadDir(currentPath)
    } catch (e) { toast.error(errMsg(e)) } finally {
      setUploadProgress(null)
      if (fileInputRef.current) fileInputRef.current.value = ''
    }
  }

  const isTilde = currentPath === '~' || currentPath.startsWith('~/')
  const breadcrumbs = isTilde
    ? currentPath
        .split('/')
        .filter(Boolean)
        .map((seg, i, arr) => ({ name: seg, path: i === 0 ? '~' : arr.slice(0, i + 1).join('/') }))
    : currentPath
        .split('/')
        .filter(Boolean)
        .map((seg, i, arr) => ({ name: seg, path: '/' + arr.slice(0, i + 1).join('/') }))
  const parentPath =
    currentPath === '~'
      ? '~'
      : currentPath.includes('/') && currentPath !== '/'
        ? currentPath.replace(/\/[^/]+\/?$/, '') || (isTilde ? '~' : '/')
        : '/'

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-card text-foreground md:flex-row">
      <div className="flex h-1/2 w-full flex-col border-b border-border/75 bg-background/60 md:h-full md:w-[44%] md:min-w-[290px] md:max-w-[460px] md:border-r md:border-b-0">
        <div className="space-y-2 border-b border-border/70 p-2.5">
          <div className="flex flex-wrap items-center gap-1.5">
            {roots.length > 0 && (
              <select
                value={roots.find((r) => currentPath.startsWith(r.path))?.path || ''}
                onChange={(e) => e.target.value && void loadDir(e.target.value)}
                className="h-7 max-w-[130px] rounded-lg border border-border bg-card px-2 text-xs text-foreground outline-none focus:border-foreground/30"
              >
                <option value="">根目录</option>
                {roots.map((r) => <option key={r.path} value={r.path}>{r.label}</option>)}
              </select>
            )}
            <button
              type="button"
              onClick={() => void appStore.launchTerminal({ node_ip: nodeIp, cwd: currentPath })}
              className="inline-flex h-7 items-center gap-1 rounded-lg bg-primary px-2.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 cursor-pointer"
            >
              <Terminal className="size-3.5" />
              <span>在此开终端</span>
            </button>
            <div className="ml-auto flex items-center gap-0.5">
              <button type="button" onClick={() => setMkdirOpen((v) => !v)} className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer" title="新建文件夹">
                <FolderPlus className="size-3.5" />
              </button>
              <button type="button" onClick={() => fileInputRef.current?.click()} className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer" title="上传文件">
                <Upload className="size-3.5" />
              </button>
              <input ref={fileInputRef} type="file" multiple className="hidden" onChange={(e) => void handleUploadFiles(e.target.files)} />
              <button
                type="button"
                onClick={() => { const next = !showHidden; setShowHidden(next); void loadDir(currentPath, next) }}
                className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
                title={showHidden ? '隐藏点文件' : '显示隐藏文件'}
              >
                {showHidden ? <Eye className="size-3.5" /> : <EyeOff className="size-3.5" />}
              </button>
              <button type="button" onClick={() => void loadDir(currentPath)} className="flex size-7 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer" title="刷新">
                <RefreshCw className={cn('size-3.5', loadingDir && 'animate-spin')} />
              </button>
            </div>
          </div>

          <div className="scrollbar-sleek flex items-center gap-0.5 overflow-x-auto pb-0.5 font-mono text-[11px]">
            <button type="button" onClick={() => void loadDir(parentPath)} className="shrink-0 rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer" title="上级">
              <ArrowUp className="size-3" />
            </button>
            <button type="button" onClick={() => void loadDir('/')} className="shrink-0 rounded px-1 text-muted-foreground hover:bg-accent hover:text-foreground cursor-pointer">/</button>
            {breadcrumbs.map((b) => (
              <span key={b.path} className="flex shrink-0 items-center">
                <ChevronRight className="size-3 text-muted-foreground/50" />
                <button type="button" onClick={() => void loadDir(b.path)} className="rounded px-1 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer">{b.name}</button>
              </span>
            ))}
          </div>

          <div className="relative">
            <Search className="absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
            <input
              type="text"
              value={searchQ}
              onChange={(e) => setSearchQ(e.target.value)}
              placeholder="快速搜索文件名…"
              className="h-7 w-full rounded-lg border border-border bg-card pr-7 pl-7 text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30"
            />
            {searchQ && (
              <button type="button" onClick={() => setSearchQ('')} className="absolute top-1/2 right-2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer">
                <X className="size-3" />
              </button>
            )}
          </div>

          {mkdirOpen && (
            <div className="flex items-center gap-1.5">
              <input
                type="text"
                autoFocus
                value={mkdirName}
                onChange={(e) => setMkdirName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void handleMkdir()
                  else if (e.key === 'Escape') { setMkdirOpen(false); setMkdirName('') }
                }}
                placeholder="新文件夹名称"
                className="h-7 flex-1 rounded-lg border border-foreground/30 bg-card px-2 text-xs text-foreground outline-none"
              />
              <button type="button" onClick={() => void handleMkdir()} className="h-7 rounded-lg bg-primary px-2.5 text-xs font-medium text-primary-foreground hover:opacity-90 cursor-pointer">创建</button>
            </div>
          )}
          {uploadProgress && (
            <div className="flex items-center gap-1.5 text-[11px] text-[var(--info)]">
              <Loader2 className="size-3 animate-spin" />
              <span className="truncate">{uploadProgress}</span>
            </div>
          )}
        </div>

        <div className="scrollbar-sleek flex-1 space-y-0.5 overflow-y-auto p-1.5">
          {dirError && <div className="m-1 rounded-lg bg-[var(--bad-bg)] p-3 text-xs text-[var(--bad)]">{dirError}</div>}
          {searchQ.trim() ? (
            <>
              <div className="flex items-center justify-between px-2 py-1 text-[11px] text-muted-foreground">
                <span>搜索结果 ({searchHits.length})</span>
                {searching && <Loader2 className="size-3 animate-spin" />}
              </div>
              {searchHits.map((hit) => (
                <button
                  key={hit.path}
                  type="button"
                  onClick={() => { setSearchQ(''); if (hit.kind === 'dir') void loadDir(hit.path); else void loadPreview(hit.path) }}
                  className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors hover:bg-accent cursor-pointer"
                >
                  {hit.kind === 'dir' ? <Folder className="size-3.5 shrink-0 text-[var(--claude)]" /> : <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />}
                  <span className="truncate font-mono text-foreground">{hit.rel}</span>
                </button>
              ))}
            </>
          ) : (
            entries.map((entry) => {
              const full = joinRemotePath(currentPath, entry.name)
              const active = selectedPath === full
              const isRenaming = renameTarget?.name === entry.name
              const isConfirmDel = deleteTarget === full
              return (
                <div
                  key={entry.name}
                  className={cn('group flex items-center gap-2 rounded-lg px-2 py-1.5 text-xs transition-colors', active ? 'bg-[var(--onyx-selected)]' : 'hover:bg-accent/70')}
                >
                  {isRenaming ? (
                    <div className="flex flex-1 items-center gap-1">
                      <input
                        autoFocus
                        value={renameVal}
                        onChange={(e) => setRenameVal(e.target.value)}
                        onKeyDown={(e) => { if (e.key === 'Enter') void handleRename(); if (e.key === 'Escape') setRenameTarget(null) }}
                        className="h-6 flex-1 rounded-md border border-foreground/30 bg-card px-1.5 font-mono text-xs text-foreground outline-none"
                      />
                      <button type="button" onClick={() => void handleRename()} className="p-1 text-[var(--ok)] cursor-pointer"><Check className="size-3.5" /></button>
                      <button type="button" onClick={() => setRenameTarget(null)} className="p-1 text-muted-foreground cursor-pointer"><X className="size-3.5" /></button>
                    </div>
                  ) : (
                    <>
                      <button
                        type="button"
                        onClick={() => (entry.kind === 'dir' ? void loadDir(full) : void loadPreview(full))}
                        className="flex min-w-0 flex-1 items-center gap-2 text-left cursor-pointer"
                      >
                        {entry.kind === 'dir' ? (
                          <Folder className="size-3.5 shrink-0 text-[var(--claude)]" />
                        ) : entry.kind === 'link' ? (
                          <Link2 className={cn('size-3.5 shrink-0', entry.broken ? 'text-[var(--bad)]' : 'text-[var(--info)]')} />
                        ) : (
                          <FileIcon className="size-3.5 shrink-0 text-muted-foreground" />
                        )}
                        <span className="truncate font-mono text-foreground">{entry.name}</span>
                      </button>
                      <span className="hidden shrink-0 font-mono text-[10px] text-muted-foreground sm:inline">
                        {entry.kind === 'dir' ? '' : formatBytes(entry.size)}
                      </span>
                      <span className="hidden shrink-0 text-[10px] text-muted-foreground lg:inline">{formatRelTime(entry.mtime)}</span>
                      {isConfirmDel ? (
                        <div className="flex shrink-0 items-center gap-1">
                          <button type="button" onClick={() => void handleDelete(full)} className="rounded bg-[var(--bad)] px-1.5 py-0.5 text-[10px] text-white cursor-pointer">确认删</button>
                          <button type="button" onClick={() => setDeleteTarget(null)} className="p-0.5 text-muted-foreground cursor-pointer"><X className="size-3" /></button>
                        </div>
                      ) : (
                        <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100">
                          <button type="button" onClick={() => { setRenameTarget(entry); setRenameVal(entry.name) }} className="rounded p-1 text-muted-foreground hover:bg-card hover:text-foreground cursor-pointer" title="重命名">
                            <Pencil className="size-3" />
                          </button>
                          <button type="button" onClick={() => setDeleteTarget(full)} className="rounded p-1 text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer" title="删除">
                            <Trash2 className="size-3" />
                          </button>
                        </div>
                      )}
                    </>
                  )}
                </div>
              )
            })
          )}
        </div>
      </div>

      <div className="flex h-1/2 min-w-0 flex-1 flex-col bg-card md:h-full">
        <FilePreviewPane nodeIp={nodeIp} preview={preview} loading={loadingFile} />
      </div>
    </div>
  )
}
