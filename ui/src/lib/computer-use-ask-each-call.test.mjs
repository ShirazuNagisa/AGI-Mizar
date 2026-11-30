import assert from 'node:assert/strict'
import test from 'node:test'

import { askEachCallEditable, askEachCallSummary } from './computer-use-ask-each-call.ts'

test('the summary says exactly what the next call will do', () => {
  assert.match(askEachCallSummary(true), /已开启.*每次电脑操作前都会弹窗/)
  assert.match(askEachCallSummary(false), /已关闭.*解锁且已登录.*不逐次弹窗/)
})

test('the switch is only editable while the tool itself is on', () => {
  assert.equal(askEachCallEditable(true, false), true)
  assert.equal(askEachCallEditable(false, false), false)
  assert.equal(askEachCallEditable(true, true), false)
  assert.equal(askEachCallEditable(false, true), false)
})
