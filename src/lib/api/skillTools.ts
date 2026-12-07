import { invoke } from "@tauri-apps/api/core";

export type SkillToolSource =
  | { kind: "npm"; package: string; manager: string; allowScripts: string[] }
  | { kind: "brew" | "pipx" | "uv"; package: string; manager: string }
  | { kind: "command"; program: string; args: string[]; repository: string };

export interface SkillTool {
  id: string;
  name: string;
  executable: string;
  versionArgs: string[];
  linkedSkills: string[];
  source: SkillToolSource;
  uninstall?: { program: string; args: string[] };
}

export interface SkillToolUninstallPlan {
  record: SkillTool;
  executablePath: string;
  realPath: string;
  program: string;
  args: string[];
  ownedPath: string | null;
  affectedSkills: string[];
  otherRecords: string[];
}

export interface SkillToolCheck {
  id: string;
  executablePath: string | null;
  currentVersion: string | null;
  latestVersion: string | null;
  updateAvailable: boolean;
  currentError: string | null;
  latestError: string | null;
}

export interface SkillToolRunResult {
  check: SkillToolCheck;
  output: string;
}

export const skillToolsApi = {
  list: () => invoke<SkillTool[]>("list_skill_tools"),
  save: (record: SkillTool) => invoke<SkillTool>("save_skill_tool", { record }),
  remove: (id: string) => invoke<void>("remove_skill_tool", { id }),
  check: (id: string) => invoke<SkillToolCheck>("check_skill_tool", { id }),
  update: (id: string) =>
    invoke<SkillToolRunResult>("update_skill_tool", { id }),
  planUninstall: (id: string) =>
    invoke<SkillToolUninstallPlan>("plan_skill_tool_uninstall", { id }),
  uninstall: (plan: SkillToolUninstallPlan) =>
    invoke<SkillToolRunResult>("uninstall_skill_tool", { plan }),
};
