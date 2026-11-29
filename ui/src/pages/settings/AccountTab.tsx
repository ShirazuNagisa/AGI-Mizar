import { useEffect, useRef, useState } from 'react'
import { toast } from 'sonner'
import type { AccountUser } from '@/api'
import { Button } from '@/components/ui/button'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Spinner } from '@/components/ui/spinner'
import { ListGroup, ListRow, ListValue } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { failureMessage } from '@/lib/utils'
import { LoginPanel } from '@/pages/settings/LoginPanel'

/**
 * The account this window talks to its servers with.
 *
 * Signing out asks first: the phone loses this computer until someone signs in
 * again, so the button opens a dialog rather than calling the relay immediately.
 */
export function AccountTab({
  account,
  serverConnected,
  busy,
  error,
  onLogin,
  onLogout,
  onGithubStart,
  onGithubExchange,
  onAppleStart,
  onAppleExchange,
}: {
  account: AccountUser | null
  serverConnected: boolean
  busy: boolean
  error: string | null
  onLogin: (identifier: string, password: string) => Promise<void>
  onLogout: () => Promise<void>
  onGithubStart: () => Promise<void>
  onGithubExchange: (handoff: string) => Promise<void>
  onAppleStart: () => Promise<void>
  onAppleExchange: (handoff: string) => Promise<void>
}) {
  const [dialogOpen, setDialogOpen] = useState(false)
  const [signingOut, setSigningOut] = useState(false)
  const [dialogError, setDialogError] = useState<string | null>(null)
  // Stays set across the render that drops the signed-in branch, so the toast
  // still fires after the account is gone.
  const armed = useRef(false)

  useEffect(() => {
    if (!armed.current || signingOut) return
    if (account === null) {
      armed.current = false
      setDialogOpen(false)
      toast.success('已退出登录')
      return
    }
    if (error) {
      armed.current = false
      setDialogError(error)
    }
  }, [account, error, signingOut])

  async function confirmSignOut() {
    armed.current = true
    setSigningOut(true)
    setDialogError(null)
    try {
      await onLogout()
    } catch (failure) {
      armed.current = false
      setDialogError(failureMessage(failure, '退出失败'))
    } finally {
      setSigningOut(false)
    }
  }

  return (
    <>
      {account === null ? (
        <LoginPanel
          serverConnected={serverConnected}
          busy={busy}
          error={error}
          onLogin={onLogin}
          onGithubStart={onGithubStart}
          onGithubExchange={onGithubExchange}
          onAppleStart={onAppleStart}
          onAppleExchange={onAppleExchange}
        />
      ) : (
        <>
          <ListGroup footer="这台电脑已作为设备登录；同一账户下的设备见「设置 → 设备与连接」。">
            <ListRow
              title="账户"
              trailing={<ListValue muted>{account.username}</ListValue>}
            />
            <ListRow
              title="邮箱"
              trailing={<ListValue muted selectable>{account.email ?? '—'}</ListValue>}
            />
            <ListRow
              title="订阅"
              trailing={<span className="text-sm text-muted-foreground">{planLabel(account)}</span>}
            />
          </ListGroup>
          <Button
            variant="outline"
            disabled={busy || signingOut}
            onClick={() => {
              setDialogError(null)
              setDialogOpen(true)
            }}
          >
            退出登录
          </Button>
        </>
      )}
      <SignOutDialog
        open={dialogOpen && account !== null}
        busy={signingOut}
        error={dialogError}
        onOpenChange={(next) => {
          if (signingOut) return
          setDialogOpen(next)
          if (!next) setDialogError(null)
        }}
        onConfirm={() => void confirmSignOut()}
      />
    </>
  )
}

function planLabel(account: AccountUser): string {
  if (account.plan !== 'paid') return '免费'
  return `付费${account.paidUntil === null ? '' : ` · 至 ${new Date(account.paidUntil).toLocaleDateString('zh-CN')}`}`
}

/** D1. Failure keeps the dialog open and shows the error under the description. */
function SignOutDialog({
  open,
  busy,
  error,
  onOpenChange,
  onConfirm,
}: {
  open: boolean
  busy: boolean
  error: string | null
  onOpenChange: (next: boolean) => void
  onConfirm: () => void
}) {
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>退出登录？</AlertDialogTitle>
          <AlertDialogDescription>
            这台电脑会退出账户，手机将不能再远程连接它，直到重新登录。
          </AlertDialogDescription>
        </AlertDialogHeader>
        {error === null ? null : <Notice tone="error">{error}</Notice>}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>取消</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={busy}
            onClick={(event) => {
              event.preventDefault()
              onConfirm()
            }}
          >
            {busy ? <Spinner /> : null}
            退出登录
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
