import type { KeyboardEvent, RefObject } from 'react';
import { ChevronDown, ChevronUp, X } from 'lucide-react';

export interface SearchOverlayProps {
  inputRef: RefObject<HTMLInputElement | null>;
  query: string;
  onQueryChange: (q: string) => void;
  caseSensitive: boolean;
  onToggleCase: () => void;
  useRegex: boolean;
  onToggleRegex: () => void;
  matchIdx: number;
  matchCount: number;
  onPrev: () => void;
  onNext: () => void;
  onClose: () => void;
}

export function SearchOverlay({
  inputRef,
  query,
  onQueryChange,
  caseSensitive,
  onToggleCase,
  useRegex,
  onToggleRegex,
  matchIdx,
  matchCount,
  onPrev,
  onNext,
  onClose,
}: SearchOverlayProps) {
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      onClose();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (e.shiftKey) onPrev();
      else onNext();
    }
  };

  return (
    <div className="absolute top-2 right-2.5 z-30 flex items-center gap-1 px-2 py-1 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)]/95 backdrop-blur-md shadow-lg">
      <input
        ref={inputRef}
        type="text"
        value={query}
        onChange={(e) => onQueryChange(e.target.value)}
        onKeyDown={onKeyDown}
        placeholder="搜索终端输出…"
        className="w-36 sm:w-44 h-6 px-1.5 text-[12px] bg-transparent text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
      />
      <span className="text-[11px] font-mono text-[var(--text-muted)] min-w-[38px] text-right pr-1">
        {query ? `${matchCount > 0 ? Math.max(0, matchIdx) + 1 : 0}/${matchCount}` : ''}
      </span>
      <button
        type="button"
        onClick={onToggleCase}
        className={`h-6 px-1.5 rounded text-[11px] font-mono border transition-colors ${
          caseSensitive
            ? 'bg-[var(--brand)]/20 border-[var(--brand)]/50 text-[var(--brand)]'
            : 'border-transparent text-[var(--text-muted)] hover:text-[var(--text)]'
        }`}
        title="区分大小写"
      >
        Aa
      </button>
      <button
        type="button"
        onClick={onToggleRegex}
        className={`h-6 px-1.5 rounded text-[11px] font-mono border transition-colors ${
          useRegex
            ? 'bg-[var(--brand)]/20 border-[var(--brand)]/50 text-[var(--brand)]'
            : 'border-transparent text-[var(--text-muted)] hover:text-[var(--text)]'
        }`}
        title="正则表达式"
      >
        .*
      </button>
      <button
        type="button"
        onClick={onPrev}
        className="h-6 w-6 rounded flex items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)]"
        title="上一个 (Shift+Enter)"
      >
        <ChevronUp className="w-3.5 h-3.5" />
      </button>
      <button
        type="button"
        onClick={onNext}
        className="h-6 w-6 rounded flex items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)]"
        title="下一个 (Enter)"
      >
        <ChevronDown className="w-3.5 h-3.5" />
      </button>
      <button
        type="button"
        onClick={onClose}
        className="h-6 w-6 rounded flex items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)]"
        title="关闭 (Esc)"
      >
        <X className="w-3.5 h-3.5" />
      </button>
    </div>
  );
}
