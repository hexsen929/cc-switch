import { describe, expect, it } from "vitest";
import {
  MAGPIE_PAGE_ORDER_STORAGE_KEY,
  moveAvailableMagpiePageId,
  moveMagpiePageId,
  orderMagpiePageIds,
  reconcileMagpiePageOrder,
  readMagpiePageOrder,
  resetMagpiePageOrder,
  writeMagpiePageOrder,
} from "@/lib/magpiePageOrder";

describe("Magpie Page order", () => {
  it("keeps saved relative order, appends new pages, and ignores removed pages", () => {
    expect(
      orderMagpiePageIds(
        ["new", "first", "third"],
        ["first", "removed", "third"],
      ),
    ).toEqual(["first", "third", "new"]);
  });

  it("moves only within the available standalone page list", () => {
    expect(moveMagpiePageId(["a", "b", "c"], "b", -1)).toEqual(["b", "a", "c"]);
    expect(moveMagpiePageId(["a", "b"], "a", -1)).toEqual(["a", "b"]);
    expect(moveMagpiePageId(["a", "b"], "missing", 1)).toEqual(["a", "b"]);
  });

  it("retains temporarily absent plugin positions in the stored order", () => {
    expect(reconcileMagpiePageOrder(["a"], ["b", "a"])).toEqual(["b", "a"]);
    expect(orderMagpiePageIds(["a", "b"], ["b", "a"])).toEqual(["b", "a"]);
  });

  it("moves available pages without discarding absent page slots", () => {
    expect(
      moveAvailableMagpiePageId(["b", "c"], ["a", "b", "c"], "c", -1),
    ).toEqual(["a", "c", "b"]);
  });

  it("reads, validates and resets the persisted order", () => {
    const storage = window.localStorage;
    storage.removeItem(MAGPIE_PAGE_ORDER_STORAGE_KEY);
    writeMagpiePageOrder(["valid", "valid", "../bad", "other"], storage);
    expect(readMagpiePageOrder(storage)).toEqual(["valid", "other"]);
    storage.setItem(MAGPIE_PAGE_ORDER_STORAGE_KEY, "not-json");
    expect(readMagpiePageOrder(storage)).toEqual([]);
    writeMagpiePageOrder(["other", "valid"], storage);
    resetMagpiePageOrder(storage);
    expect(storage.getItem(MAGPIE_PAGE_ORDER_STORAGE_KEY)).toBeNull();
    storage.removeItem(MAGPIE_PAGE_ORDER_STORAGE_KEY);
  });
});
