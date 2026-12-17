import { useEffect, useState } from 'react'
import { toast } from 'sonner'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { renameSession } from '@/lib/session-actions'
import type { RenameTarget } from '@/lib/ui'

export type { RenameTarget }

// Set a display name (备注) for a session or machine. Empty = clear (revert to auto/raw name).
export function RenameDialog({
  target,
  onOpenChange,
  onSaved,
}: {
  target: RenameTarget | null
  onOpenChange: (v: boolean) => void
  onSaved: () => void
}) {
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (target) setName(target.current)
  }, [target])

  const save = async () => {
    if (!target || busy) return
    setBusy(true)
    try {
      await renameSession({
        kind: target.kind,
        key: target.key,
        name,
        onDone: onSaved,
      })
      onOpenChange(false)
    } catch (e) {
      toast.error('保存失败', { description: (e as Error).message })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={!!target} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[400px]">
        <DialogHeader>
          <DialogTitle>{target?.kind === 'node' ? '机器备注名' : '会话备注名'}</DialogTitle>
          <DialogDescription>
            {target?.kind === 'node'
              ? `仅修改看板中的显示名，不影响底层地址 ${target?.placeholder}。`
              : `同步更新会话标题与看板备注，留空则恢复自动标题（底层会话 ${target?.placeholder}）。`}
          </DialogDescription>
        </DialogHeader>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder={target?.placeholder}
          autoFocus
          maxLength={80}
          onKeyDown={(e) => e.key === 'Enter' && void save()}
        />
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button onClick={() => void save()} disabled={busy}>
            保存
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
