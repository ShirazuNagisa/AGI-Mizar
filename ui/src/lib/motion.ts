/** Springs and easings shared with the CSS curves in styles.css. */
export const SPRING_SNAPPY = { type: 'spring' as const, visualDuration: 0.3, bounce: 0 }

export const SPRING_POP = { type: 'spring' as const, visualDuration: 0.35, bounce: 0.3 }

export const EASE_OUT_QUICK = [0.2, 0, 0, 1] as const

export const PAGE_ENTER = { duration: 0.18, ease: EASE_OUT_QUICK }
