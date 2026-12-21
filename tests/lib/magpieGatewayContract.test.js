import {
  acceptMagpieRequestBody,
  magpieGatewayChainTimeout,
  magpieGatewayHookTimeout,
  magpieMiddlewareHookTimeout,
  normalizeMagpieSignInEvent,
} from "../../src-tauri/src/proxy/magpie_gateway_contract.mjs";

describe("Magpie gateway hook contract", () => {
  it("accepts context changes while preserving model, tools, and stream", () => {
    const current = {
      model: "model-a",
      stream: true,
      tools: [{ name: "lookup" }],
      tool_choice: "auto",
      messages: [{ role: "user", content: "hello" }],
    };

    const result = acceptMagpieRequestBody(
      current,
      { ...current, metadata: { recall: "ready" } },
      4096,
    );

    expect(result).toEqual({
      accepted: true,
      body: { ...current, metadata: { recall: "ready" } },
    });
    expect(current.metadata).toBeUndefined();
  });

  it("treats undefined as an unchanged request", () => {
    const current = { model: "model-a", messages: [] };
    expect(acceptMagpieRequestBody(current, undefined, 4096)).toEqual({
      accepted: false,
      body: current,
    });
  });

  it.each([
    ["model", { model: "model-b" }],
    ["stream", { stream: false }],
    ["tools", { tools: [] }],
    ["tool_choice", { tool_choice: "none" }],
    ["config.tools", { config: { tools: [] } }],
  ])("rejects a change to protected field %s", (_field, change) => {
    const current = {
      model: "model-a",
      stream: true,
      tools: [{ name: "lookup" }],
      tool_choice: "auto",
      config: { tools: [{ name: "nested" }] },
    };
    expect(() =>
      acceptMagpieRequestBody(current, { ...current, ...change }, 4096),
    ).toThrow(/protected/);
  });

  it("rejects oversized, non-object, and non-serializable output", () => {
    expect(() => acceptMagpieRequestBody({}, { metadata: "long" }, 4)).toThrow(
      /size limit/,
    );
    expect(() => acceptMagpieRequestBody({}, [], 4096)).toThrow(/invalid/);
    const cyclic = {};
    cyclic.self = cyclic;
    expect(() => acceptMagpieRequestBody({}, cyclic, 4096)).toThrow(
      /serializable/,
    );
  });

  it("allows middleware request changes outside gateway hook guards", () => {
    const current = { model: "model-a", stream: true, tools: [] };
    expect(
      acceptMagpieRequestBody(current, { ...current, model: "model-b" }, 4096, {
        protectRoutingFields: false,
      }),
    ).toEqual({
      accepted: true,
      body: { model: "model-b", stream: true, tools: [] },
    });
  });

  it("uses Magpie's timeout bounds and sequential chain budget", () => {
    expect(magpieGatewayHookTimeout({})).toBe(1000);
    expect(magpieGatewayHookTimeout({ gatewayTimeoutMs: 10 })).toBe(100);
    expect(magpieGatewayHookTimeout({ gatewayTimeoutMs: 5000 })).toBe(5000);
    expect(magpieGatewayHookTimeout({ gatewayTimeoutMs: 60_000 })).toBe(30_000);
    expect(magpieGatewayChainTimeout([1000, 1000])).toBe(2000);
    expect(magpieGatewayChainTimeout([5000, 5000])).toBe(10_000);
    expect(magpieGatewayChainTimeout([30_000, 30_000])).toBe(30_000);
    expect(magpieMiddlewareHookTimeout("onRequest")).toBe(15_000);
    expect(magpieMiddlewareHookTimeout("onResponse")).toBe(5000);
    expect(magpieMiddlewareHookTimeout("onEvent")).toBe(1000);
  });

  it("keeps sign-in notifications to the documented account fields", () => {
    expect(
      normalizeMagpieSignInEvent({
        provider: "codex",
        providerName: "Codex",
        account: "person@example.test",
        state: "ending",
        endsAt: "2030-06-01T12:30:00Z",
        token: "must not reach a hook",
        error: "must not reach a hook",
      }),
    ).toEqual({
      provider: "codex",
      providerName: "Codex",
      account: "person@example.test",
      state: "ending",
      endsAt: "2030-06-01T12:30:00.000Z",
    });
  });

  it.each([
    [null],
    [[]],
    [
      {
        provider: "codex",
        providerName: "Codex",
        account: "a",
        state: "active",
      },
    ],
    [
      {
        provider: "codex",
        providerName: "Codex",
        account: "a",
        state: "signed-out",
        endsAt: "later",
      },
    ],
  ])("rejects invalid sign-in event data %#", (event) => {
    expect(normalizeMagpieSignInEvent(event)).toBeNull();
  });
});
