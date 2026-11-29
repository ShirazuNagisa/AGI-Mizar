import { Moon, Sun, SunMoon } from 'lucide-react'
import { cn } from '@/lib/utils'
import type { ThemePreference } from '@/theme'
import { THEMES } from '@/theme'

interface ThemeTileProps {
  value: ThemePreference
  selected: boolean
  onSelect: (value: ThemePreference) => void
}

const TILE_META: Record<ThemePreference, { icon: typeof SunMoon; label: string }> = {
  system: { icon: SunMoon, label: '跟随系统' },
  light: { icon: Sun, label: '浅色' },
  dark: { icon: Moon, label: '深色' },
}

function ThemePreview({ value }: { value: ThemePreference }) {
  // 插画，不跟随主题
  const lightSidebar = '#F2F2F2'
  const lightContent = '#FFFFFF'
  const darkSidebar = '#1F1F1F'
  const darkContent = '#0A0A0A'

  if (value === 'system') {
    return (
      <div className="flex aspect-[4/3] w-full overflow-hidden rounded-lg">
        <div className="w-[30%]" style={{ background: lightSidebar }} />
        <div className="relative flex-1" style={{ background: lightContent }}>
          <div className="absolute inset-x-0 top-0 h-[14%]" style={{ background: lightSidebar }} />
        </div>
        <div className="w-[30%]" style={{ background: darkSidebar }} />
        <div className="relative flex-1" style={{ background: darkContent }}>
          <div className="absolute inset-x-0 top-0 h-[14%]" style={{ background: darkSidebar }} />
        </div>
      </div>
    )
  }

  const sidebar = value === 'light' ? lightSidebar : darkSidebar
  const content = value === 'light' ? lightContent : darkContent

  return (
    <div className="relative aspect-[4/3] w-full overflow-hidden rounded-lg" style={{ background: content }}>
      <div className="absolute inset-y-0 left-0 w-[30%]" style={{ background: sidebar }} />
      <div className="absolute inset-x-[30%] top-0 h-[14%]" style={{ background: sidebar }} />
      <div
        className="absolute bottom-[18%] left-[36%] h-[22%] w-[24%] rounded-sm border"
        style={{ borderColor: `${sidebar}`, background: content }}
      />
      <div
        className="absolute bottom-[18%] left-[63%] h-[22%] w-[24%] rounded-sm border"
        style={{ borderColor: `${sidebar}`, background: content }}
      />
    </div>
  )
}

export function ThemeTile({ value, selected, onSelect }: ThemeTileProps) {
  const meta = TILE_META[value]
  const Icon = meta.icon
  const listed = THEMES.find((item) => item.value === value)

  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={() => onSelect(value)}
      className={cn(
        'rounded-xl border-2 p-2 text-left outline-none transition-colors duration-120 focus-visible:ring-2 focus-visible:ring-ring',
        selected ? 'border-primary' : 'border-transparent hover:border-border',
      )}
    >
      <ThemePreview value={value} />
      <div className="mt-2 flex items-center justify-center gap-1.5 text-sm">
        <Icon className="size-4 shrink-0" aria-hidden />
        <span>{listed?.label ?? meta.label}</span>
      </div>
    </button>
  )
}