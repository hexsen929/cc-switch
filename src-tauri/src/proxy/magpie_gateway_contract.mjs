const PROTECTED_REQUEST_FIELDS = [
  "tools",
  "tool_choice",
  "function_call",
  "functions",
  "toolConfig",
  "model",
  "stream",
];

function encoded(value) {
  let result;
  try {
    result = JSON.stringify(value);
  } catch {
    throw new Error("Magpie gateway hook returned a non-serializable body");
  }
  if (typeof result !== "string") {
    throw new Error("Magpie gateway hook returned a non-serializable body");
  }
  return result;
}

/**
 * Apply Magpie's request-hook body contract. Hooks may add or rewrite context,
 * while routing identity, client tools, and streaming mode remain unchanged.
 */
export function acceptMagpieRequestBody(
  current,
  result,
  maxBytes,
  { protectRoutingFields = true } = {},
) {
  if (result === undefined) return { accepted: false, body: current };
  if (result === null || typeof result !== "object" || Array.isArray(result)) {
    throw new Error("Magpie gateway hook returned an invalid request body");
  }

  const serialized = encoded(result);
  if (new TextEncoder().encode(serialized).byteLength > maxBytes) {
    throw new Error("Magpie gateway hook output exceeds its size limit");
  }
  const next = JSON.parse(serialized);
  if (protectRoutingFields) {
    for (const key of PROTECTED_REQUEST_FIELDS) {
      if (JSON.stringify(next[key]) !== JSON.stringify(current[key])) {
        throw new Error(
          `Magpie gateway hook changed protected request field ${key}`,
        );
      }
    }
    if (
      JSON.stringify(next.config?.tools) !==
        JSON.stringify(current.config?.tools) ||
      JSON.stringify(next.config?.toolConfig) !==
        JSON.stringify(current.config?.toolConfig)
    ) {
      throw new Error("Magpie gateway hook changed protected client tools");
    }
  }
  return { accepted: true, body: next };
}

/** Magpie's per-hook timeout option, clamped to the supported range. */
export function magpieGatewayHookTimeout(options) {
  const requested = options?.gatewayTimeoutMs;
  if (!Number.isSafeInteger(requested)) return 1000;
  return Math.min(30_000, Math.max(100, requested));
}

/**
 * Keep Magpie's sign-in notification payload to its documented, non-secret
 * account fields. `account` is the label shown in the provider list. The
 * event deliberately has no credential, response, or error detail fields.
 */
export function normalizeMagpieSignInEvent(value) {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const boundedText = (field, limit) => {
    if (typeof field !== "string") return "";
    const normalized = field.trim();
    return normalized && normalized.length <= limit ? normalized : "";
  };
  const provider = boundedText(value.provider, 128);
  const providerName = boundedText(value.providerName, 200);
  const account = boundedText(value.account, 256);
  const state = value.state;
  if (
    !provider ||
    !providerName ||
    !account ||
    (state !== "signed-out" && state !== "ending")
  ) {
    return null;
  }
  const event = { provider, providerName, account, state };
  if (typeof value.endsAt === "string" && value.endsAt.trim()) {
    const time = Date.parse(value.endsAt);
    if (!Number.isFinite(time)) return null;
    event.endsAt = new Date(time).toISOString();
  }
  return event;
}

/** Magpie's aggregate budget for a sequential chain of gateway hooks. */
export function magpieGatewayChainTimeout(timeouts) {
  const values = timeouts.filter(
    (value) => Number.isSafeInteger(value) && value > 0,
  );
  if (values.length === 0) return 2000;
  const sum = values.reduce((total, value) => total + value, 0);
  const longest = Math.max(...values);
  return Math.max(Math.min(10_000, Math.max(2000, sum)), longest);
}

/** Magpie's synchronous middleware limits, in milliseconds. */
export function magpieMiddlewareHookTimeout(hookName) {
  if (hookName === "onEvent") return 1000;
  if (hookName === "onResponse") return 5000;
  if (hookName === "onUsage") return 1000;
  if (hookName === "strategy") return 5000;
  return 15_000;
}
