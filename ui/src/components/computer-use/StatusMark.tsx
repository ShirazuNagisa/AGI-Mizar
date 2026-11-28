/**
 * The one status lamp the 1-bit theme has: filled, hatched (unknown), hollow.
 *
 * There is no colour to spend on a verdict, so shape is the verdict and the
 * text next to it carries the meaning.
 */
export function StatusMark({ tone }: { tone: 'ok' | 'unknown' | 'missing' }) {
  if (tone === 'ok') {
    return <span className="size-2 shrink-0 rounded-full bg-foreground" aria-hidden />
  }
  if (tone === 'unknown') {
    return (
      <span
        className="size-2 shrink-0 rounded-full border border-foreground/40"
        style={{
          backgroundImage: 'repeating-conic-gradient(currentColor 0 25%, transparent 0 50%)',
          backgroundSize: '2px 2px',
        }}
        aria-hidden
      />
    )
  }
  return <span className="size-2 shrink-0 rounded-full border border-foreground" aria-hidden />
}
