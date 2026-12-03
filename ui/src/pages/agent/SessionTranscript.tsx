import { Fragment, useEffect, useState } from 'react'
import { ComputerUseCard } from '@/components/computer-use/ComputerUseCard'
import { elapsedMs, formatDuration, type TurnBlock } from '@/lib/computer-use-inline'

/**
 * The session message stream, rendered like the Codex transcript: the user on
 * the right, the assistant on the left with its Computer Use card, the tool
 * lines it ran, then the answer.
 *
 * Presentational only: the caller owns scrolling, loading and the card frame.
 * The one clock here is the running turn's elapsed time, so the card counts up
 * while the call is live instead of waiting for `turn_end`.
 */
export function SessionTranscript({
  blocks,
  icons,
}: {
  blocks: TurnBlock[]
  icons: Map<string, string>
}) {
  const [now, setNow] = useState(() => Date.now())
  const counting = blocks.some((block) => block.running && block.startedAtMs !== null)
  useEffect(() => {
    if (!counting) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [counting])

  if (blocks.length === 0) {
    return <p className="text-sm text-muted-foreground">还没有可显示的消息。</p>
  }
  return (
    <div className="flex flex-col gap-5">
      {blocks.map((block) => {
        const elapsed = elapsedMs(block, now)
        return (
          <div key={block.turn} className="flex flex-col gap-2">
            {block.user !== null && (
              <div className="flex justify-end">
                <div className="max-w-[75%] rounded-2xl bg-accent/10 px-4 py-2 text-sm whitespace-pre-wrap">
                  {block.user.text}
                </div>
              </div>
            )}
            {(block.card !== null ||
              block.tools.length > 0 ||
              block.assistantText.length > 0 ||
              elapsed !== null) && (
              <div className="flex flex-col gap-2">
                {(block.card !== null || block.tools.length > 0) && (
                  <ComputerUseCard
                    card={block.card}
                    appIcon={icons.get(block.card?.appBundleId ?? '') ?? null}
                    status={block.status}
                    elapsedMs={elapsed}
                    running={block.running}
                  />
                )}
                {block.tools.map((line, index) => (
                  <div
                    key={`${line.turn}-${index}`}
                    className="flex items-center gap-2 text-[13px] text-muted-foreground"
                  >
                    <MonitorIcon />
                    <span className="truncate">{line.summary}</span>
                  </div>
                ))}
                {block.assistantText.length === 0
                  ? elapsed !== null && (
                      <DurationLine elapsedMs={elapsed} running={block.running} />
                    )
                  : block.assistantText.map((text, index) => (
                      <Fragment key={index}>
                        {index === block.assistantText.length - 1 &&
                          elapsed !== null && (
                            <DurationLine elapsedMs={elapsed} running={block.running} />
                          )}
                        <p className="text-sm whitespace-pre-wrap">{text}</p>
                      </Fragment>
                    ))}
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}

/** The muted one-line timing note, placed just before the answer. */
function DurationLine({ elapsedMs, running }: { elapsedMs: number; running: boolean }) {
  return (
    <div
      data-cu-duration={running ? 'running' : 'done'}
      className="flex items-center gap-1.5 text-[13px] text-muted-foreground"
    >
      {running ? (
        <>
          <span className="size-1.5 animate-pulse rounded-full bg-success" aria-hidden />
          <span>运行中 {formatDuration(elapsedMs)}</span>
        </>
      ) : (
        <span>用时 {formatDuration(elapsedMs)} ›</span>
      )}
    </div>
  )
}

/** A 14px display, the mark on every Computer Use tool line. */
function MonitorIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className="shrink-0"
    >
      <rect x="2" y="3" width="20" height="14" rx="2" />
      <path d="M8 21h8" />
      <path d="M12 17v4" />
    </svg>
  )
}
