import { QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import ProviderPluginQuotaFooter, {
  providerPluginQuotaKey,
} from "@/components/ProviderPluginQuotaFooter";
import type { Provider } from "@/types";
import type { SubscriptionQuota } from "@/types/subscription";
import { createTestQueryClient } from "../utils/testQueryClient";

const invoke = vi.hoisted(() => vi.fn());
const quotaProps = vi.hoisted(() => vi.fn());
const policy = vi.hoisted(() => ({ autoAllowed: true, manualOnly: false }));

vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@/components/quota/useQuotaDisplay", () => ({
  useQuotaDisplay: () => "left",
}));
vi.mock("@/lib/query/quotaPolicy", () => ({
  useQuotaPolicy: () => policy,
}));
vi.mock("@/components/SubscriptionQuotaFooter", () => ({
  SubscriptionQuotaView: (props: unknown) => {
    quotaProps(props);
    const value = props as {
      quota?: SubscriptionQuota;
      refetch: () => Promise<unknown>;
    };
    return (
      <div>
        <span data-testid="quota-success">{String(value.quota?.success)}</span>
        <button onClick={() => void value.refetch()}>refresh-quota</button>
      </div>
    );
  },
}));

const quota = (queriedAt: number): SubscriptionQuota => ({
  tool: "provider-plugin",
  credentialStatus: "valid",
  credentialMessage: null,
  success: true,
  tiers: [{ name: "five_hour", utilization: 37, resetsAt: null }],
  extraUsage: null,
  error: null,
  queriedAt,
});

const provider: Provider = {
  id: "plugin-card",
  name: "Plugin account",
  settingsConfig: {
    pluginCapabilities: ["transport", "quota"],
    pluginQuota: quota(Date.now() - 60_000),
  },
  meta: { gatewayPluginId: "provider-plugin" },
};

function renderQuota(isCurrent: boolean) {
  const client = createTestQueryClient();
  client.setQueryData(["providers", "claude"], {
    providers: { [provider.id]: provider },
    currentProviderId: isCurrent ? provider.id : "another-card",
  });
  const result = render(
    <QueryClientProvider client={client}>
      <ProviderPluginQuotaFooter
        provider={provider}
        appId="claude"
        isCurrent={isCurrent}
        autoQueryInterval={5}
        inline
      />
    </QueryClientProvider>,
  );
  return { ...result, client };
}

describe("ProviderPluginQuotaFooter", () => {
  beforeEach(() => {
    invoke.mockReset().mockResolvedValue(quota(Date.now()));
    quotaProps.mockClear();
    policy.autoAllowed = true;
    policy.manualOnly = false;
  });

  it("shows the saved quota without polling an inactive plugin card", async () => {
    renderQuota(false);

    await waitFor(() => expect(quotaProps).toHaveBeenCalled());
    expect(screen.getByTestId("quota-success")).toHaveTextContent("true");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("keeps manual refresh available when automatic queries are disabled", async () => {
    policy.manualOnly = true;
    renderQuota(true);

    expect(invoke).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "refresh-quota" }));

    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    expect(invoke).toHaveBeenCalledWith("refresh_provider_plugin_quota", {
      app: "claude",
      providerId: provider.id,
      pluginId: "provider-plugin",
    });
  });

  it("updates only the saved card quota cache after a successful refresh", async () => {
    const { client } = renderQuota(true);
    fireEvent.click(screen.getByRole("button", { name: "refresh-quota" }));

    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    const providerCache = client.getQueryData<{
      providers: Record<string, Provider>;
      currentProviderId: string;
    }>(["providers", "claude"]);
    expect(
      providerCache?.providers[provider.id].settingsConfig.pluginQuota,
    ).toEqual(
      expect.objectContaining({
        tool: "provider-plugin",
        success: true,
        tiers: expect.any(Array),
        queriedAt: expect.any(Number),
      }),
    );
    expect(
      client.getQueryData(
        providerPluginQuotaKey("claude", provider.id, "provider-plugin"),
      ),
    ).toEqual(
      expect.objectContaining({
        tool: "provider-plugin",
        success: true,
        queriedAt: expect.any(Number),
      }),
    );
  });
});
