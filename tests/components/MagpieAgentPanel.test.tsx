import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  discover: vi.fn(),
  discoverWithProviderPackages: vi.fn(),
  preview: vi.fn(),
  apply: vi.fn(),
  launch: vi.fn(),
  rollback: vi.fn(),
  getInstalledSkills: vi.fn(),
  getEffortPreferences: vi.fn(),
  setEffortPreference: vi.fn(),
}));

vi.mock("@/lib/api/magpieAgent", () => ({ magpieAgentApi: api }));
vi.mock("@/lib/api/skills", () => ({
  skillsApi: { getInstalled: api.getInstalledSkills },
}));

import { MagpieAgentPanel } from "@/components/proxy/MagpieAgentPanel";

const agentPackage = {
  packageName: "fixture-agent",
  packageVersion: "1.0.0",
  agent: {
    id: "fixture",
    name: "Fixture Agent",
    config: "~/.config/fixture/settings.json",
    format: "json",
    model: "",
    prefix: "",
    bin: "",
    dir: "",
    ua: [],
    aliases: [],
    library: {
      instructions: "",
      mcp: "",
      mcpFormat: "",
      skills: "~/.config/fixture/skills",
    },
    notice: "",
    merge: [],
    base: "",
    launch: null,
    effort: false,
    wsl: false,
    startup: null,
  },
  packageRoot: "/fixture-agent",
  descriptorPath: "/fixture-agent/fixture.agent.js",
  sourceKind: "magpieInstalled",
  providerPluginId: null,
  librarySkillIds: [],
  librarySelectionError: null,
  startupModel: "",
  startupSelectionError: null,
};

describe("MagpieAgentPanel Library Skills", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    api.discover.mockResolvedValue([agentPackage]);
    api.getInstalledSkills.mockResolvedValue([
      {
        id: "local:pdf",
        name: "PDF reader",
        description: "Read PDF documents",
        directory: "pdf-reader",
        apps: {},
        installedAt: 1,
      },
    ]);
    api.preview.mockResolvedValue({
      agentId: "fixture",
      agentName: "Fixture Agent",
      packageName: "fixture-agent",
      configPath: "/home/user/.config/fixture/settings.json",
      configFormat: "json",
      planToken: "preview-token",
      changes: [
        {
          path: "library.skills (~/.config/fixture/skills)",
          before: "Existing files are preserved",
          after: "1 managed Skill selected",
          redacted: true,
        },
      ],
      unsupportedLibraryDestinations: [],
      ownModels: [],
      note: "Apply creates backups.",
    });
    api.apply.mockResolvedValue({
      receiptId: "receipt",
      targetPath: "/home/user/.config/fixture/settings.json",
      backupPath: "/home/user/.config/fixture/settings.json.bak",
      appliedSha256: "abc",
      createdTarget: false,
      librarySkillIds: ["local:pdf"],
      files: [],
    });
    api.rollback.mockResolvedValue(undefined);
    api.getEffortPreferences.mockResolvedValue([]);
    api.setEffortPreference.mockImplementation(async (preference) => [
      preference,
    ]);
  });

  it("previews a selected managed Skill, applies it, and restores the selection on rollback", async () => {
    render(<MagpieAgentPanel />);
    const skill = await screen.findByRole("checkbox", {
      name: "Project PDF reader to this Agent",
    });
    expect(skill).not.toBeChecked();

    fireEvent.click(skill);
    fireEvent.click(
      screen.getByRole("button", { name: "proxy.magpieAgent.preview" }),
    );
    await screen.findByText("1 managed Skill selected");
    expect(api.preview).toHaveBeenCalledWith(
      expect.objectContaining({ librarySkillIds: ["local:pdf"] }),
    );

    fireEvent.click(
      screen.getByRole("button", { name: "proxy.magpieAgent.apply" }),
    );
    await waitFor(() =>
      expect(api.apply).toHaveBeenCalledWith(
        expect.objectContaining({ librarySkillIds: ["local:pdf"] }),
        "preview-token",
      ),
    );
    expect(skill).toBeChecked();

    fireEvent.click(
      screen.getByRole("button", { name: "proxy.magpieAgent.rollback" }),
    );
    await waitFor(() =>
      expect(api.rollback).toHaveBeenCalledWith(
        expect.objectContaining({ receiptId: "receipt" }),
      ),
    );
    expect(skill).not.toBeChecked();
  });

  it("saves a declared per-Agent reasoning effort with model and User-Agent scope", async () => {
    api.discover.mockResolvedValue([
      {
        ...agentPackage,
        agent: {
          ...agentPackage.agent,
          effort: true,
          prefix: "magpie/",
          ua: ["claude-code/"],
        },
      },
    ]);
    render(<MagpieAgentPanel />);
    await screen.findByText("Skills for this Agent");
    fireEvent.change(
      screen.getByLabelText("proxy.magpieAgent.modelListLabel"),
      {
        target: {
          value: JSON.stringify([
            {
              id: "reasoning-model",
              reasoning: true,
              efforts: ["low", "high"],
            },
          ]),
        },
      },
    );
    const effort = screen.getByRole("combobox", {
      name: "Per-Agent reasoning effort",
    });
    fireEvent.change(effort, { target: { value: "high" } });
    fireEvent.click(screen.getByRole("button", { name: "Save effort" }));
    await waitFor(() =>
      expect(api.setEffortPreference).toHaveBeenCalledWith({
        agentId: "fixture",
        modelPrefix: "magpie/",
        userAgentPrefixes: ["claude-code/"],
        models: [
          {
            id: "reasoning-model",
            reasoning: true,
            efforts: ["low", "high"],
          },
        ],
        effort: "high",
      }),
    );
  });
});
