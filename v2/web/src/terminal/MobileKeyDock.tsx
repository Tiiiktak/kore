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
  'shrink-0 h-8 min-w-[34px] px-2 rounded-md text-[12px] font-medium select-none ' +
  'flex items-center justify-center gap-1 border transition-colors active:scale-95 ' +
  'bg-[var(--bg-elevated)] border-[var(--border)] text-[var(--text)]';

const KEY_BTN_ACTIVE =
  'shrink-0 h-8 min-w-[34px] px-2 rounded-md text-[12px] font-semibold select-none ' +
  'flex items-center justify-center gap-1 border transition-colors active:scale-95 ' +
  'bg-[var(--brand)] border-[var(--brand)] text-white';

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
      className="z-30 w-full border-t border-[var(--border)] bg-[var(--bg-rail)]/95 backdrop-blur-md transition-[bottom] duration-100"
      style={
        kbInset > 0
          ? { position: 'fixed', left: 0, right: 0, bottom: `${kbInset}px`, paddingBottom: '4px' }
          : { paddingBottom: 'max(4px, env(safe-area-inset-bottom))' }
      }
    >
      {imeOpen && (
        <div className="flex items-center gap-1.5 px-2 pt-1.5 pb-1 border-b border-[var(--border)]">
          <input
            ref={imeInputRef}
            type="text"
            value={imeText}
            onChange={(e) => setImeText(e.target.value)}
            onCompositionStart={() => { composingRef.current = true; }}
            onCompositionEnd={() => { composingRef.current = false; }}
            onKeyDown={handleImeKeyDown}
            placeholder="中文输入（拼音 / 五笔）回车发送…"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            className="flex-1 h-8 px-2.5 rounded-md text-[13px] bg-[var(--bg-canvas)] border border-[var(--border)] text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none focus:border-[var(--brand)]"
          />
          <button
            type="button"
            onPointerDown={keepFocus}
            onClick={() => sendIme(false)}
            disabled={!imeText}
            className={`${KEY_BTN} px-2.5 disabled:opacity-40`}
            title="仅发送文本"
          >
            输入
          </button>
          <button
            type="button"
            onPointerDown={keepFocus}
            onClick={() => sendIme(true)}
            className={`${KEY_BTN_ACTIVE} px-2.5`}
            title="发送并回车"
          >
            <CornerDownLeft className="w-3.5 h-3.5" />
            发送
          </button>
        </div>
      )}

      <div className="flex items-center gap-1 px-1.5 pt-1.5 pb-1 overflow-x-auto no-scrollbar">
        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={() => setImeOpen((v) => !v)}
          className={imeOpen ? KEY_BTN_ACTIVE : KEY_BTN}
          title="切换中文输入栏"
        >
          <Languages className="w-3.5 h-3.5" />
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
              className="shrink-0 h-8 px-2 rounded-md text-[12px] font-mono font-semibold border border-[var(--brand)]/50 bg-[var(--brand)]/15 text-[var(--brand)] active:scale-95"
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
          <ArrowUp className="w-3.5 h-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[B', false)} className={KEY_BTN} aria-label="Down">
          <ArrowDown className="w-3.5 h-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[D', false)} className={KEY_BTN} aria-label="Left">
          <ArrowLeft className="w-3.5 h-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={() => sendKey('\x1b[C', false)} className={KEY_BTN} aria-label="Right">
          <ArrowRight className="w-3.5 h-3.5" />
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
            className={`${KEY_BTN} font-mono`}
          >
            {ch}
          </button>
        ))}

        <button type="button" onPointerDown={keepFocus} onClick={onPaste} className={KEY_BTN} title="粘贴">
          <ClipboardPaste className="w-3.5 h-3.5" />
        </button>
        <button type="button" onPointerDown={keepFocus} onClick={onToggleSearch} className={KEY_BTN} title="搜索 (⌘F)">
          <Search className="w-3.5 h-3.5" />
        </button>

        <div className="w-px h-5 bg-[var(--border)] mx-0.5 shrink-0" />

        <button type="button" onPointerDown={keepFocus} onClick={() => bumpFont(-1)} className={KEY_BTN} title="减小字号">
          <Minus className="w-3 h-3" />
        </button>
        <span className="shrink-0 text-[11px] font-mono text-[var(--text-muted)] px-0.5 select-none">
          {prefs.fontSize}
        </span>
        <button type="button" onPointerDown={keepFocus} onClick={() => bumpFont(1)} className={KEY_BTN} title="增大字号">
          <Plus className="w-3 h-3" />
        </button>

        <button
          type="button"
          onPointerDown={keepFocus}
          onClick={toggleReflow}
          className={prefs.mobileReflow ? KEY_BTN_ACTIVE : KEY_BTN}
          title={prefs.mobileReflow ? '移动重排: 开' : '移动重排: 关'}
          aria-pressed={prefs.mobileReflow}
        >
          <WrapText className="w-3.5 h-3.5" />
        </button>
      </div>
    </div>
  );
}
