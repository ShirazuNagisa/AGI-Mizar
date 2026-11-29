import { motion, useReducedMotion } from 'motion/react'
import { EASE_OUT_QUICK } from '@/lib/motion'

/** The two strokes of the Mizar ring, same geometry as `RingMark`. */
const RING_ARCS = [
  'M8 1.84 A6.16 6.16 0 0 1 12.2 12.5',
  'M10.11 13.79 A6.16 6.16 0 0 1 5.99 13.82 M3.96 12.65 A6.16 6.16 0 0 1 2.11 9.8 M1.87 7.36 A6.16 6.16 0 0 1 2.46 5.3',
]

/** Welcome mark: the two arcs draw once, then stay. Reduced motion shows the finished mark. */
function WelcomeRing() {
  const reduce = useReducedMotion() === true
  const transition = { duration: reduce ? 0 : 0.6, ease: EASE_OUT_QUICK }
  return (
    <svg width={48} height={48} viewBox="0 0 16 16" className="text-foreground" aria-hidden>
      {RING_ARCS.map((d) => (
        <motion.path
          key={d}
          d={d}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.376}
          strokeLinecap="round"
          initial={{ pathLength: reduce ? 1 : 0 }}
          animate={{ pathLength: 1 }}
          transition={transition}
        />
      ))}
      <motion.circle
        cx={4.04}
        cy={3.28}
        r={0.688}
        fill="currentColor"
        initial={{ opacity: reduce ? 1 : 0 }}
        animate={{ opacity: 1 }}
        transition={transition}
      />
    </svg>
  )
}

export function WelcomeStep() {
  return (
    <section>
      <WelcomeRing />
      <h1 className="mt-5 text-2xl font-semibold">欢迎使用 AGI Mizar</h1>
      <p className="mt-2 text-sm text-muted-foreground">
        这是一台电脑端宿主：它把本机的 agent 交给你的手机。用官方服务器时，手机端 DSH Mizar
        登录同一个账户就能看到并操控这台电脑；也可以把它接到你自己的 relay 上。
      </p>
      <p className="mt-2 text-sm text-muted-foreground">
        接下来先选服务器，再决定用哪些 Agent、准备模型，最后决定这台电脑以后怎么启动。
        已经保存的账户、已安装的 Agent 和模型都会原样带过来。
      </p>
    </section>
  )
}
