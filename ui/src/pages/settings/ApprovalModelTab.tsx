import { useState } from 'react'
import type { ModelCheck, ModelRuntime, ModelState } from '@/api'
import { Button } from '@/components/ui/button'
import { Progress } from '@/components/ui/progress'
import { Spinner } from '@/components/ui/spinner'
import { ListGroup, ListRow, ListValue } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { StatusDot } from '@/components/mizar/status-dot'
import { formatEta, formatGigabytes, formatModelVersion, formatSpeed } from '@/format'
import { kernel } from '@/lib/kernel'
import { useDownloadSpeed } from '@/lib/use-download-speed'
import { failureMessage } from '@/lib/utils'

const RUNTIME_LABELS: Record<ModelRuntime['state'], string> = {
  stopped: '未运行',
  starting: '启动中',
  ready: '就绪',
  failed: '启动失败',
}

const RUNTIME_DOTS: Record<ModelRuntime['state'], 'on' | 'off' | 'warn'> = {
  stopped: 'off',
  starting: 'warn',
  ready: 'on',
  failed: 'off',
}

/**
 * The model: what is installed, whether the sidecar that runs it is up, and the
 * two things a person does here — ask for a newer version, and go back one.
 *
 * Progress does not live on this page: the kernel pushes `model_progress` and
 * the window hands the snapshot's download down, so closing the page mid-way
 * and coming back shows the same bar.
 */
export function ApprovalModelTab({ model }: { model: ModelState | null }) {
  const [check, setCheck] = useState<ModelCheck | null>(null)
  const [checking, setChecking] = useState(false)
  const [busy, setBusy] = useState<'download' | 'cancel' | 'rollback' | null>(null)
  const [error, setError] = useState<string | null>(null)

  const runtime: ModelRuntime = model?.runtime ?? { state: 'stopped', port: null, detail: null }
  const active = model?.active ?? null
  const previous = model?.previous ?? null
  const download = model?.download ?? null
  const latest = check?.latest ?? null
  const percent =
    download === null || download.total === 0 ? 0 : Math.round((download.done / download.total) * 100)
  const { speed, eta } = useDownloadSpeed(download)
  // The source is the difference between "slow" and "slow because this machine
  // is on the release CDN"; speed and the time left say the same thing for a
  // download that is moving at all.
  const moving = [
    download?.source ?? null,
    download !== null && download.state === 'running' && speed > 0 ? formatSpeed(speed) : null,
    formatEta(eta),
  ].filter((part): part is string => part !== null)

  async function checkLatest() {
    setChecking(true)
    setError(null)
    try {
      setCheck(await kernel.send<ModelCheck>({ op: 'model_check' }))
    } catch (failure) {
      setError(failureMessage(failure, '检查模型更新失败'))
    } finally {
      setChecking(false)
    }
  }

  async function startDownload(version: string) {
    setBusy('download')
    setError(null)
    try {
      await kernel.send({ op: 'model_download', version })
    } catch (failure) {
      setError(failureMessage(failure, '下载没有开始'))
    } finally {
      setBusy(null)
    }
  }

  async function cancelDownload() {
    setBusy('cancel')
    setError(null)
    try {
      await kernel.send({ op: 'model_cancel' })
    } catch (failure) {
      setError(failureMessage(failure, '取消没有成功'))
    } finally {
      setBusy(null)
    }
  }

  async function rollback() {
    setBusy('rollback')
    setError(null)
    try {
      await kernel.send({ op: 'model_rollback' })
      setCheck(null)
    } catch (failure) {
      setError(failureMessage(failure, '回滚没有成功'))
    } finally {
      setBusy(null)
    }
  }

  return (
    <>
      <p className="text-sm leading-6 text-muted-foreground">
        审批模型是用于判断用户轮次是否结束的端侧模型，旨在实现更好的手机端会话查看体验。
      </p>
      <ListGroup>
        <ListRow
          title="模型"
          trailing={
            <ListValue selectable>
              {active === null ? '未安装' : `Mizarllm ${formatModelVersion(active.version)}`}
            </ListValue>
          }
        />
        <ListRow
          title="运行状态"
          trailing={
            <span className="flex items-center gap-2 text-sm text-foreground">
              <StatusDot state={RUNTIME_DOTS[runtime.state]} label={RUNTIME_LABELS[runtime.state]} />
              {RUNTIME_LABELS[runtime.state]}
            </span>
          }
        />
        {runtime.state === 'failed' && runtime.detail !== null ? (
          <div className="px-4 py-3">
            <Notice tone="error">{runtime.detail}</Notice>
          </div>
        ) : null}
        <ListRow
          trailing={
            <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
              {latest !== null && latest.newer && download === null ? (
                <Button
                  size="sm"
                  onClick={() => void startDownload(latest.version)}
                  disabled={busy !== null}
                >
                  {busy === 'download' ? <Spinner /> : null}
                  下载模型
                </Button>
              ) : null}
              <Button
                size="sm"
                variant="outline"
                onClick={() => void checkLatest()}
                disabled={checking || busy !== null || download !== null}
              >
                {checking ? <Spinner /> : null}
                检查模型更新
              </Button>
            </div>
          }
        >
          <CheckSummary
            checking={checking}
            check={check}
            active={active === null ? null : active.version}
            downloading={download !== null}
          />
        </ListRow>
        {download === null ? null : (
          <div className="px-4 py-3">
            <div className="flex items-center justify-between gap-4 text-sm">
              <span className="text-foreground">
                {download.state === 'verifying'
                  ? `正在校验 ${formatModelVersion(download.version)}`
                  : download.state === 'failed'
                    ? `下载失败 ${formatModelVersion(download.version)}`
                    : `正在下载 ${formatModelVersion(download.version)}`}
              </span>
              <span className="tabular shrink-0 text-muted-foreground">{percent}%</span>
            </div>
            <Progress
              className="mt-2"
              value={percent}
              aria-label={`下载模型 ${formatModelVersion(download.version)}`}
            />
            <div className="mt-1.5 flex items-center justify-between gap-4 text-sm text-muted-foreground">
              <span className="tabular">
                {formatGigabytes(download.done)} / {formatGigabytes(download.total)}
              </span>
              {download.state === 'failed' ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void startDownload(download.version)}
                  disabled={busy !== null}
                >
                  重试
                </Button>
              ) : (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void cancelDownload()}
                  disabled={busy !== null}
                >
                  {busy === 'cancel' ? <Spinner /> : null}
                  取消
                </Button>
              )}
            </div>
            {moving.length === 0 || download.state === 'failed' ? null : (
              <div className="mt-1 flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground">
                {moving.map((part) => (
                  <span key={part} className="tabular">
                    {part}
                  </span>
                ))}
              </div>
            )}
            {download.error === null ? null : (
              <Notice tone="error" className="mt-1.5">
                {download.error}
              </Notice>
            )}
          </div>
        )}
        {previous === null ? null : (
          <ListRow
            title={`上一版 ${previous.version}`}
            trailing={
              <Button size="sm" variant="outline" onClick={() => void rollback()} disabled={busy !== null}>
                {busy === 'rollback' ? <Spinner /> : null}
                回滚到 {previous.version}
              </Button>
            }
          />
        )}
        {error === null ? null : (
          <div className="px-4 py-3">
            <Notice tone="error">{error}</Notice>
          </div>
        )}
      </ListGroup>
    </>
  )
}

/** The sentence beside 检查模型更新: what was found, or why nothing was. */
function CheckSummary({
  checking,
  check,
  active,
  downloading,
}: {
  checking: boolean
  check: ModelCheck | null
  active: string | null
  downloading: boolean
}) {
  if (checking) {
    return (
      <span className="flex items-center gap-1.5 text-sm text-muted-foreground">
        <Spinner className="size-3" />
        检查中…
      </span>
    )
  }
  if (check === null) {
    return (
      <span className="text-sm text-muted-foreground">
        {active === null ? '还没有安装模型。' : '可检查是否有新版本。'}
      </span>
    )
  }
  if (check.error !== null) return <Notice tone="error">{check.error}</Notice>
  if (check.latest === null) return <span className="text-sm text-muted-foreground">没有取到最新版本。</span>
  if (check.latest.newer) {
    return (
      <span className="text-sm text-foreground">
        可更新到 {check.latest.version}
        <span className="text-muted-foreground">
          {' '}
          · {formatGigabytes(check.latest.size_bytes)}
          {downloading ? ' · 正在下载' : ''}
        </span>
      </span>
    )
  }
  return <span className="text-sm text-muted-foreground">已是最新（{check.latest.version}）。</span>
}
