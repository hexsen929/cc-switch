import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClientProvider } from "@tanstack/react-query";
import { describe, expect, it, vi } from "vitest";
import { ProviderForm } from "@/components/providers/forms/ProviderForm";
import { expectSaveBlocked } from "../utils/saveBlocked";
import { createTestQueryClient } from "../utils/testQueryClient";

const notifications = vi.hoisted(() => ({ error: vi.fn() }));
vi.mock("@/lib/toast", () => ({
  toast: { error: notifications.error, success: vi.fn() },
}));
vi.mock("@/components/JsonEditor", () => ({
  default: ({
    id,
    value,
    onChange,
  }: {
    id?: string;
    value: string;
    onChange: (value: string) => void;
  }) => (
    <textarea
      id={id}
      data-testid={id}
      value={value}
      onChange={(event) => onChange(event.target.value)}
    />
  ),
}));
vi.mock("@/components/providers/forms/hooks", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("@/components/providers/forms/hooks")>();
  const signedOut = {
    isAuthenticated: false,
    isStatusSuccess: true,
    isStatusError: false,
    accounts: [],
  };
  return {
    ...actual,
    useCopilotAuth: () => signedOut,
    useCodexOauth: () => signedOut,
    useXaiOauth: () => signedOut,
  };
});

describe("provider JSON drafts", () => {
  it.each(["codex", "gemini", "agy"] as const)(
    "refuses an invalid %s draft instead of submitting old settings",
    async (appId) => {
      const submit = vi.fn();
      notifications.error.mockClear();
      render(
        <QueryClientProvider client={createTestQueryClient()}>
          <ProviderForm
            appId={appId}
            providerId="draft"
            submitLabel="save-provider"
            onSubmit={submit}
            onCancel={vi.fn()}
            initialData={{
              name: "Draft",
              category: "third_party",
              settingsConfig:
                appId === "codex"
                  ? {
                      auth: { OPENAI_API_KEY: "placeholder" },
                      config:
                        'model = "m"\nmodel_provider = "custom"\n[model_providers.custom]\nname = "custom"\nbase_url = "https://relay.example/v1"\nwire_api = "responses"\n',
                    }
                  : {
                      env: {
                        GEMINI_API_KEY: "placeholder",
                        GOOGLE_GEMINI_BASE_URL: "https://relay.example",
                        GEMINI_MODEL: "m",
                      },
                      config: {},
                      ...(appId === "agy" ? { liveConfig: {} } : {}),
                    },
            }}
          />
        </QueryClientProvider>,
      );
      const field = {
        codex: "codexAuth",
        gemini: "geminiConfig",
        agy: "agyConfigJson",
      }[appId];
      const editor = await screen.findByTestId(field);
      fireEvent.change(editor, { target: { value: "{" } });
      await expectSaveBlocked(
        screen.getByRole("button", { name: "save-provider" }),
        submit,
        field,
      );
      expect(
        screen.getByText(
          appId === "agy"
            ? "provider.form.agy.configJsonInvalid"
            : "jsonEditor.invalidJson",
        ),
      ).toBeInTheDocument();
      expect(notifications.error).not.toHaveBeenCalled();
      expect(editor).toHaveValue("{");
    },
  );
});
