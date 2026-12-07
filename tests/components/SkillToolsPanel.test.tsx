import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SkillToolsPanel } from "@/components/skills/SkillToolsPanel";
import type { SkillTool, SkillToolCheck } from "@/lib/api/skillTools";

const m = vi.hoisted(() => ({
  list: vi.fn(),
  save: vi.fn(),
  remove: vi.fn(),
  check: vi.fn(),
  update: vi.fn(),
  success: vi.fn(),
  error: vi.fn(),
}));

vi.mock("@/lib/api/skillTools", () => ({
  skillToolsApi: {
    list: m.list,
    save: m.save,
    remove: m.remove,
    check: m.check,
    update: m.update,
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
    m.check.mockResolvedValue(status);
    m.save.mockResolvedValue({ ...entry, id: "new-record" });
    m.remove.mockResolvedValue(undefined);
    m.update.mockResolvedValue({
      check: { ...status, currentVersion: "1.4.0", updateAvailable: false },
      output: "Installed",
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
});
