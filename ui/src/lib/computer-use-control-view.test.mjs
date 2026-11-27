import assert from 'node:assert/strict'
import test from 'node:test'

import {
  approvalSummary,
  auditSummary,
  controlFailureReason,
  phaseLabel,
} from './computer-use-control-view.ts'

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
    phase: 'ready',
    snapshot: null,
    sessions: [],
    pendingApprovals: [],
    auditTail: null,
    auditError: null,
    ...overrides,
  }
}

test('phase labels come only from broker state', () => {
  assert.equal(phaseLabel(null), '未读取')
  assert.equal(phaseLabel('awaiting_approval'), '等待审批')
  assert.equal(phaseLabel('takeover'), '用户接管')
})

test('control gate requires profile, running broker, and matching ownership', () => {
  assert.equal(controlFailureReason(view(), 'desktop'), null)
  assert.match(controlFailureReason(view(), ''), /profile/)
  assert.match(controlFailureReason(null, 'desktop'), /尚未读取/)
  assert.match(
    controlFailureReason(view({ status: { ...view().status, running: false } }), 'desktop'),
    /未运行/,
  )
  assert.equal(
    controlFailureReason(
      view({
        status: {
          ...view().status,
          executionAvailable: false,
          unavailableReason: 'real target validation is incomplete',
        },
      }),
      'desktop',
    ),
    null,
  )
  assert.match(
    controlFailureReason(view({ profile: 'other' }), 'desktop'),
    /不匹配/,
  )
})

test('approval and audit summaries exclude tool arguments', () => {
  assert.equal(
    approvalSummary({
      approvalId: 'approval-1',
      clientId: 'client-a',
      sessionId: 'session-a',
      tool: 'click',
      appBundleId: 'com.apple.TextEdit',
      windowId: 'window-1',
      actionDigest: '1234567890abcdef',
      createdAtUnixMs: 1,
      expiresAtUnixMs: 2,
    }),
    'click · com.apple.TextEdit / window-1 · #approval-1 · 1234567890ab',
  )
  assert.equal(
    auditSummary({
      timestampUnixMs: 1,
      kind: 'tool',
      clientId: 'client-a',
      sessionId: 'session-a',
      appBundleId: 'com.apple.TextEdit',
      windowId: 'window-1',
      tool: 'click',
      result: 'ok',
      errorCode: null,
      actionDigest: 'digest',
      protocolFingerprint: 'fp',
    }),
    'tool · click · ok · client-a / session-a',
  )
})
