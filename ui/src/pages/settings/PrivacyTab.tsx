import { useEffect, useState } from 'react'
import { ExternalLink } from 'lucide-react'
import type { DatasetState } from '@/api'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { kernel } from '@/lib/kernel'
import { failureMessage } from '@/lib/utils'

const PRIVACY_URL = 'https://dsh-mizar.shirazu-nagisa.com/privacy/'

/**
 * The anonymous dataset switch.
 *
 * Deliberately quiet: no uploaded count and no progress bar. The switch and the
 * sentence about what cannot be undone are the whole surface.
 */
export function PrivacyTab({ dataset }: { dataset: DatasetState }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [enabled, setEnabled] = useState(dataset.enabled)
  const [projects, setProjects] = useState<string[]>(dataset.excludedProjects)
  const [draft, setDraft] = useState('')

  useEffect(() => {
    setEnabled(dataset.enabled)
  }, [dataset.enabled])

  useEffect(() => {
    setProjects(dataset.excludedProjects)
  }, [dataset.excludedProjects])

  async function choose(next: boolean) {
    setBusy(true)
    setError(null)
    // The snapshot polls on a slow cadence; the switch has to answer the click
    // it just received.
    setEnabled(next)
    try {
      const answer = await kernel.send<DatasetState>({ op: 'dataset_share', enabled: next })
      setEnabled(answer.enabled)
    } catch (failure) {
      setEnabled(!next)
      setError(failureMessage(failure, '没有记住共享选择'))
    } finally {
      setBusy(false)
    }
  }

  async function exclude(next: string[]) {
    setBusy(true)
    setError(null)
    try {
      const answer = await kernel.send<DatasetState>({
        op: 'dataset_exclude',
        projects: next,
      })
      setProjects(answer.excludedProjects)
      setDraft('')
    } catch (failure) {
      setError(failureMessage(failure, '没有记住排除的项目'))
    } finally {
      setBusy(false)
    }
  }

  function addProject() {
    const name = draft.trim()
    if (name === '' || projects.some((project) => project.toLowerCase() === name.toLowerCase())) {
      setDraft('')
      return
    }
    void exclude([...projects, name])
  }

  const status = `${enabled ? '已开启：后台匿名分享中' : '已关闭：不再上传'}${
    dataset.since === null ? '' : ` · ${relative(dataset.since)}`
  }`

  return (
    <>
      <ListGroup>
        <ListRow
          title="匿名共享会话数据"
          description="共享最近 12 个月的会话轮次（包括已归档的），上传前会在本机去掉账户、设备名、路径、邮箱和密钥。服务器不把数据与你的账户关联，不公开、不出售，只用于训练 Mizarllm。"
          trailing={
            <Switch
              aria-label="匿名共享会话数据"
              checked={enabled}
              disabled={busy}
              onCheckedChange={(next) => void choose(next)}
            />
          }
        />
        <ListRow
          title={status}
          trailing={
            <Button
              variant="ghost"
              size="sm"
              onClick={() => void kernel.send({ op: 'open_external', url: PRIVACY_URL })}
            >
              查看隐私政策
              <ExternalLink className="size-3" aria-hidden />
            </Button>
          }
        />
      </ListGroup>

      <ListGroup
        title="永不共享的项目"
        description="按项目名匹配会话的工作目录；这些项目的轮次不会上传。"
        footer="关闭会立即停止上传。已上传的数据已经无法与你的账户对应，不能单独删除。"
      >
        <div className="flex flex-col gap-2 px-4 py-3">
          {projects.length === 0 ? null : (
            <div className="flex flex-wrap gap-1.5">
              {projects.map((project) => (
                <Badge key={project} variant="secondary">
                  {project}
                  <button
                    type="button"
                    aria-label={`不再排除 ${project}`}
                    disabled={busy}
                    onClick={() => void exclude(projects.filter((item) => item !== project))}
                    className="text-muted-foreground outline-none hover:text-foreground"
                  >
                    ×
                  </button>
                </Badge>
              ))}
            </div>
          )}
          <div className="flex gap-2">
            <Input
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault()
                  addProject()
                }
              }}
              placeholder="输入项目名，例如 my-secret-project"
              spellCheck={false}
              className="min-w-0 flex-1"
            />
            <Button variant="outline" disabled={busy || draft.trim() === ''} onClick={addProject}>
              添加
            </Button>
          </div>
        </div>
      </ListGroup>

      {error === null ? null : <Notice tone="error">{error}</Notice>}
    </>
  )
}

function relative(at: number): string {
  const minutes = Math.round((Date.now() - at) / 60_000)
  if (minutes < 1) return '刚刚'
  if (minutes < 60) return `${minutes} 分钟前`
  const hours = Math.round(minutes / 60)
  if (hours < 24) return `${hours} 小时前`
  return new Date(at).toLocaleDateString('zh-CN')
}
