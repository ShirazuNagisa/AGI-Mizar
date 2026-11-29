import { useEffect, useState } from 'react'
import { kernel } from '@/lib/kernel'

/** Reachable desktops for the signed-in account; polls while `active`. */
export function useOnlineDesktops(active: boolean): Set<string> {
  const [onlineDesktops, setOnlineDesktops] = useState<Set<string>>(new Set())

  useEffect(() => {
    if (!active) {
      setOnlineDesktops(new Set())
      return
    }
    const read = () => {
      void kernel
        .send<{ desktops: { deviceId: string; online: boolean }[] }>({ op: 'account_desktops' })
        .then((answer) =>
          setOnlineDesktops(
            new Set(answer.desktops.filter((desk) => desk.online).map((desk) => desk.deviceId)),
          ),
        )
        .catch(() => setOnlineDesktops(new Set()))
    }
    read()
    const timer = window.setInterval(read, 30_000)
    return () => window.clearInterval(timer)
  }, [active])

  return onlineDesktops
}