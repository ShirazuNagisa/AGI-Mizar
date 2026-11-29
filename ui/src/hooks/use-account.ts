import { useCallback, useEffect, useState } from 'react'
import type { AccountUser } from '@/api'
import { kernel } from '@/lib/kernel'
import { announce } from '@/lib/window-bus'

export function useAccount({ refreshState }: { refreshState: () => Promise<void> }): {
  account: AccountUser | null
  accountBusy: boolean
  accountError: string | null
  refreshAccount: () => Promise<void>
  login: (identifier: string, password: string) => Promise<void>
  githubStart: () => Promise<void>
  githubExchange: (handoff: string) => Promise<void>
  appleStart: () => Promise<void>
  appleExchange: (handoff: string) => Promise<void>
  logout: () => Promise<void>
  removeDevice: (id: string, accountDevice: boolean) => Promise<void>
} {
  const [account, setAccount] = useState<AccountUser | null>(null)
  const [accountBusy, setAccountBusy] = useState(false)
  const [accountError, setAccountError] = useState<string | null>(null)

  const refreshAccount = useCallback(async () => {
    try {
      const answer = await kernel.send<{ user: AccountUser | null } | null>({ op: 'account' })
      setAccount(answer?.user ?? null)
      setAccountError(null)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '账户读取失败')
    }
  }, [])

  useEffect(() => {
    void refreshAccount()
  }, [refreshAccount])

  const login = useCallback(async (identifier: string, password: string) => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ user: AccountUser }>({
        op: 'account_login',
        identifier,
        password,
      })
      setAccount(answer.user)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '登录失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const githubStart = useCallback(async () => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ authorizeUrl: string; state: string }>({
        op: 'account_github_start',
      })
      await kernel.send({ op: 'open_external', url: answer.authorizeUrl })
      const done = await kernel.send<{ user: AccountUser }>({
        op: 'account_github_await',
        state: answer.state,
      })
      setAccount(done.user)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '无法打开 GitHub')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const githubExchange = useCallback(async (handoff: string) => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ user: AccountUser }>({
        op: 'account_github_exchange',
        handoff,
      })
      setAccount(answer.user)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : 'GitHub 登录失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const appleStart = useCallback(async () => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ authorizeUrl: string; state: string }>({
        op: 'account_apple_start',
      })
      await kernel.send({ op: 'open_external', url: answer.authorizeUrl })
      const done = await kernel.send<{ user: AccountUser }>({
        op: 'account_apple_await',
        state: answer.state,
      })
      setAccount(done.user)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '无法打开 Apple 登录')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const appleExchange = useCallback(async (handoff: string) => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ user: AccountUser }>({
        op: 'account_apple_exchange',
        handoff,
      })
      setAccount(answer.user)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : 'Apple 登录失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const logout = useCallback(async () => {
    setAccountBusy(true)
    try {
      await kernel.send({ op: 'account_logout' })
      setAccount(null)
      announce({ type: 'account' })
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '退出失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const removeDevice = useCallback(
    async (id: string, accountDevice: boolean) => {
      setAccountError(null)
      try {
        if (accountDevice) {
          const answer = await kernel.send<{ removed: boolean; user: AccountUser | null }>({
            op: 'account_device_remove',
            deviceId: id,
          })
          setAccount(answer.user)
          await refreshAccount()
        } else {
          await kernel.send({ op: 'device_forget', id })
        }
        await refreshState()
        announce({ type: 'account' })
      } catch (error) {
        setAccountError(error instanceof Error ? error.message : '删除设备失败')
        throw error
      }
    },
    [refreshAccount, refreshState],
  )

  return {
    account,
    accountBusy,
    accountError,
    refreshAccount,
    login,
    githubStart,
    githubExchange,
    appleStart,
    appleExchange,
    logout,
    removeDevice,
  }
}