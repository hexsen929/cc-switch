import { invoke } from "@tauri-apps/api/core";
import type { AppId } from "./types";

export type ProviderPluginCapability =
  | "login"
  | "models"
  | "transport"
  | "quota"
  | "tools"
  | "gatewayHooks"
  | "search"
  | "agent"
  | "page"
  | "privacy";
export interface ProviderPluginBundle {
  manifest: {
    id: string;
    name: string;
    version: string;
    api: string;
    runtime?: {
      command?: string;
      args?: string[];
      package?: {
        source: string;
        runtime: "node" | "bun";
        providerId?: string;
        options?: unknown;
      };
    };
    baseUrl?: string;
    description?: string;
    capabilities: ProviderPluginCapability[];
    permissions?: {
      processExecution?: boolean;
      requestDataAccess?: boolean;
      gatewayHooks?: boolean;
      search?: boolean;
      networkOrigins?: string[];
      secretScopes?: string[];
    };
    settingsSchema?: unknown;
    requires?: string[];
    provides?: string[];
  };
  hooks: {
    login?: string | null;
    models?: string | null;
    transport?: string | null;
    quota?: string | null;
  };
}
export interface InstalledProviderPlugin {
  bundle: ProviderPluginBundle;
  enabled: boolean;
  grantedPermissions: {
    requestDataAccess: boolean;
    processExecution: boolean;
    gatewayHooks: boolean;
    search: boolean;
    networkOrigins: string[];
    secretScopes: string[];
  };
  contentSha256: string;
  settingsConfig: Record<string, unknown>;
  scheduledCheckinAccounts?: Record<string, string[]>;
  previousBundle?: ProviderPluginBundle | null;
  previousVersion?: string | null;
}
export interface ProviderPluginRegistry {
  plugins: Record<string, InstalledProviderPlugin>;
}

export interface MagpiePackageFile {
  relative: string;
}

export interface MagpiePackageLauncher {
  command: string;
  packageFile?: MagpiePackageFile | null;
  args: string[];
}

export interface MagpiePrivacyRulesDescriptor {
  launcher: MagpiePackageLauncher;
  name: { values: Record<string, string> };
  summary: { values: Record<string, string> };
  categories: {
    id: string;
    name: { values: Record<string, string> };
    summary: { values: Record<string, string> };
    label: string;
    enabledByDefault: boolean;
  }[];
}

export interface MagpiePrivacyModelHello {
  device: string;
  id: string;
  gpu: boolean;
  ms: number;
  gpuError: string;
  error: string;
}

export interface MagpiePackageExtensions {
  packageName?: string | null;
  packageVersion?: string | null;
  hasHostEntry: boolean;
  page?: {
    title: string;
    titles: Record<string, string>;
    file: MagpiePackageFile;
    icon?: MagpiePackageFile | null;
    replaces?: string | null;
    service?: { port: number; option?: string | null } | null;
    keepAlive: boolean;
  } | null;
  panels: {
    slot: string;
    title: string;
    titles: Record<string, string>;
    file: MagpiePackageFile;
  }[];
  actions: {
    id: string;
    menu: "provider" | "agent";
    title: string;
    titles: Record<string, string>;
  }[];
  permissions: string[];
  middleware?: MagpiePackageFile | null;
  hooks?: MagpiePackageFile | null;
  agent?: MagpiePackageFile | null;
  privacyModels?: { launcher: MagpiePackageLauncher } | null;
  privacyRules?: MagpiePrivacyRulesDescriptor | null;
}

export interface ProviderPluginMagpieExtensionsDiscovery {
  pluginId: string;
  enabled: boolean;
  status:
    | "discovered"
    | "noMagpieExtensions"
    | "noPackage"
    | "notPrepared"
    | "permissionRequired"
    | "invalidManifest";
  packageName?: string | null;
  packageVersion?: string | null;
  extensions?: MagpiePackageExtensions | null;
  message?: string | null;
}

export interface ProviderPluginAuthPrompt {
  key: string;
  label?: string;
  message?: string;
  type?: string;
  placeholder?: string;
  options?: { label: string; value: string; hint?: string }[];
}

export interface ProviderPluginAuthMethod {
  type: string;
  label: string;
  prompts?: ProviderPluginAuthPrompt[];
}

export interface ProviderPluginRuntimeOption {
  key: string;
  label: string;
  description?: string;
  default: boolean;
  confirm?: string;
  labels?: Record<string, string>;
  descriptions?: Record<string, string>;
  confirms?: Record<string, string>;
  filtersModels?: boolean;
  placement?: "top";
}

export interface ProviderPluginRuntimeProvider {
  id: string;
  name?: string;
  searches?: boolean;
  risk?: { atRisk: boolean; note?: string };
  methods?: ProviderPluginAuthMethod[];
  options?: ProviderPluginRuntimeOption[];
  models?: unknown;
  accounts?: {
    id: string;
    authenticated: boolean;
    type?: string;
    expires?: number;
  }[];
  capabilities?: string[];
}

export interface ProviderPluginRuntimeInfo {
  protocolVersion?: number;
  providers: ProviderPluginRuntimeProvider[];
  runtime?: { name?: string; version?: string };
}

export const providerPluginsApi = {
  getRegistry: () =>
    invoke<ProviderPluginRegistry>("get_provider_plugin_registry"),
  discoverMagpieExtensions: (id: string) =>
    invoke<ProviderPluginMagpieExtensionsDiscovery>(
      "discover_provider_plugin_magpie_extensions",
      { id },
    ),
  install: (bundle: ProviderPluginBundle, permissionsConfirmed: boolean) =>
    invoke<ProviderPluginRegistry>("install_provider_plugin", {
      bundle,
      permissionsConfirmed,
    }),
  update: (bundle: ProviderPluginBundle, permissionsConfirmed: boolean) =>
    invoke<ProviderPluginRegistry>("update_provider_plugin", {
      bundle,
      permissionsConfirmed,
    }),
  setEnabled: (id: string, enabled: boolean) =>
    invoke<ProviderPluginRegistry>("set_provider_plugin_enabled", {
      id,
      enabled,
    }),
  setScheduledCheckinAccount: (
    id: string,
    provider: string,
    account: string,
    enabled: boolean,
  ) =>
    invoke<ProviderPluginRegistry>("set_provider_plugin_checkin_account", {
      id,
      provider,
      account,
      enabled,
    }),
  saveSettings: (id: string, settings: unknown) =>
    invoke<ProviderPluginRegistry>("save_provider_plugin_settings", {
      id,
      settings,
    }),
  savePrivacyModels: (id: string, models: unknown[]) =>
    invoke<ProviderPluginRegistry>("save_provider_plugin_privacy_models", {
      id,
      models,
    }),
  probePrivacyModel: (id: string, modelId: string) =>
    invoke<MagpiePrivacyModelHello>("probe_provider_plugin_privacy_model", {
      id,
      modelId,
    }),
  remove: (id: string) =>
    invoke<ProviderPluginRegistry>("remove_provider_plugin", { id }),
  rollback: (id: string, permissionsConfirmed: boolean) =>
    invoke<ProviderPluginRegistry>("rollback_provider_plugin", {
      id,
      permissionsConfirmed,
    }),
  runtimeInfo: (id: string) =>
    invoke<ProviderPluginRuntimeInfo>("get_provider_plugin_runtime_info", {
      id,
    }),
  bindAccountProvider: (
    app: AppId,
    providerId: string,
    pluginId: string,
    pluginProviderId: string,
    pluginAccountId?: string,
    pluginOptions?: Record<string, boolean>,
  ) =>
    invoke<void>("bind_provider_plugin_account", {
      app,
      providerId,
      pluginId,
      pluginProviderId,
      pluginAccountId,
      pluginOptions,
    }),
  bind: (
    app: AppId,
    providerId: string,
    pluginId: string | null,
    permissionsConfirmed: boolean,
  ) =>
    invoke<void>("bind_provider_to_gateway_plugin", {
      app,
      providerId,
      pluginId,
      permissionsConfirmed,
    }),
  createProviderCard: (
    app: AppId,
    pluginId: string,
    accountSettings: unknown,
    permissionsConfirmed: boolean,
  ) =>
    invoke<string>("create_provider_plugin_card", {
      app,
      pluginId,
      accountSettings,
      permissionsConfirmed,
    }),
  saveAccountSettings: (
    app: AppId,
    providerId: string,
    pluginId: string,
    accountSettings: unknown,
    permissionsConfirmed: boolean,
  ) =>
    invoke<void>("save_provider_plugin_account_settings", {
      app,
      providerId,
      pluginId,
      accountSettings,
      permissionsConfirmed,
    }),
  runHook: (
    id: string,
    capability: ProviderPluginCapability,
    input: unknown,
    app?: AppId,
    providerId?: string,
  ) =>
    invoke<unknown>("invoke_provider_plugin_hook", {
      id,
      capability,
      input,
      app: providerId ? app : null,
      providerId: providerId ?? null,
    }),
  refreshModels: (app: AppId, providerId: string, pluginId: string) =>
    invoke<unknown>("refresh_provider_plugin_models", {
      app,
      providerId,
      pluginId,
    }),
  refreshNativeSearchCapability: (
    app: AppId,
    providerId: string,
    pluginId: string,
  ) =>
    invoke<boolean>("refresh_provider_plugin_native_search_capability", {
      app,
      providerId,
      pluginId,
    }),
  refreshQuota: (app: AppId, providerId: string, pluginId: string) =>
    invoke<unknown>("refresh_provider_plugin_quota", {
      app,
      providerId,
      pluginId,
    }),
  setToolsMcpForApp: (app: AppId, enabled: boolean) =>
    invoke<void>("set_plugin_tools_mcp_for_app", { app, enabled }),
  runAccountAction: (
    app: AppId,
    providerId: string,
    pluginId: string,
    actionId: string,
  ) =>
    invoke<{ message: string; url?: string }>(
      "run_provider_plugin_account_action",
      {
        app,
        providerId,
        pluginId,
        actionId,
      },
    ),
};
