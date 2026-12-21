import { render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  preparedPagePlugins: vi.fn(),
}));

vi.mock("@/lib/api/magpiePackageHtml", () => ({
  magpiePackageHtmlApi: api,
}));
vi.mock("@/components/proxy/MagpiePackageViewer", () => ({
  MagpiePackageViewer: (props: { pluginId: string; panelSlot?: string }) => (
    <div
      data-testid="magpie-panel"
      data-plugin={props.pluginId}
      data-slot={props.panelSlot}
    />
  ),
}));

import { MagpiePanelSlots } from "@/components/proxy/MagpiePanelSlots";

describe("MagpiePanelSlots", () => {
  it("mounts only enabled approved panels for the requested slot", async () => {
    api.preparedPagePlugins.mockResolvedValue([
      {
        pluginId: "enabled",
        extensions: {
          hasHostEntry: true,
          panels: [
            {
              slot: "usage",
              title: "",
              titles: {},
              file: { relative: "panel.html" },
            },
          ],
          actions: [],
          permissions: [],
        },
      },
      {
        pluginId: "other-slot",
        extensions: {
          hasHostEntry: true,
          panels: [
            {
              slot: "settings",
              title: "",
              titles: {},
              file: { relative: "settings.html" },
            },
          ],
          actions: [],
          permissions: [],
        },
      },
    ]);

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    render(
      <QueryClientProvider client={queryClient}>
        <MagpiePanelSlots slot="usage" />
      </QueryClientProvider>,
    );
    await waitFor(() =>
      expect(screen.getByTestId("magpie-panel")).toBeTruthy(),
    );
    expect(screen.getByTestId("magpie-panel")).toHaveAttribute(
      "data-plugin",
      "enabled",
    );
    expect(api.preparedPagePlugins).toHaveBeenCalledTimes(1);
  });
});
