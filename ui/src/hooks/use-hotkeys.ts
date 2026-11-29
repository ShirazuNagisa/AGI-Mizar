import { useEffect, useRef } from 'react'

export type HotkeyChord =
  | 'mod+K'
  | 'mod+,'
  | 'mod+1'
  | 'mod+2'
  | 'mod+3'
  | 'mod+4'
  | 'mod+5'
  | 'Escape'

export type HotkeyMap = Partial<Record<HotkeyChord, () => void>>

function mainWindowOnly(): boolean {
  const params = new URLSearchParams(window.location.search)
  if (params.get('panel') === 'tray') return false
  if (params.get('window') === 'settings') return false
  return true
}

function modKey(event: KeyboardEvent): boolean {
  const mac = /Mac|iPhone|iPod|iPad/i.test(navigator.platform)
  return mac ? event.metaKey : event.ctrlKey
}

function typingSurface(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  const el = target.closest(
    'input, textarea, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]',
  )
  return el !== null
}

function matchesChord(event: KeyboardEvent, chord: HotkeyChord): boolean {
  const mod = modKey(event)
  switch (chord) {
    case 'Escape':
      return event.key === 'Escape' && !mod && !event.altKey
    case 'mod+K':
      return mod && event.key.toLowerCase() === 'k' && !event.altKey
    case 'mod+,':
      return mod && event.key === ',' && !event.altKey
    case 'mod+1':
    case 'mod+2':
    case 'mod+3':
    case 'mod+4':
    case 'mod+5':
      return mod && event.key === chord.slice(-1) && !event.altKey
    default:
      return false
  }
}

/** Register shortcuts on the main window only (§6.2). */
export function useHotkeys(map: HotkeyMap): void {
  const mapRef = useRef(map)
  mapRef.current = map

  useEffect(() => {
    if (!mainWindowOnly()) return

    const onKeyDown = (event: KeyboardEvent) => {
      const inField = typingSurface(event.target)
      const allowInField = matchesChord(event, 'mod+K')

      for (const [chord, action] of Object.entries(mapRef.current) as [
        HotkeyChord,
        (() => void) | undefined,
      ][]) {
        if (action === undefined) continue
        if (inField && chord !== 'mod+K' && !allowInField) continue
        if (!matchesChord(event, chord)) continue
        event.preventDefault()
        action()
        return
      }
    }

    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [])
}