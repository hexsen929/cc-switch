import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SkillToolsPanel } from "@/components/skills/SkillToolsPanel";
import type { SkillTool, SkillToolCheck } from "@/lib/api/skillTools";

const m = vi.hoisted(() => ({
  list: vi.fn(),
  discover: vi.fn(),
  save: vi.fn(),
  remove: vi.fn(),
  check: vi.fn(),
  update: vi.fn(),
  planUninstall: vi.fn(),
  uninstall: vi.fn(),
  success: vi.fn(),
  error: vi.fn(),
}));

vi.mock("@/lib/api/skillTools", () => ({
  skillToolsApi: {
    list: m.list,
    discover: m.discover,
    save: m.save,
    remove: m.remove,
    check: m.check,
    update: m.update,
    planUninstall: m.planUninstall,
    uninstall: m.uninstall,
  },
}));
vi.mock("@/lib/toast", () => ({
  toast: { success: m.success, error: m.error },
}));

const entry: SkillTool = {
  id: "record-1",
  name: "Desktop helper",
  executable: "agent-desktop",
  versionArgs: ["--version"],
  linkedSkills: ["agent-desktop"],
  source: {
    kind: "npm",
    package: "agent-desktop",
    manager: "",
    allowScripts: [],
  },
};
const status: SkillToolCheck = {
  id: entry.id,
  currentVersion: "1.3.0",
  latestVersion: "1.4.0",
  executablePath: "/opt/homebrew/bin/agent-desktop",
  updateAvailable: true,
  currentError: null,
  latestError: null,
};

function renderPanel() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <SkillToolsPanel skills={[]} />
    </QueryClientProvider>,
  );
}

describe("SkillToolsPanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    m.list.mockResolvedValue([entry]);
    m.discover.mockResolvedValue({ tools: [], scannedSkills: 0, warnings: [] });
    m.check.mockResolvedValue(status);
    m.save.mockResolvedValue({ ...entry, id: "new-record" });
    m.remove.mockResolvedValue(undefined);
    m.update.mockResolvedValue({
      check: { ...status, currentVersion: "1.4.0", updateAvailable: false },
      output: "Installed",
    });
    m.planUninstall.mockResolvedValue({
      record: entry,
      executablePath: "/opt/homebrew/bin/agent-desktop",
      realPath:
        "/opt/homebrew/lib/node_modules/agent-desktop/bin/agent-desktop",
      program: "/opt/homebrew/bin/npm",
      args: [
        "uninstall",
        "--global",
        "--prefix",
        "/opt/homebrew",
        "agent-desktop",
      ],
      ownedPath: "/opt/homebrew/lib/node_modules/agent-desktop",
      affectedSkills: ["agent-desktop"],
      otherRecords: [],
    });
    m.uninstall.mockResolvedValue({
      check: {
        ...status,
        executablePath: null,
        currentVersion: null,
        updateAvailable: false,
      },
      output: "Uninstalled selected package",
    });
  });

  it("does not run commands when displaying stored records", async () => {
    renderPanel();
    expect(
      await screen.findByRole("region", { name: entry.name }),
    ).toBeInTheDocument();
    expect(m.check).not.toHaveBeenCalled();
    expect(m.update).not.toHaveBeenCalled();
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.check" }),
    );
    await waitFor(() => expect(m.check).toHaveBeenCalledWith(entry.id));
    expect(
      await screen.findByText("skills.updateAvailable"),
    ).toBeInTheDocument();
  });

  it("confirms removal and only deletes the management record", async () => {
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.remove" }),
    );
    expect(m.remove).not.toHaveBeenCalled();
    const dialog = screen.getByRole("dialog");
    expect(
      within(dialog).getByText("skillTools.removeDescription"),
    ).toBeInTheDocument();
    m.list.mockResolvedValue([]);
    await userEvent.click(
      within(dialog).getByRole("button", { name: "skillTools.remove" }),
    );
    await waitFor(() => expect(m.remove).toHaveBeenCalledWith(entry.id));
    expect(await screen.findByText("skillTools.empty")).toBeInTheDocument();
    expect(m.update).not.toHaveBeenCalled();
  });

  it("adds another npm binary without running installation", async () => {
    m.list.mockResolvedValue([]);
    renderPanel();
    await screen.findByText("skillTools.empty");
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.add" }),
    );
    const dialog = screen.getByRole("dialog");
    await userEvent.type(
      within(dialog).getByLabelText("skillTools.name"),
      "Browser helper",
    );
    await userEvent.type(
      within(dialog).getByLabelText("skillTools.executable"),
      "agent-browser",
    );
    await userEvent.type(
      within(dialog).getByLabelText("skillTools.package"),
      "agent-browser",
    );
    await userEvent.type(
      within(dialog).getByLabelText("skillTools.allowScripts"),
      "esbuild,node-gyp",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "common.save" }),
    );
    await waitFor(() =>
      expect(m.save).toHaveBeenCalledWith(
        expect.objectContaining({
          name: "Browser helper",
          executable: "agent-browser",
          versionArgs: ["--version"],
          source: {
            kind: "npm",
            package: "agent-browser",
            manager: "",
            allowScripts: ["esbuild", "node-gyp"],
          },
        }),
      ),
    );
    expect(m.update).not.toHaveBeenCalled();
    expect(m.check).not.toHaveBeenCalled();
  });

  it("keeps custom program arguments separate and previews an update before running", async () => {
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await userEvent.click(screen.getByRole("button", { name: "common.edit" }));
    const editor = screen.getByRole("dialog");
    await userEvent.selectOptions(
      within(editor).getByLabelText("skillTools.source"),
      "command",
    );
    await userEvent.type(
      within(editor).getByLabelText("skillTools.updateArgs"),
      "self\nupdate\n--yes",
    );
    await userEvent.click(
      within(editor).getByRole("button", { name: "common.save" }),
    );
    await waitFor(() =>
      expect(m.save).toHaveBeenCalledWith(
        expect.objectContaining({
          source: {
            kind: "command",
            program: "agent-desktop",
            args: ["self", "update", "--yes"],
            repository: "",
          },
        }),
      ),
    );
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.update" }),
    );
    expect(m.update).not.toHaveBeenCalled();
    await userEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", {
        name: "common.confirm",
      }),
    );
    await waitFor(() => expect(m.update).toHaveBeenCalledWith(entry.id));
    expect(await screen.findByText("Installed")).toBeInTheDocument();
  });

  it("reports update failures and permits retry", async () => {
    m.update.mockRejectedValueOnce(new Error("Executable is still 1.3.0"));
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.update" }),
    );
    await userEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", {
        name: "common.confirm",
      }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Executable is still 1.3.0",
    );
    expect(
      screen.getByRole("button", { name: "skillTools.update" }),
    ).toBeEnabled();
    expect(m.success).not.toHaveBeenCalled();
  });

  it("previews the selected installation and uninstalls only after confirmation, keeping the record", async () => {
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.uninstall" }),
    );
    const dialog = await screen.findByRole("dialog");
    expect(m.planUninstall).toHaveBeenCalledWith(entry.id);
    expect(m.uninstall).not.toHaveBeenCalled();
    expect(
      within(dialog).getByText("/opt/homebrew/bin/agent-desktop"),
    ).toBeInTheDocument();
    expect(within(dialog).getByText(/--prefix/)).toHaveTextContent(
      "/opt/homebrew",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "skillTools.uninstall" }),
    );
    await waitFor(() =>
      expect(m.uninstall).toHaveBeenCalledWith(
        expect.objectContaining({ record: entry }),
      ),
    );
    expect(
      await screen.findByText("Uninstalled selected package"),
    ).toBeInTheDocument();
    expect(m.remove).not.toHaveBeenCalled();
    expect(
      screen.getByRole("region", { name: entry.name }),
    ).toBeInTheDocument();
    await userEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", {
        name: "common.close",
      }),
    );
    expect(
      screen.getByRole("button", { name: "skillTools.install" }),
    ).toBeEnabled();
  });

  it("does not execute uninstall when its preview is cancelled", async () => {
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await userEvent.click(
      screen.getByRole("button", { name: "skillTools.uninstall" }),
    );
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "common.cancel" }),
    );
    expect(m.uninstall).not.toHaveBeenCalled();
    expect(m.remove).not.toHaveBeenCalled();
  });

  it("automatically scans on entry and shows application and bundled dependencies without installing them", async () => {
    m.discover.mockResolvedValue({
      scannedSkills: 3,
      warnings: [],
      tools: [
        {
          name: "wechatide",
          executablePath: "/Applications/Devtools.app/Contents/MacOS/wechatide",
          linkedSkills: ["wechatide-skill"],
          owner: "application",
          ownerPath: "/Applications/Devtools.app",
          suggestedRecord: null,
          managedId: null,
        },
        {
          name: "panda-dex-dumper",
          executablePath: "/skills/rev-dex-dumper/panda-dex-dumper",
          linkedSkills: ["rev-dex-dumper"],
          owner: "bundled",
          ownerPath: "/skills/rev-dex-dumper",
          suggestedRecord: null,
          managedId: null,
        },
      ],
    });
    renderPanel();
    expect(
      await screen.findByRole("article", { name: "wechatide" }),
    ).toHaveTextContent("/Applications/Devtools.app");
    expect(
      screen.getByRole("article", { name: "panda-dex-dumper" }),
    ).toHaveTextContent("skillTools.owners.bundled");
    expect(m.discover).toHaveBeenCalledTimes(1);
    expect(m.save).not.toHaveBeenCalled();
    expect(m.update).not.toHaveBeenCalled();
    expect(
      within(screen.getByRole("article", { name: "wechatide" })).queryByRole(
        "button",
      ),
    ).not.toBeInTheDocument();
  });

  it("adds a verified discovery with its package and Skill associations without executing it", async () => {
    const suggested = {
      ...entry,
      id: "",
      name: "browser-helper",
      executable: "/opt/homebrew/bin/browser-helper",
      linkedSkills: ["browser-skill"],
    };
    m.discover.mockResolvedValue({
      scannedSkills: 1,
      warnings: [],
      tools: [
        {
          name: suggested.name,
          executablePath: suggested.executable,
          linkedSkills: suggested.linkedSkills,
          owner: "npm",
          ownerPath: "/opt/homebrew",
          suggestedRecord: suggested,
          managedId: null,
        },
      ],
    });
    renderPanel();
    const candidate = await screen.findByRole("article", {
      name: suggested.name,
    });
    m.list.mockResolvedValue([entry, { ...suggested, id: "new-record" }]);
    await userEvent.click(
      within(candidate).getByRole("button", { name: "skillTools.manage" }),
    );
    await waitFor(() => expect(m.save).toHaveBeenCalledWith(suggested));
    expect(
      await screen.findByRole("region", { name: suggested.name }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("article", { name: suggested.name }),
    ).not.toBeInTheDocument();
    expect(m.check).not.toHaveBeenCalled();
    expect(m.update).not.toHaveBeenCalled();
  });

  it("does not duplicate an already managed installation from a scan", async () => {
    m.discover.mockResolvedValue({
      scannedSkills: 1,
      warnings: [],
      tools: [
        {
          name: "agent-desktop",
          executablePath: "/opt/homebrew/bin/agent-desktop",
          linkedSkills: ["agent-desktop"],
          owner: "npm",
          ownerPath: "/opt/homebrew",
          suggestedRecord: entry,
          managedId: entry.id,
        },
      ],
    });
    renderPanel();
    await screen.findByRole("region", { name: entry.name });
    await waitFor(() => expect(m.discover).toHaveBeenCalled());
    expect(
      screen.queryByRole("button", { name: "skillTools.manage" }),
    ).not.toBeInTheDocument();
  });
});
