import assert from 'node:assert/strict'
import test from 'node:test'

import {
  APP_APPROVALS_EMPTY_TEXT,
  ASK_EACH_CALL_HINT,
  appApprovalEntries,
  appApprovalsFromHost,
  revokeAppApproval,
} from './computer-use-app-approvals.ts'
import { askEachCallBackfill } from './computer-use-ask-each-call.ts'

test('the stored map renders one labelled row per app', () => {
  const entries = appApprovalEntries(
    { 'com.apple.Safari': 'always', 'com.example.refused': 'never' },
    { 'com.apple.Safari': 'Safari' },
  )
  assert.deepEqual(
    entries.map((entry) => [entry.bundleId, entry.name, entry.level, entry.label]),
    [
      ['com.apple.Safari', 'Safari', 'always', '始终允许'],
      ['com.example.refused', 'com.example.refused', 'never', '已拒绝'],
    ],
  )
})

test('a name the host could not resolve falls back to the bundle id', () => {
  const entries = appApprovalEntries({ 'com.example.unknown': 'never' }, { 'com.example.unknown': '   ' })
  assert.equal(entries[0].name, 'com.example.unknown')
  assert.equal(entries[0].label, '已拒绝')
})

test('always-allowed rows come before refused ones, each sorted by name', () => {
  const entries = appApprovalEntries({
    'com.b.two': 'always',
    'com.a.one': 'never',
    'com.c.three': 'always',
  })
  assert.deepEqual(
    entries.map((entry) => entry.bundleId),
    ['com.b.two', 'com.c.three', 'com.a.one'],
  )
})

test('revoking one app removes exactly that row and keeps the rest', () => {
  const before = { 'com.a': 'always', 'com.b': 'never' }
  const after = revokeAppApproval(before, 'com.a')
  assert.deepEqual(after, { 'com.b': 'never' })
  assert.deepEqual(before, { 'com.a': 'always', 'com.b': 'never' }, 'the stored map is not mutated')
  assert.deepEqual(appApprovalEntries(after).map((entry) => entry.bundleId), ['com.b'])
})

test('revoking an app that is not stored is a no-op', () => {
  assert.deepEqual(revokeAppApproval({ 'com.a': 'always' }, 'com.missing'), { 'com.a': 'always' })
})

test('an empty map says how the first approval will happen', () => {
  assert.deepEqual(appApprovalEntries({}), [])
  assert.equal(APP_APPROVALS_EMPTY_TEXT, '还没有按应用授权。首次操作某个应用时会询问一次。')
})

test('the host map keeps only known levels and non-blank ids', () => {
  assert.deepEqual(
    appApprovalsFromHost({
      ' com.a ': 'always',
      'com.b': 'maybe',
      '': 'never',
      'com.c': 'never',
    }),
    { 'com.a': 'always', 'com.c': 'never' },
  )
  assert.deepEqual(appApprovalsFromHost(null), {})
  assert.deepEqual(appApprovalsFromHost(['com.a']), {})
})

test('the ask-each-call switch is backfilled from the stored preference', () => {
  assert.equal(askEachCallBackfill({ enabled: true }), true)
  assert.equal(askEachCallBackfill({ enabled: false }), false)
  assert.equal(askEachCallBackfill({ enabled: 'true' }), false, 'only a real boolean counts')
  assert.equal(askEachCallBackfill(null), false)
  assert.equal(askEachCallBackfill(undefined), false)
})

test('the switch hint states both modes', () => {
  assert.match(ASK_EACH_CALL_HINT, /关闭时每个应用首次询问、之后本会话放行/)
  assert.match(ASK_EACH_CALL_HINT, /打开时每次都问/)
})
