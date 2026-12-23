import fs from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";

const VERSION = 1;
const MAX_BYTES = 16 * 1024 * 1024;
const MAX_ROWS = 20_000;
const KEEP_MS = 91 * 24 * 60 * 60 * 1000;
const FIRST_READ_MS = 30 * 24 * 60 * 60 * 1000;
const GATEWAY_CALL_EXCLUSION_MS = 60 * 1000;
const ACCOUNT_KEY = (provider, account) => JSON.stringify([provider, account]);

function validStoredCall(row) {
  return (
    row &&
    typeof row.provider === "string" &&
    row.provider.length > 0 &&
    row.provider.length <= 256 &&
    typeof row.account === "string" &&
    row.account.length > 0 &&
    row.account.length <= 256 &&
    typeof row.rid === "string" &&
    row.rid.length > 0 &&
    row.rid.length <= 200 &&
    Number.isFinite(row.t) &&
    row.t > 0 &&
    row.t <= Number.MAX_SAFE_INTEGER &&
    typeof row.model === "string" &&
    row.model.length <= 200 &&
    typeof row.session === "string" &&
    row.session.length <= 500 &&
    (row.kind === undefined ||
      (typeof row.kind === "string" && /^[a-z0-9_-]{1,40}$/.test(row.kind))) &&
    (row.status === undefined ||
      (Number.isInteger(row.status) && row.status >= 0 && row.status <= 999)) &&
    (row.ms === undefined ||
      (Number.isFinite(row.ms) &&
        row.ms >= 0 &&
        row.ms <= 1_000_000_000_000)) &&
    (row.error === undefined ||
      (typeof row.error === "string" && row.error.length <= 500)) &&
    [row.in, row.out, row.cache_read, row.cache_write].every(
      (value) => Number.isFinite(value) && value >= 0,
    ) &&
    (row.cost === null || (Number.isFinite(row.cost) && row.cost >= 0))
  );
}

function storedCall(row) {
  const count = (value) =>
    Number.isFinite(value)
      ? Math.min(1_000_000_000_000, Math.max(0, Math.round(value)))
      : 0;
  return {
    provider: row.provider,
    account: row.account,
    rid: row.rid.slice(0, 200),
    t: row.t,
    model: row.model.slice(0, 200),
    in: count(row.in),
    out: count(row.out),
    cache_read: count(row.cache_read),
    cache_write: count(row.cache_write),
    cost: Number.isFinite(row.cost)
      ? Math.min(row.cost, 1_000_000_000_000)
      : null,
    session: row.session.slice(0, 500),
    ...(typeof row.kind === "string" ? { kind: row.kind.slice(0, 40) } : {}),
    ...(Number.isInteger(row.status)
      ? { status: Math.min(999, Math.max(0, row.status)) }
      : {}),
    ...(Number.isFinite(row.ms)
      ? { ms: Math.min(1_000_000_000_000, Math.max(0, Math.round(row.ms))) }
      : {}),
    ...(typeof row.error === "string"
      ? { error: row.error.slice(0, 500) }
      : {}),
  };
}

/** Private, account-scoped cache for OpenCode auth.calls plugin reports. */
export class MagpieReportedCallsStore {
  constructor(filePath) {
    if (typeof filePath !== "string" || !path.isAbsolute(filePath)) {
      throw new Error("Reported calls store path must be absolute");
    }
    this.filePath = filePath;
    this.records = [];
    this.marks = {};
    this.gatewayMarks = {};
    this.healthy = true;
    try {
      const stat = fs.lstatSync(filePath);
      if (stat.isSymbolicLink() || !stat.isFile() || stat.size > MAX_BYTES) {
        throw new Error("reported calls store exceeds its size limit");
      }
      const value = JSON.parse(fs.readFileSync(filePath, "utf8"));
      if (
        value?.version !== VERSION ||
        !Array.isArray(value.records) ||
        value.records.length > MAX_ROWS ||
        !value.marks ||
        typeof value.marks !== "object" ||
        Array.isArray(value.marks) ||
        (value.gatewayMarks !== undefined &&
          (!value.gatewayMarks ||
            typeof value.gatewayMarks !== "object" ||
            Array.isArray(value.gatewayMarks))) ||
        value.records.some((row) => !validStoredCall(row)) ||
        [
          ...Object.values(value.marks),
          ...Object.values(value.gatewayMarks ?? {}),
        ].some((mark) => !Number.isFinite(mark) || mark < 0)
      ) {
        throw new Error("reported calls store has an invalid format");
      }
      this.records = value.records.map(storedCall);
      this.marks = value.marks;
      this.gatewayMarks = value.gatewayMarks ?? {};
      if (process.platform !== "win32") fs.chmodSync(filePath, 0o600);
    } catch (error) {
      if (error.code !== "ENOENT") this.healthy = false;
    }
  }

  since(provider, account, now = Date.now()) {
    const key = ACCOUNT_KEY(provider, account);
    const mark = this.marks[key];
    if (Number.isFinite(mark)) return mark;
    const gatewayThrough = this.gatewayMarks[key];
    const firstRead = Math.max(0, now - FIRST_READ_MS);
    return Number.isFinite(gatewayThrough)
      ? Math.max(firstRead, gatewayThrough + GATEWAY_CALL_EXCLUSION_MS)
      : firstRead;
  }

  markGatewayCall(provider, account, timestamp = Date.now()) {
    if (!this.healthy || !Number.isFinite(timestamp) || timestamp < 0) return;
    const key = ACCOUNT_KEY(provider, account);
    this.gatewayMarks[key] = Math.max(this.gatewayMarks[key] ?? 0, timestamp);
  }

  merge(provider, account, calls, now = Date.now()) {
    if (!this.healthy || !Array.isArray(calls)) return 0;
    const known = new Set(
      this.records
        .filter((row) => row.provider === provider && row.account === account)
        .map((row) => row.rid),
    );
    let added = 0;
    for (const call of calls) {
      if (!call || typeof call.rid !== "string" || known.has(call.rid))
        continue;
      const row = { ...call, provider, account };
      if (!validStoredCall(row)) continue;
      this.records.push(storedCall(row));
      known.add(row.rid);
      added += 1;
    }
    const cutoff = Math.max(0, now - KEEP_MS);
    this.records = this.records
      .filter((row) => row.t >= cutoff)
      .sort((left, right) => left.t - right.t);
    if (this.records.length > MAX_ROWS) {
      this.records.splice(0, this.records.length - MAX_ROWS);
    }
    if (added) this.#write();
    return added;
  }

  advance(provider, account, through) {
    if (!this.healthy || !Number.isFinite(through) || through < 0) return;
    const key = ACCOUNT_KEY(provider, account);
    this.marks[key] = Math.max(this.marks[key] ?? 0, through);
    this.#write();
  }

  list(provider, account, since = 0) {
    return this.records
      .filter(
        (row) =>
          row.provider === provider &&
          row.account === account &&
          row.t >= since,
      )
      .sort((left, right) => left.t - right.t)
      .slice(-2000)
      .map(({ provider: _provider, account: _account, ...call }) => call);
  }

  clearAccount(provider, account) {
    if (!this.healthy) return;
    this.records = this.records.filter(
      (row) => row.provider !== provider || row.account !== account,
    );
    const key = ACCOUNT_KEY(provider, account);
    delete this.marks[key];
    delete this.gatewayMarks[key];
    this.#write();
  }

  #write() {
    const bytes = Buffer.from(
      JSON.stringify({
        version: VERSION,
        records: this.records,
        marks: this.marks,
        gatewayMarks: this.gatewayMarks,
      }),
    );
    if (bytes.length > MAX_BYTES) {
      this.healthy = false;
      return;
    }
    const directory = path.dirname(this.filePath);
    const temporary = path.join(
      directory,
      `.reported-calls-${randomUUID()}.tmp`,
    );
    let descriptor;
    try {
      fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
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
