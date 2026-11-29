import { useEffect, useState } from 'react'
import type { Balance, EngineId, Kernel } from '@/api'
import { Card } from '@/components/ui/card'
import { formatAmount } from '@/format'
import { cn } from '@/lib/utils'

interface BalanceCardProps {
  kernel: Kernel
  engine: EngineId
  connected: boolean
  className?: string
}

/** Account wallets for DSH. Other engines do not expose a balance. */
export function BalanceCard({ kernel, engine, connected, className }: BalanceCardProps) {
  const [balance, setBalance] = useState<Balance | null>(null)

  useEffect(() => {
    setBalance(null)
    if (engine !== 'dsh') return
    // Reading before the plugin attaches answers "this host has no account",
    // which is a different claim than "it is not connected yet". Wait for it.
    if (!connected) return
    let cancelled = false
    void kernel
      .send<Balance>({ op: 'balance', engine: 'dsh' })
      .then((value) => {
        if (!cancelled) setBalance(value)
      })
      .catch(() => {
        if (!cancelled) setBalance({ status: 'unavailable' })
      })
    return () => {
      cancelled = true
    }
  }, [kernel, engine, connected])

  return (
    <Card className={cn('gap-0 p-5', className)}>
      <h3 className="text-headline">账户余额</h3>
      <div className="mt-4">
        <BalanceRows balance={balance} connected={connected} />
      </div>
    </Card>
  )
}

function BalanceRows({ balance, connected }: { balance: Balance | null; connected: boolean }) {
  if (!connected) {
    return <p className="text-sm text-muted-foreground">连接后读取</p>
  }
  if (balance === null) {
    return <p className="text-sm text-muted-foreground">正在读取…</p>
  }
  switch (balance.status) {
    case 'ready':
      return balance.wallets.length === 0 ? (
        <p className="text-sm text-muted-foreground">余额为空</p>
      ) : (
        <div className="flex flex-col gap-2">
          {balance.wallets.map((wallet) => (
            <div key={wallet.currency} className="flex items-baseline justify-between">
              <span className="text-footnote text-muted-foreground">{wallet.currency}</span>
              <span className="text-display tabular-nums">{formatAmount(wallet.amount)}</span>
            </div>
          ))}
        </div>
      )
    case 'signed_out':
      return <p className="text-sm text-muted-foreground">需要先在 DSH 中登录账户</p>
    case 'unsupported':
      return <p className="text-sm text-muted-foreground">DSH 没有提供余额</p>
    default:
      return <p className="text-sm text-muted-foreground">余额暂时读不到</p>
  }
}
