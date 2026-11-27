import assert from 'node:assert/strict'
import test from 'node:test'

import {
  canContinue,
  dependencyGate,
  setupReadiness,
  setupSteps,
} from './computer-use-setup.ts'

function item(id, status, detail) {
  return { id, label: id, status, detail, fix: null }
}

function report(items) {
  return {
    tool: 'computer-use',
    ok: items.every((entry) => entry.status === 'ok'),
    summary: 'summary',
    items,
    hint: null,
    repaired: [],
    prompts: false,
  }
}

const HEALTHY_ITEMS = [
  item('platform', 'ok', 'macOS 15.1（需要 14+）'),
  item('feature-gating', 'ok', 'AGI_MIZAR_COMPUTER_USE=1'),
  item('cua-mcp', 'ok', '/Applications/AGI Mizar.app/Contents/Resources/cua-mcp'),
  item('agi-cua-bridge', 'ok', '/Applications/AGI Mizar.app/Contents/Resources/agi-cua-bridge'),
  item('cua-mcp-doctor', 'ok', '可运行（版本 0.1.0）'),
  item('accessibility', 'ok', '已授权：可以读界面、合成点击'),
  item('screen', 'ok', '已授权：可以截图'),
]

function signals(overrides = {}) {
  return {
    desktopAvailable: true,
    dependency: report(HEALTHY_ITEMS),
    dependencyError: null,
    status: {
      available: true,
      profile: 'desktop',
      enrolled: true,
      running: true,
      detail: '',
    },
    statusError: null,
    controlError: null,
    profile: 'desktop',
    control: {
      profile: 'desktop',
      status: {
        available: true,
        enrolled: true,
        running: true,
        detail: '',
        executionAvailable: true,
        unavailableReason: null,
      },
      phase: 'ready',
      snapshot: null,
      sessions: [],
      pendingApprovals: [],
      auditTail: null,
      auditError: null,
    },
    ...overrides,
  }
}

test('dependency gate separates macOS grants from enrollment blockers', () => {
  const healthy = dependencyGate(report(HEALTHY_ITEMS), null)
  assert.equal(healthy.checked, true)
  assert.equal(healthy.canEnroll, true)
  assert.equal(healthy.canExecute, true)

  const unrepaired = dependencyGate(
    report([...HEALTHY_ITEMS.slice(0, 6), item('screen', 'missing', '未授权：截图会是空的')]),
    null,
  )
  assert.equal(unrepaired.canEnroll, true, 'a missing grant does not block the enrollment write')
  assert.equal(unrepaired.canExecute, false)
  assert.deepEqual(
    unrepaired.permissions.map((entry) => entry.id),
    ['screen'],
  )

  const broken = dependencyGate(
    report([...HEALTHY_ITEMS.slice(1), item('cua-mcp', 'missing', '未找到 /Applications/AGI Mizar.app/Contents/Resources/cua-mcp')]),
    null,
  )
  assert.equal(broken.canEnroll, false)
  assert.deepEqual(
    broken.fatal.map((entry) => entry.id),
    ['cua-mcp'],
  )

  const unknown = dependencyGate(
    report([...HEALTHY_ITEMS.slice(0, 5), item('accessibility', 'unknown', 'cua-mcp doctor 未能运行，无法检查')]),
    null,
  )
  assert.equal(unknown.canEnroll, false, 'unknown fails closed')
  assert.equal(unknown.unknown.length, 1)

  const empty = dependencyGate(report([]), null)
  assert.equal(empty.canEnroll, false, 'an empty report proves nothing')
  assert.equal(setupSteps(signals({ dependency: report([]) }))[0].state, 'blocked')

  assert.equal(dependencyGate(null, null).checked, false)
  assert.equal(dependencyGate(null, 'kernel offline').checked, false)
})

test('step 1 shows the report detail verbatim and never calls a fatal report ready', () => {
  const broken = signals({
    dependency: report([
      ...HEALTHY_ITEMS.slice(1),
      item('cua-mcp', 'missing', '未找到 /Applications/AGI Mizar.app/Contents/Resources/cua-mcp'),
    ]),
  })
  const [step1] = setupSteps(broken)
  assert.equal(step1.state, 'blocked')
  assert.match(step1.blocker, /未找到 \/Applications\/AGI Mizar\.app\/Contents\/Resources\/cua-mcp/)

  const unchecked = setupSteps(signals({ dependency: null }))
  assert.equal(unchecked[0].state, 'pending')
  assert.match(unchecked[0].blocker, /检查依赖和权限/)

  const failed = setupSteps(signals({ dependency: null, dependencyError: 'kernel 502' }))
  assert.equal(failed[0].state, 'blocked')
  assert.match(failed[0].blocker, /kernel 502/)

  const permissionOnly = setupSteps(
    signals({
      dependency: report([
        ...HEALTHY_ITEMS.slice(0, 6),
        item('screen', 'missing', '未授权：截图会是空的'),
      ]),
    }),
  )
  assert.equal(permissionOnly[0].state, 'partial')
  assert.equal(permissionOnly[0].blocker, null)
})

test('readiness is fail-closed on available, executionAvailable, and unknown state', () => {
  assert.equal(setupReadiness(signals()).ready, true)
  assert.equal(setupReadiness(signals()).stage, 'ready')

  const unavailable = signals({
    status: { available: false, profile: 'desktop', enrolled: false, running: false, detail: 'cua-mcp missing' },
    control: null,
  })
  const unavailableReadiness = setupReadiness(unavailable)
  assert.equal(unavailableReadiness.ready, false)
  assert.equal(unavailableReadiness.stage, 'blocked')
  assert.ok(unavailableReadiness.missing.some((line) => line.includes('cua-mcp missing')))

  const noExecution = signals()
  noExecution.control = {
    ...noExecution.control,
    status: {
      ...noExecution.control.status,
      executionAvailable: false,
      unavailableReason: 'real target validation is incomplete',
    },
  }
  const noExecutionReadiness = setupReadiness(noExecution)
  assert.equal(noExecutionReadiness.ready, false)
  assert.equal(noExecutionReadiness.stage, 'partial')
  assert.ok(noExecutionReadiness.missing.includes('real target validation is incomplete'))

  const controlFailure = setupReadiness(signals({ controlError: '读取执行控制状态失败' }))
  assert.equal(controlFailure.ready, false)
  assert.equal(controlFailure.stage, 'partial')
  assert.ok(controlFailure.missing.includes('读取执行控制状态失败'))

  const unreadControl = setupReadiness(signals({ control: null }))
  assert.equal(unreadControl.ready, false)
  assert.ok(unreadControl.missing.some((line) => line.includes('执行层状态还没读取')))

  const unknownItem = setupReadiness(
    signals({
      dependency: report([
        ...HEALTHY_ITEMS.slice(0, 5),
        item('accessibility', 'unknown', 'cua-mcp doctor 未能运行，无法检查'),
      ]),
    }),
  )
  assert.equal(unknownItem.ready, false)
  assert.equal(unknownItem.stage, 'blocked')
  assert.ok(unknownItem.missing.some((line) => line.includes('cua-mcp doctor 未能运行，无法检查')))

  const notEnrolled = setupReadiness(
    signals({
      status: { available: true, profile: 'desktop', enrolled: false, running: false, detail: '' },
      control: null,
    }),
  )
  assert.equal(notEnrolled.ready, false)

  const browser = setupReadiness(signals({ desktopAvailable: false }))
  assert.equal(browser.stage, 'unavailable')
  assert.equal(browser.ready, false)
})

test('step progression only continues past proven steps', () => {
  const steps = setupSteps(signals())
  assert.equal(canContinue(steps, 'dependencies'), true)
  assert.equal(canContinue(steps, 'enrollment'), true)
  assert.equal(canContinue(steps, 'verify'), true)

  const permissionOnly = setupSteps(
    signals({
      dependency: report([
        ...HEALTHY_ITEMS.slice(0, 6),
        item('screen', 'missing', '未授权：截图会是空的'),
      ]),
    }),
  )
  assert.equal(canContinue(permissionOnly, 'dependencies'), true, 'grants can be fixed later')

  const fatal = setupSteps(
    signals({
      dependency: report([item('platform', 'missing', '需要 macOS 14 或更高版本；当前 macOS 13.6')]),
    }),
  )
  assert.equal(canContinue(fatal, 'dependencies'), false)
  assert.equal(canContinue(fatal, 'enrollment'), false)

  const unchecked = setupSteps(signals({ dependency: null }))
  assert.equal(canContinue(unchecked, 'dependencies'), false)

  const notEnrolled = setupSteps(
    signals({
      status: { available: true, profile: 'desktop', enrolled: false, running: false, detail: '' },
      control: null,
    }),
  )
  assert.equal(canContinue(notEnrolled, 'enrollment'), false)

  const browser = setupSteps(signals({ desktopAvailable: false }))
  assert.equal(browser[1].state, 'unavailable')
  assert.equal(canContinue(browser, 'enrollment'), false)
})

test('profile mismatch and stale status keep the wizard unready', () => {
  const mismatch = setupReadiness(
    signals({ profile: 'other', status: { ...signals().status, profile: 'desktop' } }),
  )
  assert.equal(mismatch.ready, false)
  assert.ok(mismatch.missing.some((line) => line.includes('不一致')))

  const emptyProfile = setupSteps(signals({ profile: '' }))[1]
  assert.equal(emptyProfile.state, 'pending')
  assert.match(emptyProfile.blocker, /读取所选 profile 的状态/)
})
