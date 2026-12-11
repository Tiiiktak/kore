import { isValidElement, useMemo, useState, type ReactNode } from 'react'
import ReactMarkdown, { type Components } from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { Check, Copy, WrapText } from 'lucide-react'
import { copyText } from '@/lib/clipboard'
import { highlightCode } from '@/lib/highlight'
import { cn } from '@/lib/utils'

const SAFE_PROTOCOLS = new Set(['http:', 'https:', 'mailto:'])

function stripControlChars(input: string): string {
  let out = ''
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i)
    if (code >= 0x20 && code !== 0x7f) out += input[i]
  }
  return out.trim()
}

function sanitizeUrl(raw: string): string {
  if (!raw) return ''
  const cleaned = stripControlChars(raw)
  if (!cleaned) return ''

  if (cleaned.startsWith('#')) return cleaned
  if (cleaned.startsWith('/') && !cleaned.startsWith('//')) return cleaned

  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(cleaned)
  if (schemeMatch) {
    const proto = schemeMatch[1].toLowerCase() + ':'
    return SAFE_PROTOCOLS.has(proto) ? cleaned : ''
  }

  if (!cleaned.startsWith('//') && !/^[^/?#]*:/.test(cleaned)) {
    return cleaned
  }

  return ''
}

function extractText(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(extractText).join('')
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return extractText(node.props.children)
  }
  return ''
}

// Theme-adaptive highlight.js token colors so code blocks stay legible and crisp
// on bg-chat-code-surface in BOTH light mode and dark mode (overriding github-dark.css defaults).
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
  '[&_.hljs-title\\.function_]:text-[#8250df] dark:[&_.hljs-title\\.function_]:text-[#d2a8ff]',
  '[&_.hljs-title\\.class_]:text-[#953800] dark:[&_.hljs-title\\.class_]:text-[#ffa657]',
  '[&_.hljs-attr]:text-[#0550ae] dark:[&_.hljs-attr]:text-[#79c0ff]',
  '[&_.hljs-attribute]:text-[#0550ae] dark:[&_.hljs-attribute]:text-[#79c0ff]',
  '[&_.hljs-literal]:text-[#0550ae] dark:[&_.hljs-literal]:text-[#79c0ff]',
  '[&_.hljs-meta]:text-[#0550ae] dark:[&_.hljs-meta]:text-[#79c0ff]',
  '[&_.hljs-number]:text-[#0550ae] dark:[&_.hljs-number]:text-[#79c0ff]',
  '[&_.hljs-operator]:text-[#0550ae] dark:[&_.hljs-operator]:text-[#79c0ff]',
  '[&_.hljs-variable]:text-[#953800] dark:[&_.hljs-variable]:text-[#ffa657]',
  '[&_.hljs-built_in]:text-[#953800] dark:[&_.hljs-built_in]:text-[#ffa657]',
  '[&_.hljs-symbol]:text-[#953800] dark:[&_.hljs-symbol]:text-[#ffa657]',
  '[&_.hljs-string]:text-[#0a3069] dark:[&_.hljs-string]:text-[#a5d6ff]',
  '[&_.hljs-regexp]:text-[#0a3069] dark:[&_.hljs-regexp]:text-[#a5d6ff]',
  '[&_.hljs-name]:text-[#116329] dark:[&_.hljs-name]:text-[#7ee787]',
  '[&_.hljs-selector-id]:text-[#0550ae] dark:[&_.hljs-selector-id]:text-[#79c0ff]',
  '[&_.hljs-selector-class]:text-[#0550ae] dark:[&_.hljs-selector-class]:text-[#79c0ff]',
  '[&_.hljs-addition]:text-chat-diff-added [&_.hljs-addition]:bg-[var(--diff-added-background)]',
  '[&_.hljs-deletion]:text-chat-diff-removed [&_.hljs-deletion]:bg-[var(--diff-removed-background)]',
)

function CodeBlock({ code, lang }: { code: string; lang: string }) {
  const [copied, setCopied] = useState(false)
  const [wrapped, setWrapped] = useState(false)
  const trimmed = code.endsWith('\n') ? code.slice(0, -1) : code
  const html = useMemo(() => highlightCode(trimmed, lang), [trimmed, lang])

  const onCopy = async () => {
    const ok = await copyText(trimmed)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1600)
    }
  }

  return (
    <div className="group/code relative my-3 min-w-0 max-w-full overflow-hidden rounded-xl border border-chat-code-border bg-chat-code-surface">
      <div className="flex h-9 items-center justify-between gap-2 border-b border-chat-code-border/70 px-3.5">
        <span className="truncate font-sans text-xs text-chat-foreground-faint">
          {lang || 'code'}
        </span>
        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={() => setWrapped((v) => !v)}
            aria-label={wrapped ? '关闭自动换行' : '开启自动换行'}
            aria-pressed={wrapped}
            title={wrapped ? '关闭自动换行' : '自动换行'}
            className={cn(
              'flex size-7 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground',
              wrapped && 'bg-accent text-chat-foreground',
            )}
          >
            <WrapText className="size-3.5" />
          </button>
          <button
            type="button"
            onClick={onCopy}
            aria-label="复制代码"
            title="复制代码"
            className="inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-xs text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            {copied ? <Check className="size-3.5 text-[var(--ok)]" /> : <Copy className="size-3.5" />}
            <span>{copied ? '已复制' : '复制'}</span>
          </button>
        </div>
      </div>

      <div className={cn('scrollbar-sleek', wrapped ? 'overflow-x-hidden' : 'overflow-x-auto')}>
        <pre
          className={cn(
            'm-0 bg-transparent px-4 py-3 font-mono text-[13px] leading-[1.6] text-chat-foreground',
            wrapped ? 'whitespace-pre-wrap [overflow-wrap:anywhere]' : 'whitespace-pre',
            CODE_SYNTAX_CLASSES,
          )}
        >
          <code dangerouslySetInnerHTML={{ __html: html }} />
        </pre>
      </div>
    </div>
  )
}

const markdownComponents: Components = {
  pre({ children }) {
    if (isValidElement<{ className?: string; children?: ReactNode }>(children)) {
      const className = children.props.className || ''
      const langMatch = /language-([^\s]+)/.exec(className)
      const lang = langMatch ? langMatch[1] : ''
      const raw = extractText(children.props.children)
      return <CodeBlock code={raw} lang={lang} />
    }
    return <CodeBlock code={extractText(children)} lang="" />
  },
  code({ className, children, ...props }) {
    return (
      <code
        className={cn(
          'rounded-[6px] bg-[var(--chat-inline-code-bg,var(--chat-inline-code-surface))] px-1.5 py-[0.12em] font-mono text-[0.87em] text-[var(--chat-inline-code-fg,var(--chat-foreground-strong))] break-words',
          className,
        )}
        {...props}
      >
        {children}
      </code>
    )
  },
  a({ href, children }) {
    if (!href) {
      return <span className="text-chat-foreground-faint underline decoration-dotted">{children}</span>
    }
    const isExternal = href.startsWith('http://') || href.startsWith('https://')
    return (
      <a
        href={href}
        target={isExternal ? '_blank' : undefined}
        rel={isExternal ? 'noopener noreferrer' : undefined}
        className="text-[var(--info)] underline decoration-[var(--info)]/40 underline-offset-2 break-words transition-colors hover:decoration-[var(--info)]"
      >
        {children}
      </a>
    )
  },
  img({ src, alt }) {
    if (!src) return alt ? <span className="text-xs text-chat-foreground-faint">[{alt}]</span> : null
    return (
      <img
        src={src}
        alt={alt || ''}
        loading="lazy"
        className="my-2.5 max-h-96 max-w-full rounded-xl border border-chat-code-border object-contain"
      />
    )
  },
  table({ children }) {
    return (
      <div className="scrollbar-sleek my-3 overflow-x-auto rounded-xl border border-chat-code-border">
        <table className="w-full border-collapse text-left text-[13px]">{children}</table>
      </div>
    )
  },
  thead({ children }) {
    return <thead className="bg-chat-code-surface text-chat-foreground-strong">{children}</thead>
  },
  tr({ children }) {
    return <tr className="border-b border-chat-code-border last:border-b-0">{children}</tr>
  },
  th({ children }) {
    return <th className="px-3 py-2 font-medium whitespace-nowrap">{children}</th>
  },
  td({ children }) {
    return <td className="px-3 py-2 align-top text-chat-foreground">{children}</td>
  },
  blockquote({ children }) {
    return (
      <blockquote className="my-2.5 border-l-2 border-border pl-3.5 text-chat-foreground-faint [&>p:last-child]:mb-0">
        {children}
      </blockquote>
    )
  },
  h1({ children }) {
    return (
      <h1 className="mt-5 mb-2.5 text-[19px] font-semibold tracking-tight text-chat-foreground-strong first:mt-0">
        {children}
      </h1>
    )
  },
  h2({ children }) {
    return (
      <h2 className="mt-4.5 mb-2 text-[17px] font-semibold tracking-tight text-chat-foreground-strong first:mt-0">
        {children}
      </h2>
    )
  },
  h3({ children }) {
    return (
      <h3 className="mt-4 mb-1.5 text-[15.5px] font-semibold text-chat-foreground-strong first:mt-0">
        {children}
      </h3>
    )
  },
  h4({ children }) {
    return (
      <h4 className="mt-3 mb-1 text-[14.5px] font-semibold text-chat-foreground-strong first:mt-0">
        {children}
      </h4>
    )
  },
  strong({ children }) {
    return <strong className="font-semibold text-chat-foreground-strong">{children}</strong>
  },
  p({ children }) {
    return <p className="mb-2.5 last:mb-0">{children}</p>
  },
  ul({ children }) {
    return <ul className="mb-2.5 list-disc space-y-1 pl-5 last:mb-0">{children}</ul>
  },
  ol({ children }) {
    return <ol className="mb-2.5 list-decimal space-y-1 pl-5 last:mb-0">{children}</ol>
  },
  li({ children }) {
    return <li className="leading-[1.65]">{children}</li>
  },
  hr() {
    return <hr className="my-4 border-border/70" />
  },
  input({ type, checked, ...props }) {
    if (type === 'checkbox') {
      return (
        <input
          type="checkbox"
          checked={!!checked}
          readOnly
          disabled
          className="mr-1.5 align-middle accent-foreground"
        />
      )
    }
    return <input type={type} {...props} />
  },
}

const REMARK_PLUGINS = [remarkGfm]

export function MarkdownMessage({
  content,
  className,
}: {
  content: string
  className?: string
}) {
  return (
    <div className={cn('min-w-0 text-[14px] leading-[1.65] break-words text-chat-foreground', className)}>
      <ReactMarkdown
        remarkPlugins={REMARK_PLUGINS}
        urlTransform={(url) => sanitizeUrl(url)}
        components={markdownComponents}
      >
        {content}
      </ReactMarkdown>
    </div>
  )
}
