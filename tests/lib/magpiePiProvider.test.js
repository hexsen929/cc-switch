import { describe, expect, it } from "vitest";
import {
  isPiManifest,
  piContext,
  resolvePiConfiguredApiKey,
  responseFromPi,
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

  it("rejects unsupported OAuth, native transport, and dynamic model providers explicitly", () => {
    const streamSimple = async function* () {};
    expect(() =>
      validatePiProviderRegistration("oauth-only", {
        oauth: { login() {} },
        models: [{ id: "model" }],
        streamSimple,
      }),
    ).toThrow(/OAuth prompts and token refresh are not supported/);
    expect(() =>
      validatePiProviderRegistration("native", {
        models: [{ id: "model" }],
      }),
    ).toThrow(/native Pi provider transport is not supported/);
    expect(() =>
      validatePiProviderRegistration("dynamic", { streamSimple, models: [] }),
    ).toThrow(/static model list/);
    expect(() =>
      validatePiProviderRegistration("duplicate", {
        streamSimple,
        models: [{ id: "same" }, { id: "same" }],
      }),
    ).toThrow(/duplicate model ids/);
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
