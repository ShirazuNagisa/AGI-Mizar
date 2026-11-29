import { useCallback, useEffect, useState } from 'react'
import type { UsageOverview } from '@/api'
import { kernel } from '@/lib/kernel'

const USAGE_INTERVAL_MS = 60_000

export function useUsage(
  active: boolean,
  sessionCounts: string,
): {
  usage: UsageOverview | null
  usageLoading: boolean
  usageError: string | null
} {
  const [usage, setUsage] = useState<UsageOverview | null>(null)
  const [usageLoading, setUsageLoading] = useState(true)
  const [usageError, setUsageError] = useState<string | null>(null)

  const refreshUsage = useCallback(async () => {
    setUsageLoading(true)
    try {
      const next = await kernel.send<UsageOverview>({ op: 'usage_overview' })
      setUsage(next)
      setUsageError(null)
    } catch (error) {
      setUsageError(error instanceof Error ? error.message : '统计读取失败')
    } finally {
      setUsageLoading(false)
    }
  }, [])

  useEffect(() => {
    if (!active) return
    const timer = window.setTimeout(() => void refreshUsage(), 1500)
    return () => window.clearTimeout(timer)
  }, [sessionCounts, active, refreshUsage])

  useEffect(() => {
    if (!active) return
    void refreshUsage()
    const timer = window.setInterval(() => void refreshUsage(), USAGE_INTERVAL_MS)
    const warmup = window.setInterval(() => void refreshUsage(), 30_000)
    const settle = window.setTimeout(() => window.clearInterval(warmup), 180_000)
    const onFocus = () => void refreshUsage()
    window.addEventListener('focus', onFocus)
    return () => {
      window.clearInterval(timer)
      window.clearInterval(warmup)
      window.clearTimeout(settle)
      window.removeEventListener('focus', onFocus)
    }
  }, [active, refreshUsage])

  return { usage, usageLoading, usageError }
}