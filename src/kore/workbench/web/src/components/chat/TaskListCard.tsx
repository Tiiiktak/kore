import { useMemo, useState } from 'react'
import { ChevronRight, Circle, CircleCheck, CircleDot, ListChecks } from 'lucide-react'
import type { TaskListEvent, TaskListItem } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

interface TaskChange {
  kind: 'added' | 'started' | 'finished' | 'reset' | 'updated' | 'removed'
  task: TaskListItem
}

function taskLabel(task: TaskListItem): string {
  if (task.status === 'in_progress' && task.active_form?.trim()) {
    return task.active_form.trim()
  }
  return task.content
}

function diffTaskLists(previous: TaskListItem[], current: TaskListItem[]): TaskChange[] {
  const prevByKey = new Map<string, TaskListItem>()
  for (const t of previous) {
    prevByKey.set(t.id || t.content, t)
  }
  const curKeys = new Set<string>()
  const changes: TaskChange[] = []

  for (const t of current) {
    const k = t.id || t.content
    curKeys.add(k)
    const old = prevByKey.get(k)
    if (!old) {
      changes.push({ kind: 'added', task: t })
    } else if (old.status !== t.status) {
      if (t.status === 'completed') changes.push({ kind: 'finished', task: t })
      else if (t.status === 'in_progress') changes.push({ kind: 'started', task: t })
      else changes.push({ kind: 'reset', task: t })
    } else if (old.content !== t.content) {
      changes.push({ kind: 'updated', task: t })
    }
  }
  for (const old of previous) {
    const k = old.id || old.content
    if (!curKeys.has(k)) changes.push({ kind: 'removed', task: old })
  }
  return changes
}

function changePrefix(kind: TaskChange['kind']): string {
  switch (kind) {
    case 'added':
      return '新增'
    case 'started':
      return '开始'
    case 'finished':
      return '完成'
    case 'reset':
      return '重置'
    case 'removed':
      return '移除'
    default:
      return '更新'
  }
}

function TaskRow({ task, prefix }: { task: TaskListItem; prefix?: string }) {
  const Icon =
    task.status === 'completed'
      ? CircleCheck
      : task.status === 'in_progress'
        ? CircleDot
        : Circle
  return (
    <li
      className={cn(
        'flex items-start gap-1.5 text-xs leading-relaxed',
        task.status === 'in_progress' && 'font-medium text-chat-foreground-strong',
        task.status === 'completed' && 'text-chat-foreground-faint',
        task.status === 'pending' && 'text-chat-foreground',
      )}
    >
      <Icon
        aria-hidden
        className={cn(
          'mt-0.5 size-3.5 shrink-0',
          task.status === 'completed' && 'text-[var(--ok)]',
          task.status === 'in_progress' && 'text-[var(--st-busy)]',
          task.status === 'pending' && 'text-chat-foreground-faint',
        )}
      />
      <span
        className={cn(
          'min-w-0 whitespace-pre-wrap break-words',
          !prefix && task.status === 'completed' && 'line-through opacity-75',
        )}
      >
        {prefix ? `${prefix}：${taskLabel(task)}` : taskLabel(task)}
      </span>
    </li>
  )
}

/**
 * Orca-style TaskList display (`TodoWrite` / `TaskCreate` / `TaskUpdate` / `update_steps`).
 * - `inline`: shows diffed updates (when previous list exists) + expandable full checklist.
 * - `composer`: compact collapsible strip docked above the composer showing `completed/total`.
 */
export function TaskListCard({
  event,
  previous,
  presentation = 'inline',
}: {
  event: TaskListEvent
  previous?: TaskListEvent
  presentation?: 'inline' | 'composer'
}) {
  const [open, setOpen] = useState(false)
  const tasks = event.tasks || []
  const completed = useMemo(
    () => tasks.filter((t) => t.status === 'completed').length,
    [tasks],
  )
  const inProgress = useMemo(
    () => tasks.find((t) => t.status === 'in_progress'),
    [tasks],
  )

  if (presentation === 'composer') {
    if (tasks.length === 0) return null
    return (
      <div className="mb-2 overflow-hidden rounded-xl border border-chat-composer-border bg-chat-composer-surface/85">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs text-chat-foreground-faint transition-colors hover:bg-accent/60 hover:text-chat-foreground"
        >
          <ListChecks aria-hidden className="size-3.5 shrink-0" />
          <span className="shrink-0 font-medium text-chat-foreground">任务清单</span>
          {inProgress && (
            <span className="min-w-0 flex-1 truncate text-[11.5px] text-chat-foreground-faint">
              · {taskLabel(inProgress)}
            </span>
          )}
          {!inProgress && <span className="flex-1" />}
          <span className="shrink-0 font-mono text-[11px] tabular-nums">
            {completed}/{tasks.length}
          </span>
          <ChevronRight
            aria-hidden
            className={cn('size-3.5 shrink-0 transition-transform', open && 'rotate-90')}
          />
        </button>
        {open && (
          <div className="scrollbar-sleek max-h-44 overflow-y-auto border-t border-border/60 px-3 py-2">
            <ul className="space-y-1">
              {tasks.map((task, idx) => (
                <TaskRow key={`${task.id || task.content}:${idx}`} task={task} />
              ))}
            </ul>
            {event.explanation && (
              <p className="mt-1.5 whitespace-pre-wrap break-words text-[11px] text-chat-foreground-faint">
                {event.explanation}
              </p>
            )}
          </div>
        )}
      </div>
    )
  }

  const changes = previous ? diffTaskLists(previous.tasks || [], tasks) : null

  return (
    <div className="space-y-1 py-1 text-chat-foreground-faint">
      <div className="flex items-center gap-1.5 text-xs">
        <ListChecks aria-hidden className="size-3.5 shrink-0" />
        <span className="font-medium text-chat-foreground">任务清单</span>
        <span className="font-mono text-[11px] tabular-nums">
          {completed}/{tasks.length}
        </span>
      </div>

      {changes ? (
        <>
          {changes.length > 0 ? (
            <ul className="space-y-1 pl-0.5 pt-0.5">
              {changes.map((c, idx) => (
                <TaskRow
                  key={`${c.kind}:${c.task.id || c.task.content}:${idx}`}
                  task={c.task}
                  prefix={changePrefix(c.kind)}
                />
              ))}
            </ul>
          ) : (
            <p className="pl-5 text-xs text-chat-foreground-faint">任务列表无变化</p>
          )}
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className="inline-flex items-center gap-1 rounded py-0.5 text-[11.5px] text-chat-foreground-faint transition-colors hover:text-chat-foreground"
          >
            <span>完整任务列表</span>
            <ChevronRight
              aria-hidden
              className={cn('size-3 transition-transform', open && 'rotate-90')}
            />
          </button>
          {open && (
            <ul className="space-y-1 border-l border-border/70 pl-3 pt-0.5">
              {tasks.map((task, idx) => (
                <TaskRow key={`${task.id || task.content}:${idx}`} task={task} />
              ))}
            </ul>
          )}
        </>
      ) : (
        <ul className="space-y-1 pl-0.5 pt-0.5">
          {tasks.map((task, idx) => (
            <TaskRow key={`${task.id || task.content}:${idx}`} task={task} />
          ))}
        </ul>
      )}

      {event.explanation && (
        <p className="whitespace-pre-wrap break-words pl-5 text-[11.5px] text-chat-foreground-faint">
          {event.explanation}
        </p>
      )}
    </div>
  )
}
