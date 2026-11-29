import type { KeyboardEvent } from 'react'
import { Section } from '@/components/mizar/section'
import { ThemeTile } from '@/components/mizar/theme-tile'
import { THEMES, type ThemePreference } from '@/theme'

/** The three appearances. Arrow keys move the selection the way a radio group does. */
export function AppearanceTab({
  theme,
  onThemeChange,
}: {
  theme: ThemePreference
  onThemeChange: (theme: ThemePreference) => void
}) {
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const delta =
      event.key === 'ArrowRight' || event.key === 'ArrowDown'
        ? 1
        : event.key === 'ArrowLeft' || event.key === 'ArrowUp'
          ? -1
          : 0
    if (delta === 0) return
    event.preventDefault()
    const index = THEMES.findIndex((option) => option.value === theme)
    const nextIndex = (index + delta + THEMES.length) % THEMES.length
    const next = THEMES[nextIndex]
    if (next === undefined) return
    onThemeChange(next.value)
    event.currentTarget.querySelectorAll('button').item(nextIndex)?.focus()
  }

  return (
    <Section title="主题">
      <div
        role="radiogroup"
        aria-label="主题"
        className="grid grid-cols-3 gap-3"
        onKeyDown={onKeyDown}
      >
        {THEMES.map((option) => (
          <ThemeTile
            key={option.value}
            value={option.value}
            selected={theme === option.value}
            onSelect={() => onThemeChange(option.value)}
          />
        ))}
      </div>
    </Section>
  )
}
