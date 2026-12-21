import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, mkdir, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import test from "node:test";

// These fixtures execute only when CI invokes node --test. They install no
// packages and contact no network service. Each test loads an actual temporary
// OpenCode v1 package through the public JSON-lines protocol.
const hostPath = fileURLToPath(
  new URL("../../src-tauri/src/proxy/provider_plugin_host.mjs", import.meta.url),
);
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function waitFor(predicate, message) {
  const deadline = Date.now() + 3000;
  while (!predicate()) {
    assert.ok(Date.now() < deadline, message);
    await delay(10);
  }
}

const fixtureSource = `
let refreshes = 0;
let cancelledBodies = 0;
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
export default async function fixture(input, options) {
  console.log("fixture log stays outside protocol stdout");
  return {
    auth: {
      provider: "fixture",
        options: [
          { key: "freeOnly", label: "Free models only", labels: { zh: "仅免费模型" }, default: false, filtersModels: true },
          { key: "fast", label: "Use fast path", default: true },
          { key: "bad key", label: "Discard invalid option" },
        ],
      methods: [
        {
          type: "oauth", label: "Paste code",
          prompts: [{ type: "text", key: "label", message: "Account label" }],
          authorize: async (answers) => ({
            url: "https://example.invalid/authorize", instructions: "Paste CODE",
            method: "code",
            callback: async (code) => {
              if (answers?.slow) await wait(120);
              if (code !== "CODE") return { type: "failed", error: "bad code" };
              return { type: "success", access: "code-access", refresh: "code-refresh", expires: Date.now() + 3600000 };
            },
          }),
        },
        {
          type: "api", label: "API key",
          prompts: [{ type: "text", key: "label", message: "Account label" }],
          authorize: async (inputs) => ({ type: "success", key: inputs.key, label: inputs.label }),
        },
        {
          type: "oauth", label: "Automatic callback",
          authorize: async () => ({
            url: "https://example.invalid/device", instructions: "Approve device",
            method: "auto",
            callback: async (code) => {
              if (code !== undefined) throw new Error("automatic callback received a code");
              return { type: "success", access: "auto-access", refresh: "auto-refresh", expires: Date.now() + 3600000 };
            },
          }),
        },
      ],
      loader: async (getAuth) => {
        const auth = await getAuth();
        return {
          baseURL: "https://example.invalid/v1", apiKey: auth?.key ?? auth?.access,
          headers: { "x-fixture-loader": "yes" },
          fetch: async (url, init) => {
            if (!auth) throw new Error("fixture account is missing");
            if (!init?.signal) throw new Error("fetch must receive an abort signal");
            const location = new URL(typeof url === "string" ? url : url.url);
            if (location.pathname.endsWith("/upload")) {
              const uploaded = Buffer.from(init.body ?? "");
              return new Response(\`\${uploaded.length}:\${uploaded.subarray(0, 8).toString("utf8")}\`, { status: 200 });
            }
            if (location.pathname.endsWith("/relative")) {
              return new Response(\`\${location.origin}\${location.pathname}\${location.search}\`, { status: 200 });
            }
            if (location.pathname.endsWith("/hold")) {
              return new Response(new ReadableStream({
                start(controller) { controller.enqueue(new TextEncoder().encode("first")); },
                cancel() { cancelledBodies++; },
              }), { status: 200, headers: { "content-type": "text/event-stream" } });
            }
            if (location.pathname.endsWith("/stream")) {
              return new Response(new ReadableStream({
                start(controller) {
                  controller.enqueue(new TextEncoder().encode("abcdef"));
                  controller.enqueue(new TextEncoder().encode("ghijkl"));
                  controller.close();
                },
              }), { status: 201, headers: { "content-type": "text/plain", "x-fixture": "stream" } });
            }
            return new Response(JSON.stringify({ key: auth.key ?? auth.access, option: options?.value }), {
              status: 200, headers: { "content-type": "application/json" },
            });
          },
        };
      },
      refresh: async (auth) => {
        refreshes++;
        await wait(60);
        return { access: "refreshed-" + refreshes, refresh: auth.refresh, expires: Date.now() + 3600000 };
      },
      checkin: async (getAuth) => {
        if (!(await getAuth())) throw new Error("fixture account is missing");
        if (input.magpie.account("fixture") === "action-account") {
          return { outcome: "action_required", message: "Finish setup in the vendor portal" };
        }
        return { outcome: "claimed", credit: 5, streak: 3, message: "checked in", until: Date.now() + 86400000 };
      },
      usage: async (getAuth) => {
        if (!(await getAuth())) throw new Error("fixture account is missing");
        return { plan: "Fixture Plan", windows: [{ name: "five_hour", used: 42, resetsAt: "2030-01-01T00:00:00.000Z" }] };
      },
    },
    provider: {
      id: "fixture",
      models: async (_provider, { auth }) => {
        if (!auth) throw new Error("fixture account is missing");
        return {
          ["model-" + (auth.key ?? auth.access)]: { id: "model-" + (auth.key ?? auth.access), name: "Fixture model" },
          ...(input.magpie.option("fixture", "freeOnly")
            ? { "model-free-only": { id: "model-free-only", name: "Free model" } }
            : {}),
          ...(input.magpie.options("fixture").fast
            ? { "model-fast": { id: "model-fast", name: "Fast model" } }
            : {}),
          ["refresh-count-" + refreshes]: { id: "refresh-count-" + refreshes },
          ["cancelled-bodies-" + cancelledBodies]: { id: "cancelled-bodies-" + cancelledBodies },
        };
      },
    },
    tool: {
      echo: {
        description: "Return the supplied text",
        args: {
          type: "object",
          properties: { text: { type: "string" } },
          required: ["text"],
          additionalProperties: false,
        },
        execute: async ({ text }, context) => ({
          text,
          agent: context.agent,
        }),
      },
    },
    search: {
      fixture: {
        name: "Fixture Search",
        keysURL: "https://search.example.invalid/keys",
        keyOptional: false,
        url: true,
        execute: async ({ query, count, key, url }) => [{
          title: query + " (" + count + ")",
          url: url + "/result?q=" + encodeURIComponent(query),
          text: "key:" + key,
        }],
        read: async ({ url, key, base }) => ({
          title: "Read fixture",
          url,
          text: "read:" + key + ":" + base,
        }),
      },
    },
  };
}
`;

class RpcClient {
  constructor(child) {
    this.child = child;
    this.nextId = 1;
    this.pending = new Map();
    this.stderr = "";
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (text) => {
      this.stderr = (this.stderr + text).slice(-8192);
    });
    this.lines = readline.createInterface({ input: child.stdout });
    this.lines.on("line", (line) => {
      let frame;
      try {
        frame = JSON.parse(line);
      } catch {
        this.failAll(new Error(`Invalid host protocol line ${line}`));
        return;
      }
      if (!Number.isSafeInteger(frame.id)) return;
      const request = this.pending.get(frame.id);
      if (!request) return;
      if (frame.event === "head") {
        request.head = frame;
        request.resolveHead(frame);
      } else if (frame.event === "chunk") {
        request.chunks.push(Buffer.from(frame.data, "base64"));
      } else if (Object.hasOwn(frame, "error")) {
        this.pending.delete(frame.id);
        clearTimeout(request.timer);
        const error = new Error(frame.error?.message ?? String(frame.error));
        request.reject(error);
        request.rejectHead(error);
      } else if (Object.hasOwn(frame, "result")) {
        this.pending.delete(frame.id);
        clearTimeout(request.timer);
        request.resolve(frame.result);
      }
    });
    child.on("error", (error) => this.failAll(error));
    child.on("exit", (code, signal) => {
      this.failAll(new Error(`Host exited (${code ?? signal}): ${this.stderr}`));
    });
  }

  failAll(error) {
    for (const request of this.pending.values()) {
      clearTimeout(request.timer);
      request.reject(error);
      request.rejectHead(error);
    }
    this.pending.clear();
  }

  send(frame) {
    this.child.stdin.write(`${JSON.stringify(frame)}\n`);
  }

  request(method, params) {
    const id = this.nextId++;
    const entry = { id, chunks: [], head: undefined };
    entry.result = new Promise((resolve, reject) => {
      entry.resolve = resolve;
      entry.reject = reject;
    });
    entry.headers = new Promise((resolve, reject) => {
      entry.resolveHead = resolve;
      entry.rejectHead = reject;
    });
    // Tests may attach assertions after sending cancellation, so rejection
    // handlers are installed immediately without changing the awaited promise.
    entry.result.catch(() => {});
    entry.headers.catch(() => {});
    entry.timer = setTimeout(() => {
      this.pending.delete(id);
      const error = new Error(`RPC ${method} timed out: ${this.stderr}`);
      entry.reject(error);
      entry.rejectHead(error);
    }, 5000);
    this.pending.set(id, entry);
    this.send({ id, method, params });
    return entry;
  }

  call(method, params = {}) {
    return this.request(method, params).result;
  }

  credit(id, n) {
    this.send({ method: "credit", params: { id, n } });
  }

  async stop() {
    if (this.child.exitCode !== null || this.child.signalCode !== null) return;
    const exited = once(this.child, "exit");
    this.child.stdin.end();
    const kill = setTimeout(() => this.child.kill("SIGKILL"), 1000);
    try {
      await exited;
    } finally {
      clearTimeout(kill);
      this.lines.close();
    }
  }
}

async function fixture(t) {
  const root = await mkdtemp(path.join(os.tmpdir(), "cc-switch-provider-host-"));
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  await mkdir(target);
  await writeFile(path.join(target, "package.json"), JSON.stringify({
    name: "fixture-provider",
    type: "module",
    main: "wrong-main.mjs",
    exports: { "./server": { import: "./server.mjs" } },
    magpie: { hooks: "gateway.mjs", middleware: "middleware.mjs" },
  }));
  await writeFile(path.join(target, "wrong-main.mjs"), 'throw new Error("main must not beat exports ./server")\n');
  await writeFile(path.join(target, "server.mjs"), fixtureSource);
  await writeFile(path.join(target, "gateway.mjs"), `export default {
    onRequest(body, ctx) {
      if (body.model === "reject") ctx.reject(403, "blocked by fixture");
      if (ctx.model === "rewrite-me") return { ...body, model: "rewritten" };
      return undefined;
    }
  }\n`);
  await writeFile(path.join(target, "middleware.mjs"), `export default {
    onRequest(body, ctx) {
      if (body.model === "rewritten") return { ...body, middlewareSeen: ctx.protocol };
      return undefined;
    }
  }\n`);
  const clients = new Set();
  const launch = async () => {
    const client = new RpcClient(spawn(process.execPath, [hostPath], {
      cwd: root,
      stdio: ["pipe", "pipe", "pipe"],
    }));
    clients.add(client);
    const initialized = await client.call("provider.init", {
      target,
      storageDir,
      providerId: "fixture",
      gatewayHooksGranted: true,
      options: { value: "from-options" },
    });
    return { client, initialized };
  };
  t.after(async () => {
    await Promise.all([...clients].map((client) => client.stop()));
    await rm(root, { recursive: true, force: true });
  });
  return { root, storageDir, launch };
}

function modelIds(result) {
  const models = result.models ?? result;
  assert.ok(Array.isArray(models), "models result contains an array");
  return models.map((model) => model.id);
}

async function privateFiles(directory) {
  const files = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const name = path.join(directory, entry.name);
    if (entry.isDirectory()) files.push(...await privateFiles(name));
    else if (entry.isFile()) files.push(name);
  }
  return files;
}

test("loads the package server export and isolates API-key accounts", async (t) => {
  const { launch } = await fixture(t);
  const { client, initialized } = await launch();
  assert.equal(initialized.protocolVersion, 1);
  assert.ok(initialized.providers.some((provider) => provider.id === "fixture"));
  const schema = initialized.providers.find((provider) => provider.id === "fixture");
  assert.equal(schema.methods[1].prompts[0].label, "Account label");
  assert.deepEqual(schema.options, [
    { key: "freeOnly", label: "Free models only", labels: { zh: "仅免费模型" }, default: false, filtersModels: true },
    { key: "fast", label: "Use fast path", default: true },
  ]);
  assert.ok(schema.capabilities.includes("keepAlive"));
  assert.ok(schema.capabilities.includes("checkin"));
  assert.deepEqual(await client.call("plugin.tools.list"), {
    tools: [
      {
        name: "echo",
        description: "Return the supplied text",
        inputSchema: {
          type: "object",
          properties: { text: { type: "string" } },
          required: ["text"],
          additionalProperties: false,
        },
      },
    ],
  });
  assert.deepEqual(
    await client.call("plugin.tools.call", {
      name: "echo",
      arguments: { text: "hello" },
      context: { agent: "claude" },
    }),
    { text: "hello", agent: "claude" },
  );
  const searches = await client.call("plugin.search.list");
  assert.deepEqual(searches, {
    searches: [
      {
        id: "fixture",
        name: "Fixture Search",
        keysURL: "https://search.example.invalid/keys",
        keyOptional: false,
        needURL: true,
        reads: true,
      },
    ],
  });
  assert.deepEqual(
    await client.call("plugin.search.execute", {
      searchId: "fixture",
      query: "test",
      count: 2,
      key: "search-key",
      url: "https://search.example.invalid",
    }),
    {
      pages: [
        {
          title: "test (2)",
          url: "https://search.example.invalid/result?q=test",
          text: "key:search-key",
          age: "",
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.search.read", {
      searchId: "fixture",
      page: "https://page.example.invalid",
      key: "search-key",
      url: "https://search.example.invalid",
    }),
    {
      page: {
        title: "Read fixture",
        url: "https://page.example.invalid",
        text: "read:search-key:https://search.example.invalid",
      },
    },
  );
  const accountA = await client.call("provider.apiKey", { account: "card-A", method: 1, key: "key-A", inputs: { label: "Account A" } });
  assert.equal(accountA.authenticated, true);
  assert.equal(Object.hasOwn(accountA, "accountCredentials"), false);
  await client.call("provider.apiKey", { account: "card-B", method: 1, key: "key-B" });
  assert.ok(modelIds(await client.call("provider.models", { providerId: "card-A" })).includes("model-key-A"));
  const filtered = await client.call("provider.models", {
    provider: "fixture",
    account: "card-A",
    providerOptions: { freeOnly: true, fast: false, ignored: true },
  });
  assert.ok(modelIds(filtered).includes("model-free-only"));
  assert.ok(!modelIds(filtered).includes("model-fast"));
  const unfiltered = await client.call("provider.models", {
    provider: "fixture",
    account: "card-B",
    providerOptions: { freeOnly: false },
  });
  assert.ok(!modelIds(unfiltered).includes("model-free-only"));
  assert.ok(modelIds(unfiltered).includes("model-fast"));
  assert.ok(modelIds(await client.call("provider.models", { account: "card-B" })).includes("model-key-B"));
  const usage = await client.call("provider.usage", { account: "card-A" });
  assert.equal(usage.success, true);
  assert.equal(usage.credentialStatus, "valid");
  assert.equal(usage.planName, "Fixture Plan");
  assert.equal(usage.tiers[0].utilization, 42);
  const checkin = await client.call("provider.checkin", { account: "card-A" });
  assert.equal(checkin.outcome, "claimed");
  assert.equal(checkin.credit, 5);
  await client.call("provider.apiKey", { account: "action-account", method: 1, key: "action-key" });
  const actionRequired = await client.call("provider.checkin", { account: "action-account" });
  assert.equal(actionRequired.outcome, "action_required");
  assert.equal(actionRequired.message, "Finish setup in the vendor portal");
  await client.call("provider.logout", { account: "card-A" });
  await assert.rejects(client.call("provider.models", { account: "card-A" }));
  assert.ok(modelIds(await client.call("provider.models", { account: "card-B" })).includes("model-key-B"));
});

test("runs explicitly granted Magpie gateway onRequest hooks", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  assert.deepEqual(
    await client.call("plugin.gateway.onRequest", {
      body: { model: "rewrite-me", messages: [] },
      context: { model: "rewrite-me", protocol: "claude" },
    }),
    {
      action: "continue",
      body: { model: "rewritten", messages: [], middlewareSeen: "claude" },
    },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.onRequest", {
      body: { model: "reject" },
      context: { model: "reject" },
    }),
    { action: "reject", status: 403, message: "blocked by fixture" },
  );
});

test("supports code and automatic OAuth callbacks and cancels late credentials", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  const code = await client.call("provider.authorize", { account: "code-account", method: 0, inputs: { label: "Code account" } });
  assert.equal(code.method, "code");
  assert.equal(code.url, "https://example.invalid/authorize");
  const codeResult = await client.call("provider.callback", { session: code.session, code: "CODE" });
  assert.equal(codeResult.ok, true);
  assert.equal(codeResult.account, "code-account");
  assert.equal(codeResult.authenticated, true);
  assert.equal(Object.hasOwn(codeResult, "accountCredentials"), false);
  assert.ok(modelIds(await client.call("provider.models", { account: "code-account" })).includes("model-code-access"));
  const automatic = await client.call("provider.authorize", { account: "auto-account", method: 2 });
  assert.equal(automatic.method, "auto");
  const autoResult = await client.call("provider.callback", { session: automatic.session });
  assert.equal(autoResult.authenticated, true);
  assert.equal(Object.hasOwn(autoResult, "accountCredentials"), false);
  assert.ok(modelIds(await client.call("provider.models", { account: "auto-account" })).includes("model-auto-access"));
  const slow = await client.call("provider.authorize", { account: "cancel-account", method: 0, inputs: { slow: true } });
  const completion = client.call("provider.callback", { session: slow.session, code: "CODE" });
  await delay(20);
  await client.call("provider.cancel", { session: slow.session });
  await assert.rejects(completion);
  await delay(150);
  await assert.rejects(client.call("provider.models", { account: "cancel-account" }));
});

test("persists private accounts across restarts and refreshes an account once", async (t) => {
  const { launch, storageDir } = await fixture(t);
  const first = await launch();
  const imported = await first.client.call("provider.import", {
    account: "persisted-account",
    auth: { type: "oauth", access: "old-access", refresh: "refresh-token", expires: Date.now() + 3600000 },
  });
  assert.equal(imported.authenticated, true);
  assert.equal(Object.hasOwn(imported, "accountCredentials"), false);
  await first.client.stop();
  const stored = await privateFiles(storageDir);
  assert.ok(stored.length > 0, "account credentials were stored");
  assert.ok((await Promise.all(stored.map((file) => readFile(file, "utf8")))).some((text) => text.includes("refresh-token")));
  if (process.platform !== "win32") {
    for (const file of stored) assert.equal((await stat(file)).mode & 0o777, 0o600);
  }
  const { client } = await launch();
  assert.ok(modelIds(await client.call("provider.models", { account: "persisted-account" })).includes("model-old-access"));
  const refreshed = await Promise.all([
    client.call("provider.refresh", { account: "persisted-account" }),
    client.call("provider.refresh", { account: "persisted-account" }),
  ]);
  assert.ok(refreshed.every((result) => result.authenticated === true));
  assert.ok(refreshed.every((result) => !Object.hasOwn(result, "accountCredentials")));
  const models = modelIds(await client.call("provider.models", { account: "persisted-account" }));
  assert.ok(models.includes("model-refreshed-1"));
  assert.ok(models.includes("refresh-count-1"));
  const notDue = await client.call("provider.keepAlive", { account: "persisted-account" });
  assert.equal(notDue.due, false);
  await client.call("provider.import", {
    account: "expiring-account",
    auth: { type: "oauth", access: "expiring-access", refresh: "expiring-refresh", expires: Date.now() - 1000 },
  });
  const renewed = await client.call("provider.keepAlive", { account: "expiring-account" });
  assert.deepEqual(renewed, { due: true, renewed: true, waiting: false, gone: false, error: "" });
  assert.ok(modelIds(await client.call("provider.models", { account: "expiring-account" })).includes("model-refreshed-2"));
});

test("streams the loader fetch with zero initial credit and isolates abort by request id", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", { account: "stream-account", method: 1, key: "stream-key" });
  const stream = client.request("provider.fetch", {
    account: "stream-account", url: "https://example.invalid/v1/stream", method: "POST", headers: {}, body: "{}",
  });
  const head = await stream.headers;
  assert.equal(head.status, 201);
  assert.equal(head.headers["x-fixture"], "stream");
  await delay(30);
  assert.equal(stream.chunks.length, 0, "no payload is sent without credit");
  client.credit(stream.id, 4);
  await waitFor(() => Buffer.concat(stream.chunks).length >= 4, "first credit was consumed");
  assert.equal(Buffer.concat(stream.chunks).toString(), "abcd");
  client.credit(stream.id, 64);
  await stream.result;
  assert.equal(Buffer.concat(stream.chunks).toString(), "abcdefghijkl");
  const hold = client.request("provider.fetch", {
    account: "stream-account", url: "https://example.invalid/v1/hold", method: "GET", headers: {},
  });
  await hold.headers;
  client.credit(hold.id, 32);
  await waitFor(() => Buffer.concat(hold.chunks).length >= 5, "holding stream produced its first chunk");
  assert.equal(Buffer.concat(hold.chunks).toString(), "first");
  const unaffected = client.call("provider.models", { account: "stream-account" });
  client.send({ method: "abort", params: { id: hold.id } });
  await assert.rejects(hold.result);
  assert.ok(modelIds(await unaffected).includes("model-stream-key"));
  await delay(20);
  assert.ok(modelIds(await client.call("provider.models", { account: "stream-account" })).includes("cancelled-bodies-1"));
});

test("uploads large request bodies in bounded frames before plugin fetch", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", { account: "upload-account", method: 1, key: "upload-key" });
  const body = Buffer.alloc(150 * 1024, "a");
  const id = client.nextId;
  const request = client.request("provider.fetch", {
    account: "upload-account",
    url: "https://example.invalid/v1/upload",
    method: "POST",
    headers: {},
    bodyStream: { id },
  });
  for (let offset = 0; offset < body.length; offset += 64 * 1024) {
    const chunk = body.subarray(offset, offset + 64 * 1024);
    client.send({ method: "body", params: { id, data: chunk.toString("base64") } });
  }
  client.send({ method: "bodyEnd", params: { id } });
  const head = await request.headers;
  assert.equal(head.status, 200);
  client.credit(id, 1024);
  await request.result;
  assert.equal(Buffer.concat(request.chunks).toString(), `${body.length}:aaaaaaaa`);
});

test("resolves relative Provider routes against loader baseURL with manifest fallback", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", { account: "base-account", method: 1, key: "base-key" });
  const request = client.request("provider.fetch", {
    provider: "fixture",
    account: "base-account",
    defaultBaseURL: "https://manifest.example.invalid/manifest/v2",
    url: "/relative?source=loader",
    method: "GET",
    headers: {},
  });
  const head = await request.headers;
  assert.equal(head.status, 200);
  client.credit(request.id, 1024);
  await request.result;
  assert.equal(
    Buffer.concat(request.chunks).toString(),
    "https://example.invalid/v1/relative?source=loader",
    "loader baseURL overrides manifest fallback and its path prefix is preserved",
  );
});
