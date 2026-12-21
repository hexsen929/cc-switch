import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({ npmPackageDetails: vi.fn() }));
vi.mock("@/lib/api/magpiePackageHtml", () => ({
  magpiePackageHtmlApi: api,
}));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));

import { MagpiePluginDetailsDialog } from "@/components/proxy/MagpiePluginDetailsDialog";

describe("Magpie plugin details sheet", () => {
  it("shows bounded README as inert text and asks for explicit install review", async () => {
    api.npmPackageDetails.mockResolvedValue({
      name: "@example/provider",
      version: "1.2.3",
      description: "A provider package",
      license: "MIT",
      repository: "https://github.com/example/provider",
      readme: "# Provider\n<img src=x onerror=alert(1)>",
      readmeTruncated: true,
    });
    const onInstallRequest = vi.fn();
    render(
      <MagpiePluginDetailsDialog
        packageName="@example/provider"
        onOpenChange={vi.fn()}
        onInstallRequest={onInstallRequest}
      />,
    );
    expect(await screen.findByText("A provider package")).toBeTruthy();
    expect(screen.getByText(/<img src=x onerror=alert\(1\)>/)).toBeTruthy();
    expect(document.querySelector("img[src='x']")).toBeNull();
    fireEvent.click(
      screen.getByRole("button", {
        name: "providerPlugins.magpieContinueToInstall",
      }),
    );
    expect(onInstallRequest).toHaveBeenCalledWith("@example/provider", "1.2.3");
  });

  it("shows an offline fallback without enabling unpinned installation", async () => {
    api.npmPackageDetails.mockRejectedValue(new Error("offline"));
    const onInstallRequest = vi.fn();
    render(
      <MagpiePluginDetailsDialog
        packageName="offline-plugin"
        onOpenChange={vi.fn()}
        onInstallRequest={onInstallRequest}
      />,
    );
    expect(
      await screen.findByText("providerPlugins.magpieOpenPluginUnavailable"),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", {
        name: "providerPlugins.magpieContinueToInstall",
      }),
    ).toBeDisabled();
    expect(api.npmPackageDetails).toHaveBeenCalledWith("offline-plugin");
    await waitFor(() => expect(onInstallRequest).not.toHaveBeenCalled());
  });

  it("rejects invalid names before querying the npm metadata command", async () => {
    api.npmPackageDetails.mockClear();
    render(
      <MagpiePluginDetailsDialog
        packageName="javascript:alert(1)"
        onOpenChange={vi.fn()}
        onInstallRequest={vi.fn()}
      />,
    );
    expect(
      await screen.findByText("providerPlugins.magpieOpenPluginInvalid"),
    ).toBeTruthy();
    expect(api.npmPackageDetails).not.toHaveBeenCalled();
  });
});
