import { useState, type FormEvent } from 'react'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Field, FieldGroup, FieldLabel, FieldSeparator } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Spinner } from '@/components/ui/spinner'
import { Notice } from '@/components/mizar/notice'
import { RingMark } from '@/icons'

/**
 * The signed-out account form.
 *
 * The relay is the authority; this card is the form that calls it. A session
 * the relay stops accepting arrives here as an error.
 */
export function LoginPanel({
  serverConnected,
  busy,
  error,
  onLogin,
  onGithubStart,
  onGithubExchange,
  onAppleStart,
  onAppleExchange,
}: {
  serverConnected: boolean
  busy: boolean
  error: string | null
  onLogin: (identifier: string, password: string) => Promise<void>
  onGithubStart: () => Promise<void>
  onGithubExchange: (handoff: string) => Promise<void>
  onAppleStart: () => Promise<void>
  onAppleExchange: (handoff: string) => Promise<void>
}) {
  const [identifier, setIdentifier] = useState('')
  const [password, setPassword] = useState('')
  const [codeStarted, setCodeStarted] = useState<'github' | 'apple' | null>(null)
  const [handoff, setHandoff] = useState('')

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (identifier.trim() === '' || password === '') return
    await onLogin(identifier.trim(), password)
    setPassword('')
  }

  return (
    <Card className="items-center gap-0 p-6">
      <RingMark size={36} />
      <h2 className="mt-4 w-full text-center text-xl">登录后使用远程连接</h2>
      <p className="mt-2 w-full text-center text-sm leading-6 text-muted-foreground">
        手机端需要与这台电脑登录同一个账户，才能看到它的设备并连上它。
        未登录时，本地功能照常可用，只是不能远程访问。
      </p>
      <form className="mt-6 w-full" onSubmit={submit}>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="account-identifier">邮箱或用户名</FieldLabel>
            <Input
              id="account-identifier"
              value={identifier}
              onChange={(event) => setIdentifier(event.target.value)}
              autoComplete="username"
              autoCapitalize="off"
              spellCheck={false}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="account-password">密码</FieldLabel>
            <Input
              id="account-password"
              type="password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              autoComplete="current-password"
            />
          </Field>
        </FieldGroup>

        {error === null ? null : (
          <Notice tone="error" className="mt-3">
            {error}
          </Notice>
        )}

        <p className="mt-3 text-xs text-muted-foreground">
          服务器连接：{serverConnected ? '已连接' : '未连接'}
        </p>

        <Button
          className="mt-5 w-full"
          type="submit"
          size="lg"
          disabled={busy || identifier.trim() === '' || password === ''}
        >
          {busy ? <Spinner /> : null}
          登录
        </Button>

        <FieldSeparator className="my-5">或</FieldSeparator>

        <div className="flex flex-col gap-2">
          <Button
            type="button"
            variant="outline"
            size="lg"
            className="w-full"
            disabled={busy}
            onClick={() => {
              void onGithubStart()
              setCodeStarted('github')
            }}
          >
            使用 GitHub 登录
          </Button>
          <Button
            type="button"
            variant="outline"
            size="lg"
            className="w-full"
            disabled={busy}
            onClick={() => {
              void onAppleStart()
              setCodeStarted('apple')
            }}
          >
            使用 Apple 登录
          </Button>
        </div>

        {codeStarted === null ? null : (
          <div className="mt-4 rounded-xl border p-4">
            <p className="text-sm leading-5 text-muted-foreground">
              浏览器里完成 {codeStarted === 'apple' ? 'Apple' : 'GitHub'} 授权后，页面会给出一个
              <code>MZ-XXXX-XXXX</code> 代码，粘贴到这里完成登录。
            </p>
            <div className="mt-3 flex gap-2">
              <Input
                value={handoff}
                onChange={(event) => setHandoff(event.target.value.toUpperCase())}
                placeholder="MZ-XXXX-XXXX"
                spellCheck={false}
                autoCapitalize="off"
                className="min-w-0 flex-1 font-mono uppercase"
              />
              <Button
                type="button"
                disabled={busy || handoff.trim().length < 5}
                onClick={() =>
                  void (codeStarted === 'apple'
                    ? onAppleExchange(handoff.trim())
                    : onGithubExchange(handoff.trim()))
                }
              >
                完成
              </Button>
            </div>
          </div>
        )}
      </form>
    </Card>
  )
}
