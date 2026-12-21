import { spawn } from "node:child_process";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";

const hostPath = path.resolve(
  process.cwd(),
  "src-tauri/src/proxy/provider_plugin_host.mjs",
);
const roots = [];
const children = [];

afterEach(async () => {
  for (const { child, exited } of children.splice(0)) {
    child.stdin.end();
    await exited;
  }
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true })),
  );
});

async function startHost() {
  const root = await mkdtemp(path.join(os.tmpdir(), "ccswitch-signin-host-"));
  roots.push(root);
  const packageRoot = path.join(root, "package");
  const storageDir = path.join(root, "storage");
  const eventsPath = path.join(root, "events.jsonl");
  await mkdir(packageRoot);
  await writeFile(
    path.join(packageRoot, "package.json"),
    JSON.stringify({
      type: "module",
      main: "index.mjs",
      magpie: { hooks: "hooks.mjs" },
    }),
  );
  await writeFile(
    path.join(packageRoot, "index.mjs"),
    `export function server() {
      return { auth: {
        provider: "signin-test",
        usage: async () => ({ signIn: "expired", error: "expired", windows: [] }),
      }};
    }`,
  );
  await writeFile(
    path.join(packageRoot, "hooks.mjs"),
    `import fs from "node:fs";
      export function onSignIn(event) {
        fs.appendFileSync(${JSON.stringify(eventsPath)}, JSON.stringify(event) + "\\n");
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
  await call("provider.init", {
    target: packageRoot,
    storageDir,
    providerId: "signin-test",
    gatewayHooksGranted: true,
  }).catch((error) => {
    throw new Error(`${error.message}\n${stderr}`);
  });
  return { call, eventsPath, storageDir, packageRoot };
}

async function readEvents(eventsPath, expected) {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    try {
      const lines = (await readFile(eventsPath, "utf8")).trim().split("\n");
      if (lines.length >= expected)
        return lines.map((line) => JSON.parse(line));
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`Timed out waiting for ${expected} sign-in events`);
}

describe("Magpie sign-in account alerts", () => {
  it("dispatches explicit expired usage once and keeps suppression across host restarts", async () => {
    const first = await startHost();
    await first.call("provider.import", {
      provider: "signin-test",
      account: "seat-1",
      auth: { type: "api", key: "test-key" },
    });
    await first.call("provider.usage", {
      provider: "signin-test",
      account: "seat-1",
    });
    await first.call("provider.usage", {
      provider: "signin-test",
      account: "seat-1",
    });
    expect(await readEvents(first.eventsPath, 1)).toEqual([
      {
        provider: "signin-test",
        providerName: "signin-test",
        account: "seat-1",
        state: "signed-out",
      },
    ]);

    await first.call("provider.logout", {
      provider: "signin-test",
      account: "seat-1",
    });
    const second = await startHostForExisting(first);
    await second.call("provider.usage", {
      provider: "signin-test",
      account: "seat-1",
    });
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(
      (await readFile(first.eventsPath, "utf8")).trim().split("\n"),
    ).toHaveLength(1);
  });
});

async function startHostForExisting(previous) {
  const child = spawn(process.execPath, [hostPath], {
    stdio: ["pipe", "pipe", "pipe"],
  });
  const exited = new Promise((resolve) => child.once("exit", resolve));
  children.push({ child, exited });
  let buffer = "";
  let nextId = 1;
  const pending = new Map();
  child.stdout.setEncoding("utf8");
  child.stderr.on("data", () => {});
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let newline;
    while ((newline = buffer.indexOf("\n")) !== -1) {
      const frame = JSON.parse(buffer.slice(0, newline));
      buffer = buffer.slice(newline + 1);
      const waiter = pending.get(frame.id);
      if (!waiter) continue;
      pending.delete(frame.id);
      clearTimeout(waiter.timer);
      if (frame.error) waiter.reject(new Error(frame.error.message));
      else waiter.resolve(frame.result);
    }
  });
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`Timed out waiting for ${method}`));
      }, 10_000);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
    });
  await call("provider.init", {
    target: previous.packageRoot,
    storageDir: previous.storageDir,
    providerId: "signin-test",
    gatewayHooksGranted: true,
  });
  return { call };
}
