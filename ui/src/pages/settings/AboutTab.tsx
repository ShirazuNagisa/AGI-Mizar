import { useEffect, useState } from 'react'
import { ExternalLink } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Spinner } from '@/components/ui/spinner'
import { ListGroup, ListRow, ListValue } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { RingMark } from '@/icons'
import { kernel } from '@/lib/kernel'
import {
  shellAvailable,
  shellFailure,
  updateCheck,
  updateInstall,
  updateState,
  type UpdateErrorCode,
  type UpdateStatus,
} from '@/shell'

const SOURCE_URL = 'https://github.com/ShirazuNagisa/AGI-Mizar'
const DOCS_URL = 'https://dsh-mizar.shirazu-nagisa.com/docs/'

/**
 * Version, build, and the one button that asks whether a newer app exists.
 *
 * The check goes through the shell's updater, which is the only thing that knows
 * how this app was installed; the last result is read on open so the row does
 * not start blank every time the page is visited. The updater answers with codes
 * and technical detail rather than sentences, so this page chooses the Chinese
 * words for each state — the updater's own error only ever shows as a tooltip.
 */
export function AboutTab({ version }: { version: string }) {
  const available = shellAvailable()
  const [status, setStatus] = useState<UpdateStatus | null>(null)
  const [checking, setChecking] = useState(false)
  const [installing, setInstalling] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!available) return
    let cancelled = false
    updateState()
      .then((value) => {
        if (!cancelled) setStatus(value)
      })
      .catch(() => {
        // No stored result is the normal case before the first check; the row
        // simply starts at 尚未检查.
      })
    return () => {
      cancelled = true
    }
  }, [available])

  async function check() {
    setChecking(true)
    setError(null)
    try {
      setStatus(await updateCheck())
    } catch (failure) {
      // The bridge's failures are technical English text. The row says what a
      // person can act on; the detail goes to the log for whoever debugs it.
      console.error('update check failed', shellFailure(failure))
      setError('检查更新失败，请稍后再试（详情见日志）')
    } finally {
      setChecking(false)
    }
  }

  async function install() {
    setInstalling(true)
    setError(null)
    try {
      await updateInstall()
    } catch (failure) {
      console.error('update install failed', shellFailure(failure))
      setError('安装更新失败，请稍后再试（详情见日志）')
    } finally {
      // A successful install relaunches the app; if the call returns instead,
      // the button must not stay grey for the rest of the session.
      setInstalling(false)
    }
  }

  const canInstall = status !== null && status.available && status.installable
  // A newer build exists but this channel publishes no signed installer, so the
  // page sends people to the release page instead of offering 下载并安装.
  const needsManualDownload = status !== null && status.available && !status.installable
  // The release page gets a button when the app cannot install by itself, and
  // when a failed check still knows where the release lives.
  const downloadUrl =
    status !== null &&
    status.release_url !== null &&
    (needsManualDownload || (!status.available && status.error_code !== null))
      ? status.release_url
      : null

  return (
    <>
      <div className="flex flex-col items-center py-4">
        <RingMark size={48} />
        <h2 className="mt-3 text-xl">AGI Mizar</h2>
        <p className="text-footnote text-muted-foreground">
          版本 {version === '' ? '—' : version}
        </p>
      </div>
      <ListGroup footer={available ? undefined : '检查更新由桌面窗口负责（仅桌面窗口可用）。'}>
        <ListRow
          title="构建"
          trailing={
            <ListValue selectable>
              {status === null || status.current === '' ? '—' : status.current}
            </ListValue>
          }
        />
        <ListRow
          title="查看源代码"
          onClick={() => void kernel.send({ op: 'open_external', url: SOURCE_URL })}
          trailing={<ExternalValue label="GitHub" />}
        />
        <ListRow
          title="查看文档站"
          onClick={() => void kernel.send({ op: 'open_external', url: DOCS_URL })}
          trailing={<ExternalValue label="文档" />}
        />
        <ListRow
          trailing={
            <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
              {canInstall ? (
                <Button size="sm" onClick={() => void install()} disabled={installing}>
                  {installing ? <Spinner /> : null}
                  下载并安装
                </Button>
              ) : null}
              {downloadUrl !== null ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void kernel.send({ op: 'open_external', url: downloadUrl })}
                >
                  打开下载页
                </Button>
              ) : null}
              <Button
                size="sm"
                variant="outline"
                onClick={() => void check()}
                disabled={!available || checking || installing}
              >
                {checking ? <Spinner /> : null}
                检查更新
              </Button>
            </div>
          }
        >
          <UpdateSummary checking={checking} status={status} error={error} />
        </ListRow>
      </ListGroup>
    </>
  )
}

function ExternalValue({ label }: { label: string }) {
  return (
    <span className="flex items-center gap-1 text-sm text-muted-foreground">
      {label}
      <ExternalLink className="size-3" aria-hidden />
    </span>
  )
}

/** What each failure code means to a person, in this app's words. */
const UPDATE_ERROR_COPY: Record<UpdateErrorCode, string> = {
  feed_missing: '更新通道暂未提供更新清单，请到发布页查看',
  network: '网络不可用，请稍后再试',
  unavailable: '当前构建无法检查更新',
  failed: '检查更新失败，请稍后再试',
}

/**
 * The row's status line: what the updater said, in this page's words.
 *
 * `error` is a page-level failure (the bridge itself threw), already Chinese;
 * `status.error_code` picks the copy for a check that answered with a failure.
 * The updater's technical `status.error` only ever shows as a tooltip.
 */
function UpdateSummary({
  checking,
  status,
  error,
}: {
  checking: boolean
  status: UpdateStatus | null
  error: string | null
}) {
  if (checking) {
    return (
      <span className="flex items-center gap-1.5 text-sm text-muted-foreground">
        <Spinner className="size-3" />
        检查中…
      </span>
    )
  }
  if (error !== null) return <Notice tone="error">{error}</Notice>
  if (status === null) return <span className="text-sm text-muted-foreground">尚未检查</span>
  if (status.available) {
    if (status.installable) {
      return <span className="text-sm text-foreground">可更新到 {status.latest ?? '新版本'}</span>
    }
    return (
      <span className="block text-sm">
        <span className="block text-foreground">有新版 {status.latest ?? '新版本'}，需手动下载</span>
        <span className="block text-muted-foreground">当前渠道没有签名安装包，请到发布页下载。</span>
      </span>
    )
  }
  if (status.error_code !== null) {
    return (
      <span className="block text-sm" title={status.error ?? undefined}>
        {UPDATE_ERROR_COPY[status.error_code]}
      </span>
    )
  }
  return <span className="text-sm text-muted-foreground">已是最新</span>
}
