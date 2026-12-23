import { invoke } from "@tauri-apps/api/core";

export interface MagpieAgentDescriptor {
  id: string;
  name: string;
  config: string;
  format: string;
  model: string;
  prefix: string;
  bin: string;
  dir: string;
  ua: string[];
  aliases: string[];
  library?: {
    instructions: string;
    mcp: string;
    mcpFormat: string;
    skills: string;
  } | null;
  notice: string;
  merge: string[];
  base: string;
  launch?: {
    env: Record<string, string>;
    model: string;
    args: Record<string, string>;
    plain: string[];
  } | null;
  effort: boolean;
  wsl: boolean;
  startup?: {
    config: string;
    format: string;
    model: string;
    keys: Record<string, unknown>;
  } | null;
}

export interface MagpieAgentPackage {
  packageName: string;
  packageVersion: string;
  agent: MagpieAgentDescriptor;
  packageRoot: string;
  descriptorPath: string;
  sourceKind: "magpieInstalled" | "ccSwitchProviderPlugin" | "both";
  providerPluginId: string | null;
  librarySkillIds: string[];
  librarySelectionError: string | null;
  startupModel: string;
  startupSelectionError: string | null;
}

export interface MagpieAgentDiscoveryResult {
  agents: MagpieAgentPackage[];
  notices: string[];
}

export interface MagpieEffortModel {
  id: string;
  reasoning: boolean;
  efforts: string[];
}

export interface MagpieAgentEffortPreference {
  agentId: string;
  modelPrefix: string;
  userAgentPrefixes: string[];
  models: MagpieEffortModel[];
  effort: string;
}

export interface MagpieAgentConnectInput {
  agentId: string;
  packageName: string;
  pluginsRoot: string;
  packageRoot: string;
  providerPluginId: string;
  gateway: { url: string; v1: string; key: string };
  model: string;
  models: Array<{ id: string; name: string; [key: string]: unknown }>;
  decisionModels: Array<{ id: string; name: string; [key: string]: unknown }>;
  launchPlain?: string;
  librarySkillIds: string[];
}

export interface MagpieAgentChange {
  path: string;
  before: string | null;
  after: string | null;
  redacted: boolean;
}

export interface MagpieAgentPreview {
  agentId: string;
  agentName: string;
  packageName: string;
  configPath: string;
  configFormat: string;
  planToken: string;
  changes: MagpieAgentChange[];
  unsupportedLibraryDestinations: string[];
  ownModels: unknown[];
  note: string;
}

export interface MagpieAgentApplyReceipt {
  receiptId: string;
  targetPath: string;
  backupPath: string | null;
  appliedSha256: string;
  createdTarget: boolean;
  librarySkillIds: string[];
  files?: Array<{
    targetPath: string;
    backupPath?: string | null;
    appliedSha256: string;
    createdTarget: boolean;
    appliedExists?: boolean;
    maxBytes?: number;
  }>;
}

export const magpieAgentApi = {
  discover: (pluginsRoot?: string) =>
    invoke<MagpieAgentPackage[]>("discover_magpie_agent_packages", {
      pluginsRoot: pluginsRoot?.trim() || null,
    }),
  discoverWithProviderPackages: (
    pluginsRoot: string | undefined,
    packagePreparationConfirmed: boolean,
  ) =>
    invoke<MagpieAgentDiscoveryResult>(
      "discover_provider_plugin_magpie_agents",
      {
        pluginsRoot: pluginsRoot?.trim() || null,
        packagePreparationConfirmed,
      },
    ),
  preview: (input: MagpieAgentConnectInput) =>
    invoke<MagpieAgentPreview>("preview_magpie_agent_config", { input }),
  apply: (input: MagpieAgentConnectInput, planToken: string) =>
    invoke<MagpieAgentApplyReceipt>("apply_magpie_agent_config", {
      input,
      planToken,
    }),
  launch: (input: MagpieAgentConnectInput) =>
    invoke<void>("launch_magpie_agent", { input }),
  rollback: (receipt: MagpieAgentApplyReceipt) =>
    invoke<void>("rollback_magpie_agent_config", { receipt }),
  getEffortPreferences: () =>
    invoke<MagpieAgentEffortPreference[]>(
      "get_magpie_agent_effort_preferences",
    ),
  setEffortPreference: (preference: MagpieAgentEffortPreference) =>
    invoke<MagpieAgentEffortPreference[]>(
      "set_magpie_agent_effort_preference",
      { preference },
    ),
};
