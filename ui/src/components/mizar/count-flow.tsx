import NumberFlow from '@number-flow/react'
import { useReducedMotion } from 'motion/react'

/**
 * A count that rolls to its new value, in the same shape `formatCount` prints:
 * plain below ten thousand, then 万 and 亿 with one decimal.
 */
export function CountFlow({ value, className }: { value: number | null; className?: string }) {
  const still = useReducedMotion() ?? false
  if (value === null || !Number.isFinite(value)) return <span className={className}>—</span>
  const [scaled, suffix] =
    value < 10_000 ? [value, ''] : value < 1e8 ? [value / 1e4, ' 万'] : [value / 1e8, ' 亿']
  return (
    <NumberFlow
      className={className}
      value={scaled}
      suffix={suffix}
      locales="zh-CN"
      format={{ maximumFractionDigits: value < 10_000 ? 0 : 1 }}
      animated={!still}
    />
  )
}