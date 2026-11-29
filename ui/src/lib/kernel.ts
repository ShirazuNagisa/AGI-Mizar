import { Kernel } from '../api'

/** The one kernel client. Every window talks through it. */
export const kernel = new Kernel()
