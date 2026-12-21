import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { MagpiePackageExtensions } from "@/lib/api/providerPlugins";

const api = vi.hoisted(() => ({ load: vi.fn(), call: vi.fn() }));
const external = vi.hoisted(() => ({ open: vi.fn() }));
const clipboard = vi.hoisted(() => ({ copy: vi.fn() }));

vi.mock("@/lib/api/magpiePackageHtml", () => ({
  magpiePackageHtmlApi: api,
}));
vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: () => "http://assets.local/plugin/",
}));
vi.mock("@/lib/api/settings", () => ({
  settingsApi: { openExternal: external.open },
}));
vi.mock("@/lib/clipboard", () => ({ copyText: clipboard.copy }));

import { MagpiePackageViewer } from "@/components/proxy/MagpiePackageViewer";

const extensions: MagpiePackageExtensions = {
  hasHostEntry: false,
  page: {
    title: "Page",
    titles: {},
    file: { relative: "page/index.html" },
    keepAlive: false,
  },
  panels: [],
  actions: [],
  permissions: [],
};

describe("Magpie package menu actions", () => {
  it("sends the selected agent and reports only the handler outcome", async () => {
    api.load.mockResolvedValue({
      pluginId: "example",
      relativePath: "page/index.html",
      html: "<html><head></head><body></body></html>",
      assetDirectory: "/plugin/page",
    });
    api.call.mockResolvedValue({ saved: true });
    const onActionResult = vi.fn();
    render(
      <MagpiePackageViewer
        pluginId="example"
        extensions={extensions}
        action={{
          id: "inspect-agent",
          agent: { id: "codex", name: "Codex" },
        }}
        onActionResult={onActionResult}
      />,
    );

    const frame = (await screen.findByTitle("Page")) as HTMLIFrameElement;
    const postMessage = vi.spyOn(frame.contentWindow!, "postMessage");
    fireEvent.load(frame);
    await waitFor(() =>
      expect(
        postMessage.mock.calls.some(
          ([message]) =>
            !!message &&
            typeof message === "object" &&
            (message as { event?: unknown }).event === "action",
        ),
      ).toBe(true),
    );
    const optionsRequest = {
      magpie: 1,
      event: "request",
      id: "options-set-1",
      method: "options.set",
      params: { options: { port: 3478 } },
    };
    window.dispatchEvent(
      new MessageEvent("message", {
        source: frame.contentWindow,
        data: optionsRequest,
      }),
    );
    window.dispatchEvent(
      new MessageEvent("message", {
        source: frame.contentWindow,
        data: optionsRequest,
      }),
    );
    await waitFor(() => expect(api.call).toHaveBeenCalledTimes(1));
    expect(api.call).toHaveBeenCalledWith("example", "options.set", {
      options: { port: 3478 },
    });
    const request = postMessage.mock.calls
      .map(
        ([message]) =>
          message as {
            magpie: number;
            event: string;
            requestId: string;
            data: unknown;
          },
      )
      .find((message) => message?.event === "action")!;
    expect(request).toMatchObject({
      magpie: 1,
      event: "action",
      data: { id: "inspect-agent", agent: { id: "codex", name: "Codex" } },
    });

    const result = {
      magpie: 1,
      event: "actionResult",
      requestId: request.requestId,
      success: true,
    };
    window.dispatchEvent(
      new MessageEvent("message", { source: window, data: result }),
    );
    expect(onActionResult).not.toHaveBeenCalled();
    window.dispatchEvent(
      new MessageEvent("message", {
        source: frame.contentWindow,
        data: result,
      }),
    );
    expect(onActionResult).toHaveBeenCalledWith(true);
  });

  it("mounts the declared panel file in its slot even when the package also declares a page", async () => {
    api.load.mockResolvedValue({
      pluginId: "example",
      relativePath: "page/usage.html",
      html: "<html><head></head><body></body></html>",
      assetDirectory: "/plugin/page",
    });
    render(
      <MagpiePackageViewer
        pluginId="example"
        extensions={{
          ...extensions,
          page: {
            title: "Plugin page",
            titles: {},
            file: { relative: "page/index.html" },
            keepAlive: false,
          },
          panels: [
            {
              slot: "usage",
              title: "Usage details",
              titles: {},
              file: { relative: "page/usage.html" },
            },
          ],
        }}
        panelSlot="usage"
      />,
    );

    expect(await screen.findByTitle("Usage details")).toBeTruthy();
    expect(api.load).toHaveBeenCalledWith("example", "page/usage.html");
  });

  it("allows Magpie page open and clipboard APIs only for a focused user action", async () => {
    api.load.mockResolvedValue({
      pluginId: "example",
      relativePath: "page/index.html",
      html: "<html><head></head><body></body></html>",
      assetDirectory: "/plugin/page",
    });
    external.open.mockResolvedValue(undefined);
    clipboard.copy.mockResolvedValue(undefined);
    const { unmount } = render(
      <MagpiePackageViewer
        pluginId="example"
        extensions={extensions}
        pageMode
      />,
    );
    const frame = (await screen.findByTitle("Page")) as HTMLIFrameElement;
    fireEvent.load(frame);
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const previousActiveElement = Object.getOwnPropertyDescriptor(
      document,
      "activeElement",
    );
    const previousUserActivation = Object.getOwnPropertyDescriptor(
      navigator,
      "userActivation",
    );
    Object.defineProperty(document, "activeElement", {
      configurable: true,
      get: () => frame,
    });
    Object.defineProperty(navigator, "userActivation", {
      configurable: true,
      value: { isActive: false },
    });
    const send = (
      method: string,
      params: Record<string, unknown>,
      userActivated?: boolean,
    ) =>
      window.dispatchEvent(
        new MessageEvent("message", {
          source: frame.contentWindow,
          data: {
            magpie: 1,
            event: "request",
            id: method,
            method,
            params,
            userActivated,
          },
        }),
      );
    hasFocus.mockReturnValue(false);
    send("url.open", { url: "https://example.com/ignored" });
    expect(external.open).not.toHaveBeenCalled();
    hasFocus.mockReturnValue(true);
    send("url.open", { url: "https://example.com/forged" }, true);
    expect(external.open).not.toHaveBeenCalled();
    Object.defineProperty(navigator, "userActivation", {
      configurable: true,
      value: { isActive: true },
    });
    send("text.copy", { text: "ignored" }, false);
    expect(clipboard.copy).not.toHaveBeenCalled();
    send("text.copy", { text: "ignored" }, undefined);
    expect(clipboard.copy).not.toHaveBeenCalled();
    send("url.open", { url: "javascript:alert(1)" });
    expect(external.open).not.toHaveBeenCalled();
    send("url.open", { url: "https://example.com/path" }, true);
    send("text.copy", { text: "copied" }, true);
    await waitFor(() => {
      expect(external.open).toHaveBeenCalledWith("https://example.com/path");
      expect(clipboard.copy).toHaveBeenCalledWith("copied");
    });
    hasFocus.mockRestore();
    if (previousActiveElement) {
      Object.defineProperty(document, "activeElement", previousActiveElement);
    } else {
      Reflect.deleteProperty(document, "activeElement");
    }
    if (previousUserActivation) {
      Object.defineProperty(
        navigator,
        "userActivation",
        previousUserActivation,
      );
    } else {
      Reflect.deleteProperty(navigator, "userActivation");
    }
    unmount();
  });

  it("opens an in-app plugin detail sheet from a visible Page only", async () => {
    api.load.mockResolvedValue({
      pluginId: "example",
      relativePath: "page/index.html",
      html: "<html><head></head><body></body></html>",
      assetDirectory: "/plugin/page",
    });
    const onOpenPlugin = vi.fn(() => true);
    const { unmount } = render(
      <MagpiePackageViewer
        pluginId="example"
        extensions={extensions}
        pageMode
        onOpenPlugin={onOpenPlugin}
      />,
    );
    const frame = (await screen.findByTitle("Page")) as HTMLIFrameElement;
    fireEvent.load(frame);
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const previousActiveElement = Object.getOwnPropertyDescriptor(
      document,
      "activeElement",
    );
    Object.defineProperty(document, "activeElement", {
      configurable: true,
      get: () => frame,
    });
    const send = (name: string) =>
      window.dispatchEvent(
        new MessageEvent("message", {
          source: frame.contentWindow,
          data: {
            magpie: 1,
            event: "request",
            id: `plugin-${name}`,
            method: "plugin.open",
            params: { name },
          },
        }),
      );
    document.dispatchEvent(new Event("visibilitychange"));
    send("@example/provider");
    send("javascript:alert(1)");
    expect(onOpenPlugin).toHaveBeenCalledTimes(1);
    expect(onOpenPlugin).toHaveBeenCalledWith("@example/provider");
    if (previousActiveElement) {
      Object.defineProperty(document, "activeElement", previousActiveElement);
    } else {
      Reflect.deleteProperty(document, "activeElement");
    }
    hasFocus.mockRestore();
    unmount();
  });
});
