import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createInstance } from "i18next";
import { I18nextProvider, initReactI18next } from "react-i18next";
import en from "@/i18n/locales/en.json";
import type {
  InstalledProviderPlugin,
  ProviderPluginBundle,
  ProviderPluginRegistry,
} from "@/lib/api/providerPlugins";
import type { Provider } from "@/types";
import { ProviderPluginsPanel } from "@/components/proxy/ProviderPluginsPanel";

const mocks = vi.hoisted(() => ({
  getRegistry: vi.fn(),
  install: vi.fn(),
  update: vi.fn(),
  setEnabled: vi.fn(),
  saveSettings: vi.fn(),
  remove: vi.fn(),
  rollback: vi.fn(),
  runtimeInfo: vi.fn(),
  bindAccountProvider: vi.fn(),
  bind: vi.fn(),
  createProviderCard: vi.fn(),
  saveAccountSettings: vi.fn(),
  runHook: vi.fn(),
  refreshModels: vi.fn(),
  refreshQuota: vi.fn(),
  getAll: vi.fn(),
  openExternal: vi.fn(),
  toastError: vi.fn(),
  toastSuccess: vi.fn(),
}));

vi.mock("@/lib/api/providerPlugins", () => ({
  providerPluginsApi: {
    getRegistry: mocks.getRegistry,
    install: mocks.install,
    update: mocks.update,
    setEnabled: mocks.setEnabled,
    saveSettings: mocks.saveSettings,
    remove: mocks.remove,
    rollback: mocks.rollback,
    runtimeInfo: mocks.runtimeInfo,
    bindAccountProvider: mocks.bindAccountProvider,
    bind: mocks.bind,
    createProviderCard: mocks.createProviderCard,
    saveAccountSettings: mocks.saveAccountSettings,
    runHook: mocks.runHook,
    refreshModels: mocks.refreshModels,
    refreshQuota: mocks.refreshQuota,
  },
}));
vi.mock("@/lib/api/providers", () => ({
  providersApi: { getAll: mocks.getAll },
}));
vi.mock("@/lib/api/settings", () => ({
  settingsApi: { openExternal: mocks.openExternal },
}));
vi.mock("@/lib/toast", () => ({
  toast: { error: mocks.toastError, success: mocks.toastSuccess },
}));
vi.mock("@/components/quota/useQuotaDisplay", () => ({
  useQuotaDisplay: () => "left",
}));
vi.mock("@/components/SubscriptionQuotaFooter", () => ({
  SubscriptionQuotaView: ({ quota }: { quota: { tool: string } }) => (
    <div data-testid="plugin-quota">{quota.tool}</div>
  ),
}));
vi.mock("@/components/settings/SettingsLayout", () => ({
  SettingsSwitchRow: ({ label }: { label: string }) => <span>{label}</span>,
}));

const instance = createInstance();
beforeAll(async () => {
  await instance.use(initReactI18next).init({
    lng: "en",
    fallbackLng: "en",
    resources: { en: { translation: en } },
    interpolation: { escapeValue: false },
  });
});

const card: Provider = {
  id: "card-1",
  name: "Example account",
  settingsConfig: {},
  meta: { gatewayPluginId: "example-provider" },
};

const installedPlugin = {
  bundle: {
    manifest: {
      id: "example-provider",
      name: "Example Provider",
      version: "1.0.0",
      api: "^1.0",
      runtime: {
        package: {
          source: "@example/opencode-provider-example@1.0.0",
          runtime: "node",
          providerId: "example",
        },
      },
      capabilities: ["login", "models", "transport", "quota"],
      permissions: {
        processExecution: true,
        requestDataAccess: true,
        networkOrigins: [
          "https://api.example.test",
          "https://registry.npmjs.org",
        ],
        secretScopes: ["pluginAccounts", "pluginSettings"],
      },
    },
    hooks: {},
  },
  enabled: true,
  grantedPermissions: {
    processExecution: true,
    requestDataAccess: true,
    gatewayHooks: false,
    search: false,
    networkOrigins: ["https://api.example.test", "https://registry.npmjs.org"],
    secretScopes: ["pluginAccounts", "pluginSettings"],
  },
  contentSha256: "abcdef0123456789",
  settingsConfig: {},
  previousVersion: null,
} satisfies InstalledProviderPlugin;

function renderPanel(
  magpiePackageInstallSource?: { packageName: string; version: string } | null,
) {
  return render(
    <I18nextProvider i18n={instance}>
      <ProviderPluginsPanel
        magpiePackageInstallSource={magpiePackageInstallSource}
      />
    </I18nextProvider>,
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  card.settingsConfig = {};
  const registry: ProviderPluginRegistry = { plugins: {} };
  mocks.getRegistry.mockResolvedValue(registry);
  mocks.install.mockImplementation(async (bundle) => ({
    plugins: {
      [bundle.manifest.id]: { ...installedPlugin, bundle },
    },
  }));
  mocks.update.mockResolvedValue(registry);
  mocks.setEnabled.mockResolvedValue(registry);
  mocks.saveSettings.mockResolvedValue(registry);
  mocks.remove.mockResolvedValue(registry);
  mocks.rollback.mockResolvedValue(registry);
  mocks.runtimeInfo.mockResolvedValue({
    protocolVersion: 1,
    providers: [
      {
        id: "example",
        name: "Example Provider",
        options: [
          {
            key: "freeOnly",
            label: "Free models only",
            default: false,
            filtersModels: true,
          },
        ],
        methods: [
          { type: "oauth", label: "Browser authorization", prompts: [] },
        ],
        capabilities: ["login", "models", "transport", "quota"],
        accounts: [{ id: "account-1", authenticated: false }],
      },
    ],
    runtime: { name: "node", nodeVersion: "v22" },
  });
  mocks.bindAccountProvider.mockImplementation(
    async (
      _app,
      _providerId,
      _pluginId,
      runtimeProviderId,
      runtimeAccountId,
      pluginOptions,
    ) => {
      card.settingsConfig.pluginProviderId = runtimeProviderId;
      if (runtimeAccountId)
        card.settingsConfig.pluginAccountId = runtimeAccountId;
      card.settingsConfig.pluginOptions = {
        ...(card.settingsConfig.pluginOptions ?? {}),
        [runtimeProviderId]: pluginOptions ?? {},
      };
    },
  );
  mocks.bind.mockResolvedValue(undefined);
  mocks.createProviderCard.mockResolvedValue("card-2");
  mocks.saveAccountSettings.mockResolvedValue(undefined);
  mocks.runHook.mockResolvedValue({
    session: "session-1",
    url: "https://auth.example.test/authorize",
    method: "code",
    instructions: "Authorize the plugin",
  });
  mocks.refreshModels.mockResolvedValue([]);
  mocks.refreshQuota.mockResolvedValue(null);
  mocks.getAll.mockResolvedValue({ "card-1": card });
  mocks.openExternal.mockResolvedValue(undefined);
});

describe("Magpie openPlugin install handoff", () => {
  it("prefills a pinned package source but leaves permission review unchecked", async () => {
    renderPanel({ packageName: "@example/page", version: "2.3.4" });
    const source = await screen.findByLabelText(
      "npm package or local directory/file",
    );
    expect(source).toHaveValue("@example/page@2.3.4");
    expect(screen.getByLabelText("Plugin ID (optional)")).toHaveValue("page");
    expect(
      screen.getByRole("checkbox", {
        name: /I reviewed and approve running the plugin program/,
      }),
    ).not.toBeChecked();
  });
});

describe("Provider plugin lifecycle UI", () => {
  it("reviews npm registry access and defaults the package runtime to Node.js", async () => {
    renderPanel();
    fireEvent.change(
      screen.getByRole("textbox", {
        name: "npm package or local directory/file",
      }),
      {
        target: { value: "@example/opencode-provider-example@1.0.0" },
      },
    );
    expect(
      screen.getByRole("combobox", { name: "JavaScript runtime" }),
    ).toHaveValue("node");
    expect(screen.getByText(/registry\.npmjs\.org/)).toBeInTheDocument();
    fireEvent.click(screen.getAllByRole("checkbox").at(-1)!);
    fireEvent.click(screen.getByRole("button", { name: "Install disabled" }));
    await waitFor(() => expect(mocks.install).toHaveBeenCalledTimes(1));
    const [bundle] = mocks.install.mock.calls[0] as [
      ProviderPluginBundle,
      boolean,
    ];
    expect(bundle.manifest.runtime?.package).toMatchObject({
      source: "@example/opencode-provider-example@1.0.0",
      runtime: "node",
    });
    expect(bundle.manifest.permissions?.networkOrigins).toContain(
      "https://registry.npmjs.org",
    );
  });

  it("discovers auth methods, saves the Provider mapping, and finishes OAuth without returning tokens to the UI", async () => {
    const registry: ProviderPluginRegistry = {
      plugins: { "example-provider": installedPlugin },
    };
    mocks.getRegistry.mockResolvedValue(registry);
    mocks.runHook
      .mockResolvedValueOnce({
        session: "session-1",
        url: "https://auth.example.test/authorize",
        method: "code",
        instructions: "Paste the code",
      })
      .mockResolvedValueOnce({
        authenticated: true,
        account: "card-1",
      });
    mocks.runtimeInfo.mockResolvedValue({
      protocolVersion: 1,
      providers: [
        {
          id: "example",
          name: "Example Provider",
          searches: true,
          risk: { atRisk: true },
          options: [
            {
              key: "freeOnly",
              label: "Free models only",
              default: false,
              filtersModels: true,
            },
          ],
          methods: [
            { type: "oauth", label: "Browser authorization", prompts: [] },
          ],
          capabilities: ["login", "models", "transport", "quota"],
          accounts: [{ id: "account-1", authenticated: false }],
        },
      ],
      runtime: { name: "node", nodeVersion: "v22" },
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    renderPanel();
    await screen.findByText("Example Provider · 1.0.0");
    fireEvent.change(
      screen.getByRole("combobox", { name: "Provider plugin" }),
      {
        target: { value: "example-provider" },
      },
    );
    fireEvent.click(screen.getAllByRole("checkbox").at(-1)!);
    fireEvent.click(
      screen.getByRole("button", {
        name: "Apply binding to selected Provider",
      }),
    );
    await waitFor(() => expect(mocks.bind).toHaveBeenCalled());
    fireEvent.click(
      screen.getByRole("button", {
        name: "Read plugin Providers and login methods",
      }),
    );
    await screen.findByRole("combobox", { name: "Provider in plugin" });
    const saveProviderButton = screen.getByRole("button", {
      name: "Save plugin Provider selection",
    });
    await waitFor(() => expect(saveProviderButton).toBeEnabled());
    fireEvent.click(saveProviderButton);
    await waitFor(() => expect(mocks.bindAccountProvider).toHaveBeenCalled());
    expect(screen.getByTestId("provider-plugin-auth-method")).toHaveTextContent(
      "Browser authorization",
    );
    expect(
      screen.getByText(
        /This Provider says its upstream handles native web-search tools/,
      ),
    ).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "Start plugin sign-in" }),
    );
    expect(confirm).toHaveBeenCalledWith(
      "This plugin's author warns that its vendor may suspend or ban an account it sees used outside the vendor's own apps. Use an account you can afford to lose.",
    );
    await screen.findByText("Paste the code");
    expect(mocks.openExternal).toHaveBeenCalledWith(
      "https://auth.example.test/authorize",
    );
    fireEvent.change(
      screen.getByRole("textbox", {
        name: "Paste the authorization code if requested",
      }),
      {
        target: { value: "one-time-code" },
      },
    );
    fireEvent.click(
      screen.getByRole("button", { name: "Finish sign-in and save account" }),
    );
    await waitFor(() => expect(mocks.runHook).toHaveBeenCalledTimes(2));
    expect(mocks.saveAccountSettings).not.toHaveBeenCalled();
    confirm.mockRestore();
  });

  it("stores the selected OpenCode Provider association with its capability list", async () => {
    mocks.getRegistry.mockResolvedValue({
      plugins: { "example-provider": installedPlugin },
    });
    renderPanel();
    await screen.findByText("Example Provider · 1.0.0");
    fireEvent.change(
      screen.getByRole("combobox", { name: "Provider plugin" }),
      {
        target: { value: "example-provider" },
      },
    );
    fireEvent.click(
      screen.getByRole("button", {
        name: "Read plugin Providers and login methods",
      }),
    );
    await screen.findByRole("combobox", { name: "Provider in plugin" });
    fireEvent.click(screen.getByRole("checkbox", { name: /Free models only/ }));
    fireEvent.click(
      screen.getByRole("button", { name: "Save plugin Provider selection" }),
    );
    await waitFor(() =>
      expect(mocks.bindAccountProvider).toHaveBeenCalledWith(
        "claude",
        "card-1",
        "example-provider",
        "example",
        "card-1",
        { freeOnly: true },
      ),
    );
    await waitFor(() =>
      expect(mocks.refreshModels).toHaveBeenCalledWith(
        "claude",
        "card-1",
        "example-provider",
      ),
    );
    expect(card.settingsConfig.pluginOptions).toEqual({
      example: { freeOnly: true },
    });
  });

  it("renders plugin-reported calls as account-scoped structured history", async () => {
    card.settingsConfig = {
      pluginProviderId: "example",
      pluginAccountId: "provider-account-42",
    };
    mocks.getRegistry.mockResolvedValue({
      plugins: { "example-provider": installedPlugin },
    });
    mocks.runtimeInfo.mockResolvedValue({
      protocolVersion: 1,
      providers: [
        {
          id: "example",
          name: "Example Provider",
          options: [],
          methods: [{ type: "api", label: "API key", prompts: [] }],
          capabilities: ["login", "transport", "calls"],
          accounts: [{ id: "provider-account-42", authenticated: true }],
        },
      ],
      runtime: { name: "node", nodeVersion: "v22" },
    });
    mocks.runHook.mockResolvedValue({
      calls: [
        {
          rid: "external-rid-1",
          t: 1_700_000_000_000,
          model: "provider-model",
          in: 12,
          out: 5,
          cache_read: 7,
          cache_write: 2,
          cost: 0.0025,
          session: "session-abc",
          kind: "cache_keepalive",
          status: 200,
          ms: 2988,
        },
      ],
    });
    renderPanel();
    await screen.findByText("Example Provider · 1.0.0");
    fireEvent.change(
      screen.getByRole("combobox", { name: "Provider plugin" }),
      { target: { value: "example-provider" } },
    );
    fireEvent.click(
      screen.getByRole("checkbox", {
        name: "I approve sharing this card's settings and the full model request, including prompts and tool arguments, with the plugin.",
      }),
    );
    fireEvent.click(
      screen.getByRole("button", {
        name: "Read plugin Providers and login methods",
      }),
    );
    await screen.findByRole("combobox", { name: "Provider in plugin" });
    fireEvent.click(
      screen.getByRole("button", { name: "Load external calls" }),
    );

    await screen.findByRole("region", { name: "Plugin-reported calls" });
    expect(screen.getByText("provider-account-42")).toBeInTheDocument();
    expect(screen.getAllByText("Example Provider").length).toBeGreaterThan(0);
    expect(screen.getByText("provider-model")).toBeInTheDocument();
    expect(screen.getByText("session-abc")).toBeInTheDocument();
    expect(screen.getByText("$0.0025")).toBeInTheDocument();
    expect(screen.getByText("Kind cache_keepalive")).toBeInTheDocument();
    expect(screen.getByText("Status 200")).toBeInTheDocument();
    expect(screen.getByText("Duration 2,988 ms")).toBeInTheDocument();
    expect(
      screen.queryByLabelText("Plugin call result"),
    ).not.toBeInTheDocument();
    const calls = mocks.runHook.mock.calls.find(
      ([, , params]) =>
        (params as Record<string, unknown>).operation === "calls",
    );
    expect(calls?.[2]).toMatchObject({
      operation: "calls",
      account: "card-1",
    });
    expect((calls?.[2] as Record<string, unknown>).since).toBeGreaterThan(0);
  });

  it("pins an npm version during update and offers a rollback to the prior bundle", async () => {
    const previousBundle = {
      ...installedPlugin.bundle,
      manifest: {
        ...installedPlugin.bundle.manifest,
        version: "0.9.0",
      },
    };
    mocks.update.mockImplementation(async (bundle) => ({
      plugins: {
        "example-provider": {
          ...installedPlugin,
          bundle,
          previousVersion: "0.9.0",
          previousBundle,
        },
      },
    }));
    mocks.getRegistry.mockResolvedValue({
      plugins: {
        "example-provider": {
          ...installedPlugin,
          previousVersion: "0.9.0",
          previousBundle,
        },
      },
    });
    renderPanel();
    await screen.findByText("Example Provider · 1.0.0");
    fireEvent.click(screen.getByRole("button", { name: "Edit and update" }));
    expect(
      screen.getByRole("textbox", {
        name: "npm package or local directory/file",
      }),
    ).toHaveValue("@example/opencode-provider-example@1.0.1");
    fireEvent.click(screen.getAllByRole("checkbox").at(-1)!);
    fireEvent.click(screen.getByRole("button", { name: "Update plugin" }));
    await waitFor(() => expect(mocks.update).toHaveBeenCalledTimes(1));
    const [bundle] = mocks.update.mock.calls[0] as [
      ProviderPluginBundle,
      boolean,
    ];
    expect(bundle.manifest.version).toBe("1.0.1");
    expect(bundle.manifest.runtime?.package?.source).toBe(
      "@example/opencode-provider-example@1.0.1",
    );
    fireEvent.click(screen.getByRole("button", { name: "Roll back to 0.9.0" }));
    await waitFor(() =>
      expect(mocks.rollback).toHaveBeenCalledWith("example-provider", false),
    );
  });

  it("requires a separate grant when rollback restores a requested permission", async () => {
    mocks.getRegistry.mockResolvedValue({
      plugins: {
        "example-provider": {
          ...installedPlugin,
          previousVersion: "0.9.0",
          previousBundle: {
            ...installedPlugin.bundle,
            manifest: {
              ...installedPlugin.bundle.manifest,
              version: "0.9.0",
              permissions: {
                ...installedPlugin.bundle.manifest.permissions,
                networkOrigins: [
                  ...installedPlugin.bundle.manifest.permissions.networkOrigins,
                  "https://legacy.example.test",
                ],
              },
            },
          },
        },
      },
    });
    renderPanel();
    await screen.findByText("Example Provider · 1.0.0");
    const rollback = screen.getByRole("button", {
      name: "Roll back to 0.9.0",
    });
    expect(rollback).toBeDisabled();
    fireEvent.click(
      screen.getByRole("checkbox", {
        name: "This rollback requests these permissions. Review and approve them to continue.",
      }),
    );
    fireEvent.click(rollback);
    await waitFor(() =>
      expect(mocks.rollback).toHaveBeenCalledWith("example-provider", true),
    );
  });
});
