import { describe, expect, it } from "vitest";
import {
  isPiManifest,
  piContext,
  resolvePiConfiguredApiKey,
  responseFromPi,
  refreshPiProviderModels,
  validatePiProviderRegistration,
} from "../../src-tauri/src/proxy/magpie_pi_provider.mjs";

describe("Magpie Pi Provider adapter", () => {
  it("recognizes the Pi package manifest without confusing ordinary OpenCode packages", () => {
    expect(isPiManifest({ keywords: ["pi-package"] })).toBe(true);
    expect(isPiManifest({ pi: { extensions: ["./extensions"] } })).toBe(true);
    expect(
      isPiManifest({
        dependencies: { "@earendil-works/pi-coding-agent": "1.0.0" },
      }),
    ).toBe(true);
    expect(
      isPiManifest({ main: "index.mjs", keywords: ["opencode-plugin"] }),
    ).toBe(false);
  });

  it("converts Pi stream events to an Anthropic Messages response", async () => {
    const response = await responseFromPi(
      async function* () {
        yield {
          type: "done",
          reason: "stop",
          message: {
            content: [{ type: "text", text: "hello from pi" }],
            usage: { input: 2, output: 3 },
          },
        };
      },
      { id: "fake-model", provider: "fake" },
      {
        model: "fake-model",
        stream: false,
        messages: [{ role: "user", content: "hi" }],
      },
    );
    expect(await response.json()).toMatchObject({
      type: "message",
      model: "fake-model",
      content: [{ type: "text", text: "hello from pi" }],
    });
  });

  it("projects Anthropic messages and tools into Pi context", () => {
    const context = piContext(
      {
        system: "be concise",
        tools: [
          {
            name: "lookup",
            description: "search",
            input_schema: { type: "object" },
          },
        ],
        messages: [
          { role: "user", content: [{ type: "text", text: "hello" }] },
          {
            role: "assistant",
            content: [
              {
                type: "tool_use",
                id: "call-1",
                name: "lookup",
                input: { q: "x" },
              },
            ],
          },
          {
            role: "user",
            content: [
              {
                type: "tool_result",
                tool_use_id: "call-1",
                content: [{ type: "text", text: "found" }],
              },
            ],
          },
        ],
      },
      { id: "fake-model", provider: "fake" },
    );
    expect(context.systemPrompt).toBe("be concise");
    expect(context.messages[0].content[0]).toEqual({
      type: "text",
      text: "hello",
    });
    expect(context.messages[1].content[0]).toMatchObject({
      type: "toolCall",
      id: "call-1",
      name: "lookup",
      arguments: { q: "x" },
    });
    expect(context.messages[2]).toMatchObject({
      role: "toolResult",
      toolCallId: "call-1",
      toolName: "lookup",
      content: [{ type: "text", text: "found" }],
    });
    expect(context.tools[0].name).toBe("lookup");
  });

  it("accepts native Pi Provider objects and stream/streamSimple transports", () => {
    const streamSimple = async function* () {};
    expect(() =>
      validatePiProviderRegistration("oauth-only", {
        oauth: { login() {} },
        models: [{ id: "model" }],
        streamSimple,
      }),
    ).not.toThrow();
    expect(() =>
      validatePiProviderRegistration("native", {
        models: [{ id: "model" }],
      }),
    ).toThrow(/does not export streamSimple or stream/);
    expect(() =>
      validatePiProviderRegistration("native-stream", {
        models: [{ id: "model" }],
        stream: async function* () {},
      }),
    ).not.toThrow();
    expect(() =>
      validatePiProviderRegistration("native-provider-object", {
        id: "native-provider-object",
        auth: { apiKey: {} },
        getModels: () => [{ id: "model" }],
        streamSimple,
      }),
    ).not.toThrow();
    expect(() =>
      validatePiProviderRegistration("dynamic", { streamSimple, models: [] }),
    ).toThrow(/register models or provide refreshModels/);
    expect(() =>
      validatePiProviderRegistration("duplicate", {
        streamSimple,
        models: [{ id: "same" }, { id: "same" }],
      }),
    ).toThrow(/duplicate model ids/);
  });

  it("loads dynamic Pi catalogs returned from refreshModels and forwards scoped refresh context", async () => {
    let models = [];
    let received;
    const result = await refreshPiProviderModels({
      providerId: "dynamic",
      config: {
        apiKey: "configured-key",
        baseUrl: "https://provider.example.test/v1",
        refreshModels: async (context) => {
          received = context;
          return [
            {
              id: "remote-model",
              name: "Remote model",
              api: "anthropic-messages",
              reasoning: false,
            },
          ];
        },
      },
      getAuth: async () => ({ key: "account-key" }),
      options: {
        signal: new AbortController().signal,
        allowNetwork: true,
        force: true,
      },
      getModels: () => models,
      setModels: (value) => {
        models = value;
      },
    });
    expect(result.map((model) => model.id)).toEqual(["remote-model"]);
    expect(received).toMatchObject({
      credential: { type: "api_key", key: "account-key" },
      allowNetwork: true,
      force: true,
      baseUrl: "https://provider.example.test/v1",
      stored: { models: [] },
    });
    expect(received.signal).toBeInstanceOf(AbortSignal);
    expect(models).toEqual(result);
  });

  it("keeps prior dynamic models when refresh is aborted or returns malformed data", async () => {
    let models = [{ id: "cached-model" }];
    const config = {
      refreshModels: async () => [
        { id: "refreshed-model" },
        { id: "refreshed-model" },
      ],
    };
    const controller = new AbortController();
    controller.abort();
    expect(
      (
        await refreshPiProviderModels({
          providerId: "dynamic",
          config,
          options: { signal: controller.signal },
          getModels: () => models,
          setModels: (value) => {
            models = value;
          },
        })
      ).map((model) => model.id),
    ).toEqual(["cached-model"]);
    await expect(
      refreshPiProviderModels({
        providerId: "dynamic",
        config,
        options: { signal: new AbortController().signal },
        getModels: () => models,
        setModels: (value) => {
          models = value;
        },
      }),
    ).rejects.toThrow(/duplicate model ids/);
    expect(models.map((model) => model.id)).toEqual(["cached-model"]);
  });

  it("accepts Pi catalog publication and presents stored models with the provider id", async () => {
    let models = [{ id: "cached-model" }];
    let stored;
    const next = await refreshPiProviderModels({
      providerId: "published",
      config: {
        refreshModels: async (context) => {
          stored = context.stored.models;
          await context.publish({
            persist: { models: [{ id: "published-model" }] },
            update() {},
          });
          return undefined;
        },
      },
      options: { signal: new AbortController().signal },
      getModels: () => models,
      setModels: (value) => {
        models = value;
      },
    });
    expect(stored).toEqual([{ id: "cached-model", provider: "published" }]);
    expect(next).toEqual([{ id: "published-model" }]);
  });

  it("keeps dynamic catalogs isolated by account", async () => {
    const catalogs = new Map();
    const initial = [{ id: "shared-default" }];
    const config = {
      refreshModels: async ({ credential }) => [
        { id: `model-${credential.key}` },
      ],
    };
    const refreshFor = (account, key) =>
      refreshPiProviderModels({
        providerId: "dynamic",
        config,
        getAuth: async () => ({ key }),
        options: { account, signal: new AbortController().signal },
        getModels: () => catalogs.get(account) ?? initial,
        setModels: (value) => catalogs.set(account, value),
      });
    expect((await refreshFor("account-a", "key-a"))[0].id).toBe("model-key-a");
    expect((await refreshFor("account-b", "key-b"))[0].id).toBe("model-key-b");
    expect(catalogs.get("account-a")[0].id).toBe("model-key-a");
    expect(catalogs.get("account-b")[0].id).toBe("model-key-b");
  });

  it("resolves Pi literal and explicit environment-variable API keys without shell execution", () => {
    expect(resolvePiConfiguredApiKey("literal-key", {})).toBe("literal-key");
    expect(
      resolvePiConfiguredApiKey("$PI_TEST_KEY", { PI_TEST_KEY: "env-key" }),
    ).toBe("env-key");
    expect(
      resolvePiConfiguredApiKey("${PI_TEST_KEY}", {
        PI_TEST_KEY: "wrapped-key",
      }),
    ).toBe("wrapped-key");
    expect(resolvePiConfiguredApiKey("$PI_MISSING", {})).toBeUndefined();
    expect(() =>
      resolvePiConfiguredApiKey("!secret-manager read pi", {}),
    ).toThrow(/commands are not run by CC Switch/);
  });
});
