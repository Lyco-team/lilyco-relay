// Adapted from CC Switch (e716d8d831e4abe776574b09ad1fe927aa62c2d3), MIT, Copyright (c) 2025 Jason Young.
// See third_party/cc-switch/LICENSE. Local changes: u64 counters and Relay billing boundaries.
export function parseFiniteNumber(value: unknown): number | null {
  if (typeof value === "number") {
    return Number.isFinite(value) ? value : null;
  }

  if (typeof value === "string") {
    const parsed = Number.parseFloat(value);
    return Number.isFinite(parsed) ? parsed : null;
  }

  return null;
}

export function fmtInt(
  value: unknown,
  locale?: string,
  fallback: string = "--",
): string {
  const num = parseFiniteNumber(value);
  if (num == null) return fallback;
  return new Intl.NumberFormat(locale).format(Math.trunc(num));
}


export function formatTokensCompact(value: unknown, locale?: string): string {
  const num = parseFiniteNumber(value);
  if (num == null) return "--";
  const abs = Math.abs(num);
  if (abs < 10_000) {
    return new Intl.NumberFormat(locale).format(Math.round(num));
  }
  const units: Array<[number, string]> = [
    [1e9, "B"],
    [1e6, "M"],
    [1e3, "K"],
  ];
  for (let i = 0; i < units.length; i++) {
    const [size, suffix] = units[i];
    if (abs >= size) {
      const scaled = Number((num / size).toPrecision(3));
      // 999.95K 进位成 1000K 时改用上一级单位
      if (Math.abs(scaled) >= 1000 && i > 0) {
        const [biggerSize, biggerSuffix] = units[i - 1];
        return `${Number((num / biggerSize).toPrecision(3))}${biggerSuffix}`;
      }
      return `${scaled}${suffix}`;
    }
  }
  return String(num);
}
