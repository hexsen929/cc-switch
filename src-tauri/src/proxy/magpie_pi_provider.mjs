/*
 * Magpie Pi Provider adapter.
 *
 * Pi packages register providers through @earendil-works/pi-coding-agent's
 * ExtensionAPI.  This module converts those registrations into the small
 * OpenCode-style auth/provider object consumed by provider_plugin_host.mjs.
 * It deliberately keeps discovery and transport here so the regular Provider
 * host does not need to understand Pi's ModelRuntime internals.
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const PI_CODING_AGENT = "@earendil-works/pi-coding-agent";

export function isPiManifest(manifest) {
  if (!manifest || typeof manifest !== "object") return false;
  if (manifest.pi && typeof manifest.pi === "object") return true;
  if (
    Array.isArray(manifest.keywords) &&
    manifest.keywords.includes("pi-package")
  )
    return true;
  const dependencies = {
    ...(manifest.dependencies && typeof manifest.dependencies === "object"
      ? manifest.dependencies
      : {}),
    ...(manifest.peerDependencies &&
    typeof manifest.peerDependencies === "object"
      ? manifest.peerDependencies
      : {}),
  };
  return Object.keys(dependencies).some(
    (name) =>
      name === PI_CODING_AGENT || name === "@mariozechner/pi-coding-agent",
  );
}

function packageJSON(root) {
  try {
    return JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
  } catch {
    return {};
  }
}

function resolvePackage(name, roots) {
  for (const root of roots) {
    let current = root;
    while (current && current !== path.dirname(current)) {
      const candidate = path.join(current, "node_modules", name);
      if (fs.existsSync(candidate)) return candidate;
      current = path.dirname(current);
    }
  }
  return undefined;
}

function extensionSources(root, manifest) {
  const declared = manifest?.pi?.extensions;
  if (Array.isArray(declared) && declared.length) {
    return declared
      .filter((entry) => typeof entry === "string")
      .map((entry) => resolveExtensionPath(root, entry))
      .filter(Boolean);
  }
  if (typeof declared === "string") {
    const entry = resolveExtensionPath(root, declared);
    return entry ? [entry] : [];
  }
  const implicitDir = path.join(root, "extensions");
  if (fs.existsSync(implicitDir))
    return [resolveExtensionPath(root, "extensions")];
  for (const candidate of [
    manifest.main,
    "index.mjs",
    "index.js",
    "index.ts",
    "index.tsx",
  ]) {
    if (typeof candidate !== "string" || !candidate.trim()) continue;
    if (!fs.existsSync(path.resolve(root, candidate))) continue;
    const entry = resolveExtensionPath(root, candidate);
    if (entry && fs.statSync(entry).isFile()) return [entry];
  }
  return [];
}

function resolveExtensionPath(root, relative) {
  const base = fs.realpathSync(root);
  const target = path.resolve(base, relative);
  if (!target.startsWith(`${base}${path.sep}`))
    throw new Error(
      "Pi extension entry must stay inside the installed package",
    );
  const real = fs.realpathSync(target);
  if (real !== base && !real.startsWith(`${base}${path.sep}`))
    throw new Error("Pi extension symlink leaves the installed package");
  return real;
}

function filesIn(source, packageRoot) {
  const root = fs.realpathSync(packageRoot);
  const stat = fs.statSync(source);
  if (stat.isFile()) {
    const real = fs.realpathSync(source);
    if (real !== root && !real.startsWith(`${root}${path.sep}`))
      throw new Error("Pi extension file leaves the installed package");
    return [real];
  }
  const out = [];
  for (const entry of fs.readdirSync(source, { withFileTypes: true })) {
    if (entry.name === "node_modules" || entry.name === ".git") continue;
    const file = path.join(source, entry.name);
    if (entry.isDirectory()) continue;
    if (/\.(?:[cm]?js|[cm]?ts|tsx)$/.test(entry.name)) {
      const real = fs.realpathSync(file);
      if (real !== root && !real.startsWith(`${root}${path.sep}`))
        throw new Error("Pi extension file leaves the installed package");
      out.push(real);
    }
  }
  return out;
}

function providerList(registrations) {
  return registrations
    .map((entry) => ({ id: entry.id, config: entry.config }))
    .filter(
      (entry) => entry.id && entry.config && typeof entry.config === "object",
    );
}

function piProviderModels(config) {
  const models = Array.isArray(config?.models)
    ? config.models
    : typeof config?.getModels === "function"
      ? config.getModels()
      : [];
  if (!Array.isArray(models))
    throw new Error("Pi Provider returned an invalid model catalog");
  return models.filter((model) => !model?.type || model.type === "chat");
}

function piProviderOAuth(config) {
  return config?.oauth ?? config?.auth?.oauth;
}

function piProviderStream(config) {
  return typeof config?.streamSimple === "function"
    ? config.streamSimple
    : typeof config?.stream === "function"
      ? config.stream
      : undefined;
}

function piCredential(stored) {
  if (!stored || typeof stored !== "object") return undefined;
  if (stored.type === "oauth") return { ...stored, type: "oauth" };
  if (stored.type === "api" && typeof stored.key === "string")
    return {
      type: "api_key",
      key: stored.key,
      ...(stored.metadata?.env ? { env: stored.metadata.env } : {}),
    };
  return undefined;
}

const piAuthContext = {
  async env(name) {
    return text(process.env[name]) || undefined;
  },
  async fileExists(file) {
    try {
      const resolved = file.startsWith("~")
        ? path.join(os.homedir(), file.slice(1))
        : file;
      await fs.promises.access(resolved);
      return true;
    } catch {
      return false;
    }
  },
};

export function validatePiProviderRegistration(id, config) {
  if (!id || !config || typeof config !== "object")
    throw new Error("Pi provider registration is invalid");
  if (!piProviderStream(config))
    throw new Error(`Pi Provider ${id} does not export streamSimple or stream`);
  const staticModels = piProviderModels(config);
  if (!staticModels.length && typeof config.refreshModels !== "function")
    throw new Error(
      `Pi Provider ${id} must register models or provide refreshModels`,
    );
  const oauth = piProviderOAuth(config);
  if (oauth !== undefined && (!oauth || typeof oauth.login !== "function"))
    throw new Error(`Pi Provider ${id} has an invalid OAuth login hook`);
  if (
    staticModels.some(
      (model) => !model || typeof model.id !== "string" || !model.id.trim(),
    )
  )
    throw new Error(`Pi Provider ${id} contains a model without a valid id`);
  if (
    new Set(staticModels.map((model) => model.id)).size !== staticModels.length
  )
    throw new Error(`Pi Provider ${id} contains duplicate model ids`);
  return staticModels;
}

function piPrompt(value) {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("Pi OAuth requested an invalid prompt");
  const options = Array.isArray(value.options)
    ? value.options.slice(0, 64).flatMap((option) => {
        if (typeof option === "string")
          return [{ label: text(option, 256), value: option.slice(0, 256) }];
        if (!option || typeof option !== "object") return [];
        const answer = option.id ?? option.value ?? option.label;
        const label = option.label ?? answer;
        return typeof answer === "string" && typeof label === "string"
          ? [{ label: text(label, 256), value: text(answer, 256) }]
          : [];
      })
    : [];
  if (value.type === "select" && !options.length)
    throw new Error("Pi OAuth requested an empty selection prompt");
  return {
    type: value.type === "select" ? "select" : "text",
    label: text(value.message ?? value.label, 512) || "Pi sign-in",
    placeholder: text(value.placeholder, 256),
    ...(options.length ? { options } : {}),
  };
}

function loopbackRedirect(uri) {
  try {
    const redirect = new URL(
      new URL(uri).searchParams.get("redirect_uri") ?? "",
    );
    return ["localhost", "127.0.0.1", "[::1]"].includes(redirect.hostname);
  } catch {
    return false;
  }
}

/** Start Pi's callback-based OAuth login and expose each prompt as a resumable step. */
function startPiOAuthLogin(oauth, signal) {
  const run = {
    url: "",
    instructions: "",
    methodHint: "",
    prompt: null,
    answer: null,
    authReported: false,
    result: null,
    done: false,
    waiters: [],
  };
  const notify = () => {
    for (const wake of run.waiters.splice(0)) wake();
  };
  const ask = (value) =>
    new Promise((resolve, reject) => {
      if (signal?.aborted) {
        reject(signal.reason ?? new Error("Pi sign-in cancelled"));
        return;
      }
      let prompt;
      try {
        prompt = piPrompt(value);
      } catch (error) {
        reject(error);
        return;
      }
      run.prompt = prompt;
      const abort = () => {
        if (run.answer !== answer) return;
        run.prompt = null;
        run.answer = null;
        notify();
        reject(signal.reason ?? new Error("Pi sign-in cancelled"));
      };
      const answer = (value) => {
        signal?.removeEventListener("abort", abort);
        resolve(value);
      };
      run.answer = answer;
      signal?.addEventListener("abort", abort, { once: true });
      notify();
    });
  const interaction = {
    signal,
    onAuth(value) {
      if (!value || typeof value !== "object") return;
      run.url = text(value.url, 4096);
      run.instructions = text(value.instructions, 4096);
      if (value.method === "auto" || value.method === "code")
        run.methodHint = value.method;
      notify();
    },
    onPrompt: ask,
    onSelect: (value) => ask({ ...value, type: "select" }),
    notify(value) {
      if (!value || typeof value !== "object") return;
      if (value.type === "auth_url" && typeof value.url === "string")
        interaction.onAuth(value);
      else if (value.type === "device_code")
        interaction.onAuth({
          url:
            value.verificationUriComplete ??
            value.verificationUri ??
            value.verificationUrl ??
            "",
          instructions: value.userCode ? `Enter code ${value.userCode}` : "",
          method: "auto",
        });
      else if (value.type === "info" && typeof value.message === "string")
        run.instructions = [run.instructions, text(value.message, 1024)]
          .filter(Boolean)
          .join("\n");
      notify();
    },
  };
  run.promise = Promise.resolve()
    .then(() => oauth.login(interaction))
    .then((credential) => {
      if (!credential || typeof credential !== "object")
        throw new Error("Pi OAuth login returned no credentials");
      run.result = { ...credential, type: "oauth" };
    })
    .catch((error) => {
      run.result = {
        type: "failed",
        error: text(error?.message ?? error, 512) || "Pi sign-in failed",
      };
    })
    .finally(() => {
      run.done = true;
      notify();
    });
  return run;
}

async function resumePiOAuthLogin(run, answer) {
  if (run.prompt) {
    const resolve = run.answer;
    run.prompt = null;
    run.answer = null;
    resolve?.(String(answer ?? ""));
  } else if (answer !== undefined && answer !== null && String(answer)) {
    // Some Pi packages call onAuth before onPrompt. Keep the pasted code until
    // the login hook reaches its next prompt, then answer that prompt.
    while (!run.prompt && !run.url && !run.done)
      await new Promise((resolve) => run.waiters.push(resolve));
    if (run.prompt) return resumePiOAuthLogin(run, answer);
  }
  while (!run.prompt && !run.done && (!run.url || run.authReported))
    await new Promise((resolve) => run.waiters.push(resolve));
  if (run.prompt)
    return {
      type: "prompt",
      prompt: run.prompt,
      ...(run.url ? { url: run.url } : {}),
      ...(run.instructions ? { instructions: run.instructions } : {}),
      ...(run.url
        ? {
            method:
              run.methodHint || (loopbackRedirect(run.url) ? "auto" : "code"),
          }
        : {}),
    };
  if (run.url && !run.authReported) {
    run.authReported = true;
    return {
      type: "auth",
      url: run.url,
      instructions: run.instructions,
      method: run.methodHint || (loopbackRedirect(run.url) ? "auto" : "code"),
    };
  }
  await run.promise;
  return run.result;
}

function checkedPiModels(providerId, candidate) {
  if (!Array.isArray(candidate))
    throw new Error(
      `Pi Provider ${providerId} returned an invalid model catalog`,
    );
  if (candidate.length > 512)
    throw new Error(`Pi Provider ${providerId} returned too many models`);
  const models = candidate.filter(
    (model) => !model?.type || model.type === "chat",
  );
  const ids = new Set();
  for (const model of models) {
    if (!model || typeof model.id !== "string" || !model.id.trim())
      throw new Error(
        `Pi Provider ${providerId} returned a model without an id`,
      );
    if (ids.has(model.id))
      throw new Error(`Pi Provider ${providerId} returned duplicate model ids`);
    ids.add(model.id);
  }
  return models;
}

export async function refreshPiProviderModels({
  providerId,
  config,
  getAuth,
  options = {},
  getModels,
  setModels,
}) {
  const current = getModels();
  if (typeof config.refreshModels !== "function") return current;
  const signal = options.signal;
  if (signal?.aborted) return current;
  const currentAuth = await getAuth?.();
  const apiKey = currentAuth?.key ?? resolvePiConfiguredApiKey(config.apiKey);
  let nextModels = current;
  let published = false;
  const publish = async (publication = {}) => {
    if (signal?.aborted) return false;
    if (publication.persist?.models !== undefined) {
      nextModels = checkedPiModels(providerId, publication.persist.models);
      published = true;
    } else if (publication.persist === null) {
      nextModels = [];
      published = true;
    }
    publication.update?.();
    return true;
  };
  const refreshed = await config.refreshModels({
    credential:
      currentAuth?.type === "oauth"
        ? { ...currentAuth, type: "oauth" }
        : apiKey
          ? { ...currentAuth, type: "api_key", key: apiKey }
          : undefined,
    stored: {
      models: current.map((model) => ({
        ...model,
        provider: model.provider ?? providerId,
      })),
      checkedAt: Date.now(),
    },
    publish,
    allowNetwork: options.allowNetwork !== false,
    force: options.force === true,
    signal: signal ?? new AbortController().signal,
    ...(text(config.baseUrl ?? config.baseURL)
      ? { baseUrl: text(config.baseUrl ?? config.baseURL) }
      : {}),
  });
  if (signal?.aborted) return current;
  if (refreshed !== undefined && !Array.isArray(refreshed))
    throw new Error(
      `Pi Provider ${providerId} returned an invalid model catalog`,
    );
  if (Array.isArray(refreshed)) {
    nextModels = checkedPiModels(providerId, refreshed);
    published = true;
  }
  if (!published && typeof config.getModels === "function") {
    const currentProviderModels = checkedPiModels(
      providerId,
      piProviderModels(config),
    );
    if (JSON.stringify(currentProviderModels) !== JSON.stringify(current)) {
      nextModels = currentProviderModels;
      published = true;
    }
  }
  if (published) setModels(nextModels);
  return published ? nextModels : current;
}

function accountKey(account) {
  return typeof account === "string" && account ? account : "__default__";
}

function text(value, fallback = "") {
  return typeof value === "string" && value.trim() ? value.trim() : fallback;
}

/** Resolve Pi's literal or environment-backed API key declaration. */
export function resolvePiConfiguredApiKey(
  configured,
  environment = process.env,
) {
  if (typeof configured !== "string" || !configured) return undefined;
  if (configured.startsWith("!")) {
    throw new Error(
      "Pi Provider API-key commands are not run by CC Switch; provide the key through the account form or an environment variable",
    );
  }
  const match = /^\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?$/.exec(configured);
  if (match) return text(environment[match[1]]) || undefined;
  return configured;
}

function anthropicText(block) {
  if (typeof block === "string") return block;
  if (!block || typeof block !== "object") return "";
  if (block.type === "text" || block.type === "thinking")
    return block.text ?? block.thinking ?? "";
  return "";
}

function imageContent(part) {
  const source = part?.source ?? {};
  if (source.type === "base64" && typeof source.data === "string") {
    return {
      type: "image",
      data: source.data,
      mimeType: source.media_type ?? "image/png",
    };
  }
  if (source.type === "url" && typeof source.url === "string") {
    const data = /^data:([^;,]+);base64,(.*)$/s.exec(source.url);
    if (data) return { type: "image", data: data[2], mimeType: data[1] };
  }
  return undefined;
}

const callSignatures = new Map();

function rememberCallSignature(id, signature) {
  if (!id || !signature) return;
  callSignatures.delete(id);
  callSignatures.set(id, signature);
  if (callSignatures.size > 4000)
    callSignatures.delete(callSignatures.keys().next().value);
}

export function piContext(body, model) {
  const now = Date.now();
  const names = new Map();
  const messages = [];
  for (const message of Array.isArray(body.messages) ? body.messages : []) {
    const parts = Array.isArray(message.content)
      ? message.content
      : [{ type: "text", text: text(message.content) }];
    if (message.role === "assistant") {
      const content = [];
      for (const part of parts) {
        if (part?.type === "text")
          content.push({ type: "text", text: text(part.text) });
        else if (part?.type === "thinking")
          content.push({
            type: "thinking",
            thinking: text(part.thinking),
            ...(part.signature ? { thinkingSignature: part.signature } : {}),
          });
        else if (part?.type === "redacted_thinking")
          content.push({
            type: "thinking",
            thinking: "",
            thinkingSignature: text(part.data),
            redacted: true,
          });
        else if (part?.type === "tool_use") {
          names.set(part.id, part.name);
          content.push({
            type: "toolCall",
            id: text(part.id),
            name: text(part.name),
            arguments: part.input ?? {},
            ...(callSignatures.has(part.id)
              ? { thoughtSignature: callSignatures.get(part.id) }
              : {}),
          });
        }
      }
      if (content.length)
        messages.push({
          role: "assistant",
          content,
          api: model.api,
          provider: model.provider,
          model: model.id,
          usage: {
            input: 0,
            output: 0,
            cacheRead: 0,
            cacheWrite: 0,
            totalTokens: 0,
            cost: {
              input: 0,
              output: 0,
              cacheRead: 0,
              cacheWrite: 0,
              total: 0,
            },
          },
          stopReason: content.some((part) => part.type === "toolCall")
            ? "toolUse"
            : "stop",
          timestamp: now,
        });
      continue;
    }
    let user = [];
    const flushUser = () => {
      if (user.length)
        messages.push({ role: "user", content: user, timestamp: now });
      user = [];
    };
    for (const part of parts) {
      if (part?.type === "tool_result") {
        flushUser();
        const resultContent = Array.isArray(part.content)
          ? part.content
              .map(
                (entry) =>
                  imageContent(entry) ?? {
                    type: "text",
                    text: anthropicText(entry),
                  },
              )
              .filter((entry) => entry.type === "image" || entry.text)
          : [{ type: "text", text: anthropicText(part.content) }];
        messages.push({
          role: "toolResult",
          toolCallId: part.tool_use_id,
          toolName: names.get(part.tool_use_id) ?? "",
          content: resultContent,
          isError: part.is_error === true,
          timestamp: now,
        });
      } else if (part?.type === "image") {
        const image = imageContent(part);
        if (image) user.push(image);
      } else if (part?.type === "text") {
        user.push({ type: "text", text: text(part.text) });
      }
    }
    flushUser();
  }
  const system = Array.isArray(body.system)
    ? body.system.map(anthropicText).filter(Boolean).join("\n\n")
    : text(body.system);
  return {
    ...(system ? { systemPrompt: system } : {}),
    messages,
    ...(Array.isArray(body.tools) && body.tools.length
      ? {
          tools: body.tools
            .filter(
              (tool) =>
                tool &&
                tool.name &&
                (tool.input_schema || !tool.type || tool.type === "custom"),
            )
            .map((tool) => ({
              name: tool.name,
              description: tool.description ?? "",
              parameters: tool.input_schema ?? {},
            })),
        }
      : {}),
    model,
  };
}

function reasoningLevel(body, model) {
  if (!model.reasoning || body.thinking?.type === "disabled") return undefined;
  let requested = body.output_config?.effort;
  if (!requested && body.thinking?.type === "enabled") {
    const budget = Number(body.thinking.budget_tokens);
    requested =
      budget > 0
        ? budget <= 4096
          ? "low"
          : budget <= 12000
            ? "medium"
            : budget <= 24000
              ? "high"
              : "xhigh"
        : "high";
  }
  requested ??= "high";
  const mapping = model.thinkingLevelMap;
  if (!mapping) return requested;
  if (Object.hasOwn(mapping, requested) && mapping[requested] !== null)
    return mapping[requested];
  const order = ["minimal", "low", "medium", "high", "xhigh", "max"];
  const index = order.indexOf(requested);
  for (let distance = 1; distance <= order.length; distance++) {
    for (const candidate of [
      order[index - distance],
      order[index + distance],
    ]) {
      if (
        candidate &&
        mapping[candidate] !== null &&
        mapping[candidate] !== undefined
      )
        return mapping[candidate];
    }
  }
  return undefined;
}

function normalizePiModel(providerId, provider, model, apiKey) {
  const id = text(model?.id);
  const apiId = text(model?.api, text(provider?.api, "anthropic-messages"));
  return {
    ...model,
    id,
    providerID: providerId,
    name: text(model?.name, id),
    apiKey,
    api: {
      id: apiId,
      url: text(model?.baseUrl ?? provider?.baseUrl ?? provider?.baseURL),
      npm: "@ai-sdk/anthropic",
    },
    status: "active",
    headers: {
      ...(provider?.headers && typeof provider.headers === "object"
        ? provider.headers
        : {}),
      ...(model?.headers && typeof model.headers === "object"
        ? model.headers
        : {}),
    },
    options: {},
    cost: {
      input: model?.cost?.input ?? 0,
      output: model?.cost?.output ?? 0,
      cache: {
        read: model?.cost?.cacheRead ?? 0,
        write: model?.cost?.cacheWrite ?? 0,
      },
    },
    limit: {
      context: model?.contextWindow ?? 0,
      output: model?.maxTokens ?? 0,
    },
    capabilities: {
      temperature: true,
      reasoning: !!model?.reasoning,
      attachment: (model?.input ?? []).includes("image"),
      toolcall: true,
      input: {
        text: true,
        image: (model?.input ?? []).includes("image"),
        audio: false,
        video: false,
        pdf: false,
      },
      output: {
        text: true,
        image: false,
        audio: false,
        video: false,
        pdf: false,
      },
      interleaved: false,
    },
    release_date: "",
    variants: model?.reasoning
      ? Object.fromEntries(
          ["low", "medium", "high", "xhigh"].map((level) => [level, {}]),
        )
      : {},
  };
}

function sse(type, data) {
  return `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`;
}

function usageOf(usage = {}) {
  return {
    input_tokens: usage.input ?? 0,
    output_tokens: usage.output ?? 0,
    cache_read_input_tokens: usage.cacheRead ?? 0,
    cache_creation_input_tokens: usage.cacheWrite ?? 0,
  };
}

function statusOfError(event) {
  const message = text(
    event?.error?.errorMessage,
    "Pi Provider request failed",
  );
  const status =
    event?.reason === "aborted"
      ? 499
      : /429|rate.?limit|quota/i.test(message)
        ? 429
        : /401|unauthori[sz]ed/i.test(message)
          ? 401
          : /400|context|too many tokens|too long/i.test(message)
            ? 400
            : 502;
  return { status, message };
}

function failedResponse(event) {
  const { status, message } = statusOfError(event);
  return new Response(
    JSON.stringify({
      type: "error",
      error: {
        type: status === 429 ? "rate_limit_error" : "api_error",
        message,
      },
    }),
    { status, headers: { "content-type": "application/json" } },
  );
}

function messageFromPi(event, model, id) {
  const blocks = (event?.message?.content ?? []).flatMap((block) => {
    if (block.type === "text" && block.text)
      return [{ type: "text", text: block.text }];
    if (
      block.type === "thinking" &&
      (block.thinking || block.thinkingSignature)
    ) {
      return block.redacted
        ? [{ type: "redacted_thinking", data: block.thinkingSignature ?? "" }]
        : [
            {
              type: "thinking",
              thinking: block.thinking ?? "",
              signature: block.thinkingSignature ?? "",
            },
          ];
    }
    if (block.type === "toolCall") {
      rememberCallSignature(block.id, block.thoughtSignature);
      return [
        {
          type: "tool_use",
          id: block.id,
          name: block.name,
          input: block.arguments ?? {},
        },
      ];
    }
    return [];
  });
  return {
    id,
    type: "message",
    role: "assistant",
    model,
    content: blocks,
    stop_reason:
      event?.reason === "toolUse"
        ? "tool_use"
        : event?.reason === "length"
          ? "max_tokens"
          : "end_turn",
    stop_sequence: null,
    usage: usageOf(event?.message?.usage),
  };
}

function streamFrame(event, state) {
  const output = [];
  const put = (type, data) => output.push(sse(type, data));
  const end = (contentIndex) => {
    if (!state.open.has(contentIndex)) return;
    put("content_block_stop", { index: state.open.get(contentIndex) });
    state.open.delete(contentIndex);
  };
  const begin = (contentIndex, contentBlock) => {
    const index = state.nextIndex++;
    state.open.set(contentIndex, index);
    put("content_block_start", { index, content_block: contentBlock });
    return index;
  };
  switch (event?.type) {
    case "text_delta":
      if (!event.delta) break;
      if (!state.open.has(event.contentIndex))
        begin(event.contentIndex, { type: "text", text: "" });
      put("content_block_delta", {
        index: state.open.get(event.contentIndex),
        delta: { type: "text_delta", text: event.delta },
      });
      break;
    case "text_end":
      end(event.contentIndex);
      break;
    case "thinking_delta":
      if (!event.delta) break;
      if (!state.open.has(event.contentIndex))
        begin(event.contentIndex, { type: "thinking", thinking: "" });
      put("content_block_delta", {
        index: state.open.get(event.contentIndex),
        delta: { type: "thinking_delta", thinking: event.delta },
      });
      break;
    case "thinking_end": {
      const block = event.partial?.content?.[event.contentIndex];
      if (block?.redacted) {
        end(event.contentIndex);
        if (block.thinkingSignature)
          begin(event.contentIndex, {
            type: "redacted_thinking",
            data: block.thinkingSignature,
          });
        end(event.contentIndex);
        break;
      }
      if (!state.open.has(event.contentIndex) && block?.thinkingSignature)
        begin(event.contentIndex, { type: "thinking", thinking: "" });
      if (state.open.has(event.contentIndex) && block?.thinkingSignature)
        put("content_block_delta", {
          index: state.open.get(event.contentIndex),
          delta: {
            type: "signature_delta",
            signature: block.thinkingSignature,
          },
        });
      end(event.contentIndex);
      break;
    }
    case "toolcall_end": {
      const call = event.toolCall;
      rememberCallSignature(call?.id, call?.thoughtSignature);
      const index = begin(event.contentIndex, {
        type: "tool_use",
        id: call?.id,
        name: call?.name,
        input: {},
      });
      put("content_block_delta", {
        index,
        delta: {
          type: "input_json_delta",
          partial_json: JSON.stringify(call?.arguments ?? {}),
        },
      });
      end(event.contentIndex);
      break;
    }
    case "done":
      for (const contentIndex of [...state.open.keys()]) end(contentIndex);
      put("message_delta", {
        delta: {
          stop_reason:
            event.reason === "toolUse"
              ? "tool_use"
              : event.reason === "length"
                ? "max_tokens"
                : "end_turn",
          stop_sequence: null,
        },
        usage: usageOf(event.message?.usage),
      });
      put("message_stop", {});
      state.finished = true;
      break;
    case "error": {
      for (const contentIndex of [...state.open.keys()]) end(contentIndex);
      const { status, message } = statusOfError(event);
      put("error", {
        error: {
          type: status === 429 ? "rate_limit_error" : "api_error",
          message,
        },
      });
      state.finished = true;
      break;
    }
    default:
      break;
  }
  return output;
}

export async function responseFromPi(
  streamProvider,
  model,
  body,
  signal,
  providerOptions = {},
) {
  const stream = await streamProvider(model, piContext(body, model), {
    signal,
    maxTokens:
      Number(body.max_tokens) > 0 ? Number(body.max_tokens) : undefined,
    ...(typeof body.temperature === "number"
      ? { temperature: body.temperature }
      : {}),
    ...(reasoningLevel(body, model)
      ? { reasoning: reasoningLevel(body, model) }
      : {}),
    ...(providerOptions.apiKey ? { apiKey: providerOptions.apiKey } : {}),
    ...(providerOptions.baseUrl ? { baseUrl: providerOptions.baseUrl } : {}),
    ...(providerOptions.headers ? { headers: providerOptions.headers } : {}),
    ...(providerOptions.fetch
      ? {
          fetch: (url, init = {}) => {
            const headers = new Headers(init.headers ?? {});
            headers.delete("x-magpie-effort");
            return providerOptions.fetch(url, { ...init, headers });
          },
        }
      : {}),
    ...(body.tools?.length
      ? { toolChoice: body.tool_choice?.type === "none" ? "none" : "auto" }
      : {}),
  });
  const iterator = stream[Symbol.asyncIterator]();
  const first = [];
  let ready = false;
  while (!ready) {
    const next = await iterator.next();
    if (next.done) break;
    first.push(next.value);
    if (next.value?.type === "error") return failedResponse(next.value);
    if (next.value?.type !== "start") ready = true;
  }
  const id = `msg_pi_${Math.random().toString(36).slice(2, 14)}`;
  if (body.stream === false) {
    const events = [...first];
    for (;;) {
      const next = await iterator.next();
      if (next.done) break;
      events.push(next.value);
      if (next.value?.type === "error") return failedResponse(next.value);
    }
    const done = events.filter((event) => event?.type === "done").at(-1);
    const message = messageFromPi(done, body.model, id);
    return new Response(JSON.stringify(message), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  }
  const start = first.find((event) => event?.type === "start");
  const startUsage = start?.partial?.usage ?? {};
  const state = { open: new Map(), nextIndex: 0, finished: false };
  const queue = first.slice();
  const encoder = new TextEncoder();
  const streamBody = new ReadableStream({
    start(controller) {
      controller.enqueue(
        encoder.encode(
          sse("message_start", {
            message: {
              id,
              type: "message",
              role: "assistant",
              model: body.model,
              content: [],
              stop_reason: null,
              stop_sequence: null,
              usage: usageOf(startUsage),
            },
          }),
        ),
      );
    },
    async pull(controller) {
      while (queue.length === 0 && !state.finished) {
        const next = await iterator.next();
        if (next.done) {
          controller.close();
          return;
        }
        queue.push(next.value);
      }
      const event = queue.shift();
      if (!event) return;
      const frames = streamFrame(event, state);
      if (frames.length) controller.enqueue(encoder.encode(frames.join("")));
      if (state.finished && queue.length === 0) controller.close();
    },
    async cancel(reason) {
      if (typeof iterator.return === "function") await iterator.return(reason);
    },
  });
  return new Response(streamBody, {
    status: 200,
    headers: {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
    },
  });
}

function extensionAPI(registrations, root, accountBridge) {
  const sessionStartHandlers = [];
  let sessionIdentity;
  const register = (id, config) => {
    if (
      typeof id !== "string" ||
      !id.trim() ||
      !config ||
      typeof config !== "object"
    )
      throw new Error("Pi Provider registration is invalid");
    const existing = registrations.findIndex((entry) => entry.id === id);
    const entry = { id, config };
    if (existing >= 0) registrations.splice(existing, 1, entry);
    else registrations.push(entry);
  };
  const registerProvider = (idOrProvider, config) => {
    if (typeof idOrProvider === "string") register(idOrProvider, config);
    else if (idOrProvider && typeof idOrProvider === "object")
      register(idOrProvider.id, idOrProvider);
  };
  const unregisterProvider = (id) => {
    for (let index = registrations.length - 1; index >= 0; index -= 1)
      if (registrations[index].id === id) registrations.splice(index, 1);
  };
  const modelRegistry = {
    registerProvider,
    unregisterProvider,
    getProvider(id) {
      return registrations.find((entry) => entry.id === id)?.config;
    },
    getAll() {
      return registrations.flatMap(({ id, config }) =>
        piProviderModels(config).map((model) => ({
          ...model,
          provider: model.provider ?? id,
        })),
      );
    },
    getAvailable() {
      return this.getAll();
    },
    find(provider, modelId) {
      return this.getAll().find(
        (model) => model.provider === provider && model.id === modelId,
      );
    },
    async getProviderAuth(provider) {
      const entry = registrations.find(
        (candidate) => candidate.id === provider,
      );
      if (!entry) return undefined;
      const stored = accountBridge.read(
        provider,
        sessionIdentity?.provider === provider
          ? sessionIdentity.account
          : accountBridge.account?.(provider),
      );
      const credential = piCredential(stored);
      const oauth = piProviderOAuth(entry.config);
      if (stored?.type === "oauth" && typeof oauth?.toAuth === "function")
        return {
          auth: await oauth.toAuth(credential),
          source: "OAuth",
        };
      if (stored?.type === "oauth" && typeof oauth?.getApiKey === "function")
        return {
          auth: { apiKey: await oauth.getApiKey(credential) },
          source: "OAuth",
        };
      if (stored?.type === "oauth")
        return { auth: { apiKey: stored.access }, source: "OAuth" };
      const apiKey = entry.config.auth?.apiKey;
      if (typeof apiKey?.resolve === "function") {
        const result = await apiKey.resolve({
          ctx: piAuthContext,
          credential,
          signal: sessionIdentity?.signal ?? new AbortController().signal,
        });
        return result;
      }
      const key = stored?.key ?? resolvePiConfiguredApiKey(entry.config.apiKey);
      return key
        ? { auth: { apiKey: key }, source: stored ? "API key" : "configured" }
        : undefined;
    },
    async getApiKeyForProvider(provider) {
      return (await this.getProviderAuth(provider))?.auth?.apiKey;
    },
    async hasConfiguredAuth(provider) {
      return !!(await this.getProviderAuth(provider));
    },
    async getApiKeyAndHeaders(model) {
      const resolved = await this.getProviderAuth(model.provider);
      return resolved
        ? {
            ok: true,
            apiKey: resolved.auth?.apiKey,
            headers: resolved.auth?.headers,
            baseUrl: resolved.auth?.baseUrl,
          }
        : { ok: false, error: `No API key found for "${model.provider}"` };
    },
    isUsingOAuth(provider) {
      return (
        accountBridge.read(
          provider,
          sessionIdentity?.provider === provider
            ? sessionIdentity.account
            : accountBridge.account?.(provider),
        )?.type === "oauth"
      );
    },
    getProviderAuthStatus(provider) {
      const stored = accountBridge.read(
        provider,
        sessionIdentity?.provider === provider
          ? sessionIdentity.account
          : accountBridge.account?.(provider),
      );
      return stored
        ? { configured: true, type: stored.type }
        : { configured: false };
    },
    async streamSimple(model, context, options) {
      const entry = registrations.find(
        (candidate) => candidate.id === model.provider,
      );
      const stream = piProviderStream(entry?.config);
      if (!stream)
        throw new Error(`Pi Provider ${model.provider} has no stream function`);
      const resolved = await this.getProviderAuth(model.provider);
      return stream(model, context, {
        ...options,
        apiKey: resolved?.auth?.apiKey,
        baseUrl:
          resolved?.auth?.baseUrl ??
          entry.config.baseUrl ??
          entry.config.baseURL,
        headers: {
          ...(entry.config.headers ?? {}),
          ...(resolved?.auth?.headers ?? {}),
        },
      });
    },
  };
  const context = {
    ui: {
      async select() {
        return undefined;
      },
      async input() {
        return undefined;
      },
      async confirm() {
        return false;
      },
      notify(message) {
        accountBridge.log?.(text(message, 1024));
      },
    },
    mode: "rpc",
    hasUI: false,
    cwd: root,
    sessionManager: {
      getSessionFile: () => undefined,
      getEntries: () => [],
      getLeafId: () => undefined,
      getBranch: () => [],
      getHeader: () => undefined,
    },
    modelRegistry,
    model: undefined,
    scopedModels: [],
    isIdle: () => true,
    isProjectTrusted: () => false,
    signal: undefined,
    abort() {},
    hasPendingMessages: () => false,
    shutdown() {},
    getContextUsage: () => undefined,
  };
  return {
    api: {
      registerProvider,
      registerNativeProvider(provider) {
        if (provider?.id) register(provider.id, provider);
      },
      unregisterProvider,
      on(event, handler) {
        if (event !== "session_start" || typeof handler !== "function")
          return () => {};
        sessionStartHandlers.push(handler);
        return () => {
          const index = sessionStartHandlers.indexOf(handler);
          if (index >= 0) sessionStartHandlers.splice(index, 1);
        };
      },
      registerCommand() {},
      registerTool() {},
      registerShortcut() {},
    },
    async startSession(reason = "startup", provider, account) {
      const signal = AbortSignal.timeout(20_000);
      sessionIdentity = { provider, account, signal };
      context.signal = signal;
      const event = {
        type: "session_start",
        reason: ["startup", "reload", "new", "resume", "fork"].includes(reason)
          ? reason
          : "new",
      };
      for (const handler of [...sessionStartHandlers]) {
        if (signal.aborted) break;
        try {
          await handler(event, context);
        } catch (error) {
          accountBridge.log?.(
            `Pi session_start handler failed: ${text(error?.message ?? error, 512)}`,
          );
        }
      }
      sessionIdentity = undefined;
      context.signal = undefined;
    },
  };
}

/** Discover a Pi package and return OpenCode-style hook objects. */
export async function loadPiProviderPackage({ target, accountBridge }) {
  const root = fs.statSync(target).isDirectory()
    ? target
    : path.dirname(target);
  const manifest = packageJSON(root);
  if (!isPiManifest(manifest)) return [];
  const registrations = [];
  const extension = extensionAPI(registrations, root, accountBridge);
  for (const source of extensionSources(root, manifest).flatMap((entry) =>
    filesIn(entry, root),
  )) {
    if (/\.(?:ts|tsx|mts)$/.test(source) && !globalThis.Bun)
      throw new Error(
        "This Pi package uses TypeScript extensions and requires the Bun runtime",
      );
    const module = await import(/* @vite-ignore */ pathToFileURL(source).href);
    const entry = module.default ?? module;
    if (typeof entry === "function") await entry(extension.api);
  }
  await extension.startSession("startup");
  for (const account of accountBridge.accounts?.() ?? []) {
    if (account?.provider && account?.account)
      await extension.startSession(
        "startup",
        account.provider,
        account.account,
      );
  }
  const initialProviders = providerList(registrations);
  if (!initialProviders.length)
    throw new Error(
      "Pi package did not register a Provider during load or session_start",
    );
  const makeProviderHooks = (entries = providerList(registrations)) =>
    entries.map(({ id, config }) => {
      const initialModels = validatePiProviderRegistration(id, config);
      const oauth = piProviderOAuth(config);
      const apiKeyAuth = config.auth?.apiKey;
      const methods = [
        ...(oauth
          ? [
              {
                type: "oauth",
                label:
                  text(oauth.name, 200) ||
                  `${text(config.name, 160) || id} OAuth`,
              },
            ]
          : []),
        ...(apiKeyAuth || config.apiKey !== undefined || !oauth
          ? [{ type: "api", label: text(apiKeyAuth?.name, 200) || "API key" }]
          : []),
      ];
      const accountModels = new Map();
      const modelsFor = (account) =>
        accountModels.get(accountKey(account)) ?? initialModels;
      const refreshModels = (getAuth, options = {}) => {
        const key = accountKey(options.account);
        return refreshPiProviderModels({
          providerId: id,
          config,
          getAuth,
          options,
          getModels: () => modelsFor(key),
          setModels: (value) => {
            accountModels.set(key, value);
          },
        });
      };
      const auth = {
        provider: id,
        methods,
        keepAlive:
          typeof oauth?.refreshToken === "function" ||
          typeof oauth?.refresh === "function",
        async authorize(_inputs, { signal } = {}) {
          if (typeof oauth?.login !== "function")
            throw new Error(`Pi Provider ${id} has no OAuth login hook`);
          const run = startPiOAuthLogin(oauth, signal);
          while (!run.url && !run.prompt && !run.done)
            await new Promise((resolve) => run.waiters.push(resolve));
          if (run.done && run.result?.type === "failed")
            throw new Error(run.result.error);
          const url = run.url;
          if (url) run.authReported = true;
          const method =
            run.prompt ||
            (run.url && run.methodHint !== "auto" && !loopbackRedirect(run.url))
              ? "code"
              : "auto";
          return {
            url,
            instructions: run.instructions,
            method,
            opened: false,
            ...(run.prompt ? { prompt: run.prompt } : {}),
            callback: (answer, options = {}) => {
              if (options.signal?.aborted)
                throw (
                  options.signal.reason ?? new Error("Pi sign-in cancelled")
                );
              return resumePiOAuthLogin(run, answer);
            },
          };
        },
        async refresh(stored, _providerData, { signal } = {}) {
          if (stored?.type !== "oauth") return undefined;
          const credential = piCredential(stored);
          const refreshed =
            typeof oauth?.refreshToken === "function"
              ? await oauth.refreshToken(credential, signal)
              : typeof oauth?.refresh === "function"
                ? await oauth.refresh(credential, signal)
                : undefined;
          if (refreshed === undefined) return undefined;
          if (!refreshed || typeof refreshed !== "object")
            throw new Error(
              `Pi Provider ${id} returned an invalid OAuth refresh result`,
            );
          return { ...refreshed, type: "oauth" };
        },
        async loader(getAuth, _providerData, { signal } = {}) {
          const stored = (await getAuth?.()) ?? accountBridge.read(id);
          const credential = piCredential(stored);
          let resolvedAuth = {};
          if (stored?.type === "oauth") {
            if (typeof oauth?.toAuth === "function") {
              resolvedAuth = (await oauth.toAuth(credential)) ?? {};
            } else if (typeof oauth?.getApiKey === "function") {
              resolvedAuth = {
                apiKey: await oauth.getApiKey(credential),
              };
            } else {
              resolvedAuth = { apiKey: stored.access };
            }
          } else if (typeof apiKeyAuth?.resolve === "function") {
            const resolved = await apiKeyAuth.resolve({
              ctx: piAuthContext,
              credential,
              signal: signal ?? new AbortController().signal,
            });
            resolvedAuth = resolved?.auth ?? {};
          } else {
            resolvedAuth = {
              apiKey: stored?.key ?? resolvePiConfiguredApiKey(config.apiKey),
            };
          }
          const key = resolvedAuth.apiKey;
          if (key !== undefined && typeof key !== "string")
            throw new Error(`Pi Provider ${id} returned an invalid API key`);
          const baseUrl = text(
            resolvedAuth.baseUrl ?? config.baseUrl ?? config.baseURL,
          );
          return {
            apiKey: key,
            baseURL: "http://cc-switch-pi.invalid/v1",
            fetch: (_url, init) => {
              const body = JSON.parse(init.body);
              const account = accountBridge.account?.(id) ?? id;
              const sourceModel = modelsFor(account).find(
                (entry) => entry.id === body.model,
              ) ?? {
                id: body.model,
                provider: id,
              };
              const streamProvider = piProviderStream(config);
              if (typeof streamProvider !== "function")
                throw new Error(
                  `Pi Provider ${id} has no stream or streamSimple function`,
                );
              const piModel = {
                ...sourceModel,
                id: text(sourceModel.id, body.model),
                provider: id,
                api: text(
                  sourceModel.api,
                  text(config.api, "anthropic-messages"),
                ),
                ...(text(
                  sourceModel.baseUrl ?? config.baseUrl ?? config.baseURL,
                )
                  ? {
                      baseUrl: text(
                        sourceModel.baseUrl ?? config.baseUrl ?? config.baseURL,
                      ),
                    }
                  : {}),
              };
              const effort = accountBridge.effort?.(id);
              return responseFromPi(
                streamProvider,
                piModel,
                body,
                init.signal,
                {
                  apiKey: key,
                  baseUrl:
                    text(sourceModel.baseUrl) ||
                    text(resolvedAuth.baseUrl) ||
                    baseUrl,
                  headers: {
                    ...(config.headers ?? {}),
                    ...(resolvedAuth.headers ?? {}),
                    ...(sourceModel.headers ?? {}),
                    ...(effort ? { "x-magpie-effort": effort } : {}),
                  },
                  fetch: config.fetch ?? globalThis.fetch,
                },
              );
            },
          };
        },
        async models(getAuth, _providerData, options = {}) {
          return refreshModels(getAuth, options);
        },
      };
      return {
        piPackageProvider: true,
        config(c) {
          c.provider ??= {};
          c.provider[id] ??= {};
          c.provider[id].name ??= config.name ?? id;
          c.provider[id].models ??= initialModels.map((model) =>
            normalizePiModel(id, config, model),
          );
          if (config.baseUrl || config.baseURL)
            c.provider[id].baseURL ??= config.baseUrl ?? config.baseURL;
        },
        auth,
        provider: {
          id,
          models: async (_providerData, options = {}) =>
            refreshModels(async () => options.auth, options),
        },
      };
    });
  const providers = makeProviderHooks(initialProviders);
  accountBridge.setSessionStart?.(async (reason, provider, account) => {
    await extension.startSession(reason, provider, account);
    accountBridge.syncProviders?.(makeProviderHooks());
  });
  return providers;
}
