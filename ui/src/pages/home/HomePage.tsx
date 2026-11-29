import type { DeviceStatus, EngineId, EngineStatus, ServerMode, Session, UsageOverview } from '@/api'
import { PageHeader } from '@/components/shell/PageHeader'
import { ScrollArea } from '@/components/ui/scroll-area'
import type { SettingsTabId } from '@/lib/settings-window'
import { AgentStatusCards } from './AgentStatusCards'
import { DevicesCard } from './DevicesCard'
import { UsageSection } from './UsageSection'

export interface HomePageProps {
  overview: UsageOverview | null
  loading: boolean
  error: string | null
  engines: EngineStatus[]
  sessions: Session[]
  devices: DeviceStatus[]
  serverConnected: boolean
  serverMode: ServerMode
  /** Live relay origin from `relay_status`, or null when the tunnel is down. */
  relayUrl: string | null
  onOpenAgent: (engine: EngineId) => void
  onOpenSettings: (tab: SettingsTabId) => void
}

/**
 * The landing page: what this computer has done, and which agents and phones
 * are attached to it.
 */
export function HomePage({
  overview,
  loading,
  error,
  engines,
  sessions,
  devices,
  serverConnected,
  serverMode,
  relayUrl,
  onOpenAgent,
  onOpenSettings,
}: HomePageProps) {
  return (
    <div className="flex h-full min-h-0 min-w-0 flex-1 flex-col">
      <PageHeader title="主页" />
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto flex w-full max-w-[960px] flex-col gap-8 px-8 pt-6 pb-10">
          <AgentStatusCards engines={engines} sessions={sessions} onOpenAgent={onOpenAgent} />
          <UsageSection overview={overview} loading={loading} error={error} />
          <DevicesCard
            devices={devices}
            sessions={sessions}
            serverConnected={serverConnected}
            serverMode={serverMode}
            relayUrl={relayUrl}
            onOpenSettings={onOpenSettings}
          />
        </div>
      </ScrollArea>
    </div>
  )
}
