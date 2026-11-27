import assert from 'node:assert/strict'
import test from 'node:test'

import {
  HUD_MAX_CARDS,
  foldHudCards,
  hudCards,
  hudErrorLine,
  hudNotice,
  hudPhaseLabel,
  hudProfile,
  hudRelativeTime,
  hudThumbnailImage,
  hudCardThumbnail,
} from './computer-use-hud.ts'

function view(overrides = {}) {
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
    ...overrides,
  }
}

function session(clientId, sessionId) {
  return { key: { clientId, sessionId }, registeredEpoch: 1 }
}

function approval(overrides = {}) {
  return {
    approvalId: 'approval-1',
    clientId: 'enrollment-a',
    sessionId: 'session-a',
    tool: 'click',
    appBundleId: 'com.example.editor',
    windowId: 'window-42',
    actionDigest: 'digest',
    createdAtUnixMs: 1_700_000_000_000,
    expiresAtUnixMs: 1_700_000_060_000,
    ...overrides,
  }
}

test('the HUD profile comes from the URL first, then what it remembered', () => {
  assert.equal(hudProfile('?hud=1&profile=desktop', null), 'desktop')
  assert.equal(hudProfile('?hud=1', 'desktop'), 'desktop')
  assert.equal(hudProfile('?hud=1&profile=%20desktop%20', 'other'), 'desktop')
  assert.equal(hudProfile('?hud=1&profile=', 'desktop'), 'desktop')
  // No profile anywhere is "not connected", not a failure.
  assert.equal(hudProfile('?hud=1', null), null)
  assert.equal(hudProfile('?hud=1', '   '), null)
})

test('a pending approval becomes the card for the window it names', () => {
  const cards = hudCards(view({ pendingApprovals: [approval()] }))
  assert.equal(cards.length, 1)
  assert.deepEqual(cards[0], {
    id: 'approval:approval-1',
    appName: 'com.example.editor',
    windowTitle: 'window-42',
    phase: '等待审批',
    updatedAtMs: 1_700_000_000_000,
    thumbnail: null,
  })
})

test('a missing application or window is said out loud, not filled in', () => {
  const cards = hudCards(
    view({ pendingApprovals: [approval({ appBundleId: null, windowId: null })] }),
  )
  assert.equal(cards[0].appName, '未知应用')
  assert.equal(cards[0].windowTitle, '未知窗口')
})

test('a session with a pending approval is drawn once, as that window', () => {
  const cards = hudCards(
    view({
      sessions: [session('enrollment-a', 'session-a')],
      pendingApprovals: [approval()],
    }),
  )
  assert.equal(cards.length, 1)
  assert.equal(cards[0].id, 'approval:approval-1')
})

test('a session without an approval is listed under its own ids', () => {
  const cards = hudCards(
    view({ phase: 'paused', sessions: [session('enrollment-b', 'session-b')] }),
  )
  assert.equal(cards.length, 1)
  assert.equal(cards[0].id, 'session:enrollment-b:session-b')
  assert.equal(cards[0].appName, 'enrollment-b')
  assert.equal(cards[0].windowTitle, 'session-b')
  assert.equal(cards[0].phase, '已暂停')
  // A registration time is not activity; the card does not pretend otherwise.
  assert.equal(cards[0].updatedAtMs, null)
})

test('the stack is newest first and un-timed sessions sort last', () => {
  const cards = hudCards(
    view({
      sessions: [session('enrollment-c', 'session-c')],
      pendingApprovals: [
        approval({ approvalId: 'old', createdAtUnixMs: 1_000 }),
        approval({ approvalId: 'new', createdAtUnixMs: 9_000, windowId: 'window-9' }),
      ],
    }),
  )
  assert.deepEqual(
    cards.map((card) => card.id),
    ['approval:new', 'approval:old', 'session:enrollment-c:session-c'],
  )
})

test('the fourth card is the last one drawn and the rest fold into a count', () => {
  const cards = hudCards(
    view({
      pendingApprovals: Array.from({ length: 6 }, (_unused, index) =>
        approval({ approvalId: `approval-${index}`, createdAtUnixMs: 1_000 + index }),
      ),
    }),
  )
  assert.equal(HUD_MAX_CARDS, 4)
  const folded = foldHudCards(cards)
  assert.equal(folded.visible.length, 4)
  assert.equal(folded.overflow, 2)
  assert.deepEqual(foldHudCards(cards.slice(0, 2)), { visible: cards.slice(0, 2), overflow: 0 })
  assert.deepEqual(foldHudCards(cards, 0), { visible: [], overflow: 6 })
})

const PIXEL_BASE64 = 'iVBORw0KGgo='
const PIXEL_URL = `data:image/png;base64,${PIXEL_BASE64}`

function frame(overrides = {}) {
  return {
    clientId: 'enrollment-a',
    sessionId: 'session-a',
    snapshotId: 'snapshot-swift-1',
    appBundleId: 'com.example.editor',
    windowId: 'window-42',
    width: 1600,
    height: 1200,
    scale: 2,
    pngBase64: PIXEL_BASE64,
    capturedAtUnixMs: 1_700_000_000_000,
    stale: false,
    ...overrides,
  }
}

test('a thumbnail is only ever the broker\'s own PNG', () => {
  assert.equal(hudThumbnailImage(frame()), PIXEL_URL)
  // Anything that is not a captured PNG is the placeholder, never a stand-in.
  assert.equal(hudThumbnailImage(frame({ pngBase64: null })), null)
  assert.equal(hudThumbnailImage(frame({ pngBase64: '' })), null)
  assert.equal(hudThumbnailImage(frame({ pngBase64: 'aGVsbG8gd29ybGQ=' })), null)
  assert.equal(hudThumbnailImage(frame({ pngBase64: 'https://example.com/shot.png' })), null)
  assert.equal(hudThumbnailImage(frame({ stale: true, pngBase64: null })), null)
  assert.equal(hudThumbnailImage(null), null)
  assert.equal(hudThumbnailImage(undefined), null)
})

test('a card draws the frame for its own session and window only', () => {
  const withFrame = view({ pendingApprovals: [approval()], thumbnails: [frame()] })
  const [card] = hudCards(withFrame)
  assert.equal(card.thumbnail, PIXEL_URL)

  // A frame for another window is not this card's picture.
  const otherWindow = view({
    pendingApprovals: [approval()],
    thumbnails: [frame({ windowId: 'window-99' })],
  })
  assert.equal(hudCards(otherWindow)[0].thumbnail, null)

  // A frame for another session is not this card's picture either.
  const otherSession = view({
    pendingApprovals: [approval()],
    thumbnails: [frame({ sessionId: 'session-b' })],
  })
  assert.equal(hudCards(otherSession)[0].thumbnail, null)

  // An evicted/oversized frame stays a placeholder.
  const stale = view({
    pendingApprovals: [approval()],
    thumbnails: [frame({ stale: true, pngBase64: null })],
  })
  assert.equal(hudCards(stale)[0].thumbnail, null)
})

test('a session without an approval draws its own frame, and nothing without one', () => {
  const withFrame = view({
    sessions: [session('enrollment-b', 'session-b')],
    thumbnails: [frame({ clientId: 'enrollment-b', sessionId: 'session-b' })],
  })
  assert.equal(hudCards(withFrame)[0].thumbnail, PIXEL_URL)

  // No thumbnails in the answer at all (an older shell) is not a fake frame.
  assert.equal(hudCards(view({ sessions: [session('enrollment-b', 'session-b')] }))[0].thumbnail, null)
  assert.equal(hudCardThumbnail(null, { clientId: 'a', sessionId: 'b' }), null)
})

test('the newest frame wins when a session somehow carries more than one', () => {
  const older = frame({ capturedAtUnixMs: 1_000, windowId: 'window-42' })
  const newer = frame({ capturedAtUnixMs: 9_000, windowId: 'window-42' })
  assert.equal(
    hudCardThumbnail(view({ thumbnails: [older, newer] }), {
      clientId: 'enrollment-a',
      sessionId: 'session-a',
      windowId: 'window-42',
    }),
    PIXEL_URL,
  )
})

test('recent activity reads as elapsed time and falls back to a date', () => {
  const now = 1_700_000_000_000
  assert.equal(hudRelativeTime(now, null), '—')
  assert.equal(hudRelativeTime(now, now + 5_000), '刚刚')
  assert.equal(hudRelativeTime(now, now - 12_000), '12 秒前')
  assert.equal(hudRelativeTime(now, now - 3 * 60_000), '3 分钟前')
  assert.equal(hudRelativeTime(now, now - 2 * 3_600_000), '2 小时前')
  assert.match(hudRelativeTime(now, now - 48 * 3_600_000), /^\d{2}-\d{2} \d{2}:\d{2}$/)
})

test('a broker that is not running is said in the host\'s own words', () => {
  const idle = view({
    phase: null,
    status: {
      available: true,
      enrolled: false,
      running: false,
      detail: '所选 DSH profile 没有 Computer Use 托管条目',
      executionAvailable: false,
      unavailableReason: null,
    },
  })
  assert.deepEqual(hudNotice(idle), {
    title: '未运行',
    detail: '所选 DSH profile 没有 Computer Use 托管条目',
  })
  const unavailable = view({
    status: { ...idle.status, available: false, detail: 'Computer Use 未就绪' },
  })
  assert.equal(hudNotice(unavailable)?.title, '不可用')
  assert.equal(hudNotice(view()), null)
})

test('a failure is shown as the host wrote it, never as a calm status', () => {
  assert.equal(hudErrorLine('Computer Use broker 未运行'), 'Computer Use broker 未运行')
  assert.equal(hudErrorLine(new Error('只允许主窗口调用')), '只允许主窗口调用')
  assert.equal(hudErrorLine('   '), '读取 Computer Use 状态失败')
  assert.equal(hudErrorLine(undefined), '读取 Computer Use 状态失败')
  assert.equal(hudPhaseLabel(null), '未读取')
})
