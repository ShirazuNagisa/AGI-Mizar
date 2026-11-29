import { motion } from 'motion/react'
import { useId, useRef, type KeyboardEvent, type ReactNode } from 'react'
import { cn } from '@/lib/utils'
import { SPRING_SNAPPY } from '@/lib/motion'

export interface SegmentedOption<T extends string> {
  value: T
  label: ReactNode
  title?: string
  disabled?: boolean
}

interface SegmentedProps<T extends string> {
  value: T
  onValueChange: (value: T) => void
  options: SegmentedOption<T>[]
  size?: 'sm' | 'md'
  ariaLabel: string
  className?: string
}

/**
 * A segmented control whose selection slides. The thumb is one shared layout
 * element, so moving it is a spring between two positions rather than one
 * segment fading out while another fades in.
 */
export function Segmented<T extends string>({
  value,
  onValueChange,
  options,
  size = 'md',
  ariaLabel,
  className,
}: SegmentedProps<T>) {
  const group = useId()
  const buttons = useRef<(HTMLButtonElement | null)[]>([])

  const move = (event: KeyboardEvent, index: number) => {
    const step = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0
    if (step === 0) return
    event.preventDefault()
    for (let offset = 1; offset <= options.length; offset += 1) {
      const next = (index + step * offset + options.length) % options.length
      const option = options[next]
      if (option && !option.disabled) {
        onValueChange(option.value)
        buttons.current[next]?.focus()
        return
      }
    }
  }

  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className={cn(
        'inline-flex items-center rounded-lg bg-muted p-0.5',
        size === 'sm' ? 'h-7' : 'h-8',
        className,
      )}
    >
      {options.map((option, index) => {
        const active = option.value === value
        return (
          <button
            key={option.value}
            ref={(node) => {
              buttons.current[index] = node
            }}
            type="button"
            role="radio"
            aria-checked={active}
            tabIndex={active ? 0 : -1}
            title={option.title}
            disabled={option.disabled}
            onClick={() => onValueChange(option.value)}
            onKeyDown={(event) => move(event, index)}
            className={cn(
              'relative isolate inline-flex h-full items-center justify-center gap-1.5 rounded-md font-medium outline-none transition-colors duration-120 focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50',
              size === 'sm' ? 'px-2.5 text-xs' : 'px-3 text-footnote',
              active ? 'text-foreground' : 'text-muted-foreground hover:text-foreground',
            )}
          >
            {active && (
              <motion.span
                layoutId={`${group}-thumb`}
                transition={SPRING_SNAPPY}
                className="absolute inset-0 -z-10 rounded-md bg-card shadow-sm dark:bg-accent"
              />
            )}
            {option.label}
          </button>
        )
      })}
    </div>
  )
}