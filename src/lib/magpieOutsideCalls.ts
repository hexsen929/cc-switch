export interface MagpieOutsideCall {
  rid: string;
  timestamp: number;
  model: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  cost: number | null;
  session: string;
  kind?: string;
  status?: number;
  durationMs?: number;
  error?: string;
}

const MAX_CALLS = 2_000;
const MAX_COUNTER = 1_000_000_000_000;
const MAX_DATE_MS = 8.64e15;

function boundedText(value: unknown, maxLength: number): string {
  return typeof value === "string" ? value.slice(0, maxLength) : "";
}

function boundedCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.min(MAX_COUNTER, Math.max(0, Math.round(value)))
    : 0;
}

/** Parse the bounded RPC response while retaining Magpie's documented fields. */
export function parseMagpieOutsideCalls(value: unknown): MagpieOutsideCall[] {
  if (!value || typeof value !== "object" || Array.isArray(value)) return [];
  const rows = (value as { calls?: unknown }).calls;
  if (!Array.isArray(rows)) return [];
  const seen = new Set<string>();
  const output: MagpieOutsideCall[] = [];
  for (const row of rows.slice(0, MAX_CALLS)) {
    if (!row || typeof row !== "object" || Array.isArray(row)) continue;
    const call = row as Record<string, unknown>;
    const rid = boundedText(call.rid, 200);
    const timestamp =
      typeof call.t === "number" && Number.isFinite(call.t)
        ? Math.round(call.t)
        : 0;
    if (!rid || seen.has(rid) || timestamp <= 0 || timestamp > MAX_DATE_MS)
      continue;
    seen.add(rid);
    const cost =
      typeof call.cost === "number" &&
      Number.isFinite(call.cost) &&
      call.cost >= 0
        ? Math.min(MAX_COUNTER, call.cost)
        : null;
    output.push({
      rid,
      timestamp,
      model: boundedText(call.model, 200),
      inputTokens: boundedCount(call.in),
      outputTokens: boundedCount(call.out),
      cacheReadTokens: boundedCount(call.cache_read),
      cacheWriteTokens: boundedCount(call.cache_write),
      cost,
      session: boundedText(call.session, 500),
      ...(typeof call.kind === "string" && /^[a-z0-9_-]{1,40}$/.test(call.kind)
        ? { kind: call.kind }
        : {}),
      ...(typeof call.status === "number" &&
      Number.isInteger(call.status) &&
      call.status >= 0 &&
      call.status <= 999
        ? { status: call.status }
        : {}),
      ...(typeof call.ms === "number" &&
      Number.isFinite(call.ms) &&
      call.ms >= 0
        ? { durationMs: Math.min(MAX_COUNTER, Math.round(call.ms)) }
        : {}),
      ...(typeof call.error === "string"
        ? { error: boundedText(call.error, 500) }
        : {}),
    });
  }
  return output.sort((left, right) => right.timestamp - left.timestamp);
}

export function formatMagpieCallCost(
  cost: number | null,
  locale: string,
): string {
  if (cost === null) return "—";
  return new Intl.NumberFormat(locale, {
    style: "currency",
    currency: "USD",
    maximumFractionDigits: 6,
  }).format(cost);
}

export function formatMagpieCallTime(
  timestamp: number,
  locale: string,
): string {
  return new Intl.DateTimeFormat(locale, {
    dateStyle: "short",
    timeStyle: "short",
  }).format(new Date(timestamp));
}
