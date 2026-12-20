import { invoke } from "@tauri-apps/api/core";
import type { AppId } from "./types";

export type ProviderPluginCapability =
  | "login"
  | "models"
  | "transport"
  | "quota";
export interface ProviderPluginBundle {
  manifest: {
    id: string;
    name: string;
    version: string;
    api: string;
    runtime?: {
      command: string;
      args?: string[];
    };
    baseUrl?: string;
    description?: string;
    capabilities: ProviderPluginCapability[];
    permissions?: {
      processExecution?: boolean;
      requestDataAccess?: boolean;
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
    networkOrigins: string[];
    secretScopes: string[];
  };
  contentSha256: string;
  settingsConfig: Record<string, unknown>;
}
export interface ProviderPluginRegistry {
  plugins: Record<string, InstalledProviderPlugin>;
}

export const providerPluginsApi = {
  getRegistry: () =>
    invoke<ProviderPluginRegistry>("get_provider_plugin_registry"),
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
  saveSettings: (id: string, settings: unknown) =>
    invoke<ProviderPluginRegistry>("save_provider_plugin_settings", {
      id,
      settings,
    }),
  remove: (id: string) =>
    invoke<ProviderPluginRegistry>("remove_provider_plugin", { id }),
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
  refreshQuota: (app: AppId, providerId: string, pluginId: string) =>
    invoke<unknown>("refresh_provider_plugin_quota", {
      app,
      providerId,
      pluginId,
    }),
};
