import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { MagpieSignInAlertStore } from "../../src-tauri/src/proxy/magpie_signin_alerts.mjs";

const directories = [];

function makeStore() {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "cc-switch-signin-"));
  directories.push(directory);
  return new MagpieSignInAlertStore(path.join(directory, "alerts.json"));
}

afterEach(() => {
  for (const directory of directories.splice(0))
    fs.rmSync(directory, { recursive: true, force: true });
});

describe("Magpie per-account sign-in alerts", () => {
  it("reports a signed-out account once and resets only after a settled usable period", () => {
    const store = makeStore();
    const event = {
      provider: "acme",
      providerName: "Acme",
      account: "User@example.test",
      state: "signed-out",
    };
    expect(store.observe(event, 10_000)).toEqual(event);
    expect(store.observe(event, 20_000)).toBeNull();

    store.markUsable("acme", "user@EXAMPLE.test", 30_000);
    expect(store.observe(event, 30_000 + 30 * 60 * 1000)).toEqual(event);
  });

  it("does not re-alert when an account lapses again before its usable period settles", () => {
    const store = makeStore();
    const event = {
      provider: "acme",
      providerName: "Acme",
      account: "account-2",
      state: "signed-out",
    };
    expect(store.observe(event, 10_000)).toEqual(event);
    store.markUsable("acme", "account-2", 20_000);
    expect(store.observe(event, 20_000 + 10 * 60 * 1000)).toBeNull();
  });

  it("reports each changed ending time once and clears it when the account is usable", () => {
    const store = makeStore();
    const end = Date.UTC(2030, 0, 3);
    const event = {
      provider: "acme",
      providerName: "Acme",
      account: "team-seat-1",
      state: "ending",
      endsAt: new Date(end).toISOString(),
    };
    expect(store.observe(event, end - 1000)).toEqual(event);
    expect(store.observe(event, end - 500)).toBeNull();
    store.markUsable("acme", "team-seat-1", end - 400);
    expect(store.observe(event, end - 300)).toBeNull();
    const movedEnd = {
      ...event,
      endsAt: new Date(end + 24 * 60 * 60 * 1000).toISOString(),
    };
    expect(store.observe(movedEnd, end - 200)).toEqual(movedEnd);
  });

  it("persists suppression across host restarts and fails closed for corrupt state", () => {
    const directory = fs.mkdtempSync(
      path.join(os.tmpdir(), "cc-switch-signin-"),
    );
    directories.push(directory);
    const filePath = path.join(directory, "alerts.json");
    const event = {
      provider: "acme",
      providerName: "Acme",
      account: "account-1",
      state: "signed-out",
    };
    expect(new MagpieSignInAlertStore(filePath).observe(event, 100)).toEqual(
      event,
    );
    expect(new MagpieSignInAlertStore(filePath).observe(event, 200)).toBeNull();

    fs.writeFileSync(filePath, "not json");
    const corrupt = new MagpieSignInAlertStore(filePath);
    expect(corrupt.observe(event, 300)).toBeNull();
    expect(fs.readFileSync(filePath, "utf8")).toBe("not json");
  });
});
