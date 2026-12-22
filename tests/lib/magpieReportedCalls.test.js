import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { MagpieReportedCallsStore } from "../../src-tauri/src/proxy/magpie_reported_calls.mjs";

const directories = [];

function makeStore() {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "magpie-calls-"));
  directories.push(directory);
  const filePath = path.join(directory, "calls.json");
  return { filePath, store: new MagpieReportedCallsStore(filePath) };
}

afterEach(() => {
  for (const directory of directories.splice(0))
    fs.rmSync(directory, { recursive: true, force: true });
});

const call = (rid, t, model = "model-a") => ({
  rid,
  t,
  model,
  in: 10,
  out: 2,
  cache_read: 3,
  cache_write: 1,
  cost: 0.001,
  session: "session-a",
});

describe("Magpie reported auth.calls ledger", () => {
  it("deduplicates overlapping plugin reports per account and persists rows", () => {
    const { filePath, store } = makeStore();
    const t = Date.now();
    expect(store.merge("provider-a", "account-1", [call("rid-1", t)])).toBe(1);
    expect(
      store.merge("provider-a", "account-1", [
        call("rid-1", t),
        call("rid-2", t + 1),
      ]),
    ).toBe(1);
    expect(
      store.list("provider-a", "account-1", 0).map((row) => row.rid),
    ).toEqual(["rid-1", "rid-2"]);

    const reloaded = new MagpieReportedCallsStore(filePath);
    expect(reloaded.healthy).toBe(true);
    expect(
      reloaded.list("provider-a", "account-1", 0).map((row) => row.rid),
    ).toEqual(["rid-1", "rid-2"]);
  });

  it("keeps provider accounts separate and advances a bounded overlap mark", () => {
    const { store } = makeStore();
    const now = Date.now();
    store.merge("provider-a", "account-1", [call("same-rid", now)]);
    store.merge("provider-a", "account-2", [call("same-rid", now + 1)]);
    store.advance("provider-a", "account-1", now - 30 * 60 * 1000);

    expect(store.list("provider-a", "account-1").map((row) => row.rid)).toEqual(
      ["same-rid"],
    );
    expect(store.list("provider-a", "account-2").map((row) => row.rid)).toEqual(
      ["same-rid"],
    );
    expect(store.since("provider-a", "account-1", now)).toBe(
      now - 30 * 60 * 1000,
    );
    expect(store.since("provider-a", "account-2", now)).toBeGreaterThan(
      now - 31 * 24 * 60 * 60 * 1000,
    );
  });

  it("applies the gateway boundary only on first import and preserves history", () => {
    const { store } = makeStore();
    const gatewayCall = Date.now();
    store.merge("provider-a", "account-1", [
      call("outside-earlier", gatewayCall - 3600_000),
    ]);
    store.markGatewayCall("provider-a", "account-1", gatewayCall);
    expect(store.since("provider-a", "account-1", gatewayCall)).toBe(
      gatewayCall + 60_000,
    );
    store.advance("provider-a", "account-1", gatewayCall + 60_000);
    store.markGatewayCall("provider-a", "account-1", gatewayCall + 120_000);
    expect(store.since("provider-a", "account-1", gatewayCall + 180_000)).toBe(
      gatewayCall + 60_000,
    );
    expect(
      store.list("provider-a", "account-1", 0).map((row) => row.rid),
    ).toEqual(["outside-earlier"]);
  });

  it("clears only the selected account and fails closed for corrupt state", () => {
    const { filePath, store } = makeStore();
    store.merge("provider-a", "account-1", [call("one", Date.now())]);
    store.merge("provider-a", "account-2", [call("two", Date.now())]);
    store.clearAccount("provider-a", "account-1");
    expect(store.list("provider-a", "account-1")).toEqual([]);
    expect(store.list("provider-a", "account-2")).toHaveLength(1);

    fs.writeFileSync(filePath, "not-json");
    const corrupt = new MagpieReportedCallsStore(filePath);
    expect(corrupt.healthy).toBe(false);
    expect(
      corrupt.merge("provider-a", "account-2", [call("three", Date.now())]),
    ).toBe(0);
    expect(fs.readFileSync(filePath, "utf8")).toBe("not-json");
  });
});
