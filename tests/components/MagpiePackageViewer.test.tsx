import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { MagpiePackageExtensions } from "@/lib/api/providerPlugins";

const api = vi.hoisted(() => ({ load: vi.fn() }));

vi.mock("@/lib/api/magpiePackageHtml", () => ({
  magpiePackageHtmlApi: api,
}));
vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: () => "http://assets.local/plugin/",
}));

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
    await waitFor(() => expect(postMessage).toHaveBeenCalledOnce());
    const request = postMessage.mock.calls[0][0] as {
      magpie: number;
      event: string;
      requestId: string;
      data: unknown;
    };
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
});
