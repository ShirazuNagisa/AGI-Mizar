/**
 * The per-app authorization panel in Computer Use settings.
 *
 * One row per bundle id the host stored, the icon it could read (or a
 * placeholder), the level it grants, and a revoke button that deletes the entry
 * so the next operation of that app asks once again. The ask-each-call switch
 * sits in the same list because both answer "will this app's next operation be
 * asked about?".
 */
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { APP_APPROVALS_EMPTY_TEXT, ASK_EACH_CALL_HINT } from '@/lib/computer-use-app-approvals'
import type { ComputerUseAppApprovalsModel } from '@/lib/computer-use-app-approvals-hook'
import type { ComputerUseAskEachCallModel } from '@/lib/computer-use-ask-each-call-hook'

export function ComputerUseAppApprovals({
  approvals,
  askEachCall,
  toolEnabled,
}: {
  approvals: ComputerUseAppApprovalsModel
  askEachCall: ComputerUseAskEachCallModel
  /** Revoking is a write the host refuses while the tool itself is off. */
  toolEnabled: boolean
}) {
  return (
    <ListGroup
      title="已授权的应用"
      description="每个应用的授权只影响它自己；撤销后这个应用下次操作会重新询问一次。"
    >
      <ListRow
        title="每次调用都询问"
        description={
          <span className="flex flex-col gap-1">
            <span>{ASK_EACH_CALL_HINT}</span>
            <span>屏幕锁定或无人登录时仍然一律拒绝。</span>
          </span>
        }
        trailing={
          <Switch
            checked={askEachCall.enabled}
            disabled={!askEachCall.desktopAvailable || !askEachCall.editable}
            aria-label={`每次调用都询问${askEachCall.enabled ? '已开启' : '已关闭'}`}
            onCheckedChange={(next) => void askEachCall.setEnabled(next)}
          />
        }
      />

      {approvals.empty && !approvals.loading ? (
        <div className="px-4 py-4">
          <p className="text-sm text-muted-foreground" role="status" aria-live="polite">
            {APP_APPROVALS_EMPTY_TEXT}
          </p>
        </div>
      ) : (
        approvals.entries.map((entry) => (
          <ListRow
            key={entry.bundleId}
            icon={
              <AppIcon
                name={entry.name}
                icon={approvals.icons.get(entry.bundleId) ?? null}
              />
            }
            title={entry.name}
            description={<span className="break-all font-mono text-xs">{entry.bundleId}</span>}
            trailing={
              <>
                <Badge
                  variant={entry.level === 'always' ? 'success' : 'destructive'}
                  size="sm"
                  className="shrink-0"
                >
                  {entry.label}
                </Badge>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!toolEnabled || approvals.revoking !== null}
                  aria-label={`撤销 ${entry.name} 的授权`}
                  onClick={() => void approvals.revoke(entry.bundleId)}
                >
                  {approvals.revoking === entry.bundleId ? <Spinner /> : null}
                  撤销
                </Button>
              </>
            }
          />
        ))
      )}

      {approvals.loading ? (
        <div className="px-4 py-3">
          <p className="text-footnote text-muted-foreground" role="status" aria-live="polite">
            正在读取已授权的应用…
          </p>
        </div>
      ) : null}
      {askEachCall.error === null ? null : (
        <div className="px-4 py-3">
          <Notice tone="error">{askEachCall.error}</Notice>
        </div>
      )}
      {approvals.error === null ? null : (
        <div className="px-4 py-3">
          <Notice tone="error">{approvals.error}</Notice>
        </div>
      )}
    </ListGroup>
  )
}

/** The app's icon through the existing icon channel, or a lettered placeholder. */
function AppIcon({ name, icon }: { name: string; icon: string | null }) {
  if (icon !== null) {
    return (
      <img
        src={icon}
        alt=""
        draggable={false}
        className="size-6 rounded-md object-cover"
        aria-hidden
      />
    )
  }
  const initial = name.trim().charAt(0).toUpperCase()
  return (
    <span
      aria-hidden
      className="flex size-6 items-center justify-center rounded-md bg-muted text-xs font-medium text-muted-foreground"
    >
      {initial === '' ? '?' : initial}
    </span>
  )
}
