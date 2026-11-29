import assert from 'node:assert/strict'
import test from 'node:test'

import {
  APPEAR_SPRING,
  FAN_SPRING,
  POSITION_SPRING,
  SPRING_DT,
  sampleSpring,
  springSettled,
  springZeta,
  stepSpring,
} from './pip-spring.ts'

test('the fan spring is critically damped and does not overshoot', () => {
  assert.ok(Math.abs(springZeta(FAN_SPRING.k, FAN_SPRING.c) - 1) < 0.01)
  let sample = { value: 0, velocity: 0 }
  let peak = 0
  for (let i = 0; i < 120; i++) {
    sample = stepSpring(sample.value, sample.velocity, 1, FAN_SPRING.k, FAN_SPRING.c, SPRING_DT)
    peak = Math.max(peak, sample.value)
  }
  assert.ok(peak <= 1 + 1e-6)
  const at300 = sampleSpring(0, 1, FAN_SPRING.k, FAN_SPRING.c, 0.3)
  const at400 = sampleSpring(0, 1, FAN_SPRING.k, FAN_SPRING.c, 0.4)
  const at700 = sampleSpring(0, 1, FAN_SPRING.k, FAN_SPRING.c, 0.7)
  const at1200 = sampleSpring(0, 1, FAN_SPRING.k, FAN_SPRING.c, 1.2)
  assert.ok(at300.value > 0.85, `fan at 300ms was ${at300.value}`)
  assert.ok(at400.value > 0.95, `fan at 400ms was ${at400.value}`)
  assert.ok(at700.value > 0.99, `fan at 700ms was ${at700.value}`)
  assert.ok(springSettled(at1200.value, at1200.velocity, 1))
})

test('an underdamped spring overshoots', () => {
  const k = 100
  const c = 16
  assert.ok(Math.abs(springZeta(k, c) - 0.8) < 0.001)
  let sample = { value: 0, velocity: 0 }
  let peak = 0
  for (let i = 0; i < 240; i++) {
    sample = stepSpring(sample.value, sample.velocity, 1, k, c, SPRING_DT)
    peak = Math.max(peak, sample.value)
  }
  assert.ok(peak > 1)
})

test('changing the target keeps the current velocity', () => {
  let sample = stepSpring(0, 0, 1, FAN_SPRING.k, FAN_SPRING.c, SPRING_DT)
  const before = sample.velocity
  assert.ok(before > 0)
  sample = stepSpring(sample.value, sample.velocity, 0, FAN_SPRING.k, FAN_SPRING.c, SPRING_DT)
  assert.ok(sample.velocity > 0)
  assert.ok(sample.value > 0)
})

test('a huge frame gap takes at most two substeps and stays finite', () => {
  const once = stepSpring(0, 0, 1, FAN_SPRING.k, FAN_SPRING.c, SPRING_DT)
  const twice = stepSpring(once.value, once.velocity, 1, FAN_SPRING.k, FAN_SPRING.c, SPRING_DT)
  const sample = stepSpring(0, 0, 1, FAN_SPRING.k, FAN_SPRING.c, 1e6)
  assert.ok(Number.isFinite(sample.value))
  assert.ok(Number.isFinite(sample.velocity))
  assert.ok(Math.abs(sample.value) < 10)
  assert.equal(sample.value, twice.value)
  assert.equal(sample.velocity, twice.velocity)
})

test('position and appear pairs sit on their specified damping', () => {
  assert.ok(Math.abs(springZeta(POSITION_SPRING.k, POSITION_SPRING.c) - 1) < 0.01)
  assert.ok(Math.abs(springZeta(APPEAR_SPRING.k, APPEAR_SPRING.c) - 0.9) < 0.02)
  let sample = { value: 0, velocity: 0 }
  for (let i = 0; i < 180; i++) {
    sample = stepSpring(sample.value, sample.velocity, 40, POSITION_SPRING.k, POSITION_SPRING.c, SPRING_DT)
    assert.ok(sample.value <= 40 + 1e-6)
  }
})
