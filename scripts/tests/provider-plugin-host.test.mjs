import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import {
  mkdtemp,
  mkdir,
  readFile,
  readdir,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { loadPiProviderPackage } from "../../src-tauri/src/proxy/magpie_pi_provider.mjs";

// These fixtures execute only when CI invokes node --test. They install no
// packages and contact no network service. Each test loads an actual temporary
// OpenCode v1 package through the public JSON-lines protocol.
const hostPath = fileURLToPath(
  new URL(
    "../../src-tauri/src/proxy/provider_plugin_host.mjs",
    import.meta.url,
  ),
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
            if (location.pathname.endsWith("/effort")) {
              return new Response(input.magpie.effort("fixture"), { status: 200 });
            }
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
        return {
          plan: "Fixture Plan",
          windows: [{ name: "five_hour", used: 42, resetsAt: "2030-01-01T00:00:00.000Z" }],
          actions: [
            { id: "claim", label: "Claim reward", confirm: "Claim now?" },
            { id: "claim", label: "Duplicate", confirm: "ignored" },
            { id: "bad id", label: "Invalid" },
            { id: "extra", label: "Too many" },
          ],
        };
      },
      action: async (getAuth, _provider, { id }) => {
        if (!(await getAuth())) throw new Error("fixture account is missing");
        return { message: "Action " + id, url: "https://example.invalid/action" };
      },
    },
    config: (config) => {
      config.provider.fixture = {
        ...(config.provider.fixture ?? {}),
        searches: input.magpie.chatSearches === true,
      };
    },
    provider: {
      id: "fixture",
      models: async (provider, { auth }) => {
        if (!auth) throw new Error("fixture account is missing");
        const modelId = "model-" + (auth.key ?? auth.access);
        input.magpie.load(
          "fixture",
          { [modelId.toUpperCase()]: 25 },
          { account: input.magpie.account("fixture") },
        );
        input.magpie.tag("fixture", {
          [modelId.toUpperCase()]: input.magpie.option("fixture", "freeOnly")
            ? null
            : "load test",
        });
        input.magpie.usage("fixture", {
          kind: "model_refresh",
          model: modelId,
          input: 2,
          output: 1,
          cacheRead: 3,
          cacheWrite: 4,
          status: 200,
          ms: 16,
          error: "vendor rejected the usage-key request",
        });
        return {
          [modelId]: {
            id: modelId,
            name: "Fixture model",
            tag: "listed",
            magpieSearchCards: input.magpie.searchCards === true,
            magpieChatSearches: provider.searches === true,
          },
          [modelId + "@128k"]: {
            id: modelId + "@128k",
            name: "Fixture sized model",
            tag: "listed size",
          },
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
          skills: context.skills?.map((skill) => skill.name) ?? null,
          ...(context.skills?.length
            ? { skillText: await context.readSkill(context.skills[0].name) }
            : {}),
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
      signed: {
        name: "Signed Search",
        auth: "fixture",
        execute: async ({ query }, context) => {
          const auth = await context.getAuth();
          return [{ title: "Signed result", url: "https://search.example.invalid/signed", text: query + ":" + (auth.key ?? auth.access) }];
        },
        read: async ({ url }, context) => {
          const auth = await context.getAuth();
          return { url, text: "signed-read:" + (auth.key ?? auth.access) };
        },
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
      this.failAll(
        new Error(`Host exited (${code ?? signal}): ${this.stderr}`),
      );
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

async function fixture(
  t,
  permissions = [],
  risk = "Upstream may restrict accounts used through this service.",
) {
  const root = await mkdtemp(
    path.join(os.tmpdir(), "cc-switch-provider-host-"),
  );
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  await mkdir(target);
  await writeFile(
    path.join(target, "package.json"),
    JSON.stringify({
      name: "fixture-provider",
      type: "module",
      main: "wrong-main.mjs",
      exports: { "./server": { import: "./server.mjs" } },
      magpie: {
        permissions,
        providers: {
          fixture: {
            risk,
          },
        },
        hooks: "gateway.mjs",
        middleware: "middleware.mjs",
      },
    }),
  );
  await writeFile(
    path.join(target, "wrong-main.mjs"),
    'throw new Error("main must not beat exports ./server")\n',
  );
  await writeFile(path.join(target, "server.mjs"), fixtureSource);
  await writeFile(
    path.join(target, "gateway.mjs"),
    `export default {
    events: ["message"],
    onRequest(body, ctx) {
      ctx.state.called = "gateway-onRequest";
      if (body.model === "reject") ctx.reject(403, "blocked by fixture");
      if (ctx.model === "rewrite-me") return { ...body, gatewaySeen: true };
      return undefined;
    },
    onProvider(body, ctx) {
      return {
        ...body,
        providerHookSeen: ctx.provider,
        accountHookSeen: ctx.account?.ref,
      };
    },
    onAccount(account) {
      return account?.skipMe ? { skip: true } : undefined;
    },
    onEvent(event, ctx) {
      return {
        ...event,
        gatewayEvent: ctx.event,
        accountHookSeen: ctx.account?.ref,
      };
    },
    onResponse(reply, ctx) {
      return {
        ...reply,
        responseHookSeen: ctx.success,
        stateSeen: ctx.state.called,
        accountHookSeen: ctx.account?.ref,
      };
    },
    onSignIn(event) {
      return { ...event, signInHookSeen: true };
    },
    strategies: {
      reverse(_pool, seats) {
        return seats.map((_seat, index) => seats.length - index - 1);
      },
      invalid(_pool, seats) {
        return seats.map(() => 0);
      },
    },
    onUsage(row, options) {
      if (
        !row?.status ||
        options?.value !== "from-options" ||
        options?.magpiePageOptions !== undefined
      ) {
        throw new Error("sanitized usage row or module options missing");
      }
    }
  }\n`,
  );
  await writeFile(
    path.join(target, "middleware.mjs"),
    `export default {
    onEvent(event, ctx) {
      return { ...event, middlewareEvent: ctx.event };
    },
    onRequest(body, ctx) {
      if (body.gatewaySeen) return { ...body, middlewareSeen: ctx.protocol };
      return undefined;
    }
  }\n`,
  );
  const clients = new Set();
  const launch = async () => {
    const client = new RpcClient(
      spawn(process.execPath, [hostPath], {
        cwd: root,
        stdio: ["pipe", "pipe", "pipe"],
      }),
    );
    clients.add(client);
    const initialized = await client.call("provider.init", {
      target,
      storageDir,
      providerId: "fixture",
      pluginId: "fixture-provider",
      gatewayHooksGranted: true,
      options: { value: "from-options" },
      pluginSettings: {
        magpiePageOptions: { value: "from-options" },
      },
    });
    return { client, initialized };
  };
  t.after(async () => {
    await Promise.all([...clients].map((client) => client.stop()));
    await rm(root, { recursive: true, force: true });
  });
  return { root, storageDir, launch };
}

async function piOAuthFixture(t) {
  const root = await mkdtemp(
    path.join(os.tmpdir(), "cc-switch-pi-oauth-host-"),
  );
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  await mkdir(target);
  await writeFile(
    path.join(target, "package.json"),
    JSON.stringify({ type: "module", pi: { extensions: "./extension.mjs" } }),
  );
  await writeFile(
    path.join(target, "extension.mjs"),
    `export default (pi) => pi.registerProvider("pi-oauth", {
      name: "Pi OAuth fixture",
      baseUrl: "https://pi.example.invalid/v1",
      api: "anthropic-messages",
      models: [{ id: "pi-oauth-model", name: "Pi OAuth model", input: ["text"], maxTokens: 1000 }],
      oauth: {
        name: "Pi login",
        async login(interaction) {
          const region = await interaction.onSelect({
            message: "Region?",
            options: [{ id: "north", label: "North" }, { id: "south", label: "South" }],
          });
          interaction.onAuth({ url: "https://pi.example.invalid/authorize", instructions: "Approve" });
          const account = await interaction.onPrompt({ message: "Account?", placeholder: "team" });
          const code = await interaction.onPrompt({ message: "Code?" });
          if (code !== "valid-code") throw new Error("invalid code");
          return { access: "access-" + account, refresh: "refresh-" + region, expires: Date.now() + 3600000 };
        },
        async refreshToken(credential) {
          return { ...credential, access: "renewed-" + credential.access, expires: Date.now() + 3600000 };
        },
        getApiKey: (credential) => credential.access,
      },
      streamSimple: async function* (_model, _context, options) {
        yield { type: "done", reason: "stop", message: {
          content: [{ type: "text", text: options.apiKey }],
          usage: { input: 1, output: 1 },
        } };
      },
    });`,
  );
  const clients = new Set();
  const launch = async () => {
    const client = new RpcClient(
      spawn(process.execPath, [hostPath], {
        cwd: root,
        stdio: ["pipe", "pipe", "pipe"],
      }),
    );
    clients.add(client);
    const initialized = await client.call("provider.init", {
      target,
      storageDir,
      providerId: "pi-oauth",
    });
    return { client, initialized };
  };
  t.after(async () => {
    await Promise.all([...clients].map((client) => client.stop()));
    await rm(root, { recursive: true, force: true });
  });
  return { launch };
}

async function reportedCallsFixture(t) {
  const root = await mkdtemp(
    path.join(os.tmpdir(), "cc-switch-reported-calls-"),
  );
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  const callTime = Date.now() - 60 * 60 * 1000;
  await mkdir(target);
  await writeFile(
    path.join(target, "package.json"),
    JSON.stringify({ type: "module", main: "index.mjs" }),
  );
  await writeFile(
    path.join(target, "index.mjs"),
    `export function server() {
      return { auth: {
        provider: "reported",
        methods: [{ type: "api", label: "API key" }],
        calls: async (getAuth, _provider, { since }) => {
          if (!(await getAuth())) throw new Error("account is missing");
          if (since > ${callTime}) return { calls: [] };
          return { calls: [
            { rid: "vendor-1", t: ${callTime}, model: "reported-model", in: 4, out: 2, cache_read: 1, cache_write: 0, cost: 0.02, session: "session-1" },
            { rid: "vendor-2", t: ${callTime + 1}, model: "reported-model", in: 6, out: 3, cache_read: 0, cache_write: 2, cost: null, session: "session-2" },
          ] };
        },
      }};
    }`,
  );
  const clients = new Set();
  const launch = async () => {
    const client = new RpcClient(
      spawn(process.execPath, [hostPath], {
        cwd: root,
        stdio: ["pipe", "pipe", "pipe"],
      }),
    );
    clients.add(client);
    const initialized = await client.call("provider.init", {
      target,
      storageDir,
      providerId: "reported",
      pluginId: "reported-fixture",
    });
    return { client, initialized };
  };
  t.after(async () => {
    await Promise.all([...clients].map((client) => client.stop()));
    await rm(root, { recursive: true, force: true });
  });
  return { launch, storageDir };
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
    if (entry.isDirectory()) files.push(...(await privateFiles(name)));
    else if (entry.isFile()) files.push(name);
  }
  return files;
}

test("loads the package server export and isolates API-key accounts", async (t) => {
  const { launch } = await fixture(t);
  const { client, initialized } = await launch();
  assert.equal(initialized.protocolVersion, 1);
  assert.ok(
    initialized.providers.some((provider) => provider.id === "fixture"),
  );
  const schema = initialized.providers.find(
    (provider) => provider.id === "fixture",
  );
  assert.deepEqual(schema.risk, {
    atRisk: true,
    note: "Upstream may restrict accounts used through this service.",
  });
  assert.equal(schema.methods[1].prompts[0].label, "Account label");
  assert.deepEqual(schema.options, [
    {
      key: "freeOnly",
      label: "Free models only",
      labels: { zh: "仅免费模型" },
      default: false,
      filtersModels: true,
    },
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
      skills: [{ name: "forged", file: "/tmp/forged/SKILL.md" }],
    }),
    { text: "hello", agent: "claude", skills: null },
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
      {
        id: "signed",
        name: "Signed Search",
        keyOptional: false,
        needURL: false,
        reads: true,
        auth: "fixture",
        accounts: [],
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
  const accountA = await client.call("provider.apiKey", {
    account: "card-A",
    method: 1,
    key: "key-A",
    inputs: { label: "Account A" },
  });
  assert.equal(accountA.authenticated, true);
  assert.equal(Object.hasOwn(accountA, "accountCredentials"), false);
  await client.call("provider.apiKey", {
    account: "card-B",
    method: 1,
    key: "key-B",
  });
  assert.deepEqual(await client.call("plugin.search.list"), {
    searches: [
      {
        id: "fixture",
        name: "Fixture Search",
        keysURL: "https://search.example.invalid/keys",
        keyOptional: false,
        needURL: true,
        reads: true,
      },
      {
        id: "signed",
        name: "Signed Search",
        keyOptional: false,
        needURL: false,
        reads: true,
        auth: "fixture",
        accounts: ["card-A", "card-B"],
      },
    ],
  });
  assert.deepEqual(
    await client.call("plugin.search.execute", {
      searchId: "signed",
      provider: "fixture",
      account: "card-A",
      query: "private",
    }),
    {
      pages: [
        {
          title: "Signed result",
          url: "https://search.example.invalid/signed",
          text: "private:key-A",
          age: "",
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.search.read", {
      searchId: "signed",
      provider: "fixture",
      account: "card-A",
      page: "https://page.example.invalid/signed",
    }),
    {
      page: {
        title: "",
        url: "https://page.example.invalid/signed",
        text: "signed-read:key-A",
      },
    },
  );
  await assert.rejects(
    client.call("plugin.search.execute", {
      searchId: "signed",
      provider: "fixture",
      account: "card-missing",
      query: "private",
    }),
    /not signed in|signed out|credentials/,
  );
  assert.deepEqual(
    await client.call("plugin.search.execute", {
      searchId: "signed",
      provider: "fixture",
      account: "card-B",
      query: "private",
    }),
    {
      pages: [
        {
          title: "Signed result",
          url: "https://search.example.invalid/signed",
          text: "private:key-B",
          age: "",
        },
      ],
    },
  );
  assert.ok(
    modelIds(
      await client.call("provider.models", { providerId: "card-A" }),
    ).includes("model-key-A"),
  );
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
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "card-B" }),
    ).includes("model-key-B"),
  );
  const usage = await client.call("provider.usage", { account: "card-A" });
  assert.equal(usage.success, true);
  assert.deepEqual(usage.actions, [
    { id: "claim", label: "Claim reward", confirm: "Claim now?" },
    { id: "extra", label: "Too many" },
  ]);
  assert.deepEqual(
    await client.call("provider.action", {
      provider: "fixture",
      account: "card-A",
      id: "claim",
    }),
    { message: "Action claim", url: "https://example.invalid/action" },
  );
  await assert.rejects(
    client.call("provider.action", {
      provider: "fixture",
      account: "card-A",
      id: "other",
    }),
  );
  assert.equal(usage.credentialStatus, "valid");
  assert.equal(usage.planName, "Fixture Plan");
  assert.equal(usage.tiers[0].utilization, 42);
  const checkin = await client.call("provider.checkin", { account: "card-A" });
  assert.equal(checkin.outcome, "claimed");
  assert.equal(checkin.credit, 5);
  await client.call("provider.apiKey", {
    account: "action-account",
    method: 1,
    key: "action-key",
  });
  const actionRequired = await client.call("provider.checkin", {
    account: "action-account",
  });
  assert.equal(actionRequired.outcome, "action_required");
  assert.equal(actionRequired.message, "Finish setup in the vendor portal");
  await client.call("provider.logout", { account: "card-A" });
  await assert.rejects(client.call("provider.models", { account: "card-A" }));
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "card-B" }),
    ).includes("model-key-B"),
  );
});

test("provides Magpie's default account-risk message for a true declaration", async (t) => {
  const { launch } = await fixture(t, [], true);
  const { initialized } = await launch();
  assert.deepEqual(
    initialized.providers.find((provider) => provider.id === "fixture")?.risk,
    { atRisk: true },
  );
});

test("normalizes Magpie Provider risk notes and falls back for unsafe control text", async (t) => {
  const longNote = "界".repeat(301);
  const { launch } = await fixture(t, [], longNote);
  const { initialized } = await launch();
  const note = initialized.providers.find(
    (provider) => provider.id === "fixture",
  )?.risk?.note;
  assert.equal(Array.from(note ?? "").length, 300);
  assert.equal(note?.endsWith("…"), true);

  const unsafe = await fixture(t, [], "vendor\u202Emay ban accounts");
  const unsafeInitialized = await unsafe.launch();
  assert.deepEqual(
    unsafeInitialized.initialized.providers.find(
      (provider) => provider.id === "fixture",
    )?.risk,
    { atRisk: true },
  );
});

test("gives Library skill metadata and named SKILL.md reads only to opted-in tools", async (t) => {
  const { root, launch } = await fixture(t, ["skills:read"]);
  const { client } = await launch();
  const skillPath = path.join(root, "skills", "safe", "SKILL.md");
  await mkdir(path.dirname(skillPath), { recursive: true });
  await writeFile(
    skillPath,
    "---\nname: safe-skill\ndescription: Safe\n---\nOnly this text",
  );

  const listed = await client.call("plugin.tools.list");
  assert.equal(listed.tools[0].readsSkills, true);
  const result = await client.call("plugin.tools.call", {
    name: "echo",
    arguments: { text: "hello" },
    skillsRoot: path.join(root, "skills"),
    skills: [
      {
        name: "safe-skill",
        description: "Safe skill",
        source: "fixture",
        manual: false,
        file: skillPath,
      },
    ],
  });
  assert.deepEqual(result, {
    text: "hello",
    agent: "",
    skills: ["safe-skill"],
    skillText: "---\nname: safe-skill\ndescription: Safe\n---\nOnly this text",
  });
  const outside = path.join(root, "outside.md");
  await writeFile(outside, "must stay unread");
  await assert.rejects(
    client.call("plugin.tools.call", {
      name: "echo",
      arguments: { text: "escape" },
      skillsRoot: path.join(root, "skills"),
      skills: [{ name: "outside", file: outside }],
    }),
    /outside the Library skills directory/,
  );
});

test("loads the supported static API-key subset of Magpie Pi Providers", async (t) => {
  const root = await mkdtemp(
    path.join(os.tmpdir(), "cc-switch-pi-provider-host-"),
  );
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  const clients = new Set();
  await mkdir(path.join(target, "extensions"), { recursive: true });
  await writeFile(
    path.join(target, "package.json"),
    JSON.stringify({
      name: "fixture-pi-package",
      type: "module",
      keywords: ["pi-package"],
      pi: { extensions: ["./extensions"] },
    }),
  );
  await writeFile(
    path.join(target, "extensions", "provider.mjs"),
    `export default (pi) => pi.registerProvider("pi-fixture", {
      name: "Pi fixture",
      apiKey: "PI_KEY",
      models: [{ id: "pi-model", name: "Pi Model", contextWindow: 2048, maxTokens: 256 }],
      refreshModels: async (context) => [{
        id: "pi-" + (context.credential?.key ?? "anonymous"),
        name: "Pi dynamic model",
        contextWindow: 4096,
        maxTokens: 512,
      }],
      async streamSimple(model, context, options) {
        return (async function* () {
          yield {
            type: "start",
            partial: { usage: { input: 2, output: 0 } },
          };
          yield {
            type: "text_delta",
            contentIndex: 0,
            delta: JSON.stringify({ model: model.id, api: model.api, provider: model.provider, apiKey: options.apiKey, effort: options.headers?.["x-magpie-effort"] ?? "", user: context.messages[0].content[0].text }),
          };
          yield { type: "text_end", contentIndex: 0 };
          yield {
            type: "done",
            reason: "stop",
            message: {
              content: [{ type: "text", text: JSON.stringify({ model: model.id, api: model.api, provider: model.provider, apiKey: options.apiKey, effort: options.headers?.["x-magpie-effort"] ?? "", user: context.messages[0].content[0].text }) }],
              usage: { input: 2, output: 3 },
            },
          };
        })();
      },
    });`,
  );
  const client = new RpcClient(
    spawn(process.execPath, [hostPath], {
      cwd: root,
      stdio: ["pipe", "pipe", "pipe"],
    }),
  );
  clients.add(client);
  t.after(async () => {
    await Promise.all([...clients].map((entry) => entry.stop()));
    await rm(root, { recursive: true, force: true });
  });

  const initialized = await client.call("provider.init", {
    target,
    storageDir,
    pluginId: "pi-fixture-package",
  });
  const provider = initialized.providers.find(
    (entry) => entry.id === "pi-fixture",
  );
  assert.ok(provider, "Pi extension Provider is discovered");
  assert.deepEqual(provider.capabilities, [
    "login",
    "models",
    "transport",
    "calls",
  ]);
  assert.deepEqual(
    modelIds(await client.call("provider.models", { provider: "pi-fixture" })),
    ["pi-PI_KEY"],
  );
  await client.call("provider.apiKey", {
    provider: "pi-fixture",
    account: "pi-card",
    method: 0,
    key: "pi-secret-key",
  });
  const accountModels = await client.call("provider.models", {
    provider: "pi-fixture",
    account: "pi-card",
    force: true,
    allowNetwork: true,
  });
  assert.deepEqual(modelIds(accountModels), ["pi-pi-secret-key"]);

  const request = client.request("provider.fetch", {
    provider: "pi-fixture",
    account: "pi-card",
    magpieEffort: "high",
    model: "pi-pi-secret-key",
    npm: "@ai-sdk/anthropic",
    url: "http://cc-switch-pi.invalid/v1/messages",
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      model: "pi-pi-secret-key",
      stream: false,
      messages: [{ role: "user", content: "hi from Claude" }],
    }),
  });
  const head = await request.headers;
  client.credit(request.id, 2048);
  await request.result;
  const decoded = JSON.parse(Buffer.concat(request.chunks).toString("utf8"));
  assert.equal(head.status, 200);
  assert.deepEqual(decoded.content, [
    {
      type: "text",
      text: JSON.stringify({
        model: "pi-pi-secret-key",
        api: "anthropic-messages",
        provider: "pi-fixture",
        apiKey: "pi-secret-key",
        effort: "high",
        user: "hi from Claude",
      }),
    },
  ]);
  const streaming = client.request("provider.fetch", {
    provider: "pi-fixture",
    account: "pi-card",
    model: "pi-pi-secret-key",
    npm: "@ai-sdk/anthropic",
    url: "http://cc-switch-pi.invalid/v1/messages",
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      model: "pi-pi-secret-key",
      stream: true,
      messages: [{ role: "user", content: "stream from Claude" }],
    }),
  });
  const streamingHead = await streaming.headers;
  assert.match(streamingHead.headers["content-type"], /text\/event-stream/);
  client.credit(streaming.id, 4096);
  await streaming.result;
  const streamText = Buffer.concat(streaming.chunks).toString("utf8");
  assert.match(streamText, /event: message_start/);
  assert.match(streamText, /event: content_block_delta/);
  assert.match(streamText, /event: message_stop/);
});

test("publishes Pi Providers registered after account authorization", async (t) => {
  const root = await mkdtemp(
    path.join(os.tmpdir(), "cc-switch-pi-dynamic-host-"),
  );
  const target = path.join(root, "package");
  const storageDir = path.join(root, "private");
  await mkdir(target);
  await writeFile(
    path.join(target, "package.json"),
    JSON.stringify({ type: "module", pi: { extensions: "./extension.mjs" } }),
  );
  await writeFile(
    path.join(target, "extension.mjs"),
    `export default (pi) => {
      pi.registerProvider("pi-static", {
        name: "Static Provider",
        apiKey: "CONFIGURED",
        models: [{ id: "static-model", api: "anthropic-messages" }],
        streamSimple: async function* () {},
      });
      pi.on("session_start", async (event, ctx) => {
        if (event.reason !== "new") return;
        const key = await ctx.modelRegistry.getApiKeyForProvider("pi-static");
        if (!key) throw new Error("session_start did not receive the private account");
        ctx.modelRegistry.registerProvider("pi-plan-" + key, {
          name: "Plan Provider",
          apiKey: key,
          models: [{ id: "account-plan", api: "anthropic-messages" }],
          streamSimple: async function* () {},
        });
      });
    };`,
  );
  const client = new RpcClient(
    spawn(process.execPath, [hostPath], {
      cwd: root,
      stdio: ["pipe", "pipe", "pipe"],
    }),
  );
  t.after(async () => {
    await client.stop();
    await rm(root, { recursive: true, force: true });
  });
  const initialized = await client.call("provider.init", {
    target,
    storageDir,
    pluginId: "pi-dynamic-fixture",
  });
  assert.deepEqual(
    initialized.providers.map((provider) => provider.id),
    ["pi-static"],
  );
  await client.call("provider.apiKey", {
    provider: "pi-static",
    account: "pi-card",
    method: 0,
    key: "account-key",
  });
  const afterSignIn = await client.call("provider.providers");
  assert.deepEqual(
    afterSignIn.providers.map((provider) => provider.id),
    ["pi-static", "pi-plan-account-key"],
    client.stderr,
  );
  assert.deepEqual(
    modelIds(
      await client.call("provider.models", {
        provider: "pi-plan-account-key",
        account: "pi-card",
      }),
    ),
    ["account-plan"],
  );
});

test("runs explicitly granted Magpie gateway onRequest hooks", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  const rewritten = await client.call("plugin.gateway.onRequest", {
    body: { model: "rewrite-me", messages: [] },
    context: { model: "rewrite-me", protocol: "claude" },
  });
  assert.equal(rewritten.action, "continue");
  assert.equal(typeof rewritten.requestId, "string");
  assert.deepEqual(rewritten.body, {
    model: "rewrite-me",
    gatewaySeen: true,
    messages: [],
    middlewareSeen: "claude",
  });
  await client.call("plugin.gateway.finish", {
    requestId: rewritten.requestId,
  });
  assert.deepEqual(
    await client.call("plugin.gateway.onRequest", {
      body: { model: "reject" },
      context: { model: "reject" },
    }),
    { action: "reject", status: 403, message: "blocked by fixture" },
  );
  const started = await client.call("plugin.gateway.onRequest", {
    body: { model: "ordinary", messages: [] },
    context: { model: "ordinary", protocol: "claude" },
  });
  assert.equal(typeof started.requestId, "string");
  await client.call("plugin.gateway.onAccount", {
    requestId: started.requestId,
    payload: { ref: "opaque-selected-account" },
    context: { protocol: "claude", account: "claude" },
  });
  assert.deepEqual(
    await client.call("plugin.gateway.onProvider", {
      requestId: started.requestId,
      payload: { model: "ordinary" },
      context: { provider: { id: "upstream" } },
    }),
    {
      results: [
        {
          defined: true,
          value: {
            model: "ordinary",
            providerHookSeen: { id: "upstream" },
            accountHookSeen: "opaque-selected-account",
          },
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.onResponse", {
      requestId: started.requestId,
      payload: { ok: true },
      context: { success: true },
    }),
    {
      results: [
        {
          kind: "gateway",
          defined: true,
          value: {
            ok: true,
            responseHookSeen: true,
            stateSeen: "gateway-onRequest",
            accountHookSeen: "opaque-selected-account",
          },
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.onAccount", {
      payload: { skipMe: true },
      context: { provider: "upstream" },
    }),
    { results: [{ defined: true, value: { skip: true } }] },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.onEvent", {
      requestId: started.requestId,
      payload: { message: "hello" },
      context: { event: "message" },
    }),
    {
      results: [
        {
          defined: true,
          value: {
            message: "hello",
            gatewayEvent: "message",
            accountHookSeen: "opaque-selected-account",
          },
        },
        {
          defined: true,
          value: { message: "hello", middlewareEvent: "message" },
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.onSignIn", {
      event: {
        provider: "fixture",
        providerName: "Fixture",
        account: "card-A",
        state: "signed-out",
      },
    }),
    {
      results: [
        {
          defined: true,
          value: {
            provider: "fixture",
            providerName: "Fixture",
            account: "card-A",
            state: "signed-out",
            signInHookSeen: true,
          },
        },
      ],
    },
  );
  assert.deepEqual(
    await client.call("plugin.gateway.finish", {
      requestId: started.requestId,
    }),
    { closed: true },
  );
  assert.deepEqual(await client.call("plugin.gateway.strategies.list"), {
    strategies: [
      { pluginId: "fixture-provider", name: "fixture-provider/reverse" },
      { pluginId: "fixture-provider", name: "fixture-provider/invalid" },
    ],
  });
  assert.deepEqual(
    await client.call("plugin.gateway.strategy.order", {
      name: "fixture-provider/reverse",
      pool: "claude",
      seats: [{ key: "a" }, { key: "b" }, { key: "c" }],
    }),
    { order: [2, 1, 0] },
  );
  await assert.rejects(
    client.call("plugin.gateway.strategy.order", {
      name: "fixture-provider/invalid",
      pool: "claude",
      seats: [{ key: "a" }, { key: "b" }],
    }),
    /duplicate seat index/,
  );
  assert.deepEqual(
    await client.call("plugin.gateway.usage", {
      row: { status: 200, model: "safe" },
    }),
    { results: [{ delivered: true }] },
  );
});

test("exposes the account-scoped Magpie Agent effort hint to OpenCode hooks", async (t) => {
  const { root, launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    provider: "fixture",
    account: "effort-card",
    method: 1,
    key: "effort-key",
  });
  const response = await client.request("provider.fetch", {
    provider: "fixture",
    account: "effort-card",
    magpieEffort: "xhigh",
    url: "https://example.invalid/v1/effort",
    method: "POST",
    body: JSON.stringify({ model: "model", stream: false }),
  });
  const head = await response.headers;
  client.credit(response.id, 1024);
  await response.result;
  assert.equal(head.status, 200);
  assert.equal(Buffer.concat(response.chunks).toString(), "xhigh");
});

test("exposes scoped Agent effort without forwarding the private hint", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    provider: "fixture",
    account: "effort-card",
    method: 1,
    key: "effort-key",
  });
  const response = client.request("provider.fetch", {
    provider: "fixture",
    account: "effort-card",
    magpieEffort: "xhigh",
    url: "https://example.invalid/v1/effort",
    method: "GET",
  });
  const head = await response.headers;
  client.credit(response.id, 1024);
  await response.result;
  assert.equal(head.status, 200);
  assert.equal(Buffer.concat(response.chunks).toString(), "xhigh");
});

test("supports code and automatic OAuth callbacks and cancels late credentials", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  const code = await client.call("provider.authorize", {
    account: "code-account",
    method: 0,
    inputs: { label: "Code account" },
  });
  assert.equal(code.method, "code");
  assert.equal(code.url, "https://example.invalid/authorize");
  const codeResult = await client.call("provider.callback", {
    session: code.session,
    code: "CODE",
  });
  assert.equal(codeResult.ok, true);
  assert.equal(codeResult.account, "code-account");
  assert.equal(codeResult.authenticated, true);
  assert.equal(Object.hasOwn(codeResult, "accountCredentials"), false);
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "code-account" }),
    ).includes("model-code-access"),
  );
  const automatic = await client.call("provider.authorize", {
    account: "auto-account",
    method: 2,
  });
  assert.equal(automatic.method, "auto");
  const autoResult = await client.call("provider.callback", {
    session: automatic.session,
  });
  assert.equal(autoResult.authenticated, true);
  assert.equal(Object.hasOwn(autoResult, "accountCredentials"), false);
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "auto-account" }),
    ).includes("model-auto-access"),
  );
  const slow = await client.call("provider.authorize", {
    account: "cancel-account",
    method: 0,
    inputs: { slow: true },
  });
  const completion = client.call("provider.callback", {
    session: slow.session,
    code: "CODE",
  });
  await delay(20);
  await client.call("provider.cancel", { session: slow.session });
  await assert.rejects(completion);
  await delay(150);
  await assert.rejects(
    client.call("provider.models", { account: "cancel-account" }),
  );
});

test("persists private accounts across restarts and refreshes an account once", async (t) => {
  const { launch, storageDir } = await fixture(t);
  const first = await launch();
  const imported = await first.client.call("provider.import", {
    account: "persisted-account",
    auth: {
      type: "oauth",
      access: "old-access",
      refresh: "refresh-token",
      expires: Date.now() + 3600000,
    },
  });
  assert.equal(imported.authenticated, true);
  assert.equal(Object.hasOwn(imported, "accountCredentials"), false);
  await first.client.stop();
  const stored = await privateFiles(storageDir);
  assert.ok(stored.length > 0, "account credentials were stored");
  assert.ok(
    (await Promise.all(stored.map((file) => readFile(file, "utf8")))).some(
      (text) => text.includes("refresh-token"),
    ),
  );
  if (process.platform !== "win32") {
    for (const file of stored)
      assert.equal((await stat(file)).mode & 0o777, 0o600);
  }
  const { client } = await launch();
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "persisted-account" }),
    ).includes("model-old-access"),
  );
  const refreshed = await Promise.all([
    client.call("provider.refresh", { account: "persisted-account" }),
    client.call("provider.refresh", { account: "persisted-account" }),
  ]);
  assert.ok(refreshed.every((result) => result.authenticated === true));
  assert.ok(
    refreshed.every((result) => !Object.hasOwn(result, "accountCredentials")),
  );
  const models = modelIds(
    await client.call("provider.models", { account: "persisted-account" }),
  );
  assert.ok(models.includes("model-refreshed-1"));
  assert.ok(models.includes("refresh-count-1"));
  const notDue = await client.call("provider.keepAlive", {
    account: "persisted-account",
  });
  assert.equal(notDue.due, false);
  await client.call("provider.import", {
    account: "expiring-account",
    auth: {
      type: "oauth",
      access: "expiring-access",
      refresh: "expiring-refresh",
      expires: Date.now() - 1000,
    },
  });
  const renewed = await client.call("provider.keepAlive", {
    account: "expiring-account",
  });
  assert.deepEqual(renewed, {
    due: true,
    renewed: true,
    waiting: false,
    gone: false,
    error: "",
  });
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "expiring-account" }),
    ).includes("model-refreshed-2"),
  );
});

test("exposes Magpie load and tag metadata scoped to the selected account", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    provider: "fixture",
    account: "card-a",
    method: 1,
    key: "key-a",
  });
  const first = await client.call("provider.models", {
    provider: "fixture",
    account: "card-a",
  });
  const firstModel = first.models.find((model) => model.id === "model-key-a");
  assert.equal(firstModel?.magpieSearchCards, true);
  assert.equal(firstModel?.magpieChatSearches, true);
  assert.equal(firstModel?.tag, "load test");
  assert.equal(firstModel?.load, 25);
  const sizedModel = first.models.find(
    (model) => model.id === "model-key-a@128k",
  );
  assert.equal(sizedModel?.tag, "load test");
  assert.equal(sizedModel?.load, 25);
  assert.equal(sizedModel?.__ccSwitchMagpieListedTag, "listed size");
  const clearedTag = await client.call("provider.models", {
    provider: "fixture",
    account: "card-a",
    providerOptions: { freeOnly: true },
  });
  assert.equal(
    clearedTag.models.find((model) => model.id === "model-key-a")?.tag,
    "listed",
    "tag: null restores the plugin's originally listed tag",
  );
  assert.equal(
    clearedTag.models.find((model) => model.id === "model-key-a")?.load,
    25,
  );
  await client.call("provider.apiKey", {
    provider: "fixture",
    account: "card-b",
    method: 1,
    key: "key-b",
  });
  const second = await client.call("provider.models", {
    provider: "fixture",
    account: "card-b",
  });
  const secondModel = second.models.find((model) => model.id === "model-key-b");
  assert.equal(secondModel?.tag, "load test");
  assert.equal(secondModel?.load, 25);
  assert.equal(
    second.models.some((model) => model.id === "model-key-a"),
    false,
  );
});

test("records magpie.usage calls for an account without an auth.calls hook", async (t) => {
  const { launch } = await fixture(t);
  const { client, initialized } = await launch();
  assert.ok(
    initialized.providers
      .find((provider) => provider.id === "fixture")
      ?.capabilities.includes("calls"),
  );
  await client.call("provider.apiKey", {
    provider: "fixture",
    account: "usage-account",
    method: 1,
    key: "usage-key",
  });
  await client.call("provider.models", {
    provider: "fixture",
    account: "usage-account",
  });
  const result = await client.call("provider.calls", {
    provider: "fixture",
    account: "usage-account",
    since: Date.now() - 60_000,
  });
  assert.equal(result.source, "plugin-reported");
  assert.equal(result.calls.length, 1);
  assert.deepEqual(
    {
      model: result.calls[0].model,
      in: result.calls[0].in,
      out: result.calls[0].out,
      cache_read: result.calls[0].cache_read,
      cache_write: result.calls[0].cache_write,
      kind: result.calls[0].kind,
      status: result.calls[0].status,
      ms: result.calls[0].ms,
    },
    {
      model: "model-usage-key",
      in: 2,
      out: 1,
      cache_read: 3,
      cache_write: 4,
      kind: "model_refresh",
      status: 200,
      ms: 16,
    },
  );
  assert.equal(result.calls[0].error, "vendor rejected the [redacted] request");
  await client.stop();
  const restarted = await launch();
  const afterRestart = await restarted.client.call("provider.calls", {
    provider: "fixture",
    account: "usage-account",
    since: Date.now() - 60_000,
  });
  assert.deepEqual(afterRestart.calls, result.calls);
});

test("streams the loader fetch with zero initial credit and isolates abort by request id", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    account: "stream-account",
    method: 1,
    key: "stream-key",
  });
  const stream = client.request("provider.fetch", {
    account: "stream-account",
    url: "https://example.invalid/v1/stream",
    method: "POST",
    headers: {},
    body: "{}",
  });
  const head = await stream.headers;
  assert.equal(head.status, 201);
  assert.equal(head.headers["x-fixture"], "stream");
  await delay(30);
  assert.equal(stream.chunks.length, 0, "no payload is sent without credit");
  client.credit(stream.id, 4);
  await waitFor(
    () => Buffer.concat(stream.chunks).length >= 4,
    "first credit was consumed",
  );
  assert.equal(Buffer.concat(stream.chunks).toString(), "abcd");
  client.credit(stream.id, 64);
  await stream.result;
  assert.equal(Buffer.concat(stream.chunks).toString(), "abcdefghijkl");
  const hold = client.request("provider.fetch", {
    account: "stream-account",
    url: "https://example.invalid/v1/hold",
    method: "GET",
    headers: {},
  });
  await hold.headers;
  client.credit(hold.id, 32);
  await waitFor(
    () => Buffer.concat(hold.chunks).length >= 5,
    "holding stream produced its first chunk",
  );
  assert.equal(Buffer.concat(hold.chunks).toString(), "first");
  const unaffected = client.call("provider.models", {
    account: "stream-account",
  });
  client.send({ method: "abort", params: { id: hold.id } });
  await assert.rejects(hold.result);
  assert.ok(modelIds(await unaffected).includes("model-stream-key"));
  await delay(20);
  assert.ok(
    modelIds(
      await client.call("provider.models", { account: "stream-account" }),
    ).includes("cancelled-bodies-1"),
  );
});

test("uploads large request bodies in bounded frames before plugin fetch", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    account: "upload-account",
    method: 1,
    key: "upload-key",
  });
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
    client.send({
      method: "body",
      params: { id, data: chunk.toString("base64") },
    });
  }
  client.send({ method: "bodyEnd", params: { id } });
  const head = await request.headers;
  assert.equal(head.status, 200);
  client.credit(id, 1024);
  await request.result;
  assert.equal(
    Buffer.concat(request.chunks).toString(),
    `${body.length}:aaaaaaaa`,
  );
});

test("resolves relative Provider routes against loader baseURL with manifest fallback", async (t) => {
  const { launch } = await fixture(t);
  const { client } = await launch();
  await client.call("provider.apiKey", {
    account: "base-account",
    method: 1,
    key: "base-key",
  });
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

test("resumes Pi OAuth select/text prompts and refreshes its private credential", async (t) => {
  const { launch } = await piOAuthFixture(t);
  const { client, initialized } = await launch();
  assert.deepEqual(
    initialized.providers[0].methods.map((method) => method.type),
    ["oauth"],
  );
  assert.ok(initialized.providers[0].capabilities.includes("login"));

  const authorization = await client.call("provider.authorize", {
    provider: "pi-oauth",
    account: "pi-account-card",
    method: 0,
  });
  assert.equal(authorization.method, "code");
  assert.deepEqual(authorization.prompt, {
    type: "select",
    label: "Region?",
    placeholder: "",
    options: [
      { label: "North", value: "north" },
      { label: "South", value: "south" },
    ],
  });

  const accountPrompt = await client.call("provider.callback", {
    session: authorization.session,
    code: "south",
  });
  assert.deepEqual(accountPrompt.prompt, {
    type: "text",
    label: "Account?",
    placeholder: "team",
  });
  const authPage = await client.call("provider.callback", {
    session: authorization.session,
    code: "blue-team",
  });
  assert.equal(authPage.pending, true);
  assert.equal(authPage.url, "https://pi.example.invalid/authorize");
  assert.equal(authPage.method, "code");
  const saved = await client.call("provider.callback", {
    session: authorization.session,
    code: "valid-code",
  });
  assert.deepEqual(saved, {
    ok: true,
    provider: "pi-oauth",
    account: "pi-account-card",
    authenticated: true,
  });

  assert.deepEqual(
    await client.call("provider.refresh", {
      provider: "pi-oauth",
      account: "pi-account-card",
    }),
    {
      ok: true,
      provider: "pi-oauth",
      account: "pi-account-card",
      authenticated: true,
    },
  );
  const request = client.request("provider.fetch", {
    provider: "pi-oauth",
    account: "pi-account-card",
    url: "/messages",
    method: "POST",
    headers: {},
    body: JSON.stringify({
      model: "pi-oauth-model",
      stream: false,
      messages: [{ role: "user", content: "hello" }],
    }),
  });
  assert.equal((await request.headers).status, 200);
  client.credit(request.id, 4096);
  await request.result;
  assert.equal(
    JSON.parse(Buffer.concat(request.chunks).toString()).content[0].text,
    "renewed-access-blue-team",
  );
});

test("deduplicates plugin-reported auth.calls across host restarts", async (t) => {
  const { launch, storageDir } = await reportedCallsFixture(t);
  let { client, initialized } = await launch();
  assert.ok(initialized.providers[0].capabilities.includes("calls"));
  await client.call("provider.apiKey", {
    provider: "reported",
    account: "card-1",
    method: 0,
    key: "fixture-key",
  });
  const since = Date.now() - 7 * 24 * 60 * 60 * 1000;
  const first = await client.call("provider.calls", {
    provider: "reported",
    account: "card-1",
    since: Date.now() - 7 * 24 * 60 * 60 * 1000,
  });
  assert.equal(first.source, "plugin-reported");
  assert.deepEqual(
    first.calls.map((row) => row.rid),
    ["vendor-1", "vendor-2"],
  );
  assert.equal(first.calls[0].cache_read, 1);

  await client.stop();
  ({ client, initialized } = await launch());
  const afterRestart = await client.call("provider.calls", {
    provider: "reported",
    account: "card-1",
    since,
  });
  assert.equal(afterRestart.calls.length, 2);
  assert.deepEqual(
    afterRestart.calls.map((row) => row.rid),
    ["vendor-1", "vendor-2"],
  );
  const stored = JSON.parse(
    await readFile(path.join(storageDir, "reported-calls.json"), "utf8"),
  );
  assert.equal(stored.records.length, 2);
  if (process.platform !== "win32") {
    assert.equal(
      (await stat(path.join(storageDir, "reported-calls.json"))).mode & 0o777,
      0o600,
    );
  }
});

test("runs initial and post-sign-in Pi session_start provider registration", async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "cc-switch-pi-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  let sessionStart;
  let syncedProviders = [];
  await writeFile(
    path.join(root, "package.json"),
    JSON.stringify({
      name: "pi-session-start-fixture",
      pi: { extensions: "./extension.mjs" },
    }),
  );
  await writeFile(
    path.join(root, "extension.mjs"),
    `export default (pi) => {
      pi.registerProvider("static-provider", {
        name: "Static Provider",
        apiKey: "configured-key",
        models: [{ id: "static-model", api: "anthropic-messages" }],
        streamSimple: async function* () {},
      });
      pi.on("session_start", async (event, ctx) => {
        if (ctx.mode !== "rpc") throw new Error("bad session context");
        if (event.reason === "new") {
          if (await ctx.modelRegistry.getApiKeyForProvider("static-provider") !== "account-key") throw new Error("account credential was not scoped");
          ctx.modelRegistry.registerProvider("dynamic-provider", {
            name: "Dynamic Provider",
            models: [{ id: "after-session-start", api: "anthropic-messages" }],
            streamSimple: async function* () {},
          });
        }
      });
    };`,
  );
  const providers = await loadPiProviderPackage({
    target: root,
    accountBridge: {
      read: (provider, account) =>
        provider === "static-provider" && account === "account-1"
          ? { type: "api", key: "account-key" }
          : undefined,
      setSessionStart: (callback) => {
        sessionStart = callback;
      },
      syncProviders: (next) => {
        syncedProviders = next;
      },
    },
  });
  assert.deepEqual(
    providers.map((entry) => entry.provider.id),
    ["static-provider"],
  );
  assert.equal(typeof sessionStart, "function");
  await sessionStart("new", "static-provider", "account-1");
  assert.deepEqual(
    syncedProviders.map((entry) => entry.provider.id),
    ["static-provider", "dynamic-provider"],
  );
  const config = {};
  syncedProviders[1].config(config);
  assert.equal(
    config.provider["dynamic-provider"].models[0].id,
    "after-session-start",
  );
});

test("adapts Pi native Provider auth and request stream", async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "cc-switch-pi-native-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  await writeFile(
    path.join(root, "package.json"),
    JSON.stringify({
      name: "pi-native-provider-fixture",
      pi: { extensions: "./extension.mjs" },
    }),
  );
  await writeFile(
    path.join(root, "extension.mjs"),
    `export default (pi) => pi.registerNativeProvider({
      id: "native-provider",
      name: "Native Provider",
      auth: {
        apiKey: {
          name: "Native key",
          resolve: async () => ({ auth: { apiKey: "resolved-key", headers: { "x-native": "yes" } } }),
        },
      },
      getModels: () => [{ id: "native-model", api: "anthropic-messages", input: ["text"] }],
      fetch: async (_url, init) => {
        const leaked = new Headers(init.headers).get("x-magpie-effort") ?? "";
        return new Response(leaked || "clean");
      },
      streamSimple: async function* (_model, _context, options) {
        const pluginEffort = options.headers["x-magpie-effort"] ?? "";
        const response = await options.fetch("https://provider.invalid", { headers: options.headers });
        const vendorEffort = await response.text();
        yield {
          type: "done",
          reason: "stop",
          message: {
            content: [{ type: "text", text: "native response:" + pluginEffort + ":" + vendorEffort }],
            usage: { input: 1, output: 1 },
          },
        };
      },
    });`,
  );
  const providers = await loadPiProviderPackage({
    target: root,
    accountBridge: { read: () => undefined, effort: () => "high" },
  });
  const provider = providers[0];
  assert.equal(provider.provider.id, "native-provider");
  assert.ok(
    provider.auth.methods.some(
      (method) => method.type === "api" && method.label === "Native key",
    ),
  );
  const options = await provider.auth.loader(
    async () => undefined,
    {},
    { signal: new AbortController().signal },
  );
  assert.equal(options.apiKey, "resolved-key");
  const response = await options.fetch("http://unused", {
    body: JSON.stringify({
      model: "native-model",
      messages: [{ role: "user", content: "hi" }],
      stream: false,
    }),
  });
  assert.equal(response.status, 200);
  assert.equal(
    (await response.json()).content[0].text,
    "native response:high:clean",
  );
});
