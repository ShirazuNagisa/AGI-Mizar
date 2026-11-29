import type { Kernel } from '@/api'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'

/**
 * The one question in the guide that is not about this machine working.
 *
 * Pre-ticked on a first run, because the operator asked for that. The copy is
 * the consent: what is shared, what was removed first, and the fact that it is
 * only for Mizarllm. Un-ticking it is one click and sends the same command the
 * settings page sends.
 */
export function SharingStep({
  kernel,
  share,
  onChange,
}: {
  kernel: Kernel
  share: boolean
  onChange: (next: boolean) => void
}) {
  return (
    <section>
      <h2 className="text-xl">共享会话数据</h2>
      <p className="mt-2 text-sm text-muted-foreground">
        帮助改进 Mizarllm：匿名共享这台电脑上最近 12 个月的会话轮次，包括已归档的对话。
        每个轮次只包含你的指令、用到的工具、失败调用和最后几条回复。
      </p>

      <div className="mt-4">
        <ListGroup>
          <ListRow
            title="匿名共享会话数据以帮助我们改善"
            description={
              <>
                上传前会在本机去掉账户、设备名、路径、邮箱和密钥；数据不公开、不出售、
                不与你的账户关联，只用于训练 Mizarllm 的轮次判定能力。
              </>
            }
            trailing={
              <Switch
                aria-label="匿名共享会话数据以帮助我们改善"
                checked={share}
                onCheckedChange={onChange}
              />
            }
          />
          <div className="flex items-center justify-between gap-4 px-4 py-2">
            <span className="text-footnote text-muted-foreground">默认开启，之后可以在设置里随时关闭。</span>
            <Button
              size="sm"
              variant="ghost"
              onClick={() =>
                void kernel.send({
                  op: 'open_external',
                  url: 'https://dsh-mizar.shirazu-nagisa.com/privacy/',
                })
              }
            >
              查看隐私政策
            </Button>
          </div>
        </ListGroup>
      </div>
    </section>
  )
}
