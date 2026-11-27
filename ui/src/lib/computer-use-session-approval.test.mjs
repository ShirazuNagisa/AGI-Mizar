import assert from 'node:assert/strict'
import test from 'node:test'

import {
  sessionApprovalEditable,
  sessionApprovalSummary,
} from './computer-use-session-approval.ts'

test('the summary says exactly what the next call will do', () => {
  assert.match(sessionApprovalSummary(true), /已开启.*同一会话首次批准后.*不再弹窗/)
  assert.match(sessionApprovalSummary(false), /已关闭.*每次工具调用都会弹窗确认/)
})

test('the switch is only editable while the tool itself is on', () => {
  assert.equal(sessionApprovalEditable(true, false), true)
  assert.equal(sessionApprovalEditable(false, false), false)
  assert.equal(sessionApprovalEditable(true, true), false)
  assert.equal(sessionApprovalEditable(false, true), false)
})
