#!/usr/bin/env node
/**
 * CC Switch's OpenCode v1 and supported Magpie Pi Provider host for Node.js 20+ or Bun.
 *
 * Loads an already installed OpenCode v1 package or the supported API-key
 * Magpie Pi Provider adapter with stream/streamSimple and static/refreshModels catalogs. This implements the Provider/auth surface
 * and Magpie's optional refresh/usage extensions. It
 * does not implement OpenCode's session, tool, TUI, or workspace server, nor the
 * complete Magpie plugin API. Plugins which call Bun.* must run under Bun.
 * Package installation and dependency resolution belong to the desktop app.
 *
 * JSON-lines stdin/stdout methods use provider.* names. Responses are correlated
 * by id. Fetch emits head, base64 chunks, and result:null. Fetch credit starts
 * at zero and counts decoded body bytes. Abort stops only its request. Plugin
 * credentials live in a private, atomically replaced account store. Public
 * results and lifecycle events never contain account credentials.
 */
import { AsyncLocalStorage } from "node:async_hooks";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { isPiManifest, loadPiProviderPackage } from "./magpie_pi_provider.mjs";
import {
  acceptMagpieRequestBody,
  magpieGatewayChainTimeout,
  magpieGatewayHookTimeout,
  magpieMiddlewareHookTimeout,
  normalizeMagpieSignInEvent,
} from "./magpie_gateway_contract.mjs";
import { MagpieSignInAlertStore } from "./magpie_signin_alerts.mjs";
import { MagpieReportedCallsStore } from "./magpie_reported_calls.mjs";

const rawWrite = process.stdout.write.bind(process.stdout);
const rawError = process.stderr.write.bind(process.stderr);
// A plugin's console output is diagnostic data, never an RPC frame.
for (const name of ["log", "info", "debug", "warn", "error"]) {
  console[name] = (...args) => rawError(`${args.map(String).join(" ")}\n`);
}
process.stdout.write = (...args) => process.stderr.write(...args);

const MAX_FRAME = 8 * 1024 * 1024;
const MAX_AUTH_BYTES = 1024 * 1024;
const MAX_UPLOAD_BYTES = 200 * 1024 * 1024;
const MAX_UPLOAD_CHUNK_BYTES = 64 * 1024;
const MAX_RESPONSE_BYTES = 64 * 1024 * 1024;
const MAX_GATEWAY_REQUEST_BYTES = 4 * 1024 * 1024;
const MAX_PENDING_WRITES = 8 * 1024 * 1024;
const MAX_CREDIT = 1024 * 1024;
const CHUNK_BYTES = 32 * 1024;
const MAX_CALLS = 64;
const REPORTED_CALLS_OVERLAP_MS = 30 * 60 * 1000;
const REPORTED_CALLS_SCAN_INTERVAL_MS = 10 * 60 * 1000;
const scope = new AsyncLocalStorage();
const requests = new Map();
const uploads = new Map();
const sessions = new Map();
const gatewayRuns = new Map();
const refreshes = new Map();
const loaders = new Map();
const usageActions = new Map();
let host;
let initPromise;
let initialized = false;
let writing = Promise.resolve();
let queuedBytes = 0;
let inputBuffer = Buffer.alloc(0);
let closing = false;

function aborted() {
  return new DOMException(
    "Provider plugin operation was cancelled",
    "AbortError",
  );
}

function assertActive(signal) {
  if (signal?.aborted || closing) throw aborted();
}

function text(value, max = 256) {
  return typeof value === "string" ? value.trim().slice(0, max) : "";
}

function object(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function clone(value) {
  return value === undefined ? undefined : structuredClone(value);
}

function secretStrings(value, out = []) {
  if (typeof value === "string") {
    if (value.length >= 4) out.push(value);
  } else if (Array.isArray(value)) {
    for (const item of value) secretStrings(item, out);
  } else if (object(value)) {
    for (const [key, item] of Object.entries(value)) {
      if (
        /^(?:key|access|refresh|accessToken|refreshToken|apiKey|authorization|cookie|code)$/i.test(
          key,
        )
      )
        secretStrings(item, out);
    }
  }
  return out;
}

function publicError(error, requestParams) {
  if (error?.name === "AbortError")
    return "Provider plugin operation was cancelled";
  const message =
    typeof error?.message === "string" ? error.message : String(error);
  // Avoid echoing known account secrets from a plugin's exception text.
  let safe = message;
  for (const entry of Object.values(host?.accounts ?? {})) {
    for (const field of [
      "access",
      "refresh",
      "key",
      "apiKey",
      "accessToken",
      "refreshToken",
    ]) {
      const secret = entry.auth?.[field];
      if (typeof secret === "string" && secret.length >= 4)
        safe = safe.split(secret).join("[redacted]");
    }
  }
  for (const secret of secretStrings(requestParams))
    safe = safe.split(secret).join("[redacted]");
  return safe.slice(0, 1024);
}

function send(frame) {
  if (closing) return Promise.reject(aborted());
  const line = `${JSON.stringify(frame)}\n`;
  const size = Buffer.byteLength(line);
  if (size > MAX_FRAME || queuedBytes + size > MAX_PENDING_WRITES) {
    return Promise.reject(
      new Error("Provider plugin RPC output exceeded its size limit"),
    );
  }
  queuedBytes += size;
  const next = writing.then(
    () =>
      new Promise((resolve, reject) => {
        rawWrite(line, (error) => (error ? reject(error) : resolve()));
      }),
  );
  writing = next.catch(() => {});
  return next.finally(() => {
    queuedBytes -= size;
  });
}

function event(name, provider, account) {
  // No credentials, callback codes, or plugin log payloads are emitted here.
  return send({ event: name, provider, account }).catch(() => {});
}

function bounded(promise, signal) {
  assertActive(signal);
  if (!signal) return Promise.resolve(promise);
  return new Promise((resolve, reject) => {
    const stop = () => {
      signal.removeEventListener("abort", stop);
      reject(aborted());
    };
    signal.addEventListener("abort", stop, { once: true });
    Promise.resolve(promise).then(
      (value) => {
        signal.removeEventListener("abort", stop);
        signal.aborted ? reject(aborted()) : resolve(value);
      },
      (error) => {
        signal.removeEventListener("abort", stop);
        reject(error);
      },
    );
  });
}

function storeKey(provider, account) {
  return JSON.stringify([provider, account]);
}

function firstAccountFor(provider) {
  return (
    Object.values(host.accounts).find((entry) => entry.provider === provider)
      ?.account ?? provider
  );
}

function authFor(provider, account) {
  return clone(host.accounts[storeKey(provider, account)]?.auth);
}

function writeAccounts() {
  const bytes = Buffer.from(
    JSON.stringify({ version: 1, accounts: host.accounts }),
  );
  if (bytes.length > MAX_AUTH_BYTES)
    throw new Error("Provider plugin account store exceeded its size limit");
  const target = path.join(host.storageDir, "accounts.json");
  const temporary = path.join(host.storageDir, `.accounts-${randomUUID()}.tmp`);
  let file;
  try {
    file = fs.openSync(temporary, "wx", 0o600);
    fs.writeFileSync(file, bytes);
    fs.fsyncSync(file);
    fs.closeSync(file);
    file = undefined;
    fs.renameSync(temporary, target);
    if (process.platform !== "win32") fs.chmodSync(target, 0o600);
  } finally {
    if (file !== undefined) fs.closeSync(file);
    try {
      fs.unlinkSync(temporary);
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }
}

function validAuth(value) {
  if (!object(value)) return false;
  if (value.type === "api") return typeof value.key === "string";
  return (
    value.type === "oauth" &&
    (typeof value.access === "string" || typeof value.refresh === "string")
  );
}

function hasAuthCredentials(value) {
  if (!object(value)) return false;
  if (![undefined, "success", "api", "oauth"].includes(value.type))
    return false;
  return (
    typeof value.key === "string" ||
    typeof value.access === "string" ||
    typeof value.refresh === "string"
  );
}

function normalizeAuth(value, previous) {
  if (!object(value))
    throw new Error("Provider plugin returned no account credentials");
  const { type, provider: _provider, ...fields } = value;
  const kind = type === "api" || "key" in fields ? "api" : "oauth";
  const auth = { ...(previous ?? {}), ...fields, type: kind };
  if (
    kind === "oauth" &&
    typeof auth.access === "string" &&
    !("refresh" in auth)
  )
    auth.refresh = "";
  if (!validAuth(auth))
    throw new Error("Provider plugin returned invalid account credentials");
  if (Buffer.byteLength(JSON.stringify(auth)) > 128 * 1024)
    throw new Error("Provider plugin credentials exceeded their size limit");
  return auth;
}

function keepAuth(provider, account, value, options = {}) {
  const context = scope.getStore();
  assertActive(options.signal ?? context?.signal);
  if (context?.cancelled?.()) throw aborted();
  const key = storeKey(provider, account);
  // A logout while a loader or refresh was pending must remain a logout.
  if (
    options.expected &&
    JSON.stringify(host.accounts[key]?.auth) !==
      JSON.stringify(options.expected)
  ) {
    return authFor(provider, account);
  }
  const auth = normalizeAuth(
    value,
    options.merge ? authFor(provider, account) : undefined,
  );
  const previous = host.accounts[key];
  host.accounts[key] = { provider, account, auth };
  try {
    writeAccounts();
  } catch (error) {
    previous ? (host.accounts[key] = previous) : delete host.accounts[key];
    throw error;
  }
  loaders.delete(key);
  host.signInAlerts?.markUsable(provider, account);
  const sent = event("auth", provider, account);
  if (
    !validAuth(previous?.auth) &&
    validAuth(auth) &&
    typeof host.piSessionStart === "function"
  ) {
    const session = host.piSessionRefresh
      .catch(() => {})
      .then(() => sent)
      .then(() => host.piSessionStart("new", provider, account));
    host.piSessionRefresh = session.catch((error) =>
      send({
        event: "log",
        level: "warn",
        message: `Pi session_start after sign-in failed: ${publicError(error)}`,
      }).catch(() => {}),
    );
  }
  return clone(auth);
}

function removeAuth(provider, account) {
  const key = storeKey(provider, account);
  const previous = host.accounts[key];
  if (!previous) return;
  delete host.accounts[key];
  try {
    writeAccounts();
  } catch (error) {
    host.accounts[key] = previous;
    throw error;
  }
  loaders.delete(key);
  void event("auth", provider, account);
}

function contextFor(params = {}) {
  const provider = text(params.provider ?? host.defaultProvider);
  const registration = host.providers.get(provider);
  if (!registration)
    throw new Error(
      `Provider plugin has no provider ${provider || "(select a provider)"}`,
    );
  const account = text(params.account ?? params.providerId ?? provider);
  if (!account || account.includes("\0"))
    throw new Error("Provider plugin account id is invalid");
  return {
    provider,
    account,
    registration,
    providerOptions: object(params.providerOptions)
      ? clone(params.providerOptions)
      : {},
    magpieEffort: text(params.magpieEffort, 32),
    key: storeKey(provider, account),
  };
}

function inAccount(context, signal, fn, extras = {}) {
  return scope.run({ ...context, signal, ...extras }, () =>
    bounded(Promise.resolve().then(fn), signal),
  );
}

function providerOptionsFor(provider) {
  const context = scope.getStore();
  const options =
    context?.provider === provider ? context.providerOptions : undefined;
  const declared = host.providers.get(provider)?.auth?.options;
  const values = {};
  for (const option of Array.isArray(declared) ? declared : []) {
    if (!object(option) || typeof option.key !== "string" || !option.key.trim())
      continue;
    const key = option.key.trim();
    values[key] =
      object(options) && typeof options[key] === "boolean"
        ? options[key]
        : option.default === true;
  }
  return values;
}

function declaredProviderRisk(manifest, providerId) {
  const declarations = object(manifest?.magpie?.providers)
    ? manifest.magpie.providers
    : {};
  const provider = declarations[providerId];
  if (!object(provider)) return undefined;
  const risk = provider.risk;
  if (risk === true) return { atRisk: true };
  if (typeof risk !== "string") return undefined;
  const note = risk.trim().split(/\s+/u).join(" ");
  if (!note) return undefined;
  if (/[\p{Cc}\p{Cf}]/u.test(note)) return { atRisk: true };
  const characters = Array.from(note);
  const limited =
    characters.length > 300
      ? `${characters.slice(0, 299).join("").trimEnd()}…`
      : note;
  return { atRisk: true, note: limited };
}

function reportPluginLoad(provider, loads, options) {
  const id = text(provider, 200);
  if (!id || !host.providers.has(id))
    throw new TypeError(
      "magpie.load: provider must be one of this package's providers",
    );
  if (!object(loads))
    throw new TypeError(
      "magpie.load: loads must map model ids to numbers or null",
    );
  if (options != null && !object(options))
    throw new TypeError("magpie.load: options must be an object");
  const account = text(options?.account, 260);
  if (account && account !== id && !host.accounts[storeKey(id, account)])
    throw new TypeError(
      "magpie.load: account must be one of this provider's accounts",
    );
  let taken = 0;
  for (const [model, value] of Object.entries(loads).slice(0, 1000)) {
    if (!model || model.length > 200 || /[\u0000-\u001f\u007f]/u.test(model))
      continue;
    const key = modelAnnotationKey(id, account, model);
    if (value === null) {
      host.magpieModelLoads.delete(key);
      taken += 1;
    } else if (typeof value === "number" && Number.isFinite(value)) {
      host.magpieModelLoads.set(key, {
        value: Math.min(10_000, Math.max(0, value)),
        expiresAt: Date.now() + 5 * 60 * 1000,
      });
      taken += 1;
    }
  }
  while (host.magpieModelLoads.size > 4096)
    host.magpieModelLoads.delete(host.magpieModelLoads.keys().next().value);
  return taken;
}

function reportPluginTag(provider, tags) {
  const id = text(provider, 200);
  if (!id || !host.providers.has(id))
    throw new TypeError(
      "magpie.tag: provider must be one of this package's providers",
    );
  if (!object(tags))
    throw new TypeError("magpie.tag: tags must map model ids to tags or null");
  let taken = 0;
  for (const [model, value] of Object.entries(tags).slice(0, 1000)) {
    if (!model || model.length > 200 || /[\u0000-\u001f\u007f]/u.test(model))
      continue;
    const key = JSON.stringify([id, model.toLowerCase()]);
    if (value === null) {
      host.magpieModelTags.delete(key);
      taken += 1;
    } else if (typeof value === "string") {
      const cleaned = modelTag(value);
      host.magpieModelTags.set(key, cleaned || null);
      taken += 1;
    }
  }
  while (host.magpieModelTags.size > 4096)
    host.magpieModelTags.delete(host.magpieModelTags.keys().next().value);
  return taken;
}

function reportPluginUsage(provider, call) {
  const id = text(provider, 200);
  if (!id || !host.providers.has(id))
    throw new TypeError(
      "magpie.usage: provider must be one of this package's providers",
    );
  if (!object(call))
    throw new TypeError("magpie.usage: call must be an object");
  const kind = typeof call.kind === "string" ? call.kind : "";
  if (!/^[a-z0-9_-]{1,40}$/.test(kind))
    throw new TypeError("magpie.usage: kind must be 1–40 of [a-z0-9_-]");
  const model = text(call.model, 200);
  if (!model) throw new TypeError("magpie.usage: model must be the model's id");

  const context = scope.getStore();
  const requestedAccount = text(call.account, 260);
  const account =
    requestedAccount && host.accounts[storeKey(id, requestedAccount)]
      ? requestedAccount
      : context?.provider === id
        ? context.account
        : firstAccountFor(id);
  const count = (value, max = 1_000_000_000_000) =>
    typeof value === "number" && Number.isFinite(value) && value > 0
      ? Math.min(max, Math.floor(value))
      : 0;
  const rawError = text(call.error, 500);
  const error = rawError ? publicError({ message: rawError }, call) : "";
  const row = {
    rid: `plugin:${randomUUID()}`,
    t: Date.now(),
    model,
    in: count(call.input),
    out: count(call.output),
    cache_read: count(call.cacheRead),
    cache_write: count(call.cacheWrite),
    cost: null,
    session: "",
    kind,
    status: count(call.status, 999),
    ms: count(call.ms),
    ...(error ? { error } : {}),
  };
  return host.reportedCalls?.merge(id, account, [row]) === 1;
}

function makeClient() {
  const current = (id) => {
    const context = scope.getStore();
    if (!context)
      throw new Error(
        "Provider plugin auth access requires an account-scoped operation",
      );
    const provider = text(id ?? context.provider);
    if (provider !== context.provider)
      throw new Error(
        "Provider plugin cannot access a different provider's account",
      );
    return context;
  };
  return {
    auth: {
      get: async (opts) => {
        const c = current(opts?.path?.id ?? opts?.id ?? opts?.providerID);
        return { data: authFor(c.provider, c.account) };
      },
      set: async (opts) => {
        const c = current(opts?.path?.id ?? opts?.id ?? opts?.providerID);
        keepAuth(c.provider, c.account, opts?.body ?? opts?.auth, {
          signal: c.signal,
        });
        return { data: true };
      },
      remove: async (opts) => {
        const c = current(opts?.path?.id ?? opts?.id ?? opts?.providerID);
        assertActive(c.signal);
        if (c.cancelled?.()) throw aborted();
        removeAuth(c.provider, c.account);
        return { data: true };
      },
    },
    config: { get: async () => ({ data: clone(host.config) }) },
    app: { log: async () => ({ data: true }) },
    tui: { showToast: async () => ({ data: true }) },
  };
}

function pickExport(value) {
  if (typeof value === "string") return value;
  if (!object(value)) return undefined;
  return (
    pickExport(value.node) ??
    pickExport(value.import) ??
    pickExport(value.default)
  );
}

function entryCandidates(target) {
  if (!path.isAbsolute(target))
    throw new Error("Provider plugin package target must be an absolute path");
  const stat = fs.statSync(target);
  if (!stat.isDirectory()) return [target];
  let pkg;
  try {
    pkg = JSON.parse(
      fs.readFileSync(path.join(target, "package.json"), "utf8"),
    );
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  const exports = object(pkg?.exports) ? pkg.exports : {};
  const relative = [
    pickExport(exports["./server"]),
    pkg?.main,
    pickExport(exports["."]),
    typeof pkg?.exports === "string" ? pkg.exports : undefined,
  ];
  const out = relative
    .filter((value) => typeof value === "string")
    .map((value) => path.resolve(target, value));
  for (const file of [
    "index.mjs",
    "index.js",
    "index.cjs",
    "index.ts",
    "index.tsx",
  ]) {
    if (fs.existsSync(path.join(target, file)))
      out.push(path.join(target, file));
  }
  return [...new Set(out)];
}

function serverFunctions(module) {
  const first = module.default;
  if (object(first) && ("server" in first || "id" in first || "tui" in first)) {
    return typeof first.server === "function" ? [first.server] : [];
  }
  const out = [];
  const seen = new Set();
  for (const value of Object.values(module)) {
    const fn =
      typeof value === "function"
        ? value
        : object(value)
          ? value.server
          : undefined;
    if (typeof fn === "function" && !seen.has(fn)) {
      seen.add(fn);
      out.push(fn);
    }
  }
  return out;
}

async function initialize(params, signal) {
  if (initialized) return info();
  if (initPromise) return initPromise;
  initPromise = (async () => {
    if (
      !object(params) ||
      typeof params.target !== "string" ||
      typeof params.storageDir !== "string" ||
      !path.isAbsolute(params.storageDir)
    ) {
      throw new Error(
        "provider.init requires absolute target and storageDir paths",
      );
    }
    fs.mkdirSync(params.storageDir, { recursive: true, mode: 0o700 });
    if (process.platform !== "win32") fs.chmodSync(params.storageDir, 0o700);
    const accountPath = path.join(params.storageDir, "accounts.json");
    let accounts = {};
    try {
      const stat = fs.statSync(accountPath);
      if (stat.size > MAX_AUTH_BYTES)
        throw new Error(
          "Provider plugin account store exceeded its size limit",
        );
      const stored = JSON.parse(fs.readFileSync(accountPath, "utf8"));
      if (stored.version !== 1 || !object(stored.accounts))
        throw new Error(
          "Provider plugin account store has an unrecognized format",
        );
      for (const [key, entry] of Object.entries(stored.accounts)) {
        if (
          !object(entry) ||
          typeof entry.provider !== "string" ||
          typeof entry.account !== "string" ||
          key !== storeKey(entry.provider, entry.account) ||
          !validAuth(entry.auth)
        ) {
          throw new Error("Provider plugin account store is invalid");
        }
      }
      accounts = stored.accounts;
      if (process.platform !== "win32") fs.chmodSync(accountPath, 0o600);
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
    host = {
      storageDir: params.storageDir,
      signInAlerts: new MagpieSignInAlertStore(
        path.join(params.storageDir, "signin-alerts.json"),
      ),
      reportedCalls: new MagpieReportedCallsStore(
        path.join(params.storageDir, "reported-calls.json"),
      ),
      pluginId: text(params.pluginId, 64),
      accounts,
      providers: new Map(),
      hooks: [],
      piProviderIds: new Set(),
      piSessionStart: undefined,
      piSessionRefresh: Promise.resolve(),
      config: { provider: {} },
      defaultProvider: text(params.providerId),
      gatewayModules: [],
      magpieModelLoads: new Map(),
      magpieModelTags: new Map(),
      magpieProviderRisks: new Map(),
      pluginReadsSkills: false,
    };
    host.pluginSettings = object(params.pluginSettings)
      ? clone(params.pluginSettings)
      : {};
    const input = {
      client: makeClient(),
      directory: host.storageDir,
      worktree: host.storageDir,
      project: {
        id: "cc-switch",
        worktree: host.storageDir,
        time: { created: Date.now() },
      },
      serverUrl: new URL("http://127.0.0.1"),
      ...(globalThis.Bun?.$ ? { $: globalThis.Bun.$ } : {}),
      magpie: {
        option: (provider, key) => providerOptionsFor(provider)[key] ?? false,
        options: (provider) => providerOptionsFor(provider),
        account: (provider) => {
          const c = scope.getStore();
          return c?.provider === provider
            ? c.account
            : firstAccountFor(provider);
        },
        effort: (provider) => {
          const c = scope.getStore();
          return c?.provider === provider ? (c.magpieEffort ?? "") : "";
        },
        load: reportPluginLoad,
        tag: reportPluginTag,
        usage: reportPluginUsage,
        askedOnlySearches: true,
        // Direct /chat/completions requests retain their client tools, so a
        // chat-only Provider can opt into passing a native web-search tool
        // to its own upstream. This flag does not advertise CC Switch search
        // MCP or add a tool to translated Responses requests.
        chatSearches: true,
        searchCards: true,
        cardActions: true,
        checkinActionRequired: true,
      },
    };
    const pluginSettings = object(params.pluginSettings)
      ? clone(params.pluginSettings)
      : {};
    const pageOptions = object(pluginSettings.magpiePageOptions)
      ? clone(pluginSettings.magpiePageOptions)
      : {};
    delete pluginSettings.magpiePageOptions;
    host.options = {
      ...(object(params.options) ? clone(params.options) : {}),
      ...pluginSettings,
      ...pageOptions,
    };
    let packageRoot = params.target;
    try {
      if (!fs.statSync(packageRoot).isDirectory())
        packageRoot = path.dirname(packageRoot);
    } catch (error) {
      throw new Error(
        `Could not inspect the package directory for Magpie extensions (${publicError(error)})`,
      );
    }
    packageRoot = fs.realpathSync(packageRoot);
    const packageJson = path.join(packageRoot, "package.json");
    let manifest;
    try {
      manifest = JSON.parse(fs.readFileSync(packageJson, "utf8"));
    } catch (error) {
      if (error.code !== "ENOENT")
        throw new Error(
          `Magpie package metadata is invalid (${publicError(error)})`,
        );
    }
    const magpie = object(manifest?.magpie) ? manifest.magpie : {};
    if (object(magpie.providers)) {
      for (const providerId of Object.keys(magpie.providers).slice(0, 64)) {
        const risk = declaredProviderRisk(manifest, providerId);
        if (risk) host.magpieProviderRisks.set(providerId, risk);
      }
    }
    host.pluginReadsSkills =
      Array.isArray(magpie.permissions) &&
      magpie.permissions.includes("skills:read");
    const piPackage = isPiManifest(manifest);
    let piHooks = [];
    if (piPackage) {
      piHooks = await loadPiProviderPackage({
        target: packageRoot,
        accountBridge: {
          read(provider, account) {
            const current = scope.getStore();
            const selectedAccount =
              current?.provider === provider
                ? current.account
                : text(account, 128);
            return selectedAccount
              ? authFor(provider, selectedAccount)
              : undefined;
          },
          account(provider) {
            const current = scope.getStore();
            return current?.provider === provider ? current.account : undefined;
          },
          effort(provider) {
            const current = scope.getStore();
            return current?.provider === provider
              ? text(current.magpieEffort, 32)
              : "";
          },
          setSessionStart(callback) {
            host.piSessionStart = callback;
          },
          syncProviders(nextProviders) {
            const next = new Map(
              nextProviders
                .filter((hooks) => hooks?.piPackageProvider)
                .map((hooks) => [hooks.provider.id, hooks]),
            );
            for (const id of host.piProviderIds) {
              if (next.has(id)) continue;
              host.providers.delete(id);
              if (object(host.config.provider)) delete host.config.provider[id];
            }
            host.hooks = host.hooks.filter((hooks) => !hooks.piPackageProvider);
            host.piProviderIds = new Set(next.keys());
            for (const [id, hooks] of next) {
              host.hooks.push(hooks);
              if (typeof hooks.config === "function") hooks.config(host.config);
              if (object(hooks.auth))
                host.providers.set(id, { auth: hooks.auth, hooks });
              if (object(hooks.provider)) {
                const registration = host.providers.get(id) ?? {
                  auth: {},
                  hooks,
                };
                registration.providerHook = hooks.provider;
                host.providers.set(id, registration);
              }
            }
          },
          accounts() {
            return Object.values(host.accounts)
              .filter(
                (entry) =>
                  entry.auth?.type === "api" || entry.auth?.type === "oauth",
              )
              .map((entry) => ({
                provider: entry.provider,
                account: entry.account,
              }));
          },
        },
      });
      if (!piHooks.length)
        throw new Error(
          "This Pi package registered no Provider during load or the initial session_start",
        );
      for (const hooks of piHooks) {
        host.piProviderIds.add(hooks.provider.id);
        host.hooks.push(hooks);
      }
    }
    const hasMagpiePackageExtensions = Boolean(
      (typeof magpie.agent === "string" && magpie.agent.trim()) ||
        object(magpie.page) ||
        (Array.isArray(magpie.panels) && magpie.panels.length > 0) ||
        (Array.isArray(magpie.actions) && magpie.actions.length > 0) ||
        object(magpie.privacyModels) ||
        object(magpie.privacyRules) ||
        (typeof magpie.hooks === "string" && magpie.hooks.trim()) ||
        (typeof magpie.middleware === "string" && magpie.middleware.trim()) ||
        (typeof magpie.gateway === "string" && magpie.gateway.trim()),
    );
    let gatewayLoaded = false;
    if (params.gatewayHooksGranted === true) {
      const entries = [
        {
          kind: "gateway",
          relative:
            typeof manifest?.magpie?.hooks === "string"
              ? manifest.magpie.hooks.trim()
              : "",
        },
        {
          kind: "middleware",
          relative:
            typeof manifest?.magpie?.middleware === "string"
              ? manifest.magpie.middleware.trim()
              : typeof manifest?.magpie?.gateway === "string"
                ? manifest.magpie.gateway.trim()
                : "",
        },
      ].filter((entry) => entry.relative);
      for (const entry of entries) {
        try {
          const relative = entry.relative;
          if (path.isAbsolute(relative))
            throw new Error(
              "Magpie hook entry must be relative to the installed package",
            );
          const file = fs.realpathSync(path.resolve(packageRoot, relative));
          if (file === packageRoot || !file.startsWith(packageRoot + path.sep))
            throw new Error(
              "Magpie hook entry must stay inside the installed package",
            );
          const module = await import(pathToFileURL(file).href);
          const exported = object(module.default)
            ? { ...module.default, ...module }
            : module;
          const hooks = {};
          for (const hookName of [
            "onRequest",
            "onResponse",
            "onSignIn",
            "onProvider",
            "onAccount",
            "onEvent",
          ]) {
            if (typeof exported[hookName] === "function")
              hooks[hookName] = exported[hookName];
          }
          const events = Array.isArray(exported.events)
            ? exported.events
                .filter((name) => typeof name === "string")
                .slice(0, 64)
            : [];
          const strategies = object(exported.strategies)
            ? exported.strategies
            : {};
          const strategyNames = Object.keys(strategies)
            .filter(
              (name) =>
                /^[A-Za-z0-9._-]{1,64}$/.test(name) &&
                (typeof strategies[name] === "function" ||
                  (object(strategies[name]) &&
                    typeof strategies[name].order === "function")),
            )
            .slice(0, 32);
          const onUsage =
            typeof exported.onUsage === "function"
              ? exported.onUsage
              : undefined;
          if (
            !Object.keys(hooks).length &&
            strategyNames.length === 0 &&
            !onUsage
          ) {
            throw new Error(
              "Magpie extension module exports no supported hook, strategy, or onUsage callback",
            );
          }
          host.gatewayModules.push({
            kind: entry.kind,
            hooks,
            events,
            strategies,
            strategyNames,
            onUsage,
            options: object(host.options) ? clone(host.options) : {},
          });
          gatewayLoaded = true;
        } catch (error) {
          await send({
            event: "log",
            level: "warn",
            message: `Magpie ${entry.kind} hook could not be loaded: ${publicError(error)}`,
          }).catch(() => {});
        }
      }
    }
    let loaded = piPackage && piHooks.length > 0;
    let lastError;
    for (const candidate of loaded ? [] : entryCandidates(params.target)) {
      assertActive(signal);
      let module;
      try {
        module = await import(pathToFileURL(candidate).href);
      } catch (error) {
        lastError = error;
        // A package may offer a newer ./server API and retain v1 in main.
        continue;
      }
      const functions = serverFunctions(module);
      if (!functions.length) continue;
      // Once an entrypoint exports a plugin, an execution failure is the
      // package's error. Falling through could execute it twice through main.
      for (const fn of functions) {
        const hooks = await bounded(fn(input, host.options), signal);
        if (object(hooks)) host.hooks.push(hooks);
      }
      loaded = true;
      break;
    }
    if (!loaded && !gatewayLoaded && !hasMagpiePackageExtensions)
      throw new Error(
        `Provider plugin exports no loadable OpenCode v1 or Magpie package extension${lastError ? ` (${publicError(lastError)})` : ""}`,
      );
    for (const hooks of host.hooks) {
      if (typeof hooks.config === "function")
        await bounded(hooks.config(host.config), signal);
      const auth = hooks.auth;
      if (object(auth) && text(auth.provider))
        host.providers.set(auth.provider, { auth, hooks });
    }
    for (const hooks of host.hooks) {
      if (object(hooks.provider) && text(hooks.provider.id)) {
        const old = host.providers.get(hooks.provider.id) ?? {
          auth: {},
          hooks,
        };
        old.providerHook = hooks.provider;
        host.providers.set(hooks.provider.id, old);
      }
    }
    if (
      !host.providers.size &&
      !pluginToolDefinitions().size &&
      !pluginSearchDefinitions().size &&
      host.gatewayModules.length === 0 &&
      !hasMagpiePackageExtensions
    ) {
      throw new Error(
        "Package exports no Provider, Tool, Search, Gateway hook, Agent, UI, or Privacy extension",
      );
    }
    if (!host.defaultProvider && host.providers.size === 1)
      host.defaultProvider = host.providers.keys().next().value;
    if (host.defaultProvider && !host.providers.has(host.defaultProvider))
      throw new Error(
        "The configured provider id is not exported by this plugin",
      );
    initialized = true;
    startReportedCallsScan();
    return info();
  })();
  try {
    return await initPromise;
  } catch (error) {
    initPromise = undefined;
    initialized = false;
    host = undefined;
    throw error;
  }
}

function providerData(provider) {
  const config = host.config.provider?.[provider] ?? {};
  return {
    id: provider,
    name: text(config.name, 128) || provider,
    source: "custom",
    npm: config.npm ?? "@ai-sdk/openai-compatible",
    api: config.api ?? config.baseURL ?? "",
    searches: config.searches === true,
    options: clone(config.options ?? {}),
    models: clone(config.models ?? {}),
  };
}

function methodSchema(method) {
  return {
    type: method.type === "api" ? "api" : "oauth",
    label:
      text(method.label, 200) || (method.type === "api" ? "API key" : "OAuth"),
    prompts: (Array.isArray(method.prompts) ? method.prompts : [])
      .slice(0, 64)
      .map((prompt) => ({
        key: text(prompt.key),
        label: text(prompt.label ?? prompt.message, 512),
        type: prompt.type === "select" ? "select" : "text",
        ...(typeof prompt.placeholder === "string"
          ? { placeholder: prompt.placeholder.slice(0, 512) }
          : {}),
        ...(Array.isArray(prompt.options)
          ? {
              options: prompt.options.slice(0, 128).map((option) => ({
                label: text(option.label, 256),
                value: String(option.value),
                ...(option.hint ? { hint: text(option.hint, 512) } : {}),
              })),
            }
          : {}),
        ...(object(prompt.when) ? { when: clone(prompt.when) } : {}),
        ...(typeof prompt.validate === "function" ? { validates: true } : {}),
      })),
  };
}

function loginPrompt(value) {
  if (!object(value)) return undefined;
  const type = value.type === "select" ? "select" : "text";
  const options = Array.isArray(value.options)
    ? value.options.slice(0, 64).flatMap((option) => {
        if (!object(option)) return [];
        const label = text(option.label, 256);
        const answer = text(option.value, 256);
        return label && answer ? [{ label, value: answer }] : [];
      })
    : [];
  if (type === "select" && !options.length) return undefined;
  return {
    type,
    label: text(value.label ?? value.message, 512) || "Sign-in input",
    placeholder: text(value.placeholder, 256),
    ...(type === "select" ? { options } : {}),
  };
}

function zodSchema(value, depth = 0) {
  if (!object(value) || depth > 12) return {};
  if (!value._zod && !value._def && typeof value.type === "string") {
    return clone(value);
  }
  const v4 = value._zod?.def;
  const v3 = value._def;
  if (!v4 && !v3) return {};
  const def = v4 ?? v3;
  const kind = String(v4 ? def.type : (def.typeName ?? ""))
    .replace(/^Zod/, "")
    .toLowerCase();
  const inner = (schema) => zodSchema(schema, depth + 1);
  if (kind === "object") {
    const shape =
      typeof def.shape === "function" ? def.shape() : (def.shape ?? {});
    const properties = {};
    const required = [];
    for (const [key, schema] of Object.entries(shape)) {
      properties[key] = inner(schema);
      const schemaType = schema?._zod?.def?.type ?? schema?._def?.typeName;
      if (schemaType !== "optional" && schemaType !== "default")
        required.push(key);
    }
    return {
      type: "object",
      properties,
      required,
      additionalProperties: false,
    };
  }
  if (kind === "string") return { type: "string" };
  if (kind === "number" || kind === "int" || kind === "bigint") {
    return { type: kind === "int" || kind === "bigint" ? "integer" : "number" };
  }
  if (kind === "boolean") return { type: "boolean" };
  if (kind === "array")
    return { type: "array", items: inner(v4 ? def.element : def.type) };
  if (kind === "enum")
    return {
      type: "string",
      enum: v4 ? Object.values(def.entries ?? {}) : [...(def.values ?? [])],
    };
  if (kind === "literal") {
    const values = v4 ? (def.values ?? []) : [def.value];
    return values.length === 1 ? { const: values[0] } : { enum: values };
  }
  if (["optional", "nullable", "default", "readonly", "catch"].includes(kind)) {
    return inner(def.innerType);
  }
  if (kind === "union") return { anyOf: (def.options ?? []).map(inner) };
  if (kind === "record")
    return { type: "object", additionalProperties: inner(def.valueType) };
  return {};
}

function pluginToolDefinitions() {
  const definitions = new Map();
  for (const hooks of host?.hooks ?? []) {
    if (!object(hooks.tool)) continue;
    for (const [name, definition] of Object.entries(hooks.tool)) {
      if (
        !/^[A-Za-z0-9_-]{1,48}$/.test(name) ||
        !object(definition) ||
        typeof definition.execute !== "function"
      )
        continue;
      const args = definition.args ?? definition.parameters;
      const inputSchema = zodSchema(args);
      if (inputSchema.type !== "object" || !object(inputSchema.properties))
        continue;
      definitions.set(name, {
        name,
        description: text(definition.description, 2048),
        inputSchema,
        definition,
      });
    }
  }
  return definitions;
}

function pluginToolList() {
  return [...pluginToolDefinitions().values()].map(
    ({ name, description, inputSchema }) => ({
      name,
      description,
      inputSchema,
      ...(host?.pluginReadsSkills ? { readsSkills: true } : {}),
    }),
  );
}

const SEARCH_ID = /^[a-z0-9][a-z0-9-]{0,31}$/;

function pluginSearchDefinitions() {
  const definitions = new Map();
  for (const hooks of host?.hooks ?? []) {
    if (!object(hooks.search)) continue;
    for (const [id, definition] of Object.entries(hooks.search)) {
      if (
        !SEARCH_ID.test(id) ||
        !object(definition) ||
        typeof definition.execute !== "function"
      )
        continue;
      definitions.set(id, definition);
    }
  }
  return definitions;
}

function pluginSearchList() {
  return [...pluginSearchDefinitions()].map(([id, definition]) => ({
    id,
    name: text(definition.name, 160) || id,
    ...(typeof definition.keysURL === "string" &&
    /^https?:\/\//i.test(definition.keysURL)
      ? { keysURL: definition.keysURL.slice(0, 2048) }
      : {}),
    keyOptional: definition.keyOptional === true,
    needURL: definition.url === true,
    reads: typeof definition.read === "function",
    ...(typeof definition.auth === "string" &&
    host.providers.has(text(definition.auth, 128))
      ? {
          auth: text(definition.auth, 128),
          accounts: Object.values(host.accounts)
            .filter(
              (account) => account.provider === text(definition.auth, 128),
            )
            .map((account) => account.account)
            .filter(
              (account) => typeof account === "string" && account.length <= 128,
            )
            .slice(0, 64),
        }
      : {}),
  }));
}

function pluginSearchContext(signal, context) {
  const result = {
    directory: host.storageDir,
    worktree: host.storageDir,
    abort: signal,
  };
  if (context) {
    result.getAuth = async () => {
      assertActive(signal);
      if (context.provider !== context.registration.auth?.provider) {
        throw new Error(
          "Plugin search auth provider does not match the selected account",
        );
      }
      const auth = authFor(context.provider, context.account);
      if (!auth) throw new Error("Plugin search account is signed out");
      return clone(auth);
    };
  }
  return result;
}

async function pluginSearchExecute(params, signal) {
  const id = text(params.searchId, 32);
  const definition = pluginSearchDefinitions().get(id);
  if (!definition) throw new Error("Plugin search API is unavailable");
  const authProvider =
    typeof definition.auth === "string" &&
    host.providers.has(text(definition.auth, 128))
      ? text(definition.auth, 128)
      : "";
  const query = text(params.query, 2000);
  const count = Number.isSafeInteger(params.count)
    ? Math.min(10, Math.max(1, params.count))
    : 6;
  const key = text(params.key, 4096);
  const url = text(params.url, 2048);
  let context;
  if (authProvider) {
    if (text(params.provider, 128) !== authProvider)
      throw new Error(
        "Plugin search account provider does not match its declaration",
      );
    context = contextFor({ provider: authProvider, account: params.account });
    await refresh(context, signal);
    if (!authFor(context.provider, context.account))
      throw new Error("Plugin search account is signed out");
  }
  if (!query) throw new Error("Plugin search query is empty");
  if (!authProvider && !definition.keyOptional && !key)
    throw new Error("Plugin search API key is required");
  if (!authProvider && definition.url && !url)
    throw new Error("Plugin search API address is required");
  const run = () =>
    definition.execute(
      { query, count, key: authProvider ? "" : key, url },
      pluginSearchContext(signal, context),
    );
  const result = await bounded(
    context ? inAccount(context, signal, run) : Promise.resolve().then(run),
    signal,
  );
  const pages = Array.isArray(result)
    ? result
    : Array.isArray(result?.results)
      ? result.results
      : undefined;
  if (!pages) throw new Error("Plugin search returned no result list");
  return {
    pages: pages.slice(0, count).flatMap((page) => {
      if (!object(page) || typeof page.url !== "string") return [];
      return [
        {
          title: text(page.title, 512),
          url: page.url.slice(0, 4096),
          text: text(page.text ?? page.content ?? page.snippet, 20_000),
          age: text(page.age ?? page.date, 128),
        },
      ];
    }),
  };
}

async function pluginSearchRead(params, signal) {
  const id = text(params.searchId, 32);
  const definition = pluginSearchDefinitions().get(id);
  if (!definition || typeof definition.read !== "function")
    throw new Error("Plugin search API does not read pages");
  const authProvider =
    typeof definition.auth === "string" &&
    host.providers.has(text(definition.auth, 128))
      ? text(definition.auth, 128)
      : "";
  const pageURL = text(params.page, 4096);
  const url = text(params.url, 2048);
  const key = text(params.key, 4096);
  let context;
  if (authProvider) {
    if (text(params.provider, 128) !== authProvider)
      throw new Error(
        "Plugin search account provider does not match its declaration",
      );
    context = contextFor({ provider: authProvider, account: params.account });
    await refresh(context, signal);
    if (!authFor(context.provider, context.account))
      throw new Error("Plugin search account is signed out");
  }
  if (!pageURL) throw new Error("Plugin search page URL is empty");
  if (!authProvider && !definition.keyOptional && !key)
    throw new Error("Plugin search API key is required");
  if (!authProvider && definition.url && !url)
    throw new Error("Plugin search API address is required");
  const run = () =>
    definition.read(
      { url: pageURL, key: authProvider ? "" : key, base: url },
      pluginSearchContext(signal, context),
    );
  const result = await bounded(
    context ? inAccount(context, signal, run) : Promise.resolve().then(run),
    signal,
  );
  if (typeof result === "string")
    return {
      page: { title: "", url: pageURL, text: result.slice(0, 100_000) },
    };
  if (!object(result))
    throw new Error("Plugin page reader returned invalid content");
  return {
    page: {
      title: text(result.title, 512),
      url:
        typeof result.url === "string" && /^https?:\/\//i.test(result.url)
          ? result.url.slice(0, 4096)
          : pageURL,
      text: text(result.text ?? result.content ?? result.markdown, 100_000),
    },
  };
}

function validateToolValue(schema, value, pathName = "arguments", depth = 0) {
  if (!object(schema) || depth > 32)
    throw new Error(`${pathName} schema is invalid`);
  const fail = () => {
    throw new Error(`${pathName} does not match the plugin tool schema`);
  };
  if (
    Array.isArray(schema.enum) &&
    !schema.enum.some((item) => JSON.stringify(item) === JSON.stringify(value))
  )
    fail();
  if (
    Object.hasOwn(schema, "const") &&
    JSON.stringify(schema.const) !== JSON.stringify(value)
  )
    fail();
  if (Array.isArray(schema.anyOf)) {
    let valid = false;
    for (const candidate of schema.anyOf.slice(0, 32)) {
      try {
        validateToolValue(candidate, value, pathName, depth + 1);
        valid = true;
        break;
      } catch {}
    }
    if (!valid) fail();
    return;
  }
  const type = schema.type;
  if (type === "object") {
    if (!object(value)) fail();
    const properties = object(schema.properties) ? schema.properties : {};
    const required = Array.isArray(schema.required) ? schema.required : [];
    if (
      required.some(
        (key) => typeof key !== "string" || !Object.hasOwn(value, key),
      )
    )
      fail();
    if (
      schema.additionalProperties === false &&
      Object.keys(value).some((key) => !Object.hasOwn(properties, key))
    )
      fail();
    for (const [key, child] of Object.entries(properties).slice(0, 256)) {
      if (Object.hasOwn(value, key))
        validateToolValue(child, value[key], `${pathName}.${key}`, depth + 1);
    }
  } else if (type === "array") {
    if (
      !Array.isArray(value) ||
      value.length > (schema.maxItems ?? 4096) ||
      value.length < (schema.minItems ?? 0)
    )
      fail();
    if (schema.items)
      value.forEach((item, index) =>
        validateToolValue(
          schema.items,
          item,
          `${pathName}[${index}]`,
          depth + 1,
        ),
      );
  } else if (type === "string") {
    if (
      typeof value !== "string" ||
      [...value].length < (schema.minLength ?? 0) ||
      [...value].length > (schema.maxLength ?? 65536)
    )
      fail();
  } else if (type === "integer") {
    if (!Number.isSafeInteger(value)) fail();
  } else if (type === "number") {
    if (typeof value !== "number" || !Number.isFinite(value)) fail();
  } else if (type === "boolean") {
    if (typeof value !== "boolean") fail();
  } else if (type === "null") {
    if (value !== null) fail();
  } else if (type !== undefined) {
    fail();
  }
  if (typeof value === "number") {
    if (Number.isFinite(schema.minimum) && value < schema.minimum) fail();
    if (Number.isFinite(schema.maximum) && value > schema.maximum) fail();
  }
}

async function callPluginTool(params, signal) {
  const name = text(params.name, 48);
  const tool = pluginToolDefinitions().get(name);
  if (!tool) throw new Error("Provider package does not expose this tool");
  if (!object(params.arguments))
    throw new Error("Plugin tool arguments must be an object");
  assertActive(signal);
  let args = clone(params.arguments);
  if (typeof tool.definition.args?.parse === "function") {
    args = tool.definition.args.parse(args);
  } else if (typeof tool.definition.parameters?.parse === "function") {
    args = tool.definition.parameters.parse(args);
  } else {
    validateToolValue(tool.inputSchema, args);
  }
  const skillList =
    host.pluginReadsSkills && Array.isArray(params.skills)
      ? params.skills.slice(0, 512).flatMap((skill) => {
          if (!object(skill)) return [];
          const skillName = text(skill.name, 256);
          const file = text(skill.file, 4096);
          if (!skillName || !path.isAbsolute(file)) return [];
          return [
            {
              name: skillName,
              description: text(skill.description, 2048),
              source: text(skill.source, 2048),
              manual: skill.manual === true,
              file,
            },
          ];
        })
      : null;
  const skillFiles = new Map(
    (skillList ?? []).map((skill) => [skill.name, skill.file]),
  );
  const context = {
    abort: signal,
    signal,
    agent: text(params.context?.agent, 128),
    sessionID: text(params.context?.sessionId, 256),
    messageID: text(params.context?.messageId, 256),
    callID: text(params.context?.callId, 256),
    directory: host.storageDir,
    worktree: host.storageDir,
    metadata: object(params.context?.metadata)
      ? clone(params.context.metadata)
      : {},
    ...(host.pluginReadsSkills
      ? {
          skills:
            skillList?.map(({ file: _file, ...skill }) =>
              Object.freeze(skill),
            ) ?? null,
          skillsError: skillList
            ? ""
            : text(params.skillsError, 1024) ||
              "the Library's skills couldn't be read",
          async readSkill(skillName) {
            if (!skillList) {
              throw new Error(
                text(params.skillsError, 1024) ||
                  "the Library's skills couldn't be read",
              );
            }
            const file = skillFiles.get(String(skillName));
            if (!file)
              throw new Error(
                `no skill ${String(skillName)} is given to this agent`,
              );
            const expectedRoot = text(params.skillsRoot, 4096);
            if (!path.isAbsolute(expectedRoot))
              throw new Error("the Library's skills directory is unavailable");
            const root = await fs.promises.realpath(expectedRoot);
            const real = await fs.promises.realpath(file);
            if (!real.startsWith(`${root}${path.sep}`))
              throw new Error(
                `${String(skillName)}'s SKILL.md is outside the Library skills directory`,
              );
            const stat = await fs.promises.stat(real);
            if (!stat.isFile() || stat.size > 1 << 20)
              throw new Error(
                `${String(skillName)}'s SKILL.md is over 1 MB or unreadable`,
              );
            return fs.promises.readFile(real, "utf8");
          },
        }
      : {}),
  };
  const result = await bounded(
    Promise.resolve().then(() => tool.definition.execute(args, context)),
    signal,
  );
  const output = result === undefined ? null : result;
  if (Buffer.byteLength(JSON.stringify(output)) > MAX_RESPONSE_BYTES) {
    throw new Error("Plugin tool result exceeded its size limit");
  }
  return output;
}

async function magpieGatewayOnRequest(params, signal) {
  if (!host.gatewayModules.length) {
    throw new Error("Magpie gateway hooks were not installed or approved");
  }
  if (
    !object(params.body) ||
    Buffer.byteLength(JSON.stringify(params.body)) > MAX_GATEWAY_REQUEST_BYTES
  ) {
    throw new Error(
      "Gateway hook request body is invalid or exceeds its size limit",
    );
  }
  let body = clone(params.body);
  const baseContext = object(params.context) ? clone(params.context) : {};
  const requestId = text(params.requestId, 128) || randomUUID();
  const run = {
    plugins: [],
    requestHooks: [],
    expires: Date.now() + 15 * 60 * 1000,
  };
  if (gatewayRuns.size >= 64) {
    const expired = [...gatewayRuns.entries()].find(
      ([, item]) => item.expires <= Date.now(),
    );
    gatewayRuns.delete(expired?.[0] ?? gatewayRuns.keys().next().value);
  }
  const gatewayModules = host.gatewayModules.filter(
    (hook) => hook.kind === "gateway",
  );
  const gatewayChainSignal = AbortSignal.any([
    signal,
    AbortSignal.timeout(
      magpieGatewayChainTimeout(
        gatewayModules.map((hook) => magpieGatewayHookTimeout(hook.options)),
      ),
    ),
  ]);
  for (const hook of host.gatewayModules) {
    if (signal.aborted) break;
    if (hook.kind === "gateway" && gatewayChainSignal.aborted) continue;
    let rejection;
    const context = {
      ...clone(baseContext),
      options: clone(hook.options),
      signal,
      state: {},
      report: (code, count = 0) => {
        if (
          signal.aborted ||
          ![
            "ready",
            "empty",
            "unbound",
            "unauthorized",
            "unavailable",
            "invalid",
            "skipped",
          ].includes(code)
        )
          return;
        context.reported = {
          code,
          bytes:
            Number.isSafeInteger(count) && count >= 0 && count <= 32768
              ? count
              : 0,
        };
      },
      reject: (status, message) => {
        if (!Number.isInteger(status) || status < 400 || status > 599) {
          throw new Error("Gateway hook rejection status must be 400–599");
        }
        rejection = {
          status,
          message:
            text(message, 512) || "Request rejected by a Magpie gateway hook",
        };
        throw new Error("gateway hook rejected the request");
      },
    };
    const pluginRun = { hook, context, out: false, account: undefined };
    run.plugins.push(pluginRun);
    if (typeof hook.hooks.onRequest !== "function") continue;
    const hookSignal =
      hook.kind === "gateway"
        ? AbortSignal.any([
            gatewayChainSignal,
            AbortSignal.timeout(magpieGatewayHookTimeout(hook.options)),
          ])
        : AbortSignal.any([
            signal,
            AbortSignal.timeout(magpieMiddlewareHookTimeout("onRequest")),
          ]);
    context.signal = hookSignal;
    let result;
    try {
      result = await bounded(
        Promise.resolve().then(() =>
          hook.hooks.onRequest(clone(body), context),
        ),
        hookSignal,
      );
    } catch (error) {
      if (rejection) return { action: "reject", ...rejection };
      await send({
        event: "log",
        level: "warn",
        message: `Magpie ${hook.kind} onRequest failed: ${publicError(error, { body })}`,
      }).catch(() => {});
      if (hookSignal.aborted && !signal.aborted) pluginRun.out = true;
      continue;
    }
    if (rejection) return { action: "reject", ...rejection };
    try {
      const accepted = acceptMagpieRequestBody(
        body,
        result,
        MAX_GATEWAY_REQUEST_BYTES,
        { protectRoutingFields: hook.kind === "gateway" },
      );
      if (accepted.accepted) body = accepted.body;
    } catch (error) {
      await send({
        event: "log",
        level: "warn",
        message: `Magpie ${hook.kind} onRequest result ignored: ${publicError(error, { body })}`,
      }).catch(() => {});
      continue;
    }
    if (hook.kind === "gateway") run.requestHooks.push(pluginRun);
  }
  gatewayRuns.set(requestId, run);
  return { action: "continue", body, requestId };
}

async function magpieGatewayHook(params, signal, hookName) {
  if (!host.gatewayModules.length) return { results: [] };
  const signInEvent =
    hookName === "onSignIn"
      ? normalizeMagpieSignInEvent(params.event)
      : undefined;
  if (hookName === "onSignIn" && !signInEvent) return { results: [] };
  const hookPayload = hookName === "onSignIn" ? signInEvent : params.payload;
  const payload =
    hookPayload === null ? null : object(hookPayload) ? clone(hookPayload) : {};
  const context = object(params.context) ? clone(params.context) : {};
  const requestId = text(params.requestId, 128);
  const run = requestId ? gatewayRuns.get(requestId) : undefined;
  const responseModules =
    hookName === "onResponse"
      ? (run?.plugins.filter(
          ({ hook, out }) =>
            !out &&
            ((hook.kind === "middleware" && context.streaming !== true) ||
              run.requestHooks.some(
                (requestHook) => requestHook.hook === hook,
              )),
        ) ?? [])
      : (run?.plugins ??
        host.gatewayModules
          .filter((hook) => hookName !== "onSignIn" || hook.kind === "gateway")
          .map((hook) => ({
            hook,
            out: false,
            account: undefined,
            context: {
              ...clone(context),
              options: clone(hook.options),
              signal,
              state: {},
            },
          })));
  const modules =
    hookName === "onResponse"
      ? responseModules
          .slice()
          .sort((left, right) =>
            left.hook.kind === right.hook.kind
              ? 0
              : left.hook.kind === "middleware"
                ? -1
                : 1,
          )
      : responseModules;
  const gatewayModules = modules.filter(({ hook }) => hook.kind === "gateway");
  const gatewayChainSignal = AbortSignal.any([
    signal,
    AbortSignal.timeout(
      magpieGatewayChainTimeout(
        gatewayModules.map(({ hook }) =>
          magpieGatewayHookTimeout(hook.options),
        ),
      ),
    ),
  ]);
  const results = [];
  let responsePayload = payload;
  for (const pluginRun of modules) {
    const { hook: module, context: sharedContext } = pluginRun;
    if (signal.aborted) break;
    if (pluginRun.out) continue;
    if (module.kind === "gateway" && gatewayChainSignal.aborted) continue;
    const hook = module.hooks[hookName];
    if (typeof hook !== "function") continue;
    if (
      hookName === "onEvent" &&
      module.events.length &&
      !module.events.includes(context.event)
    )
      continue;
    const timeout =
      module.kind === "gateway"
        ? magpieGatewayHookTimeout(module.options)
        : magpieMiddlewareHookTimeout(hookName);
    const hookSignal = AbortSignal.any([
      module.kind === "gateway" ? gatewayChainSignal : signal,
      AbortSignal.timeout(timeout),
    ]);
    Object.assign(sharedContext, context, { signal: hookSignal });
    if (hookName === "onAccount") {
      pluginRun.account = clone(payload);
      sharedContext.account = clone(payload);
    } else if (pluginRun.account !== undefined) {
      // The per-attempt `context` includes the client's Agent/account kind.
      // Keep Magpie's selected subscription account across callbacks in this
      // run instead of allowing that generic context field to overwrite it.
      sharedContext.account = clone(pluginRun.account);
    }
    if (hookName === "onProvider")
      sharedContext.provider = clone(context.provider);
    try {
      const result = await bounded(
        Promise.resolve().then(() =>
          hook(
            clone(hookName === "onResponse" ? responsePayload : payload),
            sharedContext,
          ),
        ),
        hookSignal,
      );
      const resultEntry =
        result === undefined
          ? { defined: false }
          : { defined: true, value: clone(result) };
      if (hookName === "onResponse") {
        resultEntry.kind = module.kind;
      }
      results.push(resultEntry);
      if (hookName === "onResponse" && module.kind === "middleware") {
        if (result === undefined) {
          // Keep the response unchanged.
        } else if (object(result)) {
          responsePayload = clone(result);
        }
      }
      if (hookName === "onAccount" && object(result) && result.skip === true) {
        break;
      }
    } catch (error) {
      await send({
        event: "log",
        level: "warn",
        message: `Magpie ${module.kind} ${hookName} failed: ${publicError(error, payload)}`,
      }).catch(() => {});
      results.push({ kind: module.kind, failed: true });
      if (hookSignal.aborted && !signal.aborted) pluginRun.out = true;
    }
  }
  return { results };
}

function magpieStrategyList() {
  const strategies = [];
  for (const module of host.gatewayModules) {
    for (const name of module.strategyNames ?? []) {
      strategies.push({
        pluginId: host.pluginId,
        name: `${host.pluginId}/${name}`,
      });
    }
  }
  return { strategies };
}

async function magpieStrategyOrder(params, signal) {
  const name = text(params.name, 128);
  const prefix = `${host.pluginId}/`;
  if (!name.startsWith(prefix))
    throw new Error("Plugin strategy name belongs to another plugin");
  const strategyName = name.slice(prefix.length);
  const module = host.gatewayModules.find((candidate) =>
    candidate.strategyNames?.includes(strategyName),
  );
  const definition = module?.strategies?.[strategyName];
  if (!module || !definition)
    throw new Error("Magpie plugin strategy is unavailable");
  const seats = Array.isArray(params.seats) ? params.seats.slice(0, 64) : [];
  if (
    seats.length !== (Array.isArray(params.seats) ? params.seats.length : 0)
  ) {
    throw new Error("Magpie strategy seat count exceeds its limit");
  }
  if (seats.some((seat) => !object(seat)))
    throw new Error("Magpie strategy seats are invalid");
  const strategy =
    typeof definition === "function" ? definition : definition.order;
  if (typeof strategy !== "function")
    throw new Error("Magpie strategy exports no order function");
  const result = await bounded(
    Promise.resolve().then(() =>
      strategy(text(params.pool, 128), clone(seats), clone(module.options)),
    ),
    signal,
  );
  const order = Array.isArray(result)
    ? result
    : object(result)
      ? result.order
      : undefined;
  if (!Array.isArray(order) || order.length !== seats.length) {
    throw new Error("Magpie strategy returned an invalid seat order");
  }
  const seen = new Set();
  const normalized = order.map((index) => {
    if (
      !Number.isSafeInteger(index) ||
      index < 0 ||
      index >= seats.length ||
      seen.has(index)
    ) {
      throw new Error(
        "Magpie strategy order contains an invalid or duplicate seat index",
      );
    }
    seen.add(index);
    return index;
  });
  if (seen.size !== seats.length)
    throw new Error("Magpie strategy order omits a seat");
  return { order: normalized };
}

async function magpieUsage(params, signal) {
  const row = object(params.row) ? clone(params.row) : {};
  const results = [];
  for (const module of host.gatewayModules) {
    if (typeof module.onUsage !== "function") continue;
    const hookSignal = AbortSignal.any([
      signal,
      AbortSignal.timeout(magpieMiddlewareHookTimeout("onUsage")),
    ]);
    try {
      // The caller supplies a strict allowlist row without prompt, headers,
      // body, session IDs, errors or request IDs.
      await bounded(
        Promise.resolve().then(() =>
          module.onUsage(row, clone(module.options)),
        ),
        hookSignal,
      );
      results.push({ delivered: true });
    } catch (error) {
      await send({
        event: "log",
        level: "warn",
        message: `Magpie ${module.kind} onUsage failed: ${publicError(error, row)}`,
      }).catch(() => {});
      results.push({ delivered: false });
    }
  }
  return { results };
}

function finishGatewayRun(params) {
  const requestId = text(params.requestId, 128);
  if (requestId) gatewayRuns.delete(requestId);
  return { closed: true };
}

function optionSchema(option) {
  if (!object(option)) return undefined;
  const key = text(option.key, 64);
  if (!/^[A-Za-z0-9_-]{1,40}$/.test(key)) return undefined;
  const localized = (value, max) => {
    if (!object(value)) return undefined;
    const out = {};
    for (const [language, word] of Object.entries(value).slice(0, 16)) {
      if (
        /^[A-Za-z0-9_-]{1,16}$/.test(language) &&
        typeof word === "string" &&
        word.trim()
      ) {
        out[language] = word.trim().slice(0, max);
      }
    }
    return Object.keys(out).length ? out : undefined;
  };
  const label = text(option.label, 60);
  if (!label) return undefined;
  const labels = localized(option.labels, 60);
  const descriptions = localized(option.descriptions, 300);
  const confirms = localized(option.confirms, 300);
  return {
    key,
    label,
    ...(typeof option.description === "string" && option.description.trim()
      ? { description: option.description.trim().slice(0, 300) }
      : {}),
    default: option.default === true,
    ...(typeof option.confirm === "string" && option.confirm.trim()
      ? { confirm: option.confirm.trim().slice(0, 300) }
      : {}),
    ...(labels ? { labels } : {}),
    ...(descriptions ? { descriptions } : {}),
    ...(confirms ? { confirms } : {}),
    ...(option.filtersModels === true ? { filtersModels: true } : {}),
    ...(option.placement === "top" ? { placement: "top" } : {}),
  };
}

function info() {
  return {
    protocolVersion: 1,
    runtime: {
      name: globalThis.Bun ? "bun" : "node",
      version: globalThis.Bun?.version ?? process.versions.node,
    },
    tools: pluginToolList(),
    providers: [...host.providers].map(([id, entry]) => {
      const data = providerData(id);
      return {
        id,
        name: data.name,
        searches: data.searches === true,
        ...(host.magpieProviderRisks.get(id)
          ? { risk: host.magpieProviderRisks.get(id) }
          : {}),
        methods: (Array.isArray(entry.auth.methods)
          ? entry.auth.methods
          : []
        ).map(methodSchema),
        options: (Array.isArray(entry.auth.options) ? entry.auth.options : [])
          .map(optionSchema)
          .filter(
            (option, index, options) =>
              option &&
              options.findIndex(
                (candidate) => candidate?.key === option.key,
              ) === index,
          )
          .slice(0, 16),
        models: normalizeModels(data.models, id),
        accounts: Object.values(host.accounts)
          .filter((account) => account.provider === id)
          .map(({ account, auth }) => ({
            id: account,
            type: auth.type,
            authenticated: true,
          })),
        capabilities: [
          ...(entry.auth.methods?.length ? ["login"] : []),
          ...(entry.providerHook?.models ||
          entry.auth.models ||
          Object.keys(data.models).length
            ? ["models"]
            : []),
          "transport",
          ...(typeof entry.auth.usage === "function" ? ["quota"] : []),
          ...(typeof entry.auth.refresh === "function" &&
          entry.auth.keepAlive !== false
            ? ["keepAlive"]
            : []),
          ...(typeof entry.auth.checkin === "function" ? ["checkin"] : []),
          // auth.calls can import provider-side history, while
          // magpie.usage can report calls made outside this gateway.
          "calls",
        ],
      };
    }),
  };
}

function getMethod(context, params, expected) {
  const methods = context.registration.auth.methods ?? [];
  const index = Number.isInteger(params.method)
    ? params.method
    : methods.findIndex((method) => method.type === expected);
  const method = methods[index];
  if (!method || method.type !== expected)
    throw new Error(`Provider plugin has no ${expected} authorization method`);
  const inputs = object(params.inputs) ? clone(params.inputs) : {};
  for (const prompt of method.prompts ?? []) {
    if (typeof prompt.condition === "function" && !prompt.condition(inputs))
      continue;
    if (object(prompt.when)) {
      const match = inputs[prompt.when.key] === prompt.when.value;
      if (prompt.when.op === "eq" ? !match : match) continue;
    }
    if (
      typeof prompt.validate === "function" &&
      inputs[prompt.key] !== undefined
    ) {
      const reason = prompt.validate(String(inputs[prompt.key]));
      if (typeof reason === "string" && reason)
        throw new Error(reason.slice(0, 512));
    }
    if (
      prompt.type === "select" &&
      inputs[prompt.key] !== undefined &&
      !prompt.options?.some(
        (option) => String(option.value) === String(inputs[prompt.key]),
      )
    ) {
      throw new Error(`Invalid choice for ${text(prompt.key)}`);
    }
  }
  return { method, inputs };
}

function saved(context) {
  return {
    ok: true,
    provider: context.provider,
    account: context.account,
    authenticated: true,
  };
}

async function authorize(params, signal) {
  const context = contextFor(params);
  const { method, inputs } = getMethod(context, params, "oauth");
  const authorizeHook =
    typeof method.authorize === "function"
      ? method.authorize
      : context.registration.auth.authorize;
  if (typeof authorizeHook !== "function")
    throw new Error("Provider plugin OAuth method has no authorize hook");
  const controller = new AbortController();
  const cancel = () => controller.abort();
  signal.addEventListener("abort", cancel, { once: true });
  let result;
  try {
    result = await inAccount(context, controller.signal, () =>
      authorizeHook(method.prompts?.length ? inputs : undefined, {
        signal: controller.signal,
      }),
    );
  } finally {
    signal.removeEventListener("abort", cancel);
  }
  if (result?.type === "failed" || result?.ok === false)
    throw new Error(
      text(result.error, 512) || "Provider plugin sign-in failed",
    );
  if (typeof result?.callback !== "function")
    throw new Error("Provider plugin authorization returned no callback");
  const session = randomUUID();
  sessions.set(session, {
    context,
    authorization: result,
    controller,
    expires: Date.now() + 10 * 60 * 1000,
  });
  return {
    ok: true,
    session,
    url: typeof result.url === "string" ? result.url : "",
    instructions:
      typeof result.instructions === "string" ? result.instructions : "",
    method: result.method === "code" ? "code" : "auto",
    opened: result.opened === true,
    ...(loginPrompt(result.prompt)
      ? { prompt: loginPrompt(result.prompt) }
      : {}),
  };
}

async function callback(params, signal) {
  const id = text(params.session);
  const session = sessions.get(id);
  if (!session || session.completing || session.expires < Date.now())
    throw new Error(
      "Provider plugin authorization session is absent, expired, or already completing",
    );
  session.completing = true;
  const stop = () => session.controller.abort();
  signal.addEventListener("abort", stop, { once: true });
  let keepSession = false;
  try {
    const { context, authorization, controller } = session;
    const code =
      authorization.method === "code" ? String(params.code ?? "") : undefined;
    if (code !== undefined && Buffer.byteLength(code) > 8192)
      throw new Error(
        "Provider plugin sign-in response exceeds its size limit",
      );
    const result = await inAccount(
      context,
      controller.signal,
      () => authorization.callback(code, { signal: controller.signal }),
      { cancelled: () => sessions.get(id) !== session },
    );
    assertActive(controller.signal);
    if (sessions.get(id) !== session) throw aborted();
    if (result?.type === "prompt" || result?.type === "auth") {
      const prompt =
        result?.type === "prompt" ? loginPrompt(result.prompt) : undefined;
      if (result?.type === "prompt" && !prompt)
        throw new Error("Provider plugin returned an invalid sign-in prompt");
      session.completing = false;
      session.expires = Date.now() + 10 * 60 * 1000;
      keepSession = true;
      return {
        ok: true,
        pending: true,
        session: id,
        ...(prompt ? { prompt } : {}),
        ...(typeof result.url === "string" ? { url: result.url } : {}),
        ...(typeof result.instructions === "string"
          ? { instructions: result.instructions }
          : {}),
        ...(result.method === "auto" || result.method === "code"
          ? { method: result.method }
          : {}),
      };
    }
    if (result?.type !== "success" && result?.type !== "oauth")
      throw new Error(
        text(result?.error, 512) || "Provider plugin sign-in failed",
      );
    const current = authFor(context.provider, context.account);
    if (hasAuthCredentials(result))
      keepAuth(context.provider, context.account, result, {
        signal: controller.signal,
      });
    else if (!validAuth(current))
      throw new Error(
        "Provider plugin sign-in completed without saving credentials",
      );
    return saved(context);
  } finally {
    signal.removeEventListener("abort", stop);
    if (!keepSession) sessions.delete(id);
  }
}

async function cancelSignIn(params) {
  const id = text(params.session);
  const session = sessions.get(id);
  if (session) {
    sessions.delete(id);
    session.controller.abort();
  }
  return { ok: true, cancelled: true };
}

async function apiKey(params, signal) {
  const context = contextFor(params);
  const { method, inputs } = getMethod(context, params, "api");
  const suppliedKey = text(params.key, 4096) || text(inputs.key, 4096);
  if (suppliedKey) inputs.key = suppliedKey;
  let result =
    typeof method.authorize === "function"
      ? await inAccount(context, signal, () =>
          method.authorize(inputs, { signal }),
        )
      : { type: "success", key: suppliedKey };
  if (
    result?.type === "success" &&
    !("key" in result) &&
    !("access" in result) &&
    !("refresh" in result)
  ) {
    const current = authFor(context.provider, context.account);
    if (validAuth(current)) return saved(context);
  }
  if (
    result?.type !== "success" &&
    validAuth(authFor(context.provider, context.account))
  )
    return saved(context);
  if (result?.type !== "success")
    throw new Error(
      text(result?.error, 512) || "Provider plugin API key sign-in failed",
    );
  if (!("key" in result) && !("access" in result) && !("refresh" in result))
    result = { ...result, key: suppliedKey };
  if (hasAuthCredentials(result))
    keepAuth(context.provider, context.account, result, { signal });
  else if (!validAuth(authFor(context.provider, context.account)))
    throw new Error(
      "Provider plugin API key sign-in completed without saving credentials",
    );
  return saved(context);
}

async function importAccounts(params, signal) {
  const context = contextFor(params);
  if (object(params.auth)) {
    keepAuth(context.provider, context.account, params.auth, { signal });
    return saved(context);
  }
  const hook = context.registration.auth.import;
  if (typeof hook !== "function")
    throw new Error("Provider plugin has no account import hook");
  const texts = (Array.isArray(params.texts) ? params.texts : []).filter(
    (value) => typeof value === "string",
  );
  const result = await inAccount(context, signal, () =>
    hook(texts, { signal }),
  );
  const list = (Array.isArray(result) ? result : [result]).slice(0, 100);
  const accounts = [];
  for (const value of list) {
    assertActive(signal);
    if (value?.type !== "success")
      throw new Error(
        text(value?.error, 512) || "Provider plugin account import failed",
      );
    const account =
      list.length === 1
        ? context.account
        : `${context.account}#${randomUUID()}`;
    keepAuth(context.provider, account, value, { signal });
    accounts.push(account);
  }
  return {
    ok: true,
    provider: context.provider,
    account: accounts[0],
    accounts,
    authenticated: accounts.length > 0,
  };
}

async function refresh(context, signal, force = false) {
  const auth = authFor(context.provider, context.account);
  const hook = context.registration.auth.refresh;
  const lead = Number.isFinite(context.registration.auth.refreshLead)
    ? Math.max(0, context.registration.auth.refreshLead)
    : 5 * 60 * 1000;
  const expires = Number(auth?.expires ?? auth?.expiresAt);
  const expiresAt = Number.isFinite(expires)
    ? expires < 1e11
      ? expires * 1000
      : expires
    : undefined;
  if (
    !auth ||
    typeof hook !== "function" ||
    auth.type !== "oauth" ||
    (!force && (!Number.isFinite(expiresAt) || expiresAt > Date.now() + lead))
  )
    return;
  if (refreshes.has(context.key))
    return bounded(refreshes.get(context.key), signal);
  const renewal = inAccount(context, signal, async () => {
    const result = await hook(clone(auth), providerData(context.provider), {
      signal,
    });
    assertActive(signal);
    const next = hasAuthCredentials(result)
      ? normalizeAuth(result, auth)
      : authFor(context.provider, context.account);
    if (!validAuth(next))
      throw new Error("Provider plugin did not return refreshed credentials");
    if (next !== auth)
      keepAuth(context.provider, context.account, next, {
        signal,
        expected: auth,
        merge: true,
      });
  });
  refreshes.set(context.key, renewal);
  try {
    await renewal;
  } finally {
    if (refreshes.get(context.key) === renewal) refreshes.delete(context.key);
  }
}

async function keepAlive(params, signal) {
  const context = contextFor(params);
  const auth = authFor(context.provider, context.account);
  if (!auth) throw new Error("Provider plugin account is not signed in");
  const hook = context.registration.auth.refresh;
  const expires = Number(auth.expires ?? auth.expiresAt);
  const expiresAt = Number.isFinite(expires)
    ? expires < 1e11
      ? expires * 1000
      : expires
    : undefined;
  const lead = Number.isFinite(context.registration.auth.refreshLead)
    ? Math.max(0, context.registration.auth.refreshLead)
    : 5 * 60 * 1000;
  const due =
    typeof hook === "function" &&
    context.registration.auth.keepAlive !== false &&
    Number.isFinite(expiresAt) &&
    Date.now() + lead >= expiresAt;
  if (!due)
    return {
      due: false,
      renewed: false,
      waiting: false,
      gone: false,
      error: "",
    };
  try {
    await refresh(context, signal, true);
    const current = authFor(context.provider, context.account);
    const renewed = JSON.stringify(current) !== JSON.stringify(auth);
    return { due: true, renewed, waiting: false, gone: false, error: "" };
  } catch (error) {
    if (signal?.aborted) throw error;
    return {
      due: true,
      renewed: false,
      waiting: false,
      gone: false,
      error: publicError(error),
    };
  }
}

async function optionsFor(context, signal) {
  await refresh(context, signal);
  const auth = authFor(context.provider, context.account);
  const fingerprint = JSON.stringify(auth);
  const cached = loaders.get(context.key);
  if (cached?.fingerprint === fingerprint) return cached.options;
  const loader = context.registration.auth.loader;
  const options =
    typeof loader === "function"
      ? ((await inAccount(context, signal, () =>
          loader(
            async () => authFor(context.provider, context.account),
            providerData(context.provider),
            { signal },
          ),
        )) ?? {})
      : {};
  assertActive(signal);
  const kept = { ...options };
  if (!kept.apiKey && auth?.type === "api") kept.apiKey = auth.key;
  loaders.set(context.key, {
    fingerprint: JSON.stringify(authFor(context.provider, context.account)),
    options: kept,
  });
  return kept;
}

function modelTag(value) {
  if (typeof value !== "string") return "";
  return Array.from(
    value
      .replace(/\s+/g, " ")
      .replace(/[\p{Cc}\p{Cf}]/gu, "")
      .trim(),
  )
    .slice(0, 16)
    .join("")
    .trim();
}

function modelAnnotationKey(provider, account, model) {
  return JSON.stringify([provider, account ?? "", model.toLowerCase()]);
}

function modelAnnotations(provider, account, model) {
  const normalizedModel = model.toLowerCase();
  const modelIds = [normalizedModel];
  const sizeAt = normalizedModel.lastIndexOf("@");
  if (sizeAt > 0) modelIds.push(normalizedModel.slice(0, sizeAt));
  const tagKey = modelIds
    .map((id) => JSON.stringify([provider, id]))
    .find((key) => host.magpieModelTags.has(key));
  const tagged = tagKey !== undefined;
  let load;
  const accountKeys = account ? [account, ""] : [""];
  for (const loadAccount of accountKeys) {
    for (const modelId of modelIds) {
      const key = modelAnnotationKey(provider, loadAccount, modelId);
      const annotation = host.magpieModelLoads.get(key);
      if (!annotation) continue;
      if (annotation.expiresAt <= Date.now()) {
        host.magpieModelLoads.delete(key);
        continue;
      }
      load = annotation.value;
      break;
    }
    if (load !== undefined) break;
  }
  return {
    tag: tagged ? host.magpieModelTags.get(tagKey) : undefined,
    load,
    tagged,
  };
}

function normalizeModels(value, provider, account, includeListedTag = false) {
  const models = object(value) && object(value.models) ? value.models : value;
  const entries = Array.isArray(models)
    ? models.map((model, index) => [String(index), model])
    : object(models)
      ? Object.entries(models)
      : [];
  const out = [];
  for (const [key, value] of entries.slice(0, 512)) {
    const model =
      typeof value === "string" ? { id: value } : object(value) ? value : {};
    const id = text(model.id ?? key);
    if (!id) continue;
    const annotations = modelAnnotations(provider, account, id);
    const listedTag = modelTag(model.tag);
    const normalized = {
      ...clone(model),
      id,
      name: text(model.name, 256) || id,
      tag: modelTag(annotations.tagged ? annotations.tag : model.tag),
      ...(annotations.load !== undefined ? { load: annotations.load } : {}),
      ownedBy: provider,
    };
    delete normalized.__ccSwitchMagpieListedTag;
    if (includeListedTag) normalized.__ccSwitchMagpieListedTag = listedTag;
    out.push(normalized);
  }
  return out;
}

async function models(params, signal) {
  const context = contextFor(params);
  await refresh(context, signal);
  const given = providerData(context.provider);
  const providerHook = context.registration.providerHook?.models;
  const authHook = context.registration.auth.models;
  const result =
    typeof providerHook === "function"
      ? await inAccount(context, signal, () =>
          providerHook(given, {
            auth: authFor(context.provider, context.account),
            signal,
            account: context.account,
            force: params.force === true,
            allowNetwork: params.allowNetwork !== false,
          }),
        )
      : typeof authHook === "function"
        ? await inAccount(context, signal, () =>
            authHook(
              async () => authFor(context.provider, context.account),
              given,
              {
                signal,
                account: context.account,
                force: params.force === true,
                allowNetwork: params.allowNetwork !== false,
              },
            ),
          )
        : given.models;
  return {
    models: normalizeModels(result, context.provider, context.account, true),
    searches: providerData(context.provider).searches === true,
  };
}

function timestamp(value) {
  if (typeof value === "number" && Number.isFinite(value)) {
    const date = new Date(value < 1e11 ? value * 1000 : value);
    return Number.isFinite(date.getTime()) ? date.toISOString() : null;
  }
  if (typeof value === "string" && Number.isFinite(Date.parse(value)))
    return new Date(value).toISOString();
  return null;
}

function normalizeUsageActions(actions) {
  if (!Array.isArray(actions)) return [];
  const seen = new Set();
  const normalized = [];
  for (const action of actions) {
    if (!object(action)) continue;
    const id = text(action.id, 40);
    const label = text(action.label, 40);
    if (!/^[a-z0-9_-]{1,40}$/.test(id) || !label || seen.has(id)) continue;
    seen.add(id);
    normalized.push({
      id,
      label,
      ...(text(action.confirm, 300)
        ? { confirm: text(action.confirm, 300) }
        : {}),
    });
    if (normalized.length >= 4) break;
  }
  return normalized;
}

function gatewaySignInHooksAvailable() {
  return host.gatewayModules.some(
    (module) =>
      module.kind === "gateway" && typeof module.hooks.onSignIn === "function",
  );
}

function emitKnownSignInState(context, state, endsAt) {
  if (!gatewaySignInHooksAvailable()) return false;
  const event = normalizeMagpieSignInEvent({
    provider: context.provider,
    providerName:
      text(providerData(context.provider).name, 200) || context.provider,
    account: context.account,
    state,
    ...(endsAt ? { endsAt } : {}),
  });
  const due = event && host.signInAlerts?.observe(event);
  if (!due) return false;
  const signal = AbortSignal.timeout(
    magpieGatewayChainTimeout(
      host.gatewayModules
        .filter((module) => module.kind === "gateway")
        .map((module) => magpieGatewayHookTimeout(module.options)),
    ),
  );
  void magpieGatewayHook({ event: due }, signal, "onSignIn").catch((error) => {
    void send({
      event: "log",
      level: "warn",
      message: `Magpie gateway onSignIn failed: ${publicError(error)}`,
    }).catch(() => {});
  });
  return true;
}

async function usage(params, signal) {
  const context = contextFor(params);
  await refresh(context, signal);
  const hook = context.registration.auth.usage;
  if (typeof hook !== "function")
    throw new Error("Provider plugin does not provide usage");
  const result = await inAccount(context, signal, () =>
    hook(
      async () => authFor(context.provider, context.account),
      providerData(context.provider),
      { signal },
    ),
  );
  if (!object(result))
    throw new Error("Provider plugin returned invalid usage");
  if (result.signIn === "expired") {
    emitKnownSignInState(context, "signed-out");
  } else if (!result.error) {
    host.signInAlerts?.markUsable(context.provider, context.account);
  }
  const actions = normalizeUsageActions(result.actions);
  usageActions.set(context.key, new Set(actions.map((action) => action.id)));
  if (Array.isArray(result.tiers) && typeof result.success === "boolean")
    return {
      ...result,
      actions,
      tool: context.provider,
      queriedAt: Date.now(),
    };
  const tiers = [];
  for (const window of (Array.isArray(result.windows)
    ? result.windows
    : []
  ).slice(0, 64)) {
    // A window without a share is unknown. It must never be displayed as 0%.
    if (!Number.isFinite(window?.used)) continue;
    const name = text(window.name, 64);
    if (!name) continue;
    tiers.push({
      name,
      utilization: Math.min(100, Math.max(0, window.used)),
      resetsAt:
        timestamp(window.resetsAt) ??
        (Number.isFinite(window.resetSecs)
          ? new Date(Date.now() + window.resetSecs * 1000).toISOString()
          : null),
      ...(Number.isFinite(window.span) && window.span > 0
        ? { paceWindow: { seconds: Math.round(window.span) } }
        : {}),
    });
  }
  return {
    tool: context.provider,
    credentialStatus: result.signIn === "expired" ? "expired" : "valid",
    credentialMessage: result.error ? text(result.error, 512) : null,
    success: !result.error,
    tiers,
    extraUsage: null,
    planName: text(result.plan, 200) || undefined,
    error: result.error ? text(result.error, 512) : null,
    actions,
    queriedAt: Date.now(),
  };
}

async function providerAction(params, signal) {
  const context = contextFor(params);
  const id = text(params.id, 40);
  const permitted = usageActions.get(context.key);
  if (!permitted?.has(id))
    throw new Error(
      "Plugin action was not offered in this account's latest usage result",
    );
  const hook = context.registration.auth.action;
  if (typeof hook !== "function")
    throw new Error("Provider plugin does not provide account actions");
  await refresh(context, signal);
  const result = await inAccount(context, signal, () =>
    hook(
      async () => authFor(context.provider, context.account),
      providerData(context.provider),
      { id, signal },
    ),
  );
  const url = typeof result?.url === "string" ? result.url.trim() : "";
  if (url) {
    let parsed;
    try {
      parsed = new URL(url);
    } catch {
      throw new Error("Provider plugin returned an invalid action URL");
    }
    if (parsed.protocol !== "https:" || parsed.username || parsed.password)
      throw new Error(
        "Provider plugin action URL must use HTTPS and contain no credentials",
      );
  }
  return { message: text(result?.message, 300), ...(url ? { url } : {}) };
}

async function checkin(params, signal) {
  const context = contextFor(params);
  if (!authFor(context.provider, context.account))
    throw new Error("Provider plugin account is not signed in");
  await refresh(context, signal);
  const hook = context.registration.auth.checkin;
  if (typeof hook !== "function")
    throw new Error("Provider plugin has no checkin hook");
  const result = await inAccount(context, signal, () =>
    hook(
      async () => authFor(context.provider, context.account),
      providerData(context.provider),
    ),
  );
  const outcomes = new Set([
    "claimed",
    "done",
    "ineligible",
    "inactive",
    "captcha",
    "action_required",
    "failed",
  ]);
  const outcome = outcomes.has(result?.outcome) ? result.outcome : "failed";
  const untilNumber =
    typeof result?.until === "number"
      ? result.until
      : typeof result?.until === "string"
        ? Date.parse(result.until)
        : NaN;
  const until =
    Number.isFinite(untilNumber) && untilNumber > 0
      ? new Date(untilNumber).toISOString()
      : "";
  return {
    outcome,
    credit: Number.isFinite(result?.credit) ? Math.max(0, result.credit) : 0,
    streak: Number.isFinite(result?.streak)
      ? Math.max(0, Math.round(result.streak))
      : 0,
    message: text(result?.message, 512),
    until,
  };
}

function normalizeOutsideCallRows(rawCalls, since = 0) {
  const callText = (value, max) =>
    typeof value === "string" ? value.slice(0, max) : "";
  const normalized = [];
  for (const item of (Array.isArray(rawCalls) ? rawCalls : []).slice(0, 2000)) {
    if (!object(item)) continue;
    const rid = callText(item.rid, 200);
    const timestamp =
      typeof item.t === "number" && Number.isFinite(item.t) ? item.t : 0;
    if (!rid || timestamp <= 0 || timestamp < since) continue;
    const count = (value) =>
      typeof value === "number" && Number.isFinite(value)
        ? Math.min(1_000_000_000_000, Math.max(0, Math.round(value)))
        : 0;
    normalized.push({
      rid,
      t: Math.min(Number.MAX_SAFE_INTEGER, Math.round(timestamp)),
      model: callText(item.model, 200),
      in: count(item.in),
      out: count(item.out),
      cache_read: count(item.cache_read),
      cache_write: count(item.cache_write),
      cost:
        typeof item.cost === "number" &&
        Number.isFinite(item.cost) &&
        item.cost >= 0
          ? Math.min(item.cost, 1_000_000_000_000)
          : null,
      session: callText(item.session, 500),
      ...(typeof item.kind === "string" && /^[a-z0-9_-]{1,40}$/.test(item.kind)
        ? { kind: item.kind }
        : {}),
      ...(Number.isInteger(item.status) &&
      item.status >= 0 &&
      item.status <= 999
        ? { status: item.status }
        : {}),
      ...(typeof item.ms === "number" &&
      Number.isFinite(item.ms) &&
      item.ms >= 0
        ? { ms: Math.min(1_000_000_000_000, Math.round(item.ms)) }
        : {}),
    });
  }
  return normalized;
}

async function fetchAccountCalls(context, since, signal) {
  const hook = context.registration.auth.calls;
  if (typeof hook !== "function") return [];
  assertActive(signal);
  const result = await inAccount(context, signal, () =>
    hook(
      async () => authFor(context.provider, context.account),
      providerData(context.provider),
      { since, signal },
    ),
  );
  return normalizeOutsideCallRows(result?.calls, since);
}

async function scanReportedCalls() {
  if (!host || closing || !host.reportedCalls?.healthy) return 0;
  let added = 0;
  for (const [provider, registration] of host.providers) {
    if (typeof registration.auth.calls !== "function") continue;
    const accounts = Object.values(host.accounts).filter(
      (entry) => entry.provider === provider,
    );
    for (const entry of accounts) {
      if (!host || closing || !authFor(provider, entry.account)) return added;
      const now = Date.now();
      const since = host.reportedCalls.since(provider, entry.account, now);
      const context = contextFor({ provider, account: entry.account });
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 5 * 60 * 1000);
      timer.unref?.();
      try {
        await refresh(context, controller.signal);
        const rows = await fetchAccountCalls(context, since, controller.signal);
        added += host.reportedCalls.merge(
          provider,
          entry.account,
          rows,
          Date.now(),
        );
        host.reportedCalls.advance(
          provider,
          entry.account,
          Math.max(since, Date.now() - REPORTED_CALLS_OVERLAP_MS),
        );
      } catch (error) {
        await send({
          event: "log",
          level: "debug",
          message: `Provider plugin call-history scan failed for ${provider}`,
        }).catch(() => {});
      } finally {
        clearTimeout(timer);
      }
    }
  }
  return added;
}

function startReportedCallsScan() {
  if (!host?.reportedCalls?.healthy) return;
  if (
    ![...host.providers.values()].some(
      (entry) => typeof entry.auth.calls === "function",
    )
  ) {
    return;
  }
  const scan = () => {
    void scanReportedCalls()
      .catch((error) => {
        void send({
          event: "log",
          level: "debug",
          message: `Provider plugin call-history scan failed: ${publicError(error)}`,
        }).catch(() => {});
      })
      .finally(() => {
        if (host && !closing) {
          host.reportedCallsTimer = setTimeout(
            scan,
            REPORTED_CALLS_SCAN_INTERVAL_MS,
          );
          host.reportedCallsTimer.unref();
        }
      });
  };
  host.reportedCallsTimer = setTimeout(scan, 60 * 1000);
  host.reportedCallsTimer.unref();
}

async function calls(params, signal) {
  const context = contextFor(params);
  if (!authFor(context.provider, context.account))
    throw new Error("Provider plugin account is not signed in");
  await refresh(context, signal);
  const rawSince = Number(params.since);
  const since = Number.isFinite(rawSince)
    ? Math.max(0, Math.floor(rawSince))
    : 0;
  const fetchSince = Math.max(
    since,
    host.reportedCalls?.since(context.provider, context.account, Date.now()) ??
      since,
  );
  if (typeof context.registration.auth.calls === "function") {
    const rows = await fetchAccountCalls(context, fetchSince, signal);
    host.reportedCalls?.merge(context.provider, context.account, rows);
    host.reportedCalls?.advance(
      context.provider,
      context.account,
      Math.max(fetchSince, Date.now() - REPORTED_CALLS_OVERLAP_MS),
    );
  }
  return {
    source: "plugin-reported",
    calls: host.reportedCalls?.healthy
      ? host.reportedCalls.list(context.provider, context.account, since)
      : rows,
  };
}

function createUpload(id) {
  let resolve;
  const promise = new Promise((done) => {
    resolve = done;
  });
  return {
    id,
    chunks: [],
    bytes: 0,
    ended: false,
    error: undefined,
    promise,
    push(encoded) {
      if (this.ended) return;
      if (
        typeof encoded !== "string" ||
        encoded.length > Math.ceil((MAX_UPLOAD_CHUNK_BYTES * 4) / 3) + 8 ||
        !/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(
          encoded,
        )
      ) {
        this.fail("Provider request body chunk is invalid");
        return;
      }
      const chunk = Buffer.from(encoded, "base64");
      if (
        chunk.length > MAX_UPLOAD_CHUNK_BYTES ||
        this.bytes + chunk.length > MAX_UPLOAD_BYTES
      ) {
        this.fail("Provider request body exceeded its size limit");
        return;
      }
      this.chunks.push(chunk);
      this.bytes += chunk.length;
    },
    finish() {
      if (this.ended) return;
      this.ended = true;
      const body = Buffer.concat(this.chunks, this.bytes);
      this.chunks = [];
      resolve(body);
    },
    fail(message) {
      if (this.ended) return;
      this.ended = true;
      this.error = message;
      this.chunks = [];
      resolve(null);
    },
    cancel() {
      this.fail("Provider request body upload was cancelled");
    },
  };
}

async function waitCredit(record) {
  assertActive(record.controller.signal);
  if (record.credit > 0) return;
  await bounded(
    new Promise((resolve) => {
      record.creditWaiter = resolve;
    }),
    record.controller.signal,
  );
  record.creditWaiter = undefined;
  assertActive(record.controller.signal);
}

function resolveFetchUrl(rawValue, loaderBase, defaultBase) {
  const raw = String(rawValue ?? "");
  // Existing/custom runtime callers may pass a complete URL. Keep it intact.
  if (URL.canParse(raw)) return new URL(raw).href;
  const baseValue =
    typeof loaderBase === "string" && loaderBase.trim()
      ? loaderBase.trim()
      : typeof defaultBase === "string"
        ? defaultBase.trim()
        : "";
  if (!baseValue || !URL.canParse(baseValue))
    throw new Error(
      "Provider plugin fetch URL is relative and no valid baseURL is available",
    );
  const base = new URL(baseValue);
  if (!["https:", "http:"].includes(base.protocol))
    throw new Error("Provider plugin baseURL requires HTTP or HTTPS");
  const markerOrigin = "http://cc-switch-plugin-route.invalid";
  const route = new URL(raw, markerOrigin);
  if (route.origin !== markerOrigin || route.username || route.password)
    throw new Error("Provider plugin route must be relative");
  // URL(path, base) discards a base pathname when path starts with `/`.
  // Join route suffixes explicitly so /v1 on a manifest/loader base remains.
  const prefix = base.pathname.replace(/\/+$/, "");
  const suffix = route.pathname.replace(/^\/+/, "");
  base.pathname = suffix ? `${prefix}/${suffix}` : prefix || "/";
  if (route.search) base.search = route.search;
  if (route.hash) base.hash = route.hash;
  return base.href;
}

async function fetchProvider(id, params, record) {
  const context = contextFor(params);
  const signal = record.controller.signal;
  if (params.bodyStream) {
    const upload = record.upload;
    if (!upload)
      throw new Error("Provider request body upload was not registered");
    const body = await bounded(upload.promise, signal);
    if (upload.error) throw new Error(upload.error);
    if (!Buffer.isBuffer(body)) throw aborted();
    params = { ...params, bodyBytes: body };
  }
  await inAccount(context, signal, async () => {
    const options = await optionsFor(context, signal);
    const config = providerData(context.provider);
    const headers = new Headers(options.headers ?? {});
    const npm = text(params.npm ?? config.npm);
    if (options.apiKey) {
      if (
        npm === "@ai-sdk/anthropic" ||
        npm === "@ai-sdk/google-vertex/anthropic"
      )
        headers.set("x-api-key", options.apiKey);
      else if (npm === "@ai-sdk/google")
        headers.set("x-goog-api-key", options.apiKey);
      else headers.set("authorization", `Bearer ${options.apiKey}`);
    }
    for (const [key, value] of Object.entries(params.headers ?? {}))
      headers.set(key, String(value));
    for (const hooks of host.hooks) {
      if (typeof hooks["chat.headers"] !== "function") continue;
      const output = { headers: {} };
      await hooks["chat.headers"](
        {
          sessionID: text(params.session),
          agent: "build",
          model: {
            id: text(params.model),
            providerID: context.provider,
            api: { id: text(params.model), npm },
          },
          provider: { source: "custom", info: config, options },
        },
        output,
      );
      for (const [key, value] of Object.entries(output.headers ?? {}))
        headers.set(key, String(value));
    }
    assertActive(signal);
    const url = resolveFetchUrl(
      params.url,
      options.baseURL,
      params.defaultBaseURL,
    );
    const parsed = new URL(url);
    if (!["https:", "http:"].includes(parsed.protocol))
      throw new Error("Provider plugin fetch requires HTTP or HTTPS");
    const method = String(params.method ?? "POST").toUpperCase();
    const body = Buffer.isBuffer(params.bodyBytes)
      ? params.bodyBytes
      : params.bodyEncoding === "base64"
        ? Buffer.from(String(params.body ?? ""), "base64")
        : params.body === undefined
          ? undefined
          : String(params.body);
    const implementation =
      typeof options.fetch === "function" ? options.fetch : globalThis.fetch;
    const response = await bounded(
      implementation(url, {
        method,
        headers,
        ...(method === "GET" || method === "HEAD" ? {} : { body }),
        signal,
      }),
      signal,
    );
    if (!response || typeof response.status !== "number" || !response.headers)
      throw new Error("Provider plugin fetch returned no Response");
    host.reportedCalls?.markGatewayCall(
      context.provider,
      context.account,
      Date.now(),
    );
    record.body = response.body;
    const responseHeaders = {};
    let headerBytes = 0;
    response.headers.forEach((value, key) => {
      headerBytes += Buffer.byteLength(key) + Buffer.byteLength(value);
      responseHeaders[key] = value;
    });
    if (Object.keys(responseHeaders).length > 256 || headerBytes > 64 * 1024)
      throw new Error(
        "Provider plugin response headers exceeded their size limit",
      );
    // Node/Bun fetch decodes response bodies before handing them to a plugin.
    delete responseHeaders["content-encoding"];
    delete responseHeaders["content-length"];
    await send({
      id,
      event: "head",
      status: response.status,
      headers: responseHeaders,
    });
    if (!response.body) return;
    const reader = response.body.getReader();
    record.reader = reader;
    let total = 0;
    try {
      while (true) {
        // Do not pull the upstream reader before the parent allows body bytes.
        await waitCredit(record);
        const part = await bounded(reader.read(), signal);
        if (part.done) break;
        const bytes = Buffer.from(part.value);
        total += bytes.length;
        if (total > MAX_RESPONSE_BYTES)
          throw new Error("Provider plugin response exceeded its size limit");
        for (let offset = 0; offset < bytes.length; ) {
          await waitCredit(record);
          const count = Math.min(
            CHUNK_BYTES,
            record.credit,
            bytes.length - offset,
          );
          record.credit -= count;
          const chunk = bytes.subarray(offset, offset + count);
          offset += count;
          assertActive(signal);
          await send({ id, event: "chunk", data: chunk.toString("base64") });
        }
      }
    } finally {
      if (signal.aborted) await reader.cancel().catch(() => {});
      reader.releaseLock();
      record.reader = undefined;
      record.body = undefined;
    }
  });
}

const handlers = {
  "provider.init": initialize,
  "provider.providers": async () => {
    await host.piSessionRefresh;
    return info();
  },
  "plugin.search.list": async () => ({ searches: pluginSearchList() }),
  "plugin.search.execute": pluginSearchExecute,
  "plugin.search.read": pluginSearchRead,
  "plugin.gateway.onRequest": magpieGatewayOnRequest,
  "plugin.gateway.onResponse": (params, signal) =>
    magpieGatewayHook(params, signal, "onResponse"),
  "plugin.gateway.onSignIn": (params, signal) =>
    magpieGatewayHook(params, signal, "onSignIn"),
  "plugin.gateway.onProvider": (params, signal) =>
    magpieGatewayHook(params, signal, "onProvider"),
  "plugin.gateway.onAccount": (params, signal) =>
    magpieGatewayHook(params, signal, "onAccount"),
  "plugin.gateway.onEvent": (params, signal) =>
    magpieGatewayHook(params, signal, "onEvent"),
  "plugin.gateway.finish": finishGatewayRun,
  "plugin.gateway.strategies.list": magpieStrategyList,
  "plugin.gateway.strategy.order": magpieStrategyOrder,
  "plugin.gateway.usage": magpieUsage,
  "plugin.tools.list": async () => ({ tools: pluginToolList() }),
  "plugin.tools.call": callPluginTool,
  "provider.action": providerAction,
  "provider.authorize": authorize,
  "provider.callback": callback,
  "provider.cancel": cancelSignIn,
  "provider.apiKey": apiKey,
  "provider.import": importAccounts,
  "provider.logout": async (params) => {
    const context = contextFor(params);
    removeAuth(context.provider, context.account);
    return {
      ok: true,
      provider: context.provider,
      account: context.account,
      authenticated: false,
    };
  },
  "provider.refresh": async (params, signal) => {
    const context = contextFor(params);
    await refresh(context, signal, true);
    return saved(context);
  },
  "provider.keepAlive": keepAlive,
  "provider.checkin": checkin,
  "provider.calls": calls,
  "provider.models": models,
  "provider.usage": usage,
};

function abortRequest(id) {
  const record = requests.get(id);
  if (!record) return;
  record.controller.abort();
  record.upload?.cancel();
  uploads.delete(id);
  record.creditWaiter?.();
  void record.reader?.cancel().catch(() => {});
  if (!record.reader) void record.body?.cancel().catch(() => {});
}

function handle(message) {
  if (!object(message))
    throw new Error("Provider plugin RPC frame must be an object");
  if (message.method === "abort") {
    abortRequest(message.params?.id);
    return;
  }
  if (message.method === "body") {
    const id = message.params?.id;
    const record = requests.get(id);
    const upload = uploads.get(id);
    if (!record || !upload) return;
    upload.push(message.params?.data);
    if (upload.error) {
      uploads.delete(id);
      record.controller.abort();
    }
    return;
  }
  if (message.method === "bodyEnd") {
    const id = message.params?.id;
    const upload = uploads.get(id);
    if (!requests.has(id) || !upload) return;
    uploads.delete(id);
    upload.finish();
    return;
  }
  if (message.method === "credit") {
    const record = requests.get(message.params?.id);
    const count = message.params?.n;
    if (record && Number.isSafeInteger(count) && count > 0) {
      record.credit = Math.min(MAX_CREDIT, record.credit + count);
      record.creditWaiter?.();
    }
    return;
  }
  const id = message.id;
  if (!Number.isSafeInteger(id) || id < 0)
    throw new Error("Provider plugin RPC request id is invalid");
  if (requests.has(id)) {
    void send({
      id,
      error: { message: "Provider plugin RPC request id is already in use" },
    });
    return;
  }
  if (requests.size >= MAX_CALLS) {
    void send({
      id,
      error: { message: "Provider plugin has too many in-flight calls" },
    });
    return;
  }
  const params = object(message.params) ? message.params : {};
  let upload;
  if (message.method === "provider.fetch" && params.bodyStream) {
    if (params.bodyStream.id !== id || uploads.has(id)) {
      void send({
        id,
        error: { message: "Provider request body stream id is invalid" },
      });
      return;
    }
    upload = createUpload(id);
    uploads.set(id, upload);
  }
  const record = { controller: new AbortController(), credit: 0, upload };
  requests.set(id, record);
  void (async () => {
    try {
      if (message.method !== "provider.init") {
        if (initPromise) await bounded(initPromise, record.controller.signal);
        if (!initialized)
          throw new Error("Provider plugin host has not been initialized");
      }
      let result;
      if (message.method === "provider.fetch")
        await fetchProvider(id, params, record);
      else {
        const handler = handlers[message.method];
        if (!handler)
          throw new Error("Provider plugin RPC method is not supported");
        result = await handler(params, record.controller.signal);
      }
      assertActive(record.controller.signal);
      await send({ id, result: result ?? null });
    } catch (error) {
      await send({
        id,
        error: { message: publicError(error, message.params) },
      }).catch(() => {});
    } finally {
      requests.delete(id);
      uploads.delete(id);
      upload?.cancel();
    }
  })();
}

function close() {
  closing = true;
  if (host?.reportedCallsTimer) clearTimeout(host.reportedCallsTimer);
  for (const [id] of requests) abortRequest(id);
  for (const session of sessions.values()) session.controller.abort();
  sessions.clear();
}

const expiryTimer = setInterval(() => {
  for (const [id, session] of sessions) {
    if (session.expires < Date.now()) {
      sessions.delete(id);
      session.controller.abort();
    }
  }
}, 30_000);
expiryTimer.unref();

process.stdin.on("data", (chunk) => {
  inputBuffer = Buffer.concat([inputBuffer, chunk]);
  let newline;
  while ((newline = inputBuffer.indexOf(10)) !== -1) {
    if (newline + 1 > MAX_FRAME) {
      close();
      process.exitCode = 1;
      process.stdin.destroy();
      return;
    }
    const line = inputBuffer.subarray(0, newline).toString("utf8");
    inputBuffer = inputBuffer.subarray(newline + 1);
    if (!line.trim()) continue;
    try {
      handle(JSON.parse(line));
    } catch {
      close();
      process.exitCode = 1;
      process.stdin.destroy();
      return;
    }
  }
  if (inputBuffer.length > MAX_FRAME) {
    close();
    process.exitCode = 1;
    process.stdin.destroy();
  }
});
process.stdin.on("end", close);
process.stdin.on("error", close);
process.stdout.on("error", close);
process.on("SIGTERM", () => {
  close();
  process.exit(0);
});
process.on("SIGINT", () => {
  close();
  process.exit(0);
});
