import { invoke } from "@tauri-apps/api/core";
import type { MagpiePackageExtensions } from "@/lib/api/providerPlugins";

export interface MagpiePluginHtmlDocument {
  pluginId: string;
  relativePath: string;
  html: string;
  assetDirectory: string;
}

export interface MagpieProviderMenuAction {
  id: string;
  title: string;
  titles: Record<string, string>;
}

export interface MagpieAgentMenuAction {
  id: string;
  title: string;
  titles: Record<string, string>;
}

export interface MagpieProviderActions {
  pluginId: string;
  packageName?: string | null;
  packageVersion?: string | null;
  extensions: MagpiePackageExtensions;
  actions: MagpieProviderMenuAction[];
  agentActions: MagpieAgentMenuAction[];
}

export interface MagpiePreparedPagePlugin {
  pluginId: string;
  extensions: MagpiePackageExtensions;
  contentSha256: string;
  pageIconPath?: string | null;
}

export interface MagpieNpmPackageDetails {
  name: string;
  version?: string | null;
  description?: string | null;
  license?: string | null;
  homepage?: string | null;
  repository?: string | null;
  publisher?: string | null;
  readme?: string | null;
  readmeTruncated: boolean;
}

export type MagpieActionContext =
  | { id: string; provider: { id: string; name: string } }
  | { id: string; agent: { id: string; name: string } };

export const magpiePackageHtmlApi = {
  load: (pluginId: string, relativePath: string) =>
    invoke<MagpiePluginHtmlDocument>("load_magpie_plugin_html", {
      pluginId,
      relativePath,
    }),
  providerActions: (pluginId: string) =>
    invoke<MagpieProviderActions>("discover_magpie_provider_actions", {
      pluginId,
    }),
  preparedPagePlugins: () =>
    invoke<MagpiePreparedPagePlugin[]>("list_prepared_magpie_page_plugins"),
  npmPackageDetails: (packageName: string) =>
    invoke<MagpieNpmPackageDetails>("get_magpie_npm_package_details", {
      packageName,
    }),
  call: (
    pluginId: string,
    method: string,
    params: Record<string, unknown> = {},
  ) => invoke<unknown>("magpie_page_call", { pluginId, method, params }),
};
