import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ClipboardPaste,
  CornerDownLeft,
  Languages,
  Minus,
  Plus,
  Search,
  WrapText,
} from 'lucide-react';
import { appStore, useAppStore } from '@/core/store';
import type { StickyModifiers } from './engine';

export interface MobileKeyDockProps {
  modifiers: StickyModifiers;
  onModifiersChange: (next: StickyModifiers) => void;
  onSendData: (data: string) => void;
  onPaste: () => void;
  onToggleSearch: () => void;
  onFocusTerminal: () => void;
}

const CTRL_QUICK: ReadonlyArray<{ label: string; seq: string }> = [
  { label: '^C', seq: '\x03' },
  { label: '^D', seq: '\x04' },
  { label: '^Z', seq: '\x1a' },
  { label: '^L', seq: '\x0c' },
];

const KEY_BTN =
  'flex h-[36px] min-w-[36px] shrink-0 items-center justify-center gap-1 rounded-xl border px-2.5 ' +
  'font-mono text-[12px] font-semibold select-none transition-colors active:scale-[0.97] ' +
  'border-border/75 bg-secondary/95 text-foreground active:bg-accent ' +
  'dark:border-white/[0.09] dark:bg-[#1e1f26] dark:active:bg-[#2a2b34]';

const KEY_BTN_ACTIVE =
  'flex h-[36px] min-w-[36px] shrink-0 items-center justify-center gap-1 rounded-xl border px-2.5 ' +
  'font-mono text-[12px] font-semibold select-none transition-colors active:scale-[0.97] ' +
  'border-foreground bg-foreground text-background';

export function MobileKeyDock({
  modifiers,
  onModifiersChange,
  onSendData,
  onPaste,
  onToggleSearch,
  onFocusTerminal,
}: MobileKeyDockProps) {
  const { prefs } = useAppStore();
  const [kbInset, setKbInset] = useState(0);
  const [imeOpen, setImeOpen] = useState(false);
  const [imeText, setImeText] = useState('');
  const composingRef = useRef(false);
  const imeInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const vv = window.visualViewport;
    if (!vv) return;
    const sync = () => {
      const inset = Math.max(0, Math.round(window.innerHeight - (vv.height + vv.offsetTop)));
      setKbInset(inset > 40 ? inset : 0);
    };
    sync();
    vv.addEventListener('resize', sync);
    vv.addEventListener('scroll', sync);
    return () => {
      vv.removeEventListener('resize', sync);
      vv.removeEventListener('scroll', sync);
    };
  }, []);

  useEffect(() => {
    if (imeOpen) {
      window.setTimeout(() => imeInputRef.current?.focus(), 20);
    }
  }, [imeOpen]);

  const sendKey = (raw: string, allowMod = true) => {
    let out = raw;
    if (allowMod && (modifiers.ctrl || modifiers.alt)) {
      if (modifiers.ctrl && out.length === 1) {
        const code = out.toUpperCase().charCodeAt(0);
        if (code >= 64 && code <= 95) out = String.fromCharCode(code - 64);
      }
      if (modifiers.alt) out = `\x1b${out}`;
      onModifiersChange({ ctrl: false, alt: false });
    }
    onSendData(out);
    if (!imeOpen) onFocusTerminal();
  };

  const toggleCtrl = () => {
    onModifiersChange({ ctrl: !modifiers.ctrl, alt: modifiers.alt });
    onFocusTerminal();
  };

  const toggleAlt = () => {
    onModifiersChange({ ctrl: modifiers.ctrl, alt: !modifiers.alt });
    onFocusTerminal();
  };

  const sendIme = (withEnter: boolean) => {
    const payload = withEnter ? `${imeText}\r` : imeText;
    if (!payload) return;
    onSendData(payload);
    setImeText('');
    imeInputRef.current?.focus();
  };

  const handleImeKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (composingRef.current || e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'Enter') {
      e.preventDefault();
      sendIme(true);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      setImeOpen(false);
      onFocusTerminal();
    }
  };

  const bumpFont = (delta: number) => {
    const next = Math.max(10, Math.min(22, prefs.fontSize + delta));
    if (next !== prefs.fontSize) appStore.setPrefs({ fontSize: next });
  };

  const toggleReflow = () => {
    appStore.setPrefs({ mobileReflow: !prefs.mobileReflow });
  };

  const keepFocus = (e: PointerEvent) => e.preventDefault();

  return (
    <div
      data-mobile-terminal-dock=""
      className="kore-mobile-glass border-border/80 dark:border-white/[0.09] relative z-30 flex w-full shrink-0 flex-col border-t transition-[bottom] duration-100"
      style={
        kbInset > 0
          ? { position: 'fixed', left: 0, right: 0, bottom: `${kbInset}px`, paddingBottom: '4px' }
          : { paddingBottom: 'max(8px, env(safe-area-inset-bottom, 0px))' }
      }
    >
      {imeOpen && (
        <div className="border-border/70 dark:border-white/[0.07] flex items-center gap-1.5 border-b px-2 pt-1.5 pb-1.5">
          <input
            ref={imeInputRef}
            type="text"
            value={imeText}
            onChange={(e) => setImeText(e.target.value)}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
            }}
            onKeyDown={handleImeKeyDown}
            placeholder="中文输入（拼音 / 五笔）回车发送…"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            className="border-border/80 bg-card/90 text-foreground placeholder:text-muted-foreground focus:border-foreground/30 h-9 flex-1 rounded-xl border px-3 text-[13px] focus:outline-none dark:border-white/[0.09]"
          />
          <button
            type="button"
            onPointerDown={keepFocus}
            onClick={() => sendIme(false)}
            disabled={!imeText}
            className={`${KEY_BTN} font-sans px-2.5 disabled:opacity-40`}
            title="仅发送文本"
          >
            输入
          </button>
          <button
            type="button"
            onPointerDown={keepFocus}
            onClick={() => sendIme(true)}
            className={`${KEY_BTN_ACTIVE} font-sans px-2.5`}
            title="发送并回车"
          >
            <CornerDownLeft className="size-3.5" />
            发送
          </button>
        </div>
      )}

      <div className="no-scrollbar flex items-center gap-1.5 overflow-x-auto px-2 pt-1.5 pb-1">
        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={() => setImeOpen((v) => !v)}
          className={`${imeOpen ? KEY_BTN_ACTIVE : KEY_BTN} font-sans`}
          title="切换中文输入栏"
        >
          <Languages className="size-3.5" />
          <span>中文</span>
        </button>

        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b', false)} className={KEY_BTN}>
          Esc
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\t', false)} className={KEY_BTN}>
          Tab
        </button>
        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={toggleCtrl}
          className={modifiers.ctrl ? KEY_BTN_ACTIVE : KEY_BTN}
          aria-pressed={modifiers.ctrl}
        >
          Ctrl
        </button>

        {modifiers.ctrl &&
          CTRL_QUICK.map((item) => (
            <button
              key={item.label}
              type="button"
              onPointerDown={keepFocus}
              onClick={() => {
                onModifiersChange({ ctrl: false, alt: false });
                onSendData(item.seq);
                onFocusTerminal();
              }}
              className="flex h-[36px] shrink-0 items-center justify-center rounded-xl border border-[var(--claude)]/50 bg-[var(--claude)]/15 px-2.5 font-mono text-[12px] font-semibold text-[var(--claude)] active:scale-[0.97]"
            >
              {item.label}
            </button>
          ))}

        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={toggleAlt}
          className={modifiers.alt ? KEY_BTN_ACTIVE : KEY_BTN}
          aria-pressed={modifiers.alt}
        >
          Alt
        </button>

        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[A', false)} className={KEY_BTN} aria-label="Up">
          <ArrowUp className="size-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[B', false)} className={KEY_BTN} aria-label="Down">
          <ArrowDown className="size-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[D', false)} className={KEY_BTN} aria-label="Left">
          <ArrowLeft className="size-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[C', false)} className={KEY_BTN} aria-label="Right">
          <ArrowRight className="size-3.5" />
        </button>

        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[H', false)} className={KEY_BTN}>
          Home
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[F', false)} className={KEY_BTN}>
          End
        </button>

        {(['/', '-', '|', '~'] as const).map((ch) => (
          <button
            key={ch}
            type="button"
            onPointerDown={keepFocus}
            onClick={() => sendKey(ch)}
            className={KEY_BTN}
          >
            {ch}
          </button>
        ))}

        <button type="button" onPointerDown={keepFocus} onClick={onPaste} className={KEY_BTN} title="粘贴">
          <ClipboardPaste className="size-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={onToggleSearch} className={KEY_BTN} title="搜索 (⌘F)">
          <Search className="size-3.5" />
        </button>

        <div className="bg-border mx-0.5 h-5 w-px shrink-0" />

        <button type="button" onPointerDown={keepFocus} onClick={() => bumpFont(-1)} className={KEY_BTN} title="减小字号">
          <Minus className="size-3" />
        </button>
        <span className="text-muted-foreground shrink-0 px-0.5 font-mono text-[11px] tabular-nums select-none">
          {prefs.fontSize}
        </span>
        <button type="button" onPointerDown={keepFocus} onClick={() => bumpFont(1)} className={KEY_BTN} title="增大字号">
          <Plus className="size-3" />
        </button>

        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={toggleReflow}
          className={prefs.mobileReflow ? KEY_BTN_ACTIVE : KEY_BTN}
          title={prefs.mobileReflow ? '移动重排: 开' : '移动重排: 关'}
          aria-pressed={prefs.mobileReflow}
        >
          <WrapText className="size-3.5" />
        </button>
      </div>
    </div>
  );
}
