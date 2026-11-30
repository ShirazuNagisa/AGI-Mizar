import { motion } from 'motion/react'
import type { EngineId, EngineStatus, Session } from '@/api'
import { Badge } from '@/components/ui/badge'
import { CountFlow } from '@/components/mizar/count-flow'
import { Section } from '@/components/mizar/section'
import { StatusDot, type DotState } from '@/components/mizar/status-dot'
import { ENGINE_MARKS } from '@/icons'
import { EASE_OUT_QUICK } from '@/lib/motion'
import { AGENTS } from '@/navigation'

interface AgentStatusCardsProps {
  engines: EngineStatus[]
  sessions: Session[]
  onOpenAgent: (engine: EngineId) => void
}

/** Sessions this engine owns on this computer. Remote-origin rows stay on the phone. */
function localSessions(sessions: Session[], engine: EngineId): Session[] {
  const prefix = `${engine}:`
  return sessions.filter((session) => session.key.startsWith(prefix) && session.origin === null)
}

/**
 * The third line under the count.
 *
 * Wording follows `engaged` (the lamp), not `connected` (the send gate):
 * Claude/Codex are send-ready whenever installed, so「已连接」would claim they
 * are live while idle. Only DSH is「已连接」while its plugin is attached;
 * Claude/Codex read「运行中」during a turn and「空闲」in between.
 *
 * Missing from the snapshot is "not connected yet", not "not installed": the
 * sidebar makes the same default (`available ?? true`) so the first paint
 * before engines arrive does not flash「本机未安装」.
 */
function statusLine(status: EngineStatus | undefined, sessionCount: number, engine: EngineId): string {
  if (status === undefined) return '未连接'
  if (status.available === false) return '本机未安装'
  if (status.configured === false) return '尚未配置'
  const sessions = ` · 共 ${sessionCount} 个会话`
  const live = engine === 'dsh' ? '已连接' : '运行中'
  const idle = engine === 'dsh' ? '未连接' : '空闲'
  return (status.engaged ? live : idle) + sessions
}

function lamp(
  status: EngineStatus | undefined,
  engine: EngineId,
): { state: DotState; label: string; pulse: boolean } {
  // The dot and the line under it must say the same thing: only DSH is
  //「已连接」while idle; Claude/Codex are「运行中」only during a turn.
  const live = engine === 'dsh' ? '已连接' : '运行中'
  const idle = engine === 'dsh' ? '未连接' : '空闲'
  if (status?.engaged === true) return { state: 'on', label: live, pulse: true }
  if (status?.available !== false) return { state: 'off', label: idle, pulse: false }
  return { state: 'absent', label: '本机未安装', pulse: false }
}

/** The three engines, each a button into its own page. */
export function AgentStatusCards({ engines, sessions, onOpenAgent }: AgentStatusCardsProps) {
  return (
    <Section title="Agent">
      <div className="grid grid-cols-3 gap-3">
        {AGENTS.map((agent, index) => {
          const status = engines.find((entry) => entry.engine === agent.engine)
          const mine = localSessions(sessions, agent.engine)
          const running = mine.filter((session) => session.running).length
          const dot = lamp(status, agent.engine)
          const Mark = ENGINE_MARKS[agent.engine]
          return (
            <motion.button
              key={agent.engine}
              type="button"
              initial={{ opacity: 0, y: 8 }}
              animate={{ opacity: 1, y: 0 }}
              transition={{ duration: 0.28, ease: EASE_OUT_QUICK, delay: 0.04 * index }}
              onClick={() => onOpenAgent(agent.engine)}
              className="min-w-0 rounded-xl border bg-card p-5 text-left outline-none transition-colors duration-120 hover:bg-accent/60 focus-visible:ring-2 focus-visible:ring-ring"
            >
              <span className="flex items-center gap-2.5">
                <Mark size={22} className="shrink-0" />
                <span className="min-w-0 truncate text-headline">{agent.name}</span>
                {agent.engine === 'dsh' ? null : (
                  <Badge variant="outline" size="sm" className="shrink-0">
                    实验性
                  </Badge>
                )}
                <StatusDot className="ml-auto shrink-0" state={dot.state} label={dot.label} pulse={dot.pulse} />
              </span>
              <span className="mt-4 flex items-baseline">
                <span className="text-display tabular-nums">
                  <CountFlow value={running} />
                </span>
                <span className="text-footnote text-muted-foreground">个运行中</span>
              </span>
              <span className="mt-1 block text-footnote text-muted-foreground">
                {statusLine(status, mine.length, agent.engine)}
              </span>
            </motion.button>
          )
        })}
      </div>
    </Section>
  )
}
