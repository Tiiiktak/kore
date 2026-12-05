import { isValidElement, useMemo, useState, type ReactNode } from 'react'
import ReactMarkdown, { type Components } from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { Check, Copy } from 'lucide-react'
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
  // Strip ASCII control characters and whitespace before scheme inspection
  const cleaned = stripControlChars(raw)
  if (!cleaned) return ''

  // Allow fragment anchors and single-slash root-relative paths (reject protocol-relative `//`)
  if (cleaned.startsWith('#')) return cleaned
  if (cleaned.startsWith('/') && !cleaned.startsWith('//')) return cleaned

  // Check explicit scheme
  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(cleaned)
  if (schemeMatch) {
    const proto = schemeMatch[1].toLowerCase() + ':'
    return SAFE_PROTOCOLS.has(proto) ? cleaned : ''
  }

  // Relative paths without scheme (no colon before first slash/query/hash)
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

function CodeBlock({ code, lang }: { code: string; lang: string }) {
  const [copied, setCopied] = useState(false)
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
    <div className="my-2.5 overflow-hidden rounded-lg border border-border bg-[var(--term-bg)] text-[#e6edf3]">
      <div className="flex items-center justify-between gap-2 border-b border-white/10 bg-white/[0.03] px-3 py-1.5">
        <span className="font-mono text-[11px] text-[#9da7b3]">{lang || 'code'}</span>
        <button
          type="button"
          onClick={onCopy}
          aria-label="复制代码"
          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[#9da7b3] transition-colors hover:bg-white/10 hover:text-white"
        >
          {copied ? <Check className="size-3 text-[#3fb950]" /> : <Copy className="size-3" />}
          <span>{copied ? '已复制' : '复制'}</span>
        </button>
      </div>
      <div className="overflow-x-auto">
        <pre className="hljs bg-transparent px-3 py-2.5 font-mono text-[12.5px] leading-[1.6] whitespace-pre">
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
          'rounded bg-muted px-1.5 py-0.5 font-mono text-[0.87em] text-foreground break-words',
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
      return <span className="text-muted-foreground underline decoration-dotted">{children}</span>
    }
    const isExternal = href.startsWith('http://') || href.startsWith('https://')
    return (
      <a
        href={href}
        target={isExternal ? '_blank' : undefined}
        rel={isExternal ? 'noopener noreferrer' : undefined}
        className="text-[var(--info)] underline underline-offset-2 break-words hover:opacity-80"
      >
        {children}
      </a>
    )
  },
  img({ src, alt }) {
    if (!src) return alt ? <span className="text-muted-foreground text-xs">[{alt}]</span> : null
    return (
      <img
        src={src}
        alt={alt || ''}
        loading="lazy"
        className="my-2 max-h-96 max-w-full rounded-lg border border-border object-contain"
      />
    )
  },
  table({ children }) {
    return (
      <div className="my-2.5 overflow-x-auto rounded-lg border border-border">
        <table className="w-full border-collapse text-left text-[13px]">{children}</table>
      </div>
    )
  },
  thead({ children }) {
    return <thead className="bg-muted/70 text-foreground">{children}</thead>
  },
  tr({ children }) {
    return <tr className="border-b border-border last:border-b-0">{children}</tr>
  },
  th({ children }) {
    return <th className="px-3 py-2 font-semibold whitespace-nowrap">{children}</th>
  },
  td({ children }) {
    return <td className="px-3 py-2 align-top">{children}</td>
  },
  blockquote({ children }) {
    return (
      <blockquote className="my-2.5 rounded-lg border border-border bg-muted/50 px-3.5 py-2 text-muted-foreground [&>p:last-child]:mb-0">
        {children}
      </blockquote>
    )
  },
  h1({ children }) {
    return <h1 className="mt-4 mb-2 text-[17px] font-semibold tracking-tight first:mt-0">{children}</h1>
  },
  h2({ children }) {
    return <h2 className="mt-3.5 mb-2 text-[15.5px] font-semibold tracking-tight first:mt-0">{children}</h2>
  },
  h3({ children }) {
    return <h3 className="mt-3 mb-1.5 text-[14.5px] font-semibold first:mt-0">{children}</h3>
  },
  h4({ children }) {
    return <h4 className="mt-2.5 mb-1 text-[14px] font-semibold first:mt-0">{children}</h4>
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
    return <li className="leading-[1.6]">{children}</li>
  },
  hr() {
    return <hr className="my-3 border-border" />
  },
  input({ type, checked, ...props }) {
    if (type === 'checkbox') {
      return (
        <input
          type="checkbox"
          checked={!!checked}
          readOnly
          disabled
          className="mr-1.5 align-middle accent-[var(--claude)]"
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
    <div className={cn('text-foreground min-w-0 text-[14px] leading-[1.65] break-words', className)}>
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
