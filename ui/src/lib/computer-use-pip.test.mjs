import assert from 'node:assert/strict'
import test from 'node:test'

import {
  PIP_BADGE_MS,
  PIP_CARD_EMPTY_H,
  PIP_CARD_W,
  PIP_BOX_H,
  PIP_BOX_W,
  PIP_LEAVE_MS,
  PIP_MAX_CARDS,
  PIP_PAGE_INSET,
  clampToPage,
  defaultPosition,
  doubleClickResets,
  dragPosition,
  nextPipPresence,
  pipAppNameFor,
  pipCardHeight,
  pipCardSize,
  pipDismissToken,
  pipLeaveDuration,
  pipLeavingView,
  pipStillFor,
  pipViewSettled,
  pipRoleOffset,
  pipShouldMount,
  pipStage,
  readPosition,
  toPipView,
  writePosition,
} from './computer-use-pip.ts'

const PIXEL = 'iVBORw0KGgo='
const JPEG_PIXEL = '/9j/4AAQSkZJRg=='
const NOW = 1_700_000_002_000

function activity(overrides = {}) {
  return {
    identity: {
      sessionId: 'session-a',
      turn: 3,
      callId: 'call-1',
      rootCallId: 'root-1',
    },
    tool: 'click',
    phase: 'running',
    windowId: 'window-1',
    ...overrides,
  }
}

function thumbnail(overrides = {}) {
  return {
    clientId: 'enrollment-a',
    sessionId: 'session-a',
    snapshotId: 'snapshot-1',
    appBundleId: 'com.example.editor',
    appName: 'Safari',
    windowId: 'window-1',
    windowTitle: 'Start',
    width: 480,
    height: 320,
    scale: 2,
    pngBase64: PIXEL,
    capturedAtUnixMs: NOW - 200,
    stale: false,
    ...overrides,
  }
}

function snapshot(overrides = {}) {
  return {
    profile: 'desktop',
    status: {
      available: true,
      enrolled: true,
      running: true,
      detail: 'ready',
      executionAvailable: true,
      unavailableReason: null,
    },
    phase: 'running',
    snapshot: null,
    sessions: [],
    pendingApprovals: [],
    auditTail: null,
    auditError: null,
    activity: activity(),
    thumbnails: [thumbnail()],
    ...overrides,
  }
}

test('A1 a disabled tool or a finished call does not mount', () => {
  const live = snapshot()
  assert.equal(pipShouldMount(false, live, ['dsh:session-a']), false)
  assert.equal(pipShouldMount(true, null, ['dsh:session-a']), false)
  assert.equal(
    pipShouldMount(true, snapshot({ activity: activity({ phase: 'completed' }) }), ['dsh:session-a']),
    false,
  )
  assert.equal(
    pipShouldMount(true, snapshot({ activity: activity({ phase: 'failed' }) }), ['dsh:session-a']),
    false,
  )
  assert.equal(
    pipShouldMount(true, snapshot({ activity: activity({ phase: 'takeover' }) }), ['dsh:session-a']),
    false,
  )
})

test('A2 only the session that owns the live call is shown', () => {
  const live = snapshot()
  assert.equal(pipShouldMount(true, live, ['dsh:session-a']), true)
  // 外部 agent 的操作在应用内保持不可见：不属于已打开会话就不挂载。
  assert.equal(pipShouldMount(true, live, ['dsh:session-b']), false)
  assert.equal(pipShouldMount(true, live, ['dsh:session-b', 'dsh:session-a']), true)
})

test('A3 a drag follows the pointer one to one and stays where it was released', () => {
  const page = { w: 800, h: 600 }
  const size = { w: 180, h: 140 }
  const grab = { x: 100, y: 80, px: 40, py: 50 }
  const moved = dragPosition(grab, { x: 140, y: 10 }, size, page)
  assert.deepEqual(moved, { x: 200, y: 40 })
  const released = dragPosition(grab, { x: 140, y: 10 }, size, page)
  assert.deepEqual(released, moved)
})

test('A8 a missing, stale, or undecodable frame is an empty card', () => {
  const empty = toPipView(snapshot({ thumbnails: [] }), 'dsh:session-a', NOW)
  assert.equal(empty.windows.length, 1)
  assert.equal(empty.windows[0].frame, null)

  const stale = toPipView(
    snapshot({
      thumbnails: [
        thumbnail({ windowId: 'window-1', capturedAtUnixMs: NOW - 100 }),
        thumbnail({
          windowId: 'window-2',
          windowTitle: 'Other',
          capturedAtUnixMs: NOW - 2100,
          pngBase64: PIXEL,
        }),
      ],
    }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(stale.windows.length, 2)
  const old = stale.windows.find((card) => card.key.endsWith('/window-2'))
  assert.equal(old.frame, null)
  assert.notEqual(stale.windows.find((card) => card.key.endsWith('/window-1')).frame, null)

  const broken = toPipView(
    snapshot({ thumbnails: [thumbnail({ pngBase64: 'not-a-png' })] }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(broken.windows[0].frame, null)
  assert.equal(
    toPipView(snapshot({ thumbnails: [thumbnail({ width: 0, height: 0 })] }), 'dsh:session-a', NOW)
      .windows[0].frame,
    null,
  )
})

test('A10 position is stored per session and bad storage is ignored', () => {
  const memory = new Map()
  const store = {
    getItem: (key) => (memory.has(key) ? memory.get(key) : null),
    setItem: (key, value) => memory.set(key, value),
  }
  writePosition('dsh:session-a', { x: 12, y: 34 }, store)
  assert.deepEqual(readPosition('dsh:session-a', store), { x: 12, y: 34 })
  assert.equal(readPosition('dsh:session-b', store), null)
  memory.set('agi-mizar.cu.pip.position.dsh:session-b', '{')
  assert.equal(readPosition('dsh:session-b', store), null)
  memory.set('agi-mizar.cu.pip.position.dsh:session-c', JSON.stringify({ x: 1, y: 'nope' }))
  assert.equal(readPosition('dsh:session-c', store), null)
  const throwing = {
    getItem: () => {
      throw new Error('denied')
    },
    setItem: () => {
      throw new Error('quota')
    },
  }
  assert.equal(readPosition('dsh:session-a', throwing), null)
  writePosition('dsh:session-a', { x: 1, y: 1 }, throwing)
  assert.equal(readPosition('dsh:session-a', null), null)
})

test('clamp keeps the card inside the page, including a page smaller than the card', () => {
  const size = { w: 180, h: 140 }
  assert.deepEqual(clampToPage(-40, -10, size, { w: 800, h: 600 }), {
    x: PIP_PAGE_INSET,
    y: PIP_PAGE_INSET,
  })
  assert.deepEqual(clampToPage(9999, 9999, size, { w: 800, h: 600 }), {
    x: 800 - 180 - PIP_PAGE_INSET,
    y: 600 - 140 - PIP_PAGE_INSET,
  })
  assert.deepEqual(clampToPage(100, 100, size, { w: 100, h: 50 }), {
    x: PIP_PAGE_INSET,
    y: PIP_PAGE_INSET,
  })
  assert.deepEqual(clampToPage(Number.NaN, 20, size, { w: 0, h: 0 }), {
    x: PIP_PAGE_INSET,
    y: PIP_PAGE_INSET,
  })
  const home = defaultPosition({ w: 800, h: 600 }, size)
  assert.equal(home.x, 800 - 180 - 16)
  assert.equal(home.y, 600 - 140 - 16)
})

test('duplicate windows keep the newest frame and the stack folds after four', () => {
  const view = toPipView(
    snapshot({
      activity: activity({ windowId: null }),
      thumbnails: [
        thumbnail({ windowId: 'window-1', capturedAtUnixMs: 10, pngBase64: null }),
        thumbnail({ windowId: 'window-1', capturedAtUnixMs: 50, windowTitle: 'Newer' }),
        ...Array.from({ length: 5 }, (_unused, index) =>
          thumbnail({
            windowId: `extra-${index}`,
            capturedAtUnixMs: 100 + index,
            windowTitle: `Extra ${index}`,
          }),
        ),
      ],
    }),
    'dsh:session-a',
    NOW,
  )
    assert.equal(view.overflow, 2)
    assert.equal(view.windows.length, PIP_MAX_CARDS)
    const newest = view.windows[0]
    assert.ok(newest.key.endsWith('/extra-4'))
})

test('a named window that has no frame still picks a front card', () => {
  const view = toPipView(
    snapshot({
      activity: activity({ windowId: 'missing' }),
      thumbnails: [thumbnail({ windowId: 'window-9', capturedAtUnixMs: 80 })],
    }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(view.frontKey, 'enrollment-a/session-a/window-9')
  assert.equal(view.windows[0].key, view.frontKey)
})

test('no activity for this session is not a view, and a pointer is never invented', () => {
  assert.equal(toPipView(snapshot({ activity: null }), 'dsh:session-a', NOW), null)
  assert.equal(toPipView(snapshot(), 'dsh:other', NOW), null)
  const view = toPipView(snapshot(), 'dsh:session-a', NOW)
  assert.equal(view.windows[0].pointer, null)
  assert.equal(view.windows[0].action, 'running')
  const pointed = toPipView(
    snapshot({
      activity: activity({ pointer: { x: 0.25, y: 0.5 }, phase: 'completed' }),
    }),
    'dsh:session-a',
    NOW,
  )
  assert.deepEqual(pointed.windows[0].pointer, { x: 0.25, y: 0.5 })
  assert.equal(pointed.windows[0].action, 'ok')
})

test('the grabbed front card stays put while the back card opens', () => {
  const closed = pipRoleOffset('front', 0, 'front')
  const open = pipRoleOffset('front', 1, 'front')
  assert.equal(closed.x, open.x)
  assert.equal(closed.y, open.y)
  assert.equal(open.scale, 1.05)
  const back = pipRoleOffset('back', 1, 'front')
  assert.ok(back.x < pipRoleOffset('back', 0, 'front').x)
  const stage = pipStage(PIP_CARD_W, PIP_CARD_EMPTY_H, 2)
  const resting = stage.place(0, 0)
  const grabbed = stage.place(0, 1)
  assert.equal(resting.x, grabbed.x)
  assert.equal(resting.y, grabbed.y)
  assert.ok(stage.w > 168)
  assert.ok(stage.h > PIP_CARD_EMPTY_H)
})

test('card height follows the frame and dismiss resets on the next call', () => {
  assert.equal(pipCardHeight(null), PIP_CARD_EMPTY_H)
  // Codex 的浮窗保持窗口形状，只在 16:9 框内缩放：
  // 竖长窗口（计算器）是一条窄条，超宽窗口是一条扁条。
  assert.deepEqual(pipCardSize({ width: 230, height: 408 }), { w: 54, h: PIP_BOX_H })
  assert.deepEqual(pipCardSize({ width: 1710, height: 1112 }), { w: 146, h: PIP_BOX_H })
  assert.deepEqual(pipCardSize({ width: 400, height: 10 }), { w: PIP_BOX_W, h: 24 })
  assert.deepEqual(pipCardSize({ width: 1, height: 1 }), { w: PIP_BOX_H, h: PIP_BOX_H })
  const first = activity()
  const next = activity({ identity: { ...activity().identity, callId: 'call-2' } })
  assert.notEqual(pipDismissToken('dsh:session-a', first), pipDismissToken('dsh:session-a', next))
})

test('a live approval without an activity field still belongs to that DSH session', () => {
  const view = snapshot()
  delete view.activity
  view.phase = 'awaiting_approval'
  view.pendingApprovals = [
    {
      approvalId: 'approval-1',
      clientId: 'client-1',
      sessionId: 'session-a',
      tool: 'get_app_state',
      appBundleId: 'com.apple.calculator',
      windowId: 'window-1',
      actionDigest: 'abc',
      createdAtUnixMs: NOW,
      expiresAtUnixMs: NOW + 60_000,
    },
  ]
  assert.equal(pipShouldMount(true, view, ['dsh:session-a']), true)
  assert.equal(pipShouldMount(true, view, ['dsh:session-b']), false)
  const pip = toPipView(view, 'dsh:session-a', NOW)
  assert.equal(pip?.phase, 'awaiting_approval')
  assert.equal(pip?.windows.length, 1)
})

test('preview frames prefer JPEG over thumbnails on the same snapshot', () => {
  const fromFrames = toPipView(
    snapshot({
      frames: [
        {
          clientId: 'enrollment-a',
          sessionId: 'session-a',
          windowId: 'window-1',
          width: 480,
          height: 320,
          scale: 2,
          jpegBase64: JPEG_PIXEL,
          capturedAtUnixMs: NOW - 200,
        },
      ],
      thumbnails: [thumbnail({ windowId: 'window-1', pngBase64: 'wrong-png' })],
    }),
    'dsh:session-a',
    NOW,
  )
  const card = fromFrames.windows.find((entry) => entry.key.endsWith('/window-1'))
  assert.notEqual(card?.frame, null)
  assert.ok(card?.frame?.src.startsWith('data:image/jpeg;base64,'))
})

test('a stale preview frame is an empty card and thumbnails are not used', () => {
  const stale = toPipView(
    snapshot({
      frames: [
        {
          clientId: 'enrollment-a',
          sessionId: 'session-a',
          windowId: 'window-1',
          width: 480,
          height: 320,
          scale: 2,
          jpegBase64: JPEG_PIXEL,
          capturedAtUnixMs: NOW - 2100,
        },
      ],
      thumbnails: [thumbnail({ capturedAtUnixMs: NOW - 200 })],
    }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(stale.windows[0].frame, null)
})

test('no frames property keeps drawing PNG thumbnails', () => {
  const view = toPipView(snapshot({ thumbnails: [thumbnail()] }), 'dsh:session-a', NOW)
  assert.notEqual(view.windows[0].frame, null)
  assert.ok(view.windows[0].frame.src.startsWith('data:image/png;base64,'))
})

test('leaving is immediate when the page changes and animated when the call ends', () => {
  assert.equal(nextPipPresence('shown', false, true), 'absent')
  assert.equal(nextPipPresence('shown', false, false), 'leaving')
  assert.equal(nextPipPresence('leaving', true, false), 'shown')
  assert.equal(nextPipPresence('absent', false, false), 'absent')
  assert.equal(doubleClickResets(3, 400), true)
  assert.equal(doubleClickResets(5, 100), false)
  assert.equal(doubleClickResets(0, 401), false)
})

const JPEG_FRAME = (overrides = {}) => ({
  clientId: 'enrollment-a',
  sessionId: 'session-a',
  windowId: 'window-1',
  width: 480,
  height: 320,
  scale: 2,
  jpegBase64: JPEG_PIXEL,
  capturedAtUnixMs: NOW - 200,
  ...overrides,
})

test('bug-1: leaving freezes the last view, then lets one terminal view paint the badge', () => {
  const running = toPipView(snapshot(), 'dsh:session-a', NOW)
  assert.equal(running.windows[0].action, 'running')
  assert.equal(pipViewSettled(running), false)
  assert.equal(pipLeaveDuration(running), PIP_LEAVE_MS)

  // The same tick that stops the call live carries `completed`: the frozen
  // view must switch once so ✓ can be drawn during the fade.
  const done = snapshot({ activity: activity({ phase: 'completed' }) })
  const terminal = pipLeavingView(done, 'dsh:session-a', running, NOW + 250)
  assert.equal(terminal.windows[0].action, 'ok')
  assert.equal(pipViewSettled(terminal), true)
  assert.equal(pipLeaveDuration(terminal), PIP_BADGE_MS + PIP_LEAVE_MS)

  // Once frozen, a later snapshot (another call, another phase) loses.
  const later = snapshot({ activity: activity({ phase: 'failed', tool: 'click' }) })
  assert.equal(pipLeavingView(later, 'dsh:session-a', terminal, NOW + 500), terminal)
})

test('bug-1: a failed terminal call also reaches the frozen view', () => {
  const running = toPipView(snapshot(), 'dsh:session-a', NOW)
  const failed = pipLeavingView(
    snapshot({ activity: activity({ phase: 'failed' }) }),
    'dsh:session-a',
    running,
    NOW + 100,
  )
  assert.equal(failed.windows[0].action, 'failed')
  assert.equal(failed.windows[0].pointer, null)
})

test('bug-2: one pointer belongs to the activity\'s window, not to every card', () => {
  const view = toPipView(
    snapshot({
      activity: activity({ windowId: 'window-2', pointer: { x: 0.25, y: 0.75 } }),
      thumbnails: [
        thumbnail({ windowId: 'window-1', capturedAtUnixMs: NOW - 100 }),
        thumbnail({ windowId: 'window-2', capturedAtUnixMs: NOW - 300 }),
      ],
    }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(view.windows.length, 2)
  const front = view.windows[0]
  assert.ok(front.key.endsWith('/window-2'))
  assert.deepEqual(front.pointer, { x: 0.25, y: 0.75 })
  for (const card of view.windows.slice(1)) assert.equal(card.pointer, null)
})

test('bug-2: a named snapshot wins over the window when both are known', () => {
  const view = toPipView(
    snapshot({
      activity: activity({
        windowId: null,
        snapshotId: 'snapshot-2',
        pointer: { x: 0.1, y: 0.2 },
      }),
      thumbnails: [
        thumbnail({ windowId: 'window-1', snapshotId: 'snapshot-1', capturedAtUnixMs: NOW - 100 }),
        thumbnail({ windowId: 'window-2', snapshotId: 'snapshot-2', capturedAtUnixMs: NOW - 300 }),
      ],
    }),
    'dsh:session-a',
    NOW,
  )
  const pointed = view.windows.filter((card) => card.pointer !== null)
  assert.equal(pointed.length, 1)
  assert.ok(pointed[0].key.endsWith('/window-2'))
  assert.deepEqual(pointed[0].pointer, { x: 0.1, y: 0.2 })
})

test('a frame card borrows its app name from the stills the broker kept', () => {
  const view = toPipView(
    snapshot({
      frames: [JPEG_FRAME()],
      stills: [thumbnail({ windowId: 'window-1', appName: 'Safari' })],
    }),
    'dsh:session-a',
    NOW,
  )
  assert.equal(view.windows[0].appName, 'Safari')
  assert.equal(pipAppNameFor(snapshot({ stills: [thumbnail({ appName: 'Safari' })] }), 'session-a', 'window-1'), 'Safari')
  assert.equal(pipAppNameFor(snapshot({ stills: [thumbnail({ appName: 'Safari' })] }), 'session-a', 'window-9'), null)
  assert.equal(pipStillFor(snapshot({ stills: [] }), 'session-a', 'window-1'), null)
})
