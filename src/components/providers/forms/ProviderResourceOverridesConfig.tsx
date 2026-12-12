import { useMemo, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { FileText, Puzzle, ServerCog } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { fieldClass } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { mcpApi } from "@/lib/api/mcp";
import { promptsApi } from "@/lib/api/prompts";
import { skillsApi } from "@/lib/api/skills";
import type { AppId } from "@/lib/api/types";
import { cn } from "@/lib/utils";
import type {
  ProviderPromptOverrideMode,
  ProviderResourceOverrides,
} from "@/types";
import { extractErrorMessage } from "@/utils/errorUtils";
import type { Prompt } from "@/lib/api/prompts";

const EMPTY_PROMPT_VALUE = "__cc_switch_provider_prompt_empty__";

const DEFAULT_OVERRIDES: Required<ProviderResourceOverrides> = {
  mcp: {
    enabled: false,
    disabledServerIds: [],
    enabledServerIds: [],
  },
  skills: {
    enabled: false,
    disabledSkillIds: [],
    enabledSkillIds: [],
  },
  prompt: {
    enabled: false,
    mode: "selected",
    promptId: undefined,
  },
};

interface ProviderResourceOverridesConfigProps {
  appId: AppId;
  value?: ProviderResourceOverrides;
  onChange: (value: ProviderResourceOverrides) => void;
}

interface OverrideCardProps {
  icon: ReactNode;
  title: string;
  description: string;
  enabled: boolean;
  onEnabledChange: (enabled: boolean) => void;
  children?: ReactNode;
}

function OverrideCard({
  icon,
  title,
  description,
  enabled,
  onEnabledChange,
  children,
}: OverrideCardProps) {
  const { t } = useTranslation();
  return (
    <div className="rounded-lg border border-border/50 bg-muted/20">
      <div className="flex items-start justify-between gap-4 p-4">
        <div className="flex gap-3">
          <div className="mt-0.5 text-muted-foreground">{icon}</div>
          <div className="space-y-1">
            <div className="font-medium">{title}</div>
            <p className="text-xs text-muted-foreground leading-5">
              {description}
            </p>
          </div>
        </div>
        <div className="flex items-center gap-2 shrink-0">
          <Label className="text-xs text-muted-foreground">
            {t(enabled ? "common.enabled" : "providerOverrides.inherit")}
          </Label>
          <Switch
            aria-label={title}
            checked={enabled}
            onCheckedChange={onEnabledChange}
          />
        </div>
      </div>
      {enabled && children ? (
        <div className="border-t border-border/50 px-4 py-3">{children}</div>
      ) : null}
    </div>
  );
}

type Policy = "inherit" | "on" | "off";
interface ResourceRow {
  id: string;
  name: string;
  global: boolean;
  indexed?: boolean;
}

function ResourcePolicies({
  items,
  enabledIds = [],
  disabledIds = [],
  onChange,
}: {
  items: ResourceRow[];
  enabledIds?: string[];
  disabledIds?: string[];
  onChange: (enabled: string[], disabled: string[]) => void;
}) {
  const { t } = useTranslation();
  if (!items.length)
    return (
      <p className="text-caption text-fg-2">
        {t("providerOverrides.emptyResources")}
      </p>
    );
  const enabledSet = new Set(enabledIds),
    disabledSet = new Set(disabledIds);
  return (
    <ul className="max-h-80 divide-y divide-border overflow-y-auto">
      {items.map((item) => {
        const policy: Policy = disabledSet.has(item.id)
          ? "off"
          : enabledSet.has(item.id)
            ? "on"
            : "inherit";
        const effective = policy === "inherit" ? item.global : policy === "on";
        return (
          <li
            key={item.id}
            className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2"
          >
            <div className="min-w-32 flex-1">
              <div className="break-all text-body font-medium" title={item.id}>
                {item.name}
              </div>
              <div className="text-caption text-fg-2">
                {t(
                  item.indexed
                    ? "magpiePorts.indexManaged"
                    : item.global
                      ? "providerOverrides.globalOn"
                      : "providerOverrides.globalOff",
                )}
              </div>
            </div>
            <select
              aria-label={item.name}
              disabled={item.indexed}
              title={
                item.indexed ? t("magpiePorts.indexOverrideHint") : undefined
              }
              className={cn(
                fieldClass,
                "h-control w-auto max-w-full py-0 text-caption",
              )}
              value={policy}
              onChange={({ target }) => {
                const on = enabledIds.filter((id) => id !== item.id);
                const off = disabledIds.filter((id) => id !== item.id);
                if (target.value === "on") on.push(item.id);
                if (target.value === "off") off.push(item.id);
                onChange(on, off);
              }}
            >
              <option value="inherit">{t("providerOverrides.inherit")}</option>
              <option value="on">{t("providerOverrides.turnOn")}</option>
              <option value="off">{t("providerOverrides.turnOff")}</option>
            </select>
            <span
              className={cn(
                "text-caption",
                effective ? "font-medium text-success-text" : "text-fg-2",
              )}
            >
              {t(
                item.indexed
                  ? "magpiePorts.globalIndex"
                  : effective
                    ? "providerOverrides.effectiveOn"
                    : "providerOverrides.effectiveOff",
              )}
            </span>
          </li>
        );
      })}
    </ul>
  );
}

export function ProviderResourceOverridesConfig({
  appId,
  value,
  onChange,
}: ProviderResourceOverridesConfigProps) {
  const { t } = useTranslation();

  const resolvedValue = useMemo(
    () => ({
      mcp: {
        ...DEFAULT_OVERRIDES.mcp,
        ...(value?.mcp ?? {}),
      },
      skills: {
        ...DEFAULT_OVERRIDES.skills,
        ...(value?.skills ?? {}),
      },
      prompt: {
        ...DEFAULT_OVERRIDES.prompt,
        ...(value?.prompt ?? {}),
      },
    }),
    [value],
  );

  const {
    data: mcpData,
    isLoading: isLoadingMcp,
    error: mcpError,
    refetch: refetchMcp,
  } = useQuery({
    queryKey: ["mcp", "all"],
    queryFn: () => mcpApi.getAllServers(),
  });

  const {
    data: skillsData,
    isLoading: isLoadingSkills,
    error: skillsError,
    refetch: refetchSkills,
  } = useQuery({
    queryKey: ["skills", "installed"],
    queryFn: () => skillsApi.getInstalled(),
  });

  const { data: promptsData, isLoading: isLoadingPrompts } = useQuery({
    queryKey: ["provider", "prompt-options", appId],
    queryFn: () => promptsApi.getPrompts(appId),
  });

  // These are the switchable clients whose local resources follow a provider.
  const supportsOverrides = ["claude", "codex", "gemini", "grokbuild"].includes(
    appId,
  );
  const mcpRows = useMemo(
    () =>
      Object.values(mcpData ?? {})
        .map((s) => ({
          id: s.id,
          name: s.name,
          global: s.apps?.[appId] === true,
        }))
        .sort((a, b) => a.name.localeCompare(b.name)),
    [mcpData, appId],
  );
  const skillRows = useMemo(
    () =>
      (skillsData ?? [])
        .map((s) => ({
          id: s.id,
          name: s.name,
          indexed: s.indexedApps?.includes(appId),
          global: s.apps?.[appId] === true,
        }))
        .sort((a, b) => a.name.localeCompare(b.name)),
    [skillsData, appId],
  );

  const availablePrompts = useMemo<Prompt[]>(
    () =>
      Object.values(promptsData ?? {}).sort((a, b) =>
        a.name.localeCompare(b.name),
      ),
    [promptsData],
  );

  const globalPrompt = useMemo(
    () => availablePrompts.find((prompt) => prompt.enabled),
    [availablePrompts],
  );

  const updateValue = (next: ProviderResourceOverrides) => {
    onChange(next);
  };

  const loadingLabel = t("common.loading", { defaultValue: "加载中..." });

  return (
    <div className="space-y-4">
      <div className="rounded-lg border border-border/50 bg-muted/10 p-4 space-y-1">
        <div className="font-medium">
          {t("providerOverrides.title", {
            defaultValue: "Provider 单独覆盖设置",
          })}
        </div>
        <p className="text-xs text-muted-foreground leading-5">
          {t("providerOverrides.scope", {
            defaultValue:
              "当此供应商是客户端的主供应商时应用这些设置。智能分流沿用客户端已加载的资源。",
          })}
        </p>
      </div>

      {supportsOverrides && (
        <>
          <OverrideCard
            icon={<ServerCog className="h-4 w-4" />}
            title={t("providerOverrides.mcpTitle")}
            description={t("providerOverrides.mcpScope")}
            enabled={resolvedValue.mcp.enabled}
            onEnabledChange={(enabled) =>
              updateValue({
                ...resolvedValue,
                mcp: { ...resolvedValue.mcp, enabled },
              })
            }
          >
            {isLoadingMcp ? (
              <p>{loadingLabel}</p>
            ) : mcpError ? (
              <p role="alert">
                {extractErrorMessage(mcpError) || t("common.error")}{" "}
                <button type="button" onClick={() => void refetchMcp()}>
                  {t("common.retry")}
                </button>
              </p>
            ) : (
              <ResourcePolicies
                items={mcpRows}
                enabledIds={resolvedValue.mcp.enabledServerIds}
                disabledIds={resolvedValue.mcp.disabledServerIds}
                onChange={(enabledServerIds, disabledServerIds) =>
                  updateValue({
                    ...resolvedValue,
                    mcp: {
                      ...resolvedValue.mcp,
                      enabledServerIds,
                      disabledServerIds,
                    },
                  })
                }
              />
            )}
          </OverrideCard>
          <OverrideCard
            icon={<Puzzle className="h-4 w-4" />}
            title={t("providerOverrides.skillTitle")}
            description={t("providerOverrides.directScope")}
            enabled={resolvedValue.skills.enabled}
            onEnabledChange={(enabled) =>
              updateValue({
                ...resolvedValue,
                skills: { ...resolvedValue.skills, enabled },
              })
            }
          >
            {isLoadingSkills ? (
              <p>{loadingLabel}</p>
            ) : skillsError ? (
              <p role="alert">
                {extractErrorMessage(skillsError) || t("common.error")}{" "}
                <button type="button" onClick={() => void refetchSkills()}>
                  {t("common.retry")}
                </button>
              </p>
            ) : (
              <ResourcePolicies
                items={skillRows}
                enabledIds={resolvedValue.skills.enabledSkillIds}
                disabledIds={resolvedValue.skills.disabledSkillIds}
                onChange={(enabledSkillIds, disabledSkillIds) =>
                  updateValue({
                    ...resolvedValue,
                    skills: {
                      ...resolvedValue.skills,
                      enabledSkillIds,
                      disabledSkillIds,
                    },
                  })
                }
              />
            )}
          </OverrideCard>
        </>
      )}

      <OverrideCard
        icon={<FileText className="h-4 w-4" />}
        title={t("providerOverrides.promptTitle", {
          defaultValue: "Prompt 覆盖",
        })}
        description={t("providerOverrides.promptDescription", {
          defaultValue: "为这个供应商单独指定 Prompt，或直接禁用 Prompt。",
        })}
        enabled={resolvedValue.prompt.enabled}
        onEnabledChange={(enabled) =>
          updateValue({
            ...resolvedValue,
            prompt: {
              ...resolvedValue.prompt,
              enabled,
            },
          })
        }
      >
        <div className="mb-3 flex items-center gap-2 text-xs text-muted-foreground">
          <Badge variant="outline">
            {t("providerOverrides.globalPrompt", {
              defaultValue: "全局 Prompt：{{name}}",
              name:
                globalPrompt?.name ??
                t("providerOverrides.none", { defaultValue: "未设置" }),
            })}
          </Badge>
        </div>

        {isLoadingPrompts ? (
          <div className="text-xs text-muted-foreground">{loadingLabel}</div>
        ) : (
          <div className="space-y-3">
            <div className="space-y-2">
              <Label>
                {t("providerOverrides.promptMode", {
                  defaultValue: "覆盖方式",
                })}
              </Label>
              <Select
                value={resolvedValue.prompt.mode ?? "selected"}
                onValueChange={(mode) =>
                  updateValue({
                    ...resolvedValue,
                    prompt: {
                      ...resolvedValue.prompt,
                      mode: mode as ProviderPromptOverrideMode,
                    },
                  })
                }
              >
                <SelectTrigger
                  aria-label={t("providerOverrides.promptMode", {
                    defaultValue: "覆盖方式",
                  })}
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="selected">
                    {t("providerOverrides.promptModeSelected", {
                      defaultValue: "使用指定 Prompt",
                    })}
                  </SelectItem>
                  <SelectItem value="disabled">
                    {t("providerOverrides.promptModeDisabled", {
                      defaultValue: "不加载 Prompt",
                    })}
                  </SelectItem>
                </SelectContent>
              </Select>
            </div>

            {resolvedValue.prompt.mode !== "disabled" ? (
              <div className="space-y-2">
                <Label>
                  {t("providerOverrides.promptSelect", {
                    defaultValue: "选择 Prompt",
                  })}
                </Label>
                <Select
                  value={resolvedValue.prompt.promptId ?? EMPTY_PROMPT_VALUE}
                  onValueChange={(promptId) =>
                    updateValue({
                      ...resolvedValue,
                      prompt: {
                        ...resolvedValue.prompt,
                        promptId:
                          promptId === EMPTY_PROMPT_VALUE
                            ? undefined
                            : promptId,
                      },
                    })
                  }
                >
                  <SelectTrigger
                    aria-label={t("providerOverrides.promptSelect", {
                      defaultValue: "选择 Prompt",
                    })}
                  >
                    <SelectValue
                      placeholder={t("providerOverrides.promptPlaceholder", {
                        defaultValue: "请选择 Prompt",
                      })}
                    />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={EMPTY_PROMPT_VALUE}>
                      {t("providerOverrides.followGlobalIfMissing", {
                        defaultValue: "未选择时回退到全局 Prompt",
                      })}
                    </SelectItem>
                    {availablePrompts.map((prompt) => (
                      <SelectItem key={prompt.id} value={prompt.id}>
                        {prompt.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                {availablePrompts.length === 0 ? (
                  <div className="text-xs text-muted-foreground">
                    {t("providerOverrides.noPrompt", {
                      defaultValue: "当前应用还没有可用 Prompt。",
                    })}
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>
        )}
      </OverrideCard>
    </div>
  );
}
