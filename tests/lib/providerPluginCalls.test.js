import { spawn } from "node:child_process";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";

const hostPath = path.resolve(
  process.cwd(),
  "src-tauri/src/proxy/provider_plugin_host.mjs",
);
const temporaryDirectories = [];
const children = [];

afterEach(async () => {
  for (const { child, exited } of children.splice(0)) {
    child.stdin.end();
    await exited;
  }
  await Promise.all(
    temporaryDirectories
      .splice(0)
      .map((directory) => rm(directory, { recursive: true, force: true })),
  );
});

async function startHost() {
  const callTime = Date.now() - 60_000;
  const root = await mkdtemp(path.join(os.tmpdir(), "ccswitch-plugin-calls-"));
  temporaryDirectories.push(root);
  const packageRoot = path.join(root, "package");
  const storageDir = path.join(root, "account-store");
  await mkdir(packageRoot);
  await writeFile(
    path.join(packageRoot, "package.json"),
    JSON.stringify({ type: "module", main: "index.mjs" }),
  );
  await writeFile(
    path.join(packageRoot, "index.mjs"),
    `export function server() {
      return { auth: {
        provider: "calls-test",
        calls: async (_getAuth, _provider, { since }) => ({ calls: [
          { rid: "valid", t: ${callTime}, model: "since-" + since, in: -1, out: 9.8, cache_read: 4, cache_write: 3, cost: 0.25, session: "session-a" },
          { rid: "", t: ${callTime}, model: "missing-rid" },
          { rid: "missing-time", t: 0, model: "missing-time" },
        ] }),
      }};
    }`,
  );
  const child = spawn(process.execPath, [hostPath], {
    stdio: ["pipe", "pipe", "pipe"],
  });
  const exited = new Promise((resolve) => child.once("exit", resolve));
  children.push({ child, exited });
  let buffer = "";
  let nextId = 1;
  const pending = new Map();
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let newline;
    while ((newline = buffer.indexOf("\n")) !== -1) {
      const frame = JSON.parse(buffer.slice(0, newline));
      buffer = buffer.slice(newline + 1);
      if (!Number.isSafeInteger(frame.id)) continue;
      const waiter = pending.get(frame.id);
      if (!waiter) continue;
      pending.delete(frame.id);
      clearTimeout(waiter.timer);
      if (frame.error) waiter.reject(new Error(frame.error.message));
      else waiter.resolve(frame.result);
    }
  });
  child.once("exit", (code, signal) => {
    const error = new Error(
      `Provider host exited (${code ?? signal ?? "unknown"})\n${stderr}`,
    );
    for (const [id, waiter] of pending) {
      clearTimeout(waiter.timer);
      pending.delete(id);
      waiter.reject(error);
    }
  });
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`Timed out waiting for ${method}\n${stderr}`));
      }, 10_000);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
    });
  const initialized = await call("provider.init", {
    target: packageRoot,
    storageDir,
    providerId: "calls-test",
  }).catch((error) => {
    throw new Error(`${error.message}\n${stderr}`);
  });
  return { call, initialized, callTime };
}

describe("Magpie auth.calls provider hook", () => {
  it("discovers the hook and returns bounded account-scoped call records", async () => {
    const { call, initialized, callTime } = await startHost();

    expect(initialized.providers[0].capabilities).toContain("calls");
    await call("provider.import", {
      provider: "calls-test",
      account: "test-account",
      auth: { type: "api", key: "test-key" },
    });

    await expect(
      call("provider.calls", {
        provider: "calls-test",
        account: "test-account",
        since: callTime - 60_000,
      }),
    ).resolves.toEqual({
      source: "plugin-reported",
      calls: [
        {
          rid: "valid",
          t: callTime,
          model: `since-${callTime - 60_000}`,
          in: 0,
          out: 10,
          cache_read: 4,
          cache_write: 3,
          cost: 0.25,
          session: "session-a",
        },
      ],
    });
  });
});
