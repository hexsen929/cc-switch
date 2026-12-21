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

export interface MagpieProviderActions {
  pluginId: string;
  packageName?: string | null;
  packageVersion?: string | null;
  extensions: MagpiePackageExtensions;
  actions: MagpieProviderMenuAction[];
}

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
};
