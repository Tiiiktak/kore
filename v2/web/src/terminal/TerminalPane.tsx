import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import { AlertCircle, Check, Copy, Loader2, Play, Upload, WifiOff } from 'lucide-react';
import { toast } from 'sonner';
import type { SessionBlock } from '@/core/types';
import { uploadFileToSession, wakeBlock } from '@/core/api';
import { appStore, useAppStore } from '@/core/store';
import { BrandMark } from '@/components/icons/BrandMark';
import { TerminalEngine, type StickyModifiers } from './engine';
import { MobileKeyDock } from './MobileKeyDock';
import { SearchOverlay } from './SearchOverlay';

export interface TerminalPaneProps {
  nodeIp: string;
  name: string;
  cwd?: string;
  paneId: string;
  focused: boolean;
  visible: boolean;
  mobile: boolean;
  reloadKey?: number;
  session?: SessionBlock | null;
}

export function TerminalPane({
  nodeIp, name, cwd, paneId, focused, visible, mobile, reloadKey, session,
}: TerminalPaneProps) {
  const { prefs, wsState } = useAppStore();
  const hostRef = useRef<HTMLDivElement | null>(null);
  const engineRef = useRef<TerminalEngine | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const dragDepthRef = useRef(0);

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [useRegex, setUseRegex] = useState(false);
  const [matchIdx, setMatchIdx] = useState(-1);
  const [matchCount, setMatchCount] = useState(0);

  const [hasSelection, setHasSelection] = useState(false);
  const [copiedSel, setCopiedSel] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [termError, setTermError] = useState<string | null>(null);
  const [runtimeDormant, setRuntimeDormant] = useState(false);
  const [waking, setWaking] = useState(false);
  const [modifiers, setModifiers] = useState<StickyModifiers>({ ctrl: false, alt: false });

  const isDormant = Boolean(session?.dormant || session?.state === 'dormant' || runtimeDormant);
  const effectiveCwd = cwd || session?.live_cwd || session?.cwd;

  useEffect(() => {
    if (session && !session.dormant && session.state !== 'dormant') setRuntimeDormant(false);
  }, [session?.dormant, session?.state]);

  const openSearch = useCallback(() => {
    setSearchOpen(true);
    window.setTimeout(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    }, 10);
  }, []);

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
    engineRef.current?.clearSearch();
    engineRef.current?.focus();
  }, []);

  const handleWake = useCallback(async () => {
    if (waking) return;
    setWaking(true);
    try {
      const res = await wakeBlock(nodeIp, name);
      if (res.ok) {
        setRuntimeDormant(false);
        void appStore.refreshRoster();
        engineRef.current?.focus();
      } else {
        toast.error('唤醒会话失败');
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '唤醒会话失败');
    } finally {
      setWaking(false);
    }
  }, [nodeIp, name, waking]);

  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    setTermError(null);
    setHasSelection(false);
    const engine = new TerminalEngine({
      nodeIp, name, paneId, mobile, visible, focused,
      prefs: { theme: prefs.theme, fontSize: prefs.fontSize, fontFamily: prefs.fontFamily, mobileReflow: prefs.mobileReflow },
      callbacks: {
        onOpenSearch: openSearch,
        onSelectionChange: (has) => { setHasSelection(has); if (!has) setCopiedSel(false); },
        onSearchResults: (idx, count) => { setMatchIdx(idx); setMatchCount(count); },
        onError: (err) => setTermError(err),
        onModifiersConsumed: () => setModifiers({ ctrl: false, alt: false }),
        onEvent: (ev) => {
          if (ev.type === 'session_dormant') setRuntimeDormant(true);
          if (ev.type === 'session_woken') { setRuntimeDormant(false); setTermError(null); }
        },
      },
    });
    engineRef.current = engine;
    engine.mount(el);
    return () => {
      engine.dispose();
      if (engineRef.current === engine) engineRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeIp, name, paneId, reloadKey, mobile]);

  useEffect(() => {
    engineRef.current?.applyPrefs({ theme: prefs.theme, fontSize: prefs.fontSize, fontFamily: prefs.fontFamily, mobileReflow: prefs.mobileReflow });
  }, [prefs.theme, prefs.fontSize, prefs.fontFamily, prefs.mobileReflow]);

  useEffect(() => { engineRef.current?.setVisible(visible); }, [visible]);
  useEffect(() => { engineRef.current?.setFocused(focused); }, [focused]);
  useEffect(() => { engineRef.current?.setStickyModifiers(modifiers); }, [modifiers]);

  useEffect(() => {
    if (!isDormant || !focused || !visible || waking) return;
    const onKey = (ev: globalThis.KeyboardEvent) => {
      if (ev.isComposing || ev.metaKey || ev.ctrlKey || ev.altKey) return;
      if (['Shift', 'Control', 'Alt', 'Meta', 'CapsLock', 'Tab', 'Escape'].includes(ev.key)) return;
      ev.preventDefault();
      void handleWake();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [isDormant, focused, visible, waking, handleWake]);

  const runSearch = useCallback(
    (q: string, dir: 'next' | 'prev') => {
      engineRef.current?.search(q, dir, { caseSensitive, regex: useRegex });
    },
    [caseSensitive, useRegex],
  );

  useEffect(() => {
    if (searchOpen) runSearch(searchQuery, 'next');
  }, [searchOpen, searchQuery, caseSensitive, useRegex, runSearch]);

  const uploadFiles = useCallback(
    async (files: File[]) => {
      if (files.length === 0) return;
      setUploading(true);
      try {
        const paths: string[] = [];
        for (const file of files) {
          const res = await uploadFileToSession(file, nodeIp, name, effectiveCwd);
          paths.push(res.escaped_path || res.remote_path);
        }
        if (paths.length > 0) {
          engineRef.current?.sendText(`${paths.join(' ')} `);
          engineRef.current?.focus();
          toast.success(`已上传 ${files.length} 个文件并插入路径`);
        }
      } catch (err) {
        toast.error(err instanceof Error ? err.message : '文件上传失败');
      } finally {
        setUploading(false);
      }
    },
    [nodeIp, name, effectiveCwd],
  );

  const handleDragEnter = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    dragDepthRef.current += 1;
    setDragging(true);
  };

  const handleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
  };

  const handleDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setDragging(false);
  };

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    dragDepthRef.current = 0;
    setDragging(false);
    const files = Array.from(e.dataTransfer.files || []);
    if (files.length > 0) void uploadFiles(files);
  };

  const handlePasteCapture = (e: ClipboardEvent<HTMLDivElement>) => {
    const dt = e.clipboardData;
    if (!dt) return;
    const files: File[] = dt.files?.length
      ? Array.from(dt.files)
      : Array.from(dt.items || [])
          .filter((i) => i.kind === 'file')
          .map((i) => i.getAsFile())
          .filter((f): f is File => f !== null);
    if (files.length > 0) {
      e.preventDefault();
      e.stopPropagation();
      void uploadFiles(files);
    }
  };

  const handleCopySelection = async () => {
    const text = engineRef.current?.getSelection();
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedSel(true);
      window.setTimeout(() => {
        setCopiedSel(false);
        engineRef.current?.clearSelection();
      }, 900);
    } catch {
      toast.error('剪贴板写入受限');
    }
  };

  const handleMobilePaste = async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (text) engineRef.current?.pasteText(text);
    } catch {
      toast.error('请长按终端或使用中文输入栏粘贴');
    }
  };

  const connPill =
    wsState === 'offline'
      ? { tone: 'bad', text: '离线 · 可浏览本地历史' }
      : wsState === 'reconnecting' || wsState === 'connecting'
        ? { tone: 'warn', text: '正在重连…' }
        : null;

  return (
    <div
      className="relative flex flex-col w-full h-full min-h-0 overflow-hidden bg-[var(--bg-canvas)] select-none"
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onPasteCapture={handlePasteCapture}
    >
      <div className="relative flex-1 min-h-0 w-full overflow-hidden">
        <div
          ref={hostRef}
          className={`w-full h-full px-1.5 py-1 ${mobile && !prefs.mobileReflow ? 'overflow-x-auto' : 'overflow-hidden'}`}
        />

        {(connPill || termError || uploading) && (
          <div className="pointer-events-none absolute top-2 left-2.5 z-20 flex flex-wrap items-center gap-1.5">
            {connPill && (
              <div
                className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium border backdrop-blur-md shadow-sm ${
                  connPill.tone === 'bad'
                    ? 'bg-[var(--bg-elevated)]/90 border-[var(--bad)]/40 text-[var(--bad)]'
                    : 'bg-[var(--bg-elevated)]/90 border-[var(--warn)]/40 text-[var(--warn)]'
                }`}
              >
                {connPill.tone === 'bad' ? (
                  <WifiOff className="w-3 h-3" />
                ) : (
                  <span className="w-1.5 h-1.5 rounded-full bg-[var(--warn)] animate-pulse" />
                )}
                <span>{connPill.text}</span>
              </div>
            )}
            {uploading && (
              <div className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium border border-[var(--brand)]/40 bg-[var(--bg-elevated)]/90 text-[var(--brand)] backdrop-blur-md shadow-sm">
                <Loader2 className="w-3 h-3 animate-spin" />
                <span>上传文件中…</span>
              </div>
            )}
            {termError && !connPill && (
              <div className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium border border-[var(--bad)]/40 bg-[var(--bg-elevated)]/90 text-[var(--bad)] backdrop-blur-md shadow-sm max-w-[320px] truncate">
                <AlertCircle className="w-3 h-3 shrink-0" />
                <span className="truncate">{termError}</span>
              </div>
            )}
          </div>
        )}

        {searchOpen && (
          <SearchOverlay
            inputRef={searchInputRef}
            query={searchQuery}
            onQueryChange={setSearchQuery}
            caseSensitive={caseSensitive}
            onToggleCase={() => setCaseSensitive((v) => !v)}
            useRegex={useRegex}
            onToggleRegex={() => setUseRegex((v) => !v)}
            matchIdx={matchIdx}
            matchCount={matchCount}
            onPrev={() => runSearch(searchQuery, 'prev')}
            onNext={() => runSearch(searchQuery, 'next')}
            onClose={closeSearch}
          />
        )}

        {hasSelection && !isDormant && (
          <button
            type="button"
            onPointerDown={(e) => e.preventDefault()}
            onClick={() => void handleCopySelection()}
            className="absolute bottom-3 right-3 z-20 inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] font-medium border border-[var(--border)] bg-[var(--bg-elevated)]/95 text-[var(--text)] shadow-md hover:border-[var(--brand)]/60 hover:text-[var(--brand)] transition-colors backdrop-blur-md"
          >
            {copiedSel ? <Check className="w-3.5 h-3.5 text-[var(--ok)]" /> : <Copy className="w-3.5 h-3.5" />}
            <span>{copiedSel ? '已复制' : '复制选中'}</span>
          </button>
        )}

        {dragging && (
          <div className="pointer-events-none absolute inset-2 z-30 rounded-xl border-2 border-dashed border-[var(--brand)] bg-[var(--bg-canvas)]/85 backdrop-blur-sm flex flex-col items-center justify-center gap-2 text-[var(--text)]">
            <Upload className="w-7 h-7 text-[var(--brand)]" />
            <div className="text-[13px] font-medium">松开上传文件并注入转义路径</div>
            <div className="text-[11px] text-[var(--text-muted)]">{effectiveCwd || name}</div>
          </div>
        )}

        {isDormant && (
          <div className="absolute inset-0 z-25 bg-[var(--bg-canvas)]/82 backdrop-blur-sm flex flex-col items-center justify-center gap-3 p-6 text-center">
            <BrandMark animate={waking ? 'loop' : 'hover'} className="w-9 h-9" />
            <div className="space-y-1">
              <div className="text-[14px] font-semibold text-[var(--text)]">会话已休眠</div>
              <div className="text-[12px] text-[var(--text-muted)] max-w-[260px]">
                点击唤醒或按任意键立即恢复终端进程与历史上下文
              </div>
            </div>
            <button
              type="button"
              disabled={waking}
              onClick={() => void handleWake()}
              className="inline-flex items-center gap-1.5 px-4 py-2 rounded-lg text-[13px] font-medium bg-[var(--brand)] text-white hover:opacity-90 active:scale-[0.98] disabled:opacity-60 transition cursor-pointer shadow-sm"
            >
              {waking ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : <Play className="w-3.5 h-3.5 fill-current" />}
              <span>{waking ? '正在唤醒…' : '唤醒会话'}</span>
            </button>
          </div>
        )}
      </div>

      {mobile && visible && (
        <MobileKeyDock
          modifiers={modifiers}
          onModifiersChange={setModifiers}
          onSendData={(data) => engineRef.current?.sendText(data)}
          onPaste={() => void handleMobilePaste()}
          onToggleSearch={() => (searchOpen ? closeSearch() : openSearch())}
          onFocusTerminal={() => engineRef.current?.focus()}
        />
      )}
    </div>
  );
}
