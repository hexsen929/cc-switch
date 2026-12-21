import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MagpiePreparedPagePlugin } from "@/lib/api/magpiePackageHtml";

const api = vi.hoisted(() => ({ load: vi.fn(), call: vi.fn() }));
const locale = vi.hoisted(() => ({ language: "en" }));

vi.mock("@/lib/api/magpiePackageHtml", () => ({
  magpiePackageHtmlApi: api,
}));
vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: (path: string) => `http://assets.local/${path}`,
}));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: locale }),
}));

import {
  MAGPIE_PAGE_IDLE_MS,
  MagpiePageHost,
} from "@/components/proxy/MagpiePageHost";

const plugin = (keepAlive = false): MagpiePreparedPagePlugin => ({
  pluginId: "page-plugin",
  contentSha256: "stable-content",
  extensions: {
    hasHostEntry: false,
    page: {
      title: "Plugin page",
      titles: { zh: "页面", "zh-TW": "繁體頁面" },
      file: { relative: "page/index.html" },
      keepAlive,
    },
    panels: [],
    actions: [],
    permissions: [],
  },
});

async function flushPageLoad() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("Magpie Page host lifecycle", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    locale.language = "en";
    api.load.mockReset().mockResolvedValue({
      pluginId: "page-plugin",
      relativePath: "page/index.html",
      html: "<html><head></head><body>Page</body></html>",
      assetDirectory: "/page-plugin/page",
    });
    api.call.mockReset().mockResolvedValue({});
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it("retains an ordinary page for ten minutes and releases it afterward", async () => {
    const { rerender } = render(
      <MagpiePageHost plugins={[plugin()]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    expect(screen.getByTitle("Plugin page")).toBeTruthy();

    rerender(<MagpiePageHost plugins={[plugin()]} activePluginId={null} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS - 1);
    });
    expect(screen.getByTitle("Plugin page")).toBeTruthy();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(screen.queryByTitle("Plugin page")).toBeNull();
  });

  it("keeps keepAlive pages mounted while hidden", async () => {
    const { rerender } = render(
      <MagpiePageHost plugins={[plugin(true)]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    rerender(<MagpiePageHost plugins={[plugin(true)]} activePluginId={null} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS * 2);
    });
    expect(screen.getByTitle("Plugin page")).toBeTruthy();
  });

  it("cancels release when reopened and restarts it after busy work ends", async () => {
    const { rerender } = render(
      <MagpiePageHost plugins={[plugin()]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    const frame = screen.getByTitle("Plugin page") as HTMLIFrameElement;
    rerender(<MagpiePageHost plugins={[plugin()]} activePluginId={null} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS - 1);
    });
    rerender(
      <MagpiePageHost plugins={[plugin()]} activePluginId="page-plugin" />,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS + 1);
    });
    expect(screen.getByTitle("Plugin page")).toBeTruthy();

    rerender(<MagpiePageHost plugins={[plugin()]} activePluginId={null} />);
    fireEvent(
      window,
      new MessageEvent("message", {
        source: frame.contentWindow,
        data: { magpie: 1, method: "busy", params: { busy: true } },
      }),
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS * 2);
    });
    expect(screen.getByTitle("Plugin page")).toBeTruthy();
    fireEvent(
      window,
      new MessageEvent("message", {
        source: frame.contentWindow,
        data: { magpie: 1, method: "busy", params: { busy: false } },
      }),
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAGPIE_PAGE_IDLE_MS);
    });
    expect(screen.queryByTitle("Plugin page")).toBeNull();
  });

  it("removes a page immediately when its plugin is disabled", async () => {
    const { rerender } = render(
      <MagpiePageHost plugins={[plugin()]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    expect(screen.getByTitle("Plugin page")).toBeTruthy();
    rerender(<MagpiePageHost plugins={[]} activePluginId={null} />);
    expect(screen.queryByTitle("Plugin page")).toBeNull();
  });

  it("uses the localized Magpie title for the iframe", async () => {
    locale.language = "zh-TW";
    render(
      <MagpiePageHost plugins={[plugin()]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    expect(screen.getByTitle("繁體頁面")).toBeTruthy();
  });

  it("reloads the active iframe when the descriptor or package content changes", async () => {
    locale.language = "zh-CN";
    const initial = plugin();
    const { rerender } = render(
      <MagpiePageHost plugins={[initial]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    const updated: MagpiePreparedPagePlugin = {
      ...initial,
      contentSha256: "updated-content",
      extensions: {
        ...initial.extensions,
        page: {
          ...initial.extensions.page!,
          file: { relative: "page/updated.html" },
        },
      },
    };
    rerender(
      <MagpiePageHost plugins={[updated]} activePluginId="page-plugin" />,
    );
    await flushPageLoad();
    expect(api.load).toHaveBeenLastCalledWith(
      "page-plugin",
      "page/updated.html",
    );
    expect(screen.getByTitle("页面")).toBeTruthy();
  });
});
