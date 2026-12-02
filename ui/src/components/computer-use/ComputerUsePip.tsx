import { useCallback, useEffect, useRef, useState } from 'react'
import type { MouseEvent as ReactMouseEvent, PointerEvent as ReactPointerEvent, RefObject } from 'react'
import { ComputerUseControlPanel } from '../ComputerUseControlPanel'
import { computerUseDshStatus } from '../../lib/computer-use-desktop'
import {
  FAN_SPRING,
  POSITION_SPRING,
  SPRING_DT,
  springSettled,
  stepSpring,
} from '../../lib/pip-spring'
import {
  PIP_APPEAR_MS,
  PIP_LEAVE_MS,
  PIP_POLL_MS,
  PIP_Z,
  browserPositionStore,
  clampToPage,
  defaultPosition,
  doubleClickResets,
  dragPosition,
  easeOut,
  pipCardSize,
  pipActivityForSession,
  pipDismissToken,
  pipLeaveDuration,
  pipLeavingView,
  pipShadow,
  pipStage,
  pipSnapshot,
  pipVisibleSession,
  readPosition,
  toPipView,
  type PipSnapshot,
  writePosition,
  type PageSize,
  type PipView,
  type PointerGrab,
} from '../../lib/computer-use-pip'
import { PipCard } from './pip/PipCard'
import { PipChrome } from './pip/PipChrome'

type Motion = 'appearing' | 'idle' | 'dragging' | 'settling' | 'recentering'

function prefersReducedMotion(): boolean {
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

function measure(pageRef: RefObject<HTMLElement | null>): PageSize {
  const node = pageRef.current
  if (node === null) return { w: 0, h: 0 }
  const rect = node.getBoundingClientRect()
  return { w: rect.width, h: rect.height }
}

/**
 * The draggable stack for one live call.
 *
 * Position, fan and opacity are written onto the DOM from a single animation
 * frame. React re-renders when the window list changes; it does not own the
 * transform, so a snapshot poll cannot pull the card back to where it started.
 */
export function ComputerUsePip({
  sessionKey,
  view,
  pageRef,
  leaving,
  controlAvailable,
  onDismiss,
  onOpenControl,
  onLeft,
}: {
  sessionKey: string
  view: PipView
  pageRef: RefObject<HTMLElement | null>
  leaving: boolean
  controlAvailable: boolean
  onDismiss: () => void
  onOpenControl: () => void
  onLeft: () => void
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const cardNodes = useRef<Array<HTMLElement | null>>([])
  const posRef = useRef({ x: 0, y: 0 })
  const fanRef = useRef(0)
  const fanVelocity = useRef(0)
  const fanTarget = useRef(0)
  const motion = useRef<Motion>('appearing')
  const recenter = useRef<{ x: number; y: number } | null>(null)
  const recenterVelocity = useRef({ x: 0, y: 0 })
  const pageSize = useRef<PageSize>({ w: 0, h: 0 })
  const grab = useRef<PointerGrab | null>(null)
  const release = useRef({ at: 0, moved: 0 })
  const appearAt = useRef(0)
  const leaveAt = useRef<number | null>(null)
  const leaveMs = useRef(PIP_LEAVE_MS)
  const frame = useRef<number>(0)
  const lastFrame = useRef<number | null>(null)
  const userSelect = useRef('')
  const draggingBody = useRef(false)
  const reduced = useRef(prefersReducedMotion())
  const [hover, setHover] = useState(false)
  const onLeftRef = useRef(onLeft)
  onLeftRef.current = onLeft

  const windowsRef = useRef(view.windows)
  windowsRef.current = view.windows
  const viewRef = useRef(view)
  viewRef.current = view
  // 所有卡片共用一个尺寸：取最前那张卡的窗口形状，塞进 16:9 框。
  // 多窗口时形状取前者、其余用 object-contain 信箱对齐。
  const cardSize = pipCardSize(view.windows[0]?.frame ?? null)
  const stage = pipStage(cardSize.w, cardSize.h, view.windows.length)
  const stageRef = useRef(stage)
  stageRef.current = stage

  // 卡片尺寸会随被控窗口的形状变化（计算器是窄条、Safari 接近满框）。
  // 尺寸一变就要重新夹取，否则窗口缩小时卡片可能整个落到可视区之外。
  useEffect(() => {
    const page = measure(pageRefRef.current)
    pageSize.current = page
    const nextSize = { w: stage.w, h: stage.h }
    posRef.current = clampToPage(posRef.current.x, posRef.current.y, nextSize, page)
    paintRef.current()
  }, [stage.w, stage.h])

  const paint = useCallback(() => {
    const root = rootRef.current
    if (root === null) return
    const current = stageRef.current
    const fan = fanRef.current
    const pos = posRef.current
    const now = performance.now()
    let appear = 1
    if (!reduced.current && motion.current === 'appearing') {
      appear = easeOut((now - appearAt.current) / PIP_APPEAR_MS)
    }
    let opacity = appear
    if (leaveAt.current !== null) {
      opacity = reduced.current ? 0 : 1 - easeOut((now - leaveAt.current) / leaveMs.current)
    }
    const scale = reduced.current ? 1 : 0.96 + 0.04 * appear
    root.style.opacity = String(Math.max(0, Math.min(1, opacity)))
    root.style.transform = `translate3d(${pos.x}px, ${pos.y}px, 0) scale(${scale})`
    windowsRef.current.forEach((_card, index) => {
      const node = cardNodes.current[index]
      if (node === undefined || node === null) return
      const place = current.place(index, fan)
      node.style.transform = `translate3d(${place.x}px, ${place.y}px, 0) scale(${place.scale})`
      if (index === 0) node.style.boxShadow = pipShadow(fan)
    })
  }, [])

  const stopBodyDrag = useCallback(() => {
    if (!draggingBody.current) return
    document.body.style.userSelect = userSelect.current
    draggingBody.current = false
    const root = rootRef.current
    if (root !== null) root.style.cursor = ''
  }, [])

  const tick = useCallback((now: number) => {
    frame.current = 0
    const previous = lastFrame.current
    lastFrame.current = now
    const dt = previous === null ? SPRING_DT : Math.max(0, (now - previous) / 1000)
    if (reduced.current) {
      fanRef.current = fanTarget.current
      fanVelocity.current = 0
    } else {
      const nextFan = stepSpring(
        fanRef.current,
        fanVelocity.current,
        fanTarget.current,
        FAN_SPRING.k,
        FAN_SPRING.c,
        dt,
      )
      fanRef.current = nextFan.value
      fanVelocity.current = nextFan.velocity
    }
    if (motion.current === 'recentering' && recenter.current !== null) {
      const target = recenter.current
      if (reduced.current) {
        posRef.current = target
        motion.current = 'idle'
        writePosition(sessionKey, target, browserPositionStore())
      } else {
        const nextX = stepSpring(
          posRef.current.x,
          recenterVelocity.current.x,
          target.x,
          POSITION_SPRING.k,
          POSITION_SPRING.c,
          dt,
        )
        const nextY = stepSpring(
          posRef.current.y,
          recenterVelocity.current.y,
          target.y,
          POSITION_SPRING.k,
          POSITION_SPRING.c,
          dt,
        )
        posRef.current = { x: nextX.value, y: nextY.value }
        recenterVelocity.current = { x: nextX.velocity, y: nextY.velocity }
        if (springSettled(nextX.value, nextX.velocity, target.x) && springSettled(nextY.value, nextY.velocity, target.y)) {
          posRef.current = target
          motion.current = 'idle'
          writePosition(sessionKey, target, browserPositionStore())
        }
      }
    }
    if (motion.current === 'appearing') {
      const done = reduced.current || now - appearAt.current >= PIP_APPEAR_MS
      if (done) motion.current = 'idle'
    }
    if (motion.current === 'settling' && springSettled(fanRef.current, fanVelocity.current, fanTarget.current)) {
      fanRef.current = fanTarget.current
      fanVelocity.current = 0
      motion.current = 'idle'
    }
    paint()
    const leavingNow = leaveAt.current !== null
    const leaveDone = leavingNow && (reduced.current || now - (leaveAt.current ?? now) >= leaveMs.current)
    if (leaveDone) {
      onLeftRef.current()
      return
    }
    const fanMoving = !springSettled(fanRef.current, fanVelocity.current, fanTarget.current)
    const busy =
      motion.current === 'appearing' ||
      motion.current === 'dragging' ||
      motion.current === 'settling' ||
      motion.current === 'recentering' ||
      leavingNow ||
      fanMoving
    if (busy) frame.current = window.requestAnimationFrame(tick)
  }, [paint, sessionKey])

  const ensureLoop = useCallback(() => {
    if (frame.current !== 0) return
    lastFrame.current = null
    frame.current = window.requestAnimationFrame(tick)
  }, [tick])
  const ensureLoopRef = useRef(ensureLoop)
  ensureLoopRef.current = ensureLoop
  const paintRef = useRef(paint)
  paintRef.current = paint
  const pageRefRef = useRef(pageRef)
  pageRefRef.current = pageRef

  useEffect(() => {
    reduced.current = prefersReducedMotion()
    const page = measure(pageRefRef.current)
    pageSize.current = page
    const size = { w: stageRef.current.w, h: stageRef.current.h }
    const stored = readPosition(sessionKey, browserPositionStore())
    posRef.current = stored === null ? defaultPosition(page, size) : clampToPage(stored.x, stored.y, size, page)
    fanRef.current = 0
    fanVelocity.current = 0
    fanTarget.current = 0
    motion.current = reduced.current ? 'idle' : 'appearing'
    appearAt.current = performance.now()
    leaveAt.current = null
    paintRef.current()
    ensureLoopRef.current()
    const observed = pageRefRef.current.current
    // 窗口变小 / 卡片变大 / 缩放变化都要重新夹取，否则卡片会停在窗口外"消失"。
    const reclamp = () => {
      const nextPage = measure(pageRefRef.current)
      pageSize.current = nextPage
      const nextSize = { w: stageRef.current.w, h: stageRef.current.h }
      posRef.current = clampToPage(posRef.current.x, posRef.current.y, nextSize, nextPage)
      if (motion.current !== 'dragging') writePosition(sessionKey, posRef.current, browserPositionStore())
      paintRef.current()
    }
    const observer = new ResizeObserver(reclamp)
    if (observed !== null) observer.observe(observed)
    window.addEventListener('resize', reclamp)
    return () => {
      window.removeEventListener('resize', reclamp)
      observer.disconnect()
      if (frame.current !== 0) window.cancelAnimationFrame(frame.current)
      frame.current = 0
      stopBodyDrag()
    }
  }, [sessionKey, stopBodyDrag])

  // A settled ✓/× needs its 1200 ms of paint before the 150 ms fade. The host
  // hands over the terminal view together with `leaving`, so the decision is
  // made once, at the start of the fade.
  const settled = view.windows.some(
    (card) => card.action === 'ok' || card.action === 'failed',
  )
  useEffect(() => {
    if (!leaving) {
      leaveAt.current = null
      leaveMs.current = PIP_LEAVE_MS
      return
    }
    leaveMs.current = settled ? pipLeaveDuration(viewRef.current) : PIP_LEAVE_MS
    leaveAt.current = performance.now()
    motion.current = motion.current === 'dragging' ? 'settling' : motion.current
    fanTarget.current = 0
    stopBodyDrag()
    ensureLoop()
  }, [ensureLoop, leaving, settled, stopBodyDrag])

  function endDrag(event: ReactPointerEvent<HTMLDivElement>) {
    if (motion.current !== 'dragging') return
    motion.current = 'settling'
    fanTarget.current = 0
    const root = rootRef.current
    if (root !== null && root.hasPointerCapture(event.pointerId)) root.releasePointerCapture(event.pointerId)
    stopBodyDrag()
    const origin = grab.current
    const moved = origin === null ? 0 : Math.hypot(event.clientX - origin.px, event.clientY - origin.py)
    release.current = { at: performance.now(), moved }
    grab.current = null
    writePosition(sessionKey, posRef.current, browserPositionStore())
    ensureLoop()
  }

  function onPointerDown(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.button !== 0 && event.pointerType === 'mouse') return
    const target = event.target
    if (target instanceof Element && target.closest('[data-drag="off"]') !== null) return
    if (motion.current !== 'idle' && motion.current !== 'settling') return
    const root = rootRef.current
    if (root === null) return
    event.preventDefault()
    root.setPointerCapture(event.pointerId)
    pageSize.current = measure(pageRef)
    grab.current = { x: posRef.current.x, y: posRef.current.y, px: event.clientX, py: event.clientY }
    motion.current = 'dragging'
    fanTarget.current = 1
    userSelect.current = document.body.style.userSelect
    document.body.style.userSelect = 'none'
    draggingBody.current = true
    root.style.cursor = 'grabbing'
    ensureLoop()
  }

  function onPointerMove(event: ReactPointerEvent<HTMLDivElement>) {
    if (motion.current !== 'dragging' || grab.current === null) return
    const size = { w: stageRef.current.w, h: stageRef.current.h }
    posRef.current = dragPosition(
      grab.current,
      { x: event.clientX, y: event.clientY },
      size,
      pageSize.current,
    )
  }

  function onDoubleClick(event: ReactMouseEvent<HTMLDivElement>) {
    const target = event.target
    if (target instanceof Element && target.closest('[data-drag="off"]') !== null) return
    const elapsed = performance.now() - release.current.at
    if (!doubleClickResets(release.current.moved, elapsed)) return
    if (motion.current !== 'idle' && motion.current !== 'settling') return
    const page = measure(pageRef)
    pageSize.current = page
    const size = { w: stageRef.current.w, h: stageRef.current.h }
    recenter.current = defaultPosition(page, size)
    recenterVelocity.current = { x: 0, y: 0 }
    motion.current = 'recentering'
    ensureLoop()
  }

  const frontKey = view.frontKey
  return (
    <div
      ref={rootRef}
      data-testid="cu-pip"
      className="absolute left-0 top-0 cursor-grab touch-none select-none"
      style={{
        zIndex: PIP_Z,
        width: stage.w,
        height: stage.h,
        willChange: 'transform',
        contain: 'layout paint',
        transformOrigin: '0 0',
      }}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onLostPointerCapture={endDrag}
      onDoubleClick={onDoubleClick}
      onPointerEnter={() => setHover(true)}
      onPointerLeave={() => setHover(false)}
    >
      <div className="relative h-full w-full">
        {view.windows.map((card, index) => (
          <PipCard
            key={card.key}
            card={card}
            width={cardSize.w}
            height={cardSize.h}
            isFront={card.key === frontKey || (frontKey === null && index === 0)}
            cardRef={(node) => {
              cardNodes.current[index] = node
            }}
          />
        ))}
        {view.overflow > 0 ? (
          <span className="pointer-events-none absolute bottom-1 right-1 z-[2] text-[11px] text-muted-foreground">
            +{view.overflow}
          </span>
        ) : null}
        <PipChrome
          visible={hover}
          controlAvailable={controlAvailable}
          onDismiss={onDismiss}
          onOpen={onOpenControl}
        />
      </div>
    </div>
  )
}

/**
 * Mounts the layer only while this page's session has a live call.
 *
 * The fast poll runs only then. Ending the call fades the layer out; leaving
 * the page, or the session dropping out of the recent list, removes it at once.
 */
export function ComputerUsePipHost({
  enabled,
  sessionKeys,
  pageRef,
  controlAvailable,
}: {
  enabled: boolean
  sessionKeys: readonly string[]
  pageRef: RefObject<HTMLElement | null>
  controlAvailable: boolean
}) {
  const [source, setSource] = useState<PipSnapshot | null>(null)
  const [dismissed, setDismissed] = useState<string | null>(null)
  const [held, setHeld] = useState<{ key: string; view: PipView } | null>(null)
  const [leaving, setLeaving] = useState(false)
  const [controlOpen, setControlOpen] = useState(false)
  const heldKey = useRef<string | null>(null)
  // The view the fade keeps. Set once when the call stops being live, so the
  // terminal phase can replace the "running" badge exactly once.
  const frozenView = useRef<PipView | null>(null)
  const sessionKeyList = useRef(sessionKeys)
  sessionKeyList.current = sessionKeys
  const keys = sessionKeys.join('\u0000')
  const liveKey = enabled ? pipVisibleSession(source, sessionKeys) : null
  const activity = liveKey !== null && source !== null ? pipActivityForSession(source, liveKey) : null
  const token = liveKey !== null && activity !== null ? pipDismissToken(liveKey, activity) : null
  const live = liveKey !== null && token !== dismissed

  useEffect(() => {
    if (!enabled || !controlAvailable) {
      setSource(null)
      return
    }
    let alive = true
    let failures = 0
    let profile = ''
    const read = async () => {
      if (document.visibilityState === 'hidden') return
      try {
        if (profile === '') {
          const status = await computerUseDshStatus(null)
          profile = status.profile?.trim() ?? ''
          if (profile === '') return
        }
        const next = await pipSnapshot(profile, 0)
        if (!alive) return
        failures = 0
        const reported = next.profile?.trim() ?? ''
        if (reported !== '') profile = reported
        setSource(next)
      } catch {
        if (!alive) return
        failures += 1
        if (failures >= 3) setSource(null)
      }
    }
    void read()
    const timer = window.setInterval(() => void read(), PIP_POLL_MS)
    return () => {
      alive = false
      window.clearInterval(timer)
    }
  }, [controlAvailable, enabled, keys])

  useEffect(() => {
    const list = sessionKeyList.current
    const currentKey = heldKey.current
    const sessionGone = currentKey !== null && !list.includes(currentKey)
    if (!enabled || sessionGone) {
      heldKey.current = null
      frozenView.current = null
      setLeaving(false)
      setHeld(null)
      setControlOpen(false)
      return
    }
    if (live && liveKey !== null && source !== null) {
      const next = toPipView(source, liveKey)
      if (next !== null) {
        heldKey.current = liveKey
        frozenView.current = null
        setHeld({ key: liveKey, view: next })
        setLeaving(false)
      }
      return
    }
    if (currentKey !== null) {
      // Freeze the last view, but let a terminal snapshot replace the running
      // one once: that is the render the ok/failed badge needs.
      const frozen = pipLeavingView(source, currentKey, frozenView.current)
      if (frozen !== null && frozen !== frozenView.current) {
        frozenView.current = frozen
        setHeld({ key: currentKey, view: frozen })
      }
      setLeaving(true)
    }
  }, [enabled, keys, live, liveKey, source])

  const close = useCallback(() => {
    heldKey.current = null
    frozenView.current = null
    setLeaving(false)
    setHeld(null)
    setControlOpen(false)
  }, [])

  if (held === null) return null
  const profile = (source?.profile ?? '').trim()
  return (
    <>
      <ComputerUsePip
        sessionKey={held.key}
        view={held.view}
        pageRef={pageRef}
        leaving={leaving}
        controlAvailable={controlAvailable}
        onDismiss={() => {
          if (token !== null) setDismissed(token)
          else setDismissed(held.key)
        }}
        onOpenControl={() => {
          if (controlAvailable) setControlOpen(true)
        }}
        onLeft={close}
      />
      {controlOpen ? (
        <div
          data-drag="off"
          className="absolute bottom-3 right-3 z-30 max-h-[70%] w-[min(420px,calc(100%-24px))] overflow-y-auto"
        >
          <div className="mb-2 flex justify-end">
            <button
              type="button"
              tabIndex={-1}
              className="bg-card px-2 py-1 text-[11px] text-muted-foreground"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => setControlOpen(false)}
            >
              关闭
            </button>
          </div>
          <ComputerUseControlPanel
            profile={profile}
            desktopAvailable={controlAvailable}
            computerUseEnabled
          />
        </div>
      ) : null}
    </>
  )
}
