import assert from 'node:assert/strict'
import test from 'node:test'

import {
  hudActionAvailability,
  hudActivityForSession,
  hudActivityImageKey,
  hudActivityReadApplies,
  hudActivityTargetKey,
  hudActivityThumbnail,
  hudActivityVisible,
  hudApprovalThumbnail,
  hudControlOwnerThumbnail,
} from './computer-use-hud.ts'

const PIXEL_BASE64 = 'iVBORw0KGgo='
const PIXEL_URL = `data:image/png;base64,${PIXEL_BASE64}`

function session(clientId = 'enrollment-a', sessionId = 'session-a') {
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

function frame(overrides = {}) {
  return {
    clientId: 'enrollment-a',
    sessionId: 'session-a',
    snapshotId: 'snapshot-1',
    appBundleId: 'com.example.editor',
    appName: 'Editor',
    windowId: 'window-42',
    windowTitle: 'Draft.txt',
    width: 1600,
    height: 1000,
    scale: 2,
    pngBase64: PIXEL_BASE64,
    capturedAtUnixMs: 1_700_000_000_000,
    stale: false,
    ...overrides,
  }
}

function brokerSnapshot(overrides = {}) {
  return {
    state: 'awaiting_approval',
    stateEpoch: 1,
    snapshotId: 'snapshot-1',
    sessions: [session()],
    approvalCount: 1,
    approvals: [approval()],
    controlOwner: null,
    inputLease: null,
    activeFrames: 1,
    ...overrides,
  }
}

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
    phase: 'awaiting_approval',
    snapshot: brokerSnapshot(),
    sessions: [session()],
    pendingApprovals: [approval()],
    auditTail: null,
    auditError: null,
    thumbnails: [frame()],
    ...overrides,
  }
}

test('the activity surface renders only for real broker activity', () => {
  assert.equal(hudActivityVisible(null), false)

  const empty = view({
    snapshot: brokerSnapshot({ sessions: [], approvalCount: 0, approvals: [] }),
    sessions: [],
    pendingApprovals: [],
    thumbnails: [],
  })
  assert.equal(hudActivityVisible(empty), false)
  assert.equal(hudActivityVisible(view()), true)
  assert.equal(
    hudActivityVisible(
      view({
        phase: 'ready',
        snapshot: brokerSnapshot({
          state: 'ready',
          sessions: [session()],
          approvalCount: 0,
          approvals: [],
        }),
        pendingApprovals: [],
        sessions: [session()],
      }),
    ),
    false,
  )

  assert.equal(
    hudActivityVisible(
      view({
        status: {
          ...view().status,
          available: false,
        },
      }),
    ),
    false,
  )
})

test('paused, takeover, disconnected, and lost ownership states suppress frames', () => {
  const pending = approval()
  assert.equal(hudApprovalThumbnail(view(), pending)?.src, PIXEL_URL)

  for (const phase of [
    'paused',
    'takeover',
    'recovering',
    'stopped',
    'failed',
    'unavailable',
    'needs_permissions',
  ]) {
    assert.equal(
      hudApprovalThumbnail(
        view({
          phase,
          snapshot: brokerSnapshot({ state: phase }),
        }),
        pending,
      ),
      null,
      phase,
    )
  }

  assert.equal(
    hudApprovalThumbnail(
      view({
        status: {
          ...view().status,
          running: false,
        },
      }),
      pending,
    ),
    null,
  )
  assert.equal(hudApprovalThumbnail(view({ profile: null }), pending), null)
})

test('a pending approval draws only its exact broker session, window, and snapshot', () => {
  const pending = approval()
  assert.deepEqual(hudApprovalThumbnail(view(), pending), {
    src: PIXEL_URL,
    width: 1600,
    height: 1000,
    appName: 'Editor',
    windowTitle: 'Draft.txt',
  })

  assert.equal(
    hudApprovalThumbnail(view({ thumbnails: [frame({ windowId: 'window-99' })] }), pending),
    null,
  )
  assert.equal(
    hudApprovalThumbnail(view({ thumbnails: [frame({ sessionId: 'session-b' })] }), pending),
    null,
  )
  assert.equal(
    hudApprovalThumbnail(view({ thumbnails: [frame({ snapshotId: 'snapshot-2' })] }), pending),
    null,
  )
  assert.equal(
    hudApprovalThumbnail(
      view({ thumbnails: [frame({ appBundleId: 'com.example.other' })] }),
      pending,
    ),
    null,
  )
  assert.equal(
    hudApprovalThumbnail(
      view({ pendingApprovals: [approval({ appBundleId: 'com.example.other' })] }),
      pending,
    ),
    null,
  )
  assert.equal(
    hudApprovalThumbnail(
      view({
        session: undefined,
        snapshot: brokerSnapshot({ sessions: [session('enrollment-a', 'session-b')] }),
      }),
      pending,
    ),
    null,
  )
})

test('running draws only the control owner frame from the same broker snapshot', () => {
  const owner = { clientId: 'enrollment-a', sessionId: 'session-a' }
  const running = (overrides = {}) =>
    runningView('running', {
      pendingApprovals: [],
      snapshot: brokerSnapshot({
        state: 'running',
        approvalCount: 0,
        approvals: [],
        controlOwner: owner,
      }),
      thumbnails: [frame({ appName: 'Owner App', windowTitle: 'Owner Window' })],
      ...overrides,
    })

  assert.deepEqual(hudControlOwnerThumbnail(running()), {
    src: PIXEL_URL,
    width: 1600,
    height: 1000,
    appName: 'Owner App',
    windowTitle: 'Owner Window',
  })
  assert.equal(
    hudControlOwnerThumbnail(
      running({
        thumbnails: [frame({ clientId: 'enrollment-b', sessionId: 'session-b' })],
      }),
    ),
    null,
  )
  assert.equal(
    hudControlOwnerThumbnail(running({ thumbnails: [frame({ snapshotId: 'snapshot-2' })] })),
    null,
  )
  assert.equal(
    hudControlOwnerThumbnail(
      running({
        snapshot: brokerSnapshot({
          state: 'running',
          sessions: [session('enrollment-a', 'session-b')],
          approvalCount: 0,
          approvals: [],
          controlOwner: owner,
        }),
      }),
    ),
    null,
  )
})

function runningView(phase, overrides = {}) {
  return view({
    phase,
    snapshot: brokerSnapshot({ state: phase }),
    ...overrides,
  })
}

test('action availability follows the broker phase machine', () => {
  assert.deepEqual(hudActionAvailability(runningView('running')), {
    pause: true,
    resume: false,
    takeover: true,
    stop: true,
  })
  assert.deepEqual(hudActionAvailability(runningView('awaiting_approval')), {
    pause: true,
    resume: false,
    takeover: true,
    stop: true,
  })
  assert.deepEqual(hudActionAvailability(runningView('paused')), {
    pause: false,
    resume: true,
    takeover: true,
    stop: true,
  })
  assert.deepEqual(hudActionAvailability(runningView('takeover')), {
    pause: false,
    resume: true,
    takeover: false,
    stop: true,
  })
  assert.equal(hudActionAvailability(runningView('stopped')).stop, false)
  assert.equal(hudActionAvailability(runningView('failed')).stop, false)
})

test('expanded image target follows logical ownership rather than frame refreshes', () => {
  const first = view({
    thumbnails: [frame({ pngBase64: 'iVBORw0KGgoAAAA' })],
  })
  const refreshed = view({
    thumbnails: [frame({ pngBase64: 'iVBORw0KGgoBBBB' })],
  })
  assert.equal(hudActivityTargetKey(first), hudActivityTargetKey(refreshed))
  assert.notEqual(
    hudActivityTargetKey(first),
    hudActivityTargetKey(
      view({
        pendingApprovals: [approval({ windowId: 'window-99' })],
        thumbnails: [frame({ windowId: 'window-99' })],
      }),
    ),
  )
  assert.equal(
    hudActivityTargetKey(view({ thumbnails: [frame({ appBundleId: 'com.example.other' })] })),
    null,
  )

  const owner = { clientId: 'enrollment-a', sessionId: 'session-a' }
  const running = runningView('running', {
    pendingApprovals: [],
    snapshot: brokerSnapshot({
      state: 'running',
      approvalCount: 0,
      approvals: [],
      controlOwner: owner,
    }),
    thumbnails: [frame({ appName: 'Owner App', windowTitle: 'Owner Window' })],
  })
  assert.match(hudActivityTargetKey(running) ?? '', /^\["running"/)
})

test('no profile, unavailable broker, or mismatched profile means no actions', () => {
  const none = { pause: false, resume: false, takeover: false, stop: false }
  assert.deepEqual(hudActionAvailability(runningView('running', { profile: null })), none)
  assert.deepEqual(hudActionAvailability(runningView('running'), 'other-profile'), none)
  assert.deepEqual(
    hudActionAvailability(
      runningView('running', {
        status: {
          ...view().status,
          available: false,
        },
      }),
    ),
    none,
  )
  assert.deepEqual(
    hudActionAvailability(
      runningView('running', {
        status: {
          ...view().status,
          running: false,
        },
      }),
    ),
    none,
  )
})

test('executionAvailable is reporting only and does not deny local controls', () => {
  assert.deepEqual(
    hudActionAvailability(
      runningView('running', {
        status: {
          ...view().status,
          executionAvailable: false,
          unavailableReason: 'reported elsewhere',
        },
      }),
    ),
    {
      pause: true,
      resume: false,
      takeover: true,
      stop: true,
    },
  )
})

test('a settled read cannot overwrite an action or run after visibility loss', () => {
  const fresh = {
    visible: true,
    disposed: false,
    readId: 4,
    currentReadId: 4,
    actionPending: false,
  }
  assert.equal(hudActivityReadApplies(fresh), true)
  assert.equal(hudActivityReadApplies({ ...fresh, readId: 3 }), false)
  assert.equal(hudActivityReadApplies({ ...fresh, visible: false }), false)
  assert.equal(hudActivityReadApplies({ ...fresh, disposed: true }), false)
  assert.equal(hudActivityReadApplies({ ...fresh, actionPending: true }), false)
})

function activityIdentity(overrides = {}) {
  return {
    sessionId: 'session-a',
    turn: 3,
    callId: 'call-a-3',
    rootCallId: 'root-a-3',
    ...overrides,
  }
}

function activity(overrides = {}) {
  return {
    identity: activityIdentity(),
    tool: 'computer-use.click',
    phase: 'running',
    message: '正在点击编辑器窗口',
    percent: 42,
    ...overrides,
  }
}

function activityFrame(identity, overrides = {}) {
  return frame({
    identity,
    pngBase64: 'iVBORw0KGgoAAAA',
    stale: false,
    ...overrides,
  })
}

function runningActivityView(overrides = {}) {
  return view({
    phase: 'running',
    snapshot: brokerSnapshot({
      state: 'running',
      approvalCount: 0,
      approvals: [],
      controlOwner: { clientId: 'enrollment-a', sessionId: 'session-a' },
    }),
    pendingApprovals: [],
    activity: activity(),
    ...overrides,
  })
}

test('activity rows bind to the exact DSH session key', () => {
  const first = view({ activity: activity() })
  const second = view({
    activity: activity({
      identity: activityIdentity({
        sessionId: 'session-b',
        callId: 'call-b-5',
        rootCallId: 'root-b-5',
      }),
      tool: 'computer-use.type',
    }),
  })

  assert.equal(hudActivityForSession(first, 'dsh:session-a')?.identity.sessionId, 'session-a')
  assert.equal(hudActivityForSession(first, 'dsh:session-b'), null)
  assert.equal(hudActivityForSession(first, 'session-a'), null)
  assert.equal(hudActivityForSession(second, 'dsh:session-b')?.identity.sessionId, 'session-b')
  assert.equal(hudActivityForSession(second, 'dsh:session-a'), null)
})

test('activity screenshots bind to the session round rather than the current call', () => {
  const currentIdentity = activityIdentity()
  const oldIdentity = activityIdentity({
    turn: 2,
    callId: 'call-a-2',
    rootCallId: 'root-a-2',
  })
  const otherSession = activityIdentity({
    sessionId: 'session-b',
    callId: 'call-b-3',
    rootCallId: 'root-b-3',
  })
  const current = activity()
  const bound = runningActivityView({
    activity: current,
    thumbnails: [
      activityFrame(oldIdentity, { capturedAtUnixMs: 3 }),
      activityFrame(otherSession, { capturedAtUnixMs: 4 }),
      activityFrame(
        { sessionId: currentIdentity.sessionId, turn: currentIdentity.turn },
        { capturedAtUnixMs: 5 },
      ),
      activityFrame(
        {
          ...currentIdentity,
          callId: 'call-earlier-in-the-same-turn',
          rootCallId: 'root-earlier-in-the-same-turn',
        },
        { capturedAtUnixMs: 2 },
      ),
    ],
  })

  assert.equal(
    hudActivityThumbnail(bound, current)?.src,
    'data:image/png;base64,iVBORw0KGgoAAAA',
  )
  assert.equal(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [activityFrame(oldIdentity), activityFrame(otherSession)],
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [frame({ pngBase64: 'iVBORw0KGgoAAAA' })],
      }),
      current,
    ),
    null,
  )
  assert.notEqual(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [
          activityFrame({
            ...currentIdentity,
            callId: 'call-a-other',
          }),
        ],
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityImageKey(activity()),
    hudActivityImageKey(
      activity({
        identity: activityIdentity({
          callId: 'call-a-later',
          rootCallId: 'root-a-later',
        }),
      }),
    ),
  )
})

test('activity screenshots apply an optional app and window target', () => {
  const current = activity({
    appBundleId: 'com.example.editor',
    windowId: 'window-42',
  })
  const sameRound = {
    sessionId: current.identity.sessionId,
    turn: current.identity.turn,
  }

  assert.notEqual(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [activityFrame(sameRound)],
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [
          activityFrame(sameRound, {
            appBundleId: 'com.example.other',
          }),
        ],
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      runningActivityView({
        activity: current,
        thumbnails: [
          activityFrame(sameRound, {
            windowId: 'window-99',
          }),
        ],
      }),
      current,
    ),
    null,
  )
})

test('paused, takeover, approval loss, and ownership loss clear activity frames', () => {
  const current = activity()
  const screen = activityFrame({
    sessionId: current.identity.sessionId,
    turn: current.identity.turn,
  })
  const withFrame = (overrides = {}) =>
    runningActivityView({
      activity: current,
      thumbnails: [screen],
      ...overrides,
    })

  assert.notEqual(hudActivityThumbnail(withFrame(), current), null)
  const paused = { ...current, phase: 'paused' }
  assert.equal(
    hudActivityThumbnail(withFrame({ activity: paused }), paused),
    null,
  )
  const takeover = { ...current, phase: 'takeover' }
  assert.equal(
    hudActivityThumbnail(withFrame({ activity: takeover }), takeover),
    null,
  )
  assert.equal(hudActivityThumbnail(withFrame({ phase: 'paused' }), current), null)
  assert.equal(hudActivityThumbnail(withFrame({ phase: 'takeover' }), current), null)
  assert.equal(
    hudActivityThumbnail(
      withFrame({
        status: { ...view().status, running: false },
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      withFrame({
        snapshot: brokerSnapshot({
          state: 'running',
          sessions: [session()],
          approvalCount: 0,
          approvals: [],
          controlOwner: null,
        }),
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      withFrame({
        snapshot: brokerSnapshot({
          state: 'running',
          sessions: [session()],
          approvalCount: 0,
          approvals: [],
          controlOwner: { clientId: 'enrollment-a', sessionId: 'session-b' },
        }),
      }),
      current,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      withFrame({
        snapshot: brokerSnapshot({
          state: 'running',
          sessions: [session('enrollment-a', 'session-b')],
          approvalCount: 0,
          approvals: [],
          controlOwner: { clientId: 'enrollment-a', sessionId: 'session-a' },
        }),
      }),
      current,
    ),
    null,
  )

  const pending = activity({ phase: 'awaiting_approval' })
  assert.notEqual(
    hudActivityThumbnail(
      view({ activity: pending, thumbnails: [screen] }),
      pending,
    ),
    null,
  )
  assert.equal(
    hudActivityThumbnail(
      view({
        activity: pending,
        pendingApprovals: [],
        thumbnails: [screen],
      }),
      pending,
    ),
    null,
  )
})

test('activity without a complete invocation identity never renders', () => {
  const broken = view({
    activity: activity({
      identity: {
        ...activityIdentity(),
        rootCallId: '',
      },
    }),
  })
  assert.equal(hudActivityForSession(broken, 'dsh:session-a'), null)
  assert.equal(hudActivityImageKey(activity({ identity: null })), null)
})
