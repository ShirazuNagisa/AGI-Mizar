/**
 * Step 2's form: the DSH profile draft and the enrollment write.
 *
 * The switch is a draft. Nothing is written until 「保存」, and the save stays
 * disabled while step 1 has a fatal item, the profile is unconfirmed, or the
 * host reports itself unavailable.
 */
import { useEffect, useState } from 'react'
import { Spinner } from '../../icons'
import type { ComputerUseEnrollmentModel } from '../../lib/computer-use-enrollment'
import { Button } from '../ui/button'
import { Switch } from '../ui/switch'

function HostStatus({ model }: { model: ComputerUseEnrollmentModel }) {
  if (model.status === null) {
    return (
      <p className="text-[12px] text-muted-foreground" role="status" aria-live="polite">
        {model.checking ? '正在读取 DSH 接入状态…' : '还没有读取到 DSH 接入状态。'}
      </p>
    )
  }
  return (
    <div className="flex flex-col gap-2" role="status" aria-live="polite" aria-atomic="true">
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-[11px] leading-5">
        <dt className="text-muted-foreground">宿主</dt>
        <dd>{model.status.available ? '可用' : '不可用'}</dd>
        <dt className="text-muted-foreground">Profile</dt>
        <dd className="break-all font-mono">{model.status.profile ?? '未选择'}</dd>
        <dt className="text-muted-foreground">托管配置</dt>
        <dd>{model.status.enrolled ? '已启用' : '未启用'}</dd>
        <dt className="text-muted-foreground">运行状态</dt>
        <dd>{model.status.running ? '运行中' : '未运行'}</dd>
      </dl>
      {model.status.detail === '' ? null : (
        <p className="break-words text-[11px] leading-5 text-muted-foreground">{model.status.detail}</p>
      )}
    </div>
  )
}

export function DshEnrollmentForm({
  model,
  writeBlocked,
  writeBlockedReason,
}: {
  model: ComputerUseEnrollmentModel
  /** Step 1 has a fatal item; the save button is disabled rather than hidden. */
  writeBlocked: boolean
  writeBlockedReason: string | null
}) {
  const enrolled = model.status?.enrolled ?? false
  const [draft, setDraft] = useState(enrolled)

  // A successful read or save is the new baseline for the draft.
  useEffect(() => {
    setDraft(enrolled)
  }, [enrolled, model.status?.profile])

  const dirty = draft !== enrolled
  const targetAvailable = draft ? model.status?.available === true : true
  const canSave = model.idle && model.statusMatchesProfile && !writeBlocked && dirty && targetAvailable

  return (
    <div className="flex flex-col gap-3" aria-busy={!model.idle}>
      <p className="text-[11px] leading-5 text-muted-foreground">
        接入会写入所选 DSH profile 的托管配置；下发后每次 Computer Use 请求仍需逐次确认。
      </p>

      <label className="flex flex-col gap-1.5">
        <span className="text-[12px] text-foreground">DSH profile</span>
        <input
          className="h-8 w-full border border-border bg-transparent px-2 font-mono text-[12px] text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
          value={model.profile}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          disabled={!model.idle}
          onChange={(event) => model.setProfile(event.target.value)}
          placeholder="desktop"
          aria-label="DSH profile"
        />
        <span className="text-[11px] leading-5 text-muted-foreground">
          更改 profile 后需要重新读取状态。
        </span>
      </label>

      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="min-w-0">
          <p className="text-[12px]">保存后启用 Computer Use 接入</p>
          <p className="mt-0.5 text-[11px] leading-5 text-muted-foreground">
            只改草稿；点「保存」才会写入，关闭后保存即撤销。
          </p>
        </div>
        <Switch
          checked={draft}
          disabled={!model.idle || !model.statusMatchesProfile}
          aria-label={`DSH 接入${draft ? '将启用' : '将撤销'}`}
          onCheckedChange={setDraft}
        />
      </div>

      <HostStatus model={model} />

      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="outline" disabled={!model.idle} onClick={() => void model.readStatus()}>
          {model.checking ? <Spinner /> : null}
          {model.checking ? '正在读取…' : '读取状态'}
        </Button>
        <Button size="sm" variant="outline" disabled={!canSave} onClick={() => void model.configure(draft)}>
          {model.configuring !== null ? <Spinner /> : null}
          {model.configuring === 'enable'
            ? '正在保存…'
            : model.configuring === 'disable'
              ? '正在撤销…'
              : draft
                ? '保存接入'
                : '保存撤销'}
        </Button>
        {dirty ? (
          <span className="text-[11px] leading-5 text-muted-foreground">有未保存的改动</span>
        ) : null}
      </div>

      {draft && model.status !== null && !model.status.available ? (
        <p className="border border-border px-2.5 py-1.5 text-[11px] leading-5 text-foreground">
          宿主当前不可用，不能保存「启用」；已有接入仍可关闭后保存撤销。
        </p>
      ) : null}
      {writeBlocked ? (
        <p className="border border-border px-2.5 py-1.5 text-[11px] leading-5 text-foreground">
          第 1 步还没通过，保存已停用。
          {writeBlockedReason === null ? null : ` ${writeBlockedReason}`}
        </p>
      ) : null}
      {model.notice === null ? null : (
        <p className="text-[11px] leading-5 text-foreground" role="status" aria-live="polite">
          {model.notice}
        </p>
      )}
      {model.error === null ? null : (
        <p className="bg-primary px-3 py-1.5 text-[12px] leading-5 text-primary-foreground" role="alert">
          {model.error}
        </p>
      )}
    </div>
  )
}
