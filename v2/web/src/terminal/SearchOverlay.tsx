import type { KeyboardEvent, RefObject } from 'react';
import { CaseSensitive, ChevronDown, ChevronUp, Regex, X } from 'lucide-react';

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
      e.stopPropagation();
      onClose();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      e.stopPropagation();
      if (e.shiftKey) onPrev();
      else onNext();
    }
  };

  const countLabel = !query
    ? ''
    : matchCount > 0
      ? `${matchIdx >= 0 ? matchIdx + 1 : 1}/${matchCount}`
      : '0/0';

  return (
    <div
      role="search"
      aria-label="终端搜索"
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        }
      }}
      className="bg-popover/95 text-popover-foreground border-border/80 dark:border-white/[0.12] absolute top-2 right-2 left-2 z-30 flex max-w-[calc(100%-16px)] items-center gap-0.5 rounded-[14px] border px-2 py-1 shadow-lg backdrop-blur-md sm:right-3 sm:left-auto sm:w-[min(430px,calc(100%-24px))] sm:gap-1"
    >
      <input
        ref={inputRef}
        type="text"
        value={query}
        aria-label="搜索终端输出"
        onChange={(e) => onQueryChange(e.target.value)}
        onKeyDown={onKeyDown}
        placeholder="搜索终端输出…"
        className="text-foreground placeholder:text-muted-foreground focus-visible:ring-ring h-8 min-w-0 flex-1 rounded-md bg-transparent px-1.5 font-mono text-[12px] outline-none focus-visible:ring-2"
      />
      {countLabel && (
        <span
          aria-live="polite"
          className={`min-w-[30px] shrink-0 text-right font-mono text-[11px] tabular-nums ${
            matchCount === 0 ? 'text-rose-600 dark:text-rose-400' : 'text-muted-foreground'
          }`}
        >
          {countLabel}
        </span>
      )}
      <div className="bg-border mx-0.5 h-4 w-px shrink-0" />
      <button
        type="button"
        onClick={onToggleCase}
        aria-pressed={caseSensitive}
        aria-label="区分大小写"
        title="区分大小写"
        className={`focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0 ${
          caseSensitive
            ? 'bg-foreground text-background'
            : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground'
        }`}
      >
        <CaseSensitive className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onToggleRegex}
        aria-pressed={useRegex}
        aria-label="正则表达式"
        title="正则表达式"
        className={`focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0 ${
          useRegex
            ? 'bg-foreground text-background'
            : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground'
        }`}
      >
        <Regex className="size-3.5" />
      </button>
      <div className="bg-border mx-0.5 h-4 w-px shrink-0" />
      <button
        type="button"
        onClick={onPrev}
        disabled={!query}
        aria-label="上一个匹配"
        title="上一个 (Shift+Enter)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none disabled:opacity-35 sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <ChevronUp className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onNext}
        disabled={!query}
        aria-label="下一个匹配"
        title="下一个 (Enter)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none disabled:opacity-35 sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <ChevronDown className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onClose}
        aria-label="关闭搜索"
        title="关闭 (Esc)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <X className="size-3.5" />
      </button>
    </div>
  );
}
