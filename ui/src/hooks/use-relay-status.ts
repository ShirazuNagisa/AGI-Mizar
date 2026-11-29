import { useCallback, useEffect, useState } from 'react'
import { kernel } from '@/lib/kernel'

export function useRelayStatus(): {
  serverConnected: boolean
  relayUrl: string | null
  readRelayStatus: () => Promise<void>
} {
  const [serverConnected, setServerConnected] = useState(false)
  const [relayUrl, setRelayUrl] = useState<string | null>(null)

  const readRelayStatus = useCallback(async () => {
    try {
      const answer = await kernel.send<{ connected: boolean; url?: string | null }>({
        op: 'relay_status',
      })
      setServerConnected(answer.connected)
      setRelayUrl(answer.url ?? null)
    } catch {
      setServerConnected(false)
      setRelayUrl(null)
    }
  }, [])

  useEffect(() => {
    void readRelayStatus()
    const timer = window.setInterval(() => void readRelayStatus(), 5_000)
    return () => window.clearInterval(timer)
  }, [readRelayStatus])

  return { serverConnected, relayUrl, readRelayStatus }
}