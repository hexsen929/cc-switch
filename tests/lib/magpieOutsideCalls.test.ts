import { describe, expect, it } from "vitest";
import {
  formatMagpieCallCost,
  formatMagpieCallTime,
  parseMagpieOutsideCalls,
} from "@/lib/magpieOutsideCalls";

describe("Magpie outside call rows", () => {
  it("returns an empty history for an empty or malformed response", () => {
    expect(parseMagpieOutsideCalls({ calls: [] })).toEqual([]);
    expect(parseMagpieOutsideCalls({ calls: "not-an-array" })).toEqual([]);
    expect(parseMagpieOutsideCalls(null)).toEqual([]);
  });

  it("normalizes documented rows, drops duplicate IDs and orders newest first", () => {
    expect(
      parseMagpieOutsideCalls({
        calls: [
          {
            rid: "older",
            t: 1_700_000_000_000,
            model: "model-a",
            in: 10.2,
            out: 3,
            cache_read: 7,
            cache_write: 2,
            cost: 0.012345678,
            session: "session-one",
            kind: "cache_keepalive",
            status: 200,
            ms: 320,
            error: "",
          },
          {
            rid: "newer",
            t: 1_700_000_001_000,
            model: "model-b",
            in: 2,
          },
          { rid: "older", t: 1_700_000_002_000, model: "duplicate" },
          { rid: "bad-time", t: 0 },
          { rid: "out-of-range-time", t: Number.MAX_SAFE_INTEGER },
          null,
        ],
      }),
    ).toEqual([
      {
        rid: "newer",
        timestamp: 1_700_000_001_000,
        model: "model-b",
        inputTokens: 2,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        cost: null,
        session: "",
      },
      {
        rid: "older",
        timestamp: 1_700_000_000_000,
        model: "model-a",
        inputTokens: 10,
        outputTokens: 3,
        cacheReadTokens: 7,
        cacheWriteTokens: 2,
        cost: 0.012345678,
        session: "session-one",
        kind: "cache_keepalive",
        status: 200,
        durationMs: 320,
        error: "",
      },
    ]);
  });

  it("bounds strings, token counts and result count", () => {
    const calls = Array.from({ length: 2_005 }, (_, index) => ({
      rid: `rid-${index}`,
      t: 1_700_000_000_000 + index,
      model: "m".repeat(250),
      in: Number.MAX_SAFE_INTEGER,
      session: "s".repeat(600),
    }));
    const parsed = parseMagpieOutsideCalls({ calls });
    expect(parsed).toHaveLength(2_000);
    expect(parsed[0].model).toHaveLength(200);
    expect(parsed[0].session).toHaveLength(500);
    expect(parsed[0].inputTokens).toBe(1_000_000_000_000);
  });

  it("formats plugin-reported cost and time without requiring optional fields", () => {
    expect(formatMagpieCallCost(null, "en-US")).toBe("—");
    expect(formatMagpieCallCost(1.25, "en-US")).toBe("$1.25");
    expect(formatMagpieCallTime(1_700_000_000_000, "en-US")).not.toBe("");
  });
});
