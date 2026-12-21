export const MAGPIE_PAGE_ORDER_STORAGE_KEY = "cc-switch-magpie-page-order";

function validStoredOrder(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const order: string[] = [];
  for (const item of value) {
    if (
      typeof item === "string" &&
      /^[a-z][a-z0-9_-]{0,63}$/.test(item) &&
      !seen.has(item)
    ) {
      seen.add(item);
      order.push(item);
    }
  }
  return order;
}

export function readMagpiePageOrder(storage: Storage = localStorage): string[] {
  try {
    const raw = storage.getItem(MAGPIE_PAGE_ORDER_STORAGE_KEY);
    if (!raw) return [];
    return validStoredOrder(JSON.parse(raw));
  } catch {
    return [];
  }
}

export function writeMagpiePageOrder(
  order: string[],
  storage: Storage = localStorage,
): void {
  try {
    storage.setItem(
      MAGPIE_PAGE_ORDER_STORAGE_KEY,
      JSON.stringify(validStoredOrder(order)),
    );
  } catch {
    // Private browsing or a full storage area should not block navigation.
  }
}

export function resetMagpiePageOrder(storage: Storage = localStorage): void {
  try {
    storage.removeItem(MAGPIE_PAGE_ORDER_STORAGE_KEY);
  } catch {
    // Reset is best-effort when storage is unavailable.
  }
}

/** Keep saved order, retain positions of absent plugins, append new IDs. */
export function orderMagpiePageIds(
  ids: readonly string[],
  savedOrder: readonly string[],
): string[] {
  const available = new Set(ids);
  const output: string[] = [];
  for (const id of savedOrder) {
    if (available.has(id) && !output.includes(id)) output.push(id);
  }
  for (const id of ids) {
    if (!output.includes(id)) output.push(id);
  }
  return output;
}

/** Persisted identity order retains temporarily disabled or removed IDs. */
export function reconcileMagpiePageOrder(
  ids: readonly string[],
  savedOrder: readonly string[],
): string[] {
  const output = validStoredOrder([...savedOrder]);
  for (const id of ids) {
    if (!output.includes(id)) output.push(id);
  }
  return output;
}

export function moveMagpiePageId(
  order: readonly string[],
  pluginId: string,
  direction: -1 | 1,
): string[] {
  const index = order.indexOf(pluginId);
  const nextIndex = index + direction;
  if (index < 0 || nextIndex < 0 || nextIndex >= order.length) {
    return [...order];
  }
  const next = [...order];
  [next[index], next[nextIndex]] = [next[nextIndex], next[index]];
  return next;
}

/** Move visible pages while preserving the saved slots of absent plugin IDs. */
export function moveAvailableMagpiePageId(
  ids: readonly string[],
  savedOrder: readonly string[],
  pluginId: string,
  direction: -1 | 1,
): string[] {
  const reconciled = reconcileMagpiePageOrder(ids, savedOrder);
  const moved = moveMagpiePageId(
    orderMagpiePageIds(ids, reconciled),
    pluginId,
    direction,
  );
  const available = new Set(ids);
  let cursor = 0;
  return reconciled.map((id) => {
    if (!available.has(id)) return id;
    const replacement = moved[cursor];
    cursor += 1;
    return replacement ?? id;
  });
}
