import { useCallback, useEffect, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import { AlertCircle, Check, Copy, Loader2, Moon, Play, Upload, WifiOff } from 'lucide-react';
import { toast } from 'sonner';
import type { SessionBlock } from '@/core/types';
import { uploadFileToSession, wakeBlock } from '@/core/api';
import { copyToClipboard, readClipboardText } from '@/core/clipboard';
import { appStore, useAppStore } from '@/core/store';
import { BrandMark } from '@/components/icons/BrandMark';
import { TerminalEngine, type StickyModifiers } from './engine';
import { syncTermCssVars } from './theme';
import { MobileKeyDock } from './MobileKeyDock';
import { SearchOverlay } from './SearchOverlay';
import { useKeyboardInset } from './useKeyboardInset';

export interface TerminalPaneProps {
  nodeIp: string;
  name: string;
  blockId?: string;
  cwd?: string;
  paneId: string;
  focused: boolean;
  visible: boolean;
  mobile: boolean;
  reloadKey?: number;
  session?: SessionBlock | null;
}

export function TerminalPane({
  nodeIp, name, blockId, cwd, paneId, focused, visible, mobile, reloadKey, session,
}: TerminalPaneProps) {
  const { prefs, wsState } = useAppStore();
  const kbInset = useKeyboardInset();
  const hostRef = useRef<HTMLDivElement | null>(null);
  const engineRef = useRef<TerminalEngine | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const dragDepthRef = useRef(0);

  const [ready, setReady] = useState(false);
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
    syncTermCssVars(prefs.theme);
  }, [prefs.theme]);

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
    setReady(false);
    setTermError(null);
    setHasSelection(false);
    const resolvedBlockId = blockId || session?.entity_id || name;
    const engine = new TerminalEngine({
      nodeIp, name, blockId: resolvedBlockId, paneId, mobile, visible, focused,
      prefs: {
        theme: prefs.theme,
        fontSize: prefs.fontSize,
        fontFamily: prefs.fontFamily,
        scrollback: prefs.scrollback,
        cursorStyle: prefs.cursorStyle,
        mobileReflow: prefs.mobileReflow,
      },
      callbacks: {
        onOpenSearch: openSearch,
        onSelectionChange: (has) => { setHasSelection(has); if (!has) setCopiedSel(false); },
        onSearchResults: (idx, count) => { setMatchIdx(idx); setMatchCount(count); },
        onError: (err) => {
          setTermError(err);
          if (err === null) setReady(true);
        },
        onModifiersConsumed: () => setModifiers({ ctrl: false, alt: false }),
        onEvent: (ev) => {
          if (ev.type === 'session_dormant') setRuntimeDormant(true);
          if (ev.type === 'session_woken') { setRuntimeDormant(false); setTermError(null); setReady(true); }
          if (resolvedBlockId) {
            appStore.recordTermEvent(resolvedBlockId, ev as unknown as Record<string, unknown>);
          }
        },
      },
    });
    engineRef.current = engine;
    const writeDisp = engine.term.onWriteParsed(() => setReady(true));
    engine.mount(el);
    return () => {
      writeDisp.dispose();
      engine.dispose();
      if (engineRef.current === engine) engineRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeIp, name, paneId, reloadKey, mobile]);

  useEffect(() => {
    engineRef.current?.applyPrefs({
      theme: prefs.theme,
      fontSize: prefs.fontSize,
      fontFamily: prefs.fontFamily,
      scrollback: prefs.scrollback,
      cursorStyle: prefs.cursorStyle,
      mobileReflow: prefs.mobileReflow,
    });
  }, [prefs.theme, prefs.fontSize, prefs.fontFamily, prefs.scrollback, prefs.cursorStyle, prefs.mobileReflow]);

  useEffect(() => { engineRef.current?.setVisible(visible); }, [visible]);
  useEffect(() => { engineRef.current?.setFocused(focused); }, [focused]);
  useEffect(() => { engineRef.current?.setStickyModifiers(modifiers); }, [modifiers]);

  useEffect(() => {
    const resolvedBlockId = blockId || session?.entity_id || name;
    const onTermAction = (ev: Event) => {
      const detail = (ev as CustomEvent<{ blockId?: string; paneId?: string; action?: 'clear' | 'reset' }>).detail;
      if (!detail) return;
      const matches =
        (detail.paneId && detail.paneId === paneId) ||
        (detail.blockId && detail.blockId === resolvedBlockId);
      if (!matches) return;
      if (detail.action === 'clear') engineRef.current?.clearTerminalLocal();
      else if (detail.action === 'reset') engineRef.current?.resetTerminalLocal();
    };
    window.addEventListener('kore:term-action', onTermAction);
    return () => window.removeEventListener('kore:term-action', onTermAction);
  }, [blockId, session?.entity_id, name, paneId]);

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
    if (!(await copyToClipboard(text))) {
      toast.error('剪贴板写入受限');
      return;
    }
    setCopiedSel(true);
    window.setTimeout(() => {
      setCopiedSel(false);
      engineRef.current?.clearSelection();
    }, 900);
  };

  const handleMobilePaste = async () => {
    const text = await readClipboardText();
    if (text === null) {
      toast.error('请长按终端或使用中文输入栏粘贴');
      return;
    }
    if (text) engineRef.current?.pasteText(text);
  };

  const connPill =
    wsState === 'offline'
      ? { tone: 'bad', text: '离线 · 可浏览本地历史' }
      : wsState === 'reconnecting' || wsState === 'connecting'
        ? { tone: 'warn', text: '正在重连…' }
        : null;

  return (
    <div
      className="relative flex size-full min-h-0 flex-col overflow-hidden bg-[var(--term-bg)] select-none"
      style={mobile && kbInset > 0 ? { paddingBottom: kbInset } : undefined}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onPasteCapture={handlePasteCapture}
    >
      <div className="relative min-h-0 flex-1 w-full overflow-hidden">
        {/* Main xterm host (exact padding & full-brightness Soft Onyx invariant) */}
        <div
          ref={hostRef}
          data-ready={ready ? 'true' : 'false'}
          className={
            'tw-host absolute inset-0 ' +
            (mobile && !prefs.mobileReflow ? 'overflow-x-auto overflow-y-hidden ' : 'overflow-hidden ') +
            "[&:not([data-ready='true'])_.xterm-cursor-layer]:opacity-0 [&_.xterm]:!bg-transparent [&_.xterm-viewport]:!bg-transparent " +
            (mobile ? '[&_.xterm]:px-1 [&_.xterm]:pt-0.5' : '[&_.xterm]:px-2.5 [&_.xterm]:pt-1.5')
          }
        />

        {/* Subtle BrandMark Connecting overlay (delayed 300ms via termLoadIn so fast local connects never flash) */}
        {!ready && !isDormant && !termError && (
          <div
            aria-hidden
            className="pointer-events-none absolute inset-0 z-[1] flex flex-col items-center justify-center gap-4 [animation:termLoadIn_.2s_ease_.3s_both]"
            style={{ transform: 'translateY(-5%)' }}
          >
            <BrandMark
              animate="loop"
              className="size-11 text-[var(--claude)] select-none"
              style={{
                filter: 'drop-shadow(0 0 7px color-mix(in oklch, var(--claude) 60%, transparent))',
              }}
            />
            <div className="text-muted-foreground text-[10px] font-medium tracking-[0.3em] uppercase">
              Connecting…
            </div>
          </div>
        )}

        {(connPill || termError || uploading) && (
          <div className="pointer-events-none absolute top-2 left-2.5 z-20 flex flex-wrap items-center gap-1.5">
            {connPill && (
              <div
                className={`bg-popover/95 inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11px] font-medium shadow-sm backdrop-blur-md ${
                  connPill.tone === 'bad'
                    ? 'border-bad/40 text-bad'
                    : 'border-warn/40 text-warn'
                }`}
              >
                {connPill.tone === 'bad' ? (
                  <WifiOff className="size-3" />
                ) : (
                  <span className="bg-warn size-1.5 animate-pulse rounded-full" />
                )}
                <span>{connPill.text}</span>
              </div>
            )}
            {uploading && (
              <div className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[11.5px] shadow-lg backdrop-blur-md">
                <Loader2 className="size-3.5 animate-spin text-sky-500 dark:text-sky-400" />
                <span>上传文件中…</span>
              </div>
            )}
            {termError && !connPill && (
              <div className="border-bad/40 bg-popover/95 text-bad inline-flex max-w-[320px] items-center gap-1.5 truncate rounded-full border px-2.5 py-1 text-[11px] font-medium shadow-sm backdrop-blur-md">
                <AlertCircle className="size-3 shrink-0" />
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
          <div className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] absolute right-3 bottom-3 z-20 flex items-center gap-1 rounded-full border p-1 text-[11.5px] shadow-lg backdrop-blur-md">
            <button
              type="button"
              onPointerDown={(e) => e.preventDefault()}
              onClick={() => void handleCopySelection()}
              className="bg-foreground/10 text-foreground hover:bg-foreground/16 inline-flex min-h-[28px] items-center gap-1.5 rounded-full px-2.5 font-medium transition-colors touch:min-h-[36px]"
            >
              {copiedSel ? <Check className="text-ok size-3.5" /> : <Copy className="size-3.5" />}
              <span>{copiedSel ? '已复制' : '复制选区'}</span>
            </button>
          </div>
        )}

        {dragging && (
          <div className="pointer-events-none absolute inset-2 z-30 flex flex-col items-center justify-center gap-2 rounded-[12px] border-2 border-dashed border-sky-500/70 bg-sky-500/15 text-sky-950 backdrop-blur-[2px] dark:bg-sky-950/40 dark:text-sky-100">
            <Upload className="size-7 text-sky-600 dark:text-sky-300" />
            <div className="text-[13px] font-medium">松开上传文件并插入转义路径</div>
            {effectiveCwd && (
              <div className="max-w-[80%] truncate font-mono text-[11px] text-sky-800/80 dark:text-sky-200/80">
                {effectiveCwd}
              </div>
            )}
          </div>
        )}

        {isDormant && (
          <div className="pointer-events-none absolute inset-x-0 bottom-3 z-[25] flex justify-center px-3">
            <div
              role="status"
              aria-live="polite"
              className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.12] pointer-events-auto flex max-w-full items-center gap-2 rounded-full border py-1 pr-1 pl-2.5 text-[11.5px] shadow-xl backdrop-blur-md"
            >
              <span className="text-st-dormant bg-st-dormant-bg inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10.5px] font-semibold">
                <Moon className="size-3 shrink-0" aria-hidden />
                <span>已休眠</span>
              </span>
              <span className="text-muted-foreground hidden shrink-0 sm:inline">历史已保留</span>
              {effectiveCwd && (
                <>
                  <span aria-hidden className="bg-border/80 hidden h-3.5 w-px shrink-0 sm:inline-block" />
                  <span className="text-foreground/85 hidden min-w-0 truncate font-mono text-[11px] md:inline">
                    {effectiveCwd}
                  </span>
                </>
              )}
              <button
                type="button"
                disabled={waking}
                onClick={(e) => {
                  e.stopPropagation();
                  void handleWake();
                }}
                onMouseDown={(e) => e.preventDefault()}
                className="bg-st-dormant text-background inline-flex min-h-[26px] shrink-0 items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium transition-opacity hover:opacity-90 disabled:opacity-70 touch:min-h-[34px]"
              >
                {waking ? (
                  <Loader2 className="size-3 shrink-0 animate-spin" aria-hidden />
                ) : (
                  <Play className="size-3 shrink-0 fill-current" aria-hidden />
                )}
                <span className="sm:hidden">{waking ? '正在唤醒…' : '点击唤醒'}</span>
                <span className="hidden sm:inline">
                  {waking ? '正在唤醒…' : '按任意键或点击唤醒'}
                </span>
              </button>
            </div>
          </div>
        )}
      </div>

      {mobile && visible && (
        <MobileKeyDock
          kbInset={kbInset}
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
