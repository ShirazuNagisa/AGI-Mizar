/**
 * The scalar spring the Computer Use picture-in-picture integrates by hand.
 *
 * One fixed substep, at most two per frame. A slow frame therefore does a
 * bounded amount of work and cannot explode the way a single Euler step of
 * the whole gap would. ζ = c / (2√k); the fan pair is chosen to sit on 1.
 */

export const SPRING_DT = 1 / 120
export const SPRING_MAX_STEPS = 2

/** Fan open and close. ζ ≈ 1, so a grab does not overshoot. */
export const FAN_SPRING = { k: 170, c: 26 } as const
/** Double-click return to the session's default corner. */
export const POSITION_SPRING = { k: 110, c: 21 } as const
/** Appear scale. ζ ≈ 0.9. */
export const APPEAR_SPRING = { k: 210, c: 26 } as const

/** Fan and position are "there" once both the error and the speed are this small. */
export const SPRING_SETTLE = 0.002

export interface SpringSample {
  value: number
  velocity: number
}

export function springZeta(k: number, c: number): number {
  return c / (2 * Math.sqrt(k))
}

/**
 * Advance one sample toward `target`.
 *
 * `dt` is the frame gap in seconds. Only the first two 1/120 s substeps run,
 * so a stalled frame does not integrate the stall.
 */
export function stepSpring(
  value: number,
  velocity: number,
  target: number,
  k: number,
  c: number,
  dt: number,
): SpringSample {
  if (!Number.isFinite(value) || !Number.isFinite(velocity) || !Number.isFinite(target)) {
    return { value: Number.isFinite(target) ? target : 0, velocity: 0 }
  }
  if (!Number.isFinite(dt) || dt <= 0 || !Number.isFinite(k) || !Number.isFinite(c)) {
    return { value, velocity }
  }
  const steps = Math.min(SPRING_MAX_STEPS, Math.max(1, Math.ceil(dt / SPRING_DT - 1e-12)))
  const h = Math.min(SPRING_DT, dt)
  let x = value
  let v = velocity
  for (let i = 0; i < steps; i++) {
    const a = -k * (x - target) - c * v
    v += a * h
    x += v * h
    if (!Number.isFinite(x) || !Number.isFinite(v)) return { value: target, velocity: 0 }
  }
  return { value: x, velocity: v }
}

export function springSettled(
  value: number,
  velocity: number,
  target: number,
  epsilon: number = SPRING_SETTLE,
): boolean {
  return Math.abs(value - target) < epsilon && Math.abs(velocity) < epsilon
}

/** How far a critically damped fan gets. Used by the motion tests, not the frame loop. */
export function sampleSpring(
  from: number,
  target: number,
  k: number,
  c: number,
  seconds: number,
): SpringSample {
  let sample: SpringSample = { value: from, velocity: 0 }
  const frames = Math.max(0, Math.round(seconds / SPRING_DT))
  for (let i = 0; i < frames; i++) {
    sample = stepSpring(sample.value, sample.velocity, target, k, c, SPRING_DT)
  }
  return sample
}
