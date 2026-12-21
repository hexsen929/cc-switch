import fs from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { normalizeMagpieSignInEvent } from "./magpie_gateway_contract.mjs";

const ALERT_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
const SIGN_IN_SETTLES_MS = 30 * 60 * 1000;
const MAX_STORE_BYTES = 256 * 1024;

function accountKey(provider, account) {
  return JSON.stringify([provider, account.toLowerCase()]);
}

/** Persist Magpie-style per-account alert suppression for known auth state. */
export class MagpieSignInAlertStore {
  constructor(filePath) {
    if (typeof filePath !== "string" || !path.isAbsolute(filePath))
      throw new Error("Sign-in alert store path must be absolute");
    this.filePath = filePath;
    this.records = {};
    this.healthy = true;
    try {
      const stat = fs.statSync(filePath);
      if (stat.size > MAX_STORE_BYTES) throw new Error("store too large");
      const value = JSON.parse(fs.readFileSync(filePath, "utf8"));
      if (
        value?.version !== 1 ||
        !value.records ||
        typeof value.records !== "object"
      )
        throw new Error("invalid store format");
      this.records = value.records;
    } catch (error) {
      if (error.code !== "ENOENT") this.healthy = false;
    }
  }

  /**
   * Observe only an already-known status. Returns one sanitized event when
   * Magpie's repeat-suppression rules say this transition should be reported.
   */
  observe(input, now = Date.now()) {
    if (!this.healthy) return null;
    const event = normalizeMagpieSignInEvent(input);
    if (!event) return null;
    const key = accountKey(event.provider, event.account);
    const previous = this.records[key] ?? {};
    let next = { ...previous };
    let notify = false;
    if (event.state === "signed-out") {
      const settled =
        Number.isFinite(previous.usableSince) &&
        now - previous.usableSince >= SIGN_IN_SETTLES_MS;
      if (!previous.signedOutAt || settled) {
        notify = true;
        next.signedOutAt = now;
      }
      next.usableSince = null;
    } else {
      const endTime = Date.parse(event.endsAt ?? "");
      if (
        !Number.isFinite(endTime) ||
        endTime <= now ||
        endTime - now > ALERT_WINDOW_MS
      ) {
        delete next.endingAt;
      } else if (previous.endingAt !== event.endsAt) {
        notify = true;
        next.endingAt = event.endsAt;
      }
    }
    this.records[key] = next;
    this.#write();
    return notify ? event : null;
  }

  /** A known successful auth result starts Magpie's signed-out settle window. */
  markUsable(provider, account, now = Date.now()) {
    if (!this.healthy) return;
    if (typeof provider !== "string" || typeof account !== "string") return;
    const key = accountKey(provider, account);
    const record = this.records[key];
    if (!record) return;
    record.usableSince ??= now;
    this.#write();
  }

  #write() {
    const bytes = Buffer.from(
      JSON.stringify({ version: 1, records: this.records }),
    );
    if (bytes.length > MAX_STORE_BYTES) {
      this.healthy = false;
      return;
    }
    const directory = path.dirname(this.filePath);
    fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
    const temporary = path.join(
      directory,
      `.signin-alerts-${randomUUID()}.tmp`,
    );
    let descriptor;
    try {
      descriptor = fs.openSync(temporary, "wx", 0o600);
      fs.writeFileSync(descriptor, bytes);
      fs.fsyncSync(descriptor);
      fs.closeSync(descriptor);
      descriptor = undefined;
      fs.renameSync(temporary, this.filePath);
      if (process.platform !== "win32") fs.chmodSync(this.filePath, 0o600);
    } catch {
      this.healthy = false;
    } finally {
      if (descriptor !== undefined) fs.closeSync(descriptor);
      try {
        fs.unlinkSync(temporary);
      } catch (error) {
        if (error.code !== "ENOENT") this.healthy = false;
      }
    }
  }
}
