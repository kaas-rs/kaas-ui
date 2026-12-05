// Number formatting shared by every page that renders a broker's answer.

export function bytes(value: number | null | undefined): string {
  if (value === null || value === undefined) return "—"
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"]
  let size = value
  let unit = 0
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024
    unit += 1
  }
  return `${size < 10 && unit > 0 ? size.toFixed(1) : Math.round(size)} ${units[unit]}`
}

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"]

/**
 * A size against the limit it is retained down to: `0.6 / 10 GiB`.
 *
 * One unit for both when the size is at least a hundredth of the limit, so
 * the pair reads as a fraction at a glance. Below that the size keeps its own
 * unit — `244 KiB / 160 GiB` — because `0.0 / 160 GiB` says nothing about a
 * topic that does hold something.
 */
export function bytesOfLimit(value: number, limit: number): string {
  let scale = 1
  let unit = 0
  while (limit / scale >= 1024 && unit < BYTE_UNITS.length - 1) {
    scale *= 1024
    unit += 1
  }
  const whole = (amount: number) =>
    amount < 10 && unit > 0 && !Number.isInteger(amount)
      ? amount.toFixed(1)
      : String(Math.round(amount))
  if (value === 0 || value * 100 >= limit) {
    return `${whole(value / scale)} / ${whole(limit / scale)} ${BYTE_UNITS[unit]}`
  }
  return `${bytes(value)} / ${byteLimit(limit)}`
}

/**
 * A configured byte limit: `1 GiB`, not the `1.0 GiB` a measured size earns.
 *
 * A limit is a number somebody typed, usually a round one, and the tenth is
 * precision nobody put there.
 */
export function byteLimit(value: number): string {
  return bytes(value).replace(".0 ", " ")
}

export function count(value: number | null | undefined): string {
  if (value === null || value === undefined) return "—"
  return value.toLocaleString()
}

/**
 * A span of time in the largest unit that leaves it above one, to a tenth.
 *
 * For ages and windows — `13.3 d`, `2 h` — where `duration` is for how long
 * something took. The same rendering the advisor's own prose uses, so a
 * number in a sentence and the same number in a tile read alike.
 */
export function span(ms: number): string {
  const units: Array<[number, string]> = [
    [86_400_000, "d"],
    [3_600_000, "h"],
    [60_000, "min"],
    [1_000, "s"],
  ]
  for (const [unit, name] of units) {
    if (ms >= unit) {
      const tenths = Math.floor((ms * 10) / unit)
      return tenths % 10 === 0
        ? `${tenths / 10} ${name}`
        : `${(tenths / 10).toFixed(1)} ${name}`
    }
  }
  return `${Math.max(0, Math.round(ms))} ms`
}

export function duration(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`
  const seconds = ms / 1000
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 1 : 0)}s`
  const minutes = seconds / 60
  if (minutes < 60) return `${Math.round(minutes)}m`
  return `${Math.round(minutes / 60)}h`
}
