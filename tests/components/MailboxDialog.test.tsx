import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MailboxDialog } from "@/components/mcp/MailboxDialog";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  error: vi.fn(),
  success: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: mocks.invoke,
  isTauri: () => false,
}));
vi.mock("@/lib/toast", () => ({
  toast: { error: mocks.error, success: mocks.success },
}));
vi.mock("@/components/shell/AppGlyph", () => ({
  APP_DISPLAY_NAME: { codex: "Codex", claude: "Claude Code" },
}));

const endpoint = "http://127.0.0.1:15721/mcp/cc-switch/mailbox";
const config = { enabled: false, retentionDays: 14, disabledTools: [] };
function button(name: string) {
  return screen.getByRole("button", { name });
}
async function openDialog() {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <MailboxDialog appIds={["codex", "claude"]} onClose={vi.fn()} />
    </QueryClientProvider>,
  );
  return await screen.findByRole("switch", { name: "mailbox.enable" });
}

describe("MailboxDialog", () => {
  beforeEach(() => {
    mocks.invoke
      .mockReset()
      .mockImplementation(
        async (command: string, args?: Record<string, unknown>) => {
          switch (command) {
            case "get_mailbox_config":
              return { config, running: false, endpoint };
            case "set_mailbox_config":
              return { config: args?.config, running: true, endpoint };
            case "add_mailbox_to_apps":
              return;
            case "list_mailbox_channels":
              return [
                { name: "team", folder: "/repo", messages: 1, last_id: 43 },
              ];
            case "read_mailbox_channel":
              return {
                messages: [
                  {
                    id: 43,
                    agent: "codex",
                    at: "2026-12-01T00:00:00Z",
                    text: "Check <b>build</b>",
                  },
                ],
                has_older: false,
              };
            case "delete_mailbox_messages":
              return 1;
            default:
              throw new Error(command);
          }
        },
      );
  });
  it("associates the access notice and confirmation with their respective dialogs", async () => {
    await openDialog();
    expect(
      screen.getByRole("dialog", { name: "mailbox.title" }),
    ).toHaveAccessibleDescription("mailbox.help");
    fireEvent.change(screen.getByRole("spinbutton"), {
      target: { value: "2" },
    });
    fireEvent.click(button("common.save"));
    expect(
      await screen.findByRole("dialog", { name: "mailbox.retention" }),
    ).toHaveAccessibleDescription("mailbox.shorten");
  });
  it("keeps saving separate from syncing and writes only selected clients", async () => {
    const toggle = await openDialog();
    expect(toggle).not.toBeChecked();
    expect(button("mailbox.install")).toBeDisabled();
    fireEvent.click(toggle);
    fireEvent.click(screen.getByLabelText("post"));
    fireEvent.click(button("common.save"));
    await screen.findByText("mailbox.online");
    expect(mocks.invoke).toHaveBeenCalledWith("set_mailbox_config", {
      config: { ...config, enabled: true, disabledTools: ["post"] },
    });
    expect(
      mocks.invoke.mock.calls.some(([cmd]) => cmd === "add_mailbox_to_apps"),
    ).toBe(false);
    expect(button("mailbox.install")).toBeDisabled();
    fireEvent.click(screen.getByLabelText("Codex"));
    fireEvent.click(button("mailbox.install"));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("add_mailbox_to_apps", {
        apps: ["codex"],
      }),
    );
  });
  it("confirms a shorter retention before changing the saved policy", async () => {
    await openDialog();
    fireEvent.change(screen.getByRole("spinbutton"), {
      target: { value: "7" },
    });
    fireEvent.click(button("common.save"));
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
    fireEvent.click(
      await screen.findByRole("button", { name: "common.confirm" }),
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("set_mailbox_config", {
        config: { ...config, retentionDays: 7 },
      }),
    );
  });
  it("shows messages as plain text and limits a confirmed clear to the selected snapshot", async () => {
    await openDialog();
    fireEvent.click(button("mailbox.inbox"));
    expect(await screen.findByText("Check <b>build</b>")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("read_mailbox_channel", {
      folder: "/repo",
      channel: "team",
      before: null,
    });
    fireEvent.click(button("mailbox.clear"));
    expect(
      mocks.invoke.mock.calls.some(
        ([cmd]) => cmd === "delete_mailbox_messages",
      ),
    ).toBe(false);
    fireEvent.click(
      await screen.findByRole("button", { name: "common.delete" }),
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("delete_mailbox_messages", {
        folder: "/repo",
        channel: "team",
        id: null,
        through: 43,
      }),
    );
  });
  it("labels named project scopes in the inbox", async () => {
    mocks.invoke.mockImplementation(
      async (command: string, args?: Record<string, unknown>) => {
        if (command === "get_mailbox_config")
          return { config, running: true, endpoint };
        if (command === "list_mailbox_channels")
          return [
            {
              name: "handoff",
              folder: "project:cc-switch",
              messages: 1,
              last_id: 43,
            },
          ];
        if (command === "read_mailbox_channel")
          return {
            messages: [
              {
                id: 43,
                agent: "codex",
                at: "2026-12-01T00:00:00Z",
                text: "Worktree reply",
              },
            ],
            has_older: false,
          };
        throw new Error(command);
      },
    );
    await openDialog();
    fireEvent.click(button("mailbox.inbox"));
    expect(await screen.findByRole("option")).toHaveTextContent(
      "handoff · Project cc-switch (1)",
    );
    expect(await screen.findByText("Worktree reply")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("read_mailbox_channel", {
      folder: "project:cc-switch",
      channel: "handoff",
      before: null,
    });
  });
  it("does not install when the listener cannot serve loopback clients", async () => {
    mocks.invoke.mockResolvedValueOnce({
      config,
      running: true,
      endpoint: null,
    });
    fireEvent.click(await openDialog());
    expect(screen.getByRole("alert")).toHaveTextContent("mailbox.loopback");
    expect(button("common.save")).toBeDisabled();
    expect(button("mailbox.install")).toBeDisabled();
  });
});
