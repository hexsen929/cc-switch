import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { skillsApi, type InstalledSkill } from "@/lib/api/skills";
import {
  magpieAgentApi,
  type MagpieAgentApplyReceipt,
  type MagpieAgentConnectInput,
  type MagpieAgentEffortPreference,
  type MagpieEffortModel,
  type MagpieAgentDiscoveryResult,
  type MagpieAgentPackage,
  type MagpieAgentPreview,
} from "@/lib/api/magpieAgent";

const fieldClassName =
  "h-control w-full rounded-control border border-border bg-surface px-3 text-body text-fg-1";
const textAreaClassName =
  "w-full rounded-control border border-border bg-surface px-3 py-2 font-mono text-xs text-fg-1";

function effortModelsFromText(source: string): MagpieEffortModel[] {
  const parsed: unknown = JSON.parse(source);
  if (!Array.isArray(parsed) || parsed.length > 512)
    throw new Error(
      "Magpie Agent model list must be an array with at most 512 entries",
    );
  return parsed.flatMap((entry) => {
    if (!entry || typeof entry !== "object" || typeof entry.id !== "string")
      return [];
    const declaredEfforts = Array.isArray(entry.efforts)
      ? entry.efforts
      : Array.isArray(entry.reasoning_options)
        ? entry.reasoning_options.flatMap((option: unknown) =>
            option &&
            typeof option === "object" &&
            "type" in option &&
            option.type === "effort" &&
            "values" in option &&
            Array.isArray(option.values)
              ? option.values
              : [],
          )
        : [];
    return [
      {
        id: entry.id.trim(),
        reasoning: entry.reasoning === true,
        efforts: declaredEfforts.filter(
          (level: unknown): level is string => typeof level === "string",
        ),
      },
    ];
  });
}

function effortLevels(models: MagpieEffortModel[]): string[] {
  const rank = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
  const available = new Set(models.flatMap((model) => model.efforts));
  if (!available.size && models.some((model) => model.reasoning)) {
    for (const level of ["low", "medium", "high"]) available.add(level);
  }
  return rank.filter((level) => available.has(level));
}

export function MagpieAgentPanel() {
  const { t } = useTranslation();
  const [pluginsRoot, setPluginsRoot] = useState("");
  const [packages, setPackages] = useState<MagpieAgentPackage[]>([]);
  const [installedSkills, setInstalledSkills] = useState<InstalledSkill[]>([]);
  const [skillLoadError, setSkillLoadError] = useState("");
  const [selectedLibrarySkillIds, setSelectedLibrarySkillIds] = useState<
    string[]
  >([]);
  const [rollbackLibrarySkillIds, setRollbackLibrarySkillIds] = useState<
    string[] | null
  >(null);
  const [rollbackStartupModel, setRollbackStartupModel] = useState<
    string | null
  >(null);
  const [notices, setNotices] = useState<string[]>([]);
  const [selectedKey, setSelectedKey] = useState("");
  const [gatewayUrl, setGatewayUrl] = useState("");
  const [gatewayV1, setGatewayV1] = useState("");
  const [gatewayKey, setGatewayKey] = useState("");
  const [model, setModel] = useState("");
  const [modelsText, setModelsText] = useState("[]");
  const [effortPreferences, setEffortPreferences] = useState<
    MagpieAgentEffortPreference[]
  >([]);
  const [effortDraft, setEffortDraft] = useState("");
  const [decisionModelsText, setDecisionModelsText] = useState("[]");
  const [launchPlain, setLaunchPlain] = useState("");
  const [preview, setPreview] = useState<MagpieAgentPreview | null>(null);
  const [receipt, setReceipt] = useState<MagpieAgentApplyReceipt | null>(null);
  const [busy, setBusy] = useState(false);
  const [packagePreparationConfirmed, setPackagePreparationConfirmed] =
    useState(false);
  const [error, setError] = useState("");

  const selected = useMemo(
    () =>
      packages.find(
        (item) => `${item.packageName}:${item.agent.id}` === selectedKey,
      ) ?? null,
    [packages, selectedKey],
  );
  const selectedEffortLevels = useMemo(() => {
    try {
      return effortLevels(effortModelsFromText(modelsText));
    } catch {
      return [];
    }
  }, [modelsText]);

  useEffect(() => {
    void magpieAgentApi
      .getEffortPreferences()
      .then(setEffortPreferences)
      .catch(() => setEffortPreferences([]));
  }, []);

  useEffect(() => {
    setEffortDraft(
      (selected?.agent.ua.length
        ? effortPreferences.find((entry) => entry.agentId === selected.agent.id)
        : undefined
      )?.effort ?? "",
    );
  }, [effortPreferences, selected?.agent.id]);

  const discover = async () => {
    setBusy(true);
    setError("");
    setPreview(null);
    try {
      const found = await magpieAgentApi.discover(pluginsRoot);
      setPackages(found);
      setNotices([]);
      const next =
        found.find(
          (item) => `${item.packageName}:${item.agent.id}` === selectedKey,
        ) ?? found[0];
      setSelectedKey(next ? `${next.packageName}:${next.agent.id}` : "");
      setSelectedLibrarySkillIds(next?.librarySkillIds ?? []);
      setModel(next?.startupModel ?? "");
    } catch (cause) {
      setError(String(cause));
      setPackages([]);
      setSelectedKey("");
    } finally {
      setBusy(false);
    }
  };

  const discoverProviderPackages = async () => {
    setBusy(true);
    setError("");
    setPreview(null);
    setReceipt(null);
    try {
      const found: MagpieAgentDiscoveryResult =
        await magpieAgentApi.discoverWithProviderPackages(
          pluginsRoot,
          packagePreparationConfirmed,
        );
      setPackages(found.agents);
      setNotices(found.notices);
      const next =
        found.agents.find(
          (item) => `${item.packageName}:${item.agent.id}` === selectedKey,
        ) ?? found.agents[0];
      setSelectedKey(next ? `${next.packageName}:${next.agent.id}` : "");
      setSelectedLibrarySkillIds(next?.librarySkillIds ?? []);
      setModel(next?.startupModel ?? "");
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    void discover();
    // The first discovery uses Magpie's documented default install path.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    let active = true;
    void skillsApi
      .getInstalled()
      .then((skills) => {
        if (active) setInstalledSkills(skills);
      })
      .catch((cause) => {
        if (active) setSkillLoadError(String(cause));
      });
    return () => {
      active = false;
    };
  }, []);

  const buildInput = (): MagpieAgentConnectInput => {
    if (!selected) throw new Error(t("proxy.magpieAgent.notSelected"));
    const parseModelList = (
      source: string,
      fieldLabel: string,
    ): Array<{ id: string; name: string; [key: string]: unknown }> => {
      try {
        const parsed: unknown = JSON.parse(source);
        if (
          !Array.isArray(parsed) ||
          parsed.length > 512 ||
          parsed.some(
            (item) =>
              !item ||
              typeof item !== "object" ||
              !("id" in item) ||
              typeof (item as { id?: unknown }).id !== "string" ||
              !(item as { id: string }).id.trim() ||
              ("name" in item &&
                typeof (item as { name?: unknown }).name !== "string"),
          )
        ) {
          throw new Error(t("proxy.magpieAgent.modelsInvalid"));
        }
        return parsed.map((item) => {
          const model = item as Record<string, unknown> & {
            id: string;
            name?: string;
          };
          return {
            ...model,
            id: model.id.trim(),
            name: typeof model.name === "string" ? model.name.trim() : "",
          };
        });
      } catch (cause) {
        throw new Error(
          `${fieldLabel}: ${t("proxy.magpieAgent.modelsParseFailed", {
            error: String(cause),
          })}`,
        );
      }
    };
    const models = parseModelList(
      modelsText,
      t("proxy.magpieAgent.modelListLabel"),
    );
    const decisionModels = parseModelList(
      decisionModelsText,
      t("proxy.magpieAgent.decisionModelListLabel"),
    );
    return {
      agentId: selected.agent.id,
      packageName: selected.packageName,
      pluginsRoot: pluginsRoot.trim(),
      packageRoot: selected.providerPluginId ? selected.packageRoot : "",
      providerPluginId: selected.providerPluginId ?? "",
      gateway: {
        url: gatewayUrl.trim(),
        v1: gatewayV1.trim(),
        key: gatewayKey,
      },
      model: model.trim(),
      models,
      decisionModels,
      launchPlain,
      librarySkillIds: selectedLibrarySkillIds,
    };
  };

  const previewConfig = async () => {
    setBusy(true);
    setError("");
    setReceipt(null);
    try {
      const next = await magpieAgentApi.preview(buildInput());
      setPreview(next);
    } catch (cause) {
      setError(String(cause));
      setPreview(null);
    } finally {
      setBusy(false);
    }
  };

  const applyConfig = async () => {
    if (!preview) return;
    setBusy(true);
    setError("");
    try {
      const input = buildInput();
      const previousSkillIds = selected?.librarySkillIds ?? [];
      const previousStartupModel = selected?.startupModel ?? "";
      const appliedStartupModel = selected?.agent.startup
        ? input.model
        : previousStartupModel;
      const next = await magpieAgentApi.apply(input, preview.planToken);
      setReceipt(next);
      setSelectedLibrarySkillIds(next.librarySkillIds);
      setModel(input.model);
      setRollbackLibrarySkillIds(previousSkillIds);
      setRollbackStartupModel(previousStartupModel);
      setPackages((current) =>
        current.map((item) =>
          `${item.packageName}:${item.agent.id}` === selectedKey
            ? {
                ...item,
                librarySkillIds: next.librarySkillIds,
                startupModel: appliedStartupModel,
              }
            : item,
        ),
      );
      setPreview(null);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const saveAgentEffort = async () => {
    if (!selected) return;
    setBusy(true);
    setError("");
    try {
      const models = effortModelsFromText(modelsText);
      if (effortDraft && !effortLevels(models).includes(effortDraft)) {
        throw new Error(
          t("proxy.magpieAgent.effortModelRequired", {
            defaultValue:
              "Add reasoning models and their effort levels to the model list first.",
          }),
        );
      }
      const next = await magpieAgentApi.setEffortPreference({
        agentId: selected.agent.id,
        modelPrefix: selected.agent.prefix,
        userAgentPrefixes: selected.agent.ua,
        models,
        effort: effortDraft,
      });
      setEffortPreferences(next);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const rollback = async () => {
    if (!receipt) return;
    setBusy(true);
    setError("");
    try {
      await magpieAgentApi.rollback(receipt);
      const restoredSkillIds = rollbackLibrarySkillIds ?? [];
      setSelectedLibrarySkillIds(restoredSkillIds);
      const restoredStartupModel = rollbackStartupModel ?? "";
      setModel(restoredStartupModel);
      setPackages((current) =>
        current.map((item) =>
          `${item.packageName}:${item.agent.id}` === selectedKey
            ? {
                ...item,
                librarySkillIds: restoredSkillIds,
                startupModel: item.agent.startup
                  ? restoredStartupModel
                  : item.startupModel,
              }
            : item,
        ),
      );
      setReceipt(null);
      setRollbackLibrarySkillIds(null);
      setRollbackStartupModel(null);
      setError(t("proxy.magpieAgent.rollbackDone"));
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const launch = async () => {
    setBusy(true);
    setError("");
    try {
      await magpieAgentApi.launch(buildInput());
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <p className="text-xs text-fg-2">
        {t("proxy.magpieAgent.description", { extension: "magpie.agent" })}
      </p>
      <div className="grid gap-2 md:grid-cols-[1fr_auto]">
        <input
          className={fieldClassName}
          value={pluginsRoot}
          onChange={(event) => setPluginsRoot(event.target.value)}
          placeholder={t("proxy.magpieAgent.pluginsRootPlaceholder")}
          aria-label={t("proxy.magpieAgent.pluginsRootLabel")}
        />
        <Button
          variant="neutral"
          disabled={busy}
          onClick={() => void discover()}
        >
          {t("proxy.magpieAgent.rediscover")}
        </Button>
      </div>
      <label className="flex items-start gap-2 rounded-control border border-warning/40 bg-warning/5 p-2 text-xs text-fg-2">
        <input
          type="checkbox"
          checked={packagePreparationConfirmed}
          onChange={(event) =>
            setPackagePreparationConfirmed(event.target.checked)
          }
        />
        <span>{t("proxy.magpieAgent.packagePreparationConsent")}</span>
      </label>
      <Button
        variant="neutral"
        disabled={busy || !packagePreparationConfirmed}
        onClick={() => void discoverProviderPackages()}
      >
        {t("proxy.magpieAgent.discoverProviderPackages")}
      </Button>
      {notices.length > 0 && (
        <ul className="list-inside list-disc space-y-1 text-xs text-fg-2">
          {notices.map((notice, index) => (
            <li key={`${index}-${notice}`}>{notice}</li>
          ))}
        </ul>
      )}
      <div className="grid gap-2 md:grid-cols-2">
        <select
          className={fieldClassName}
          value={selectedKey}
          onChange={(event) => {
            const nextKey = event.target.value;
            const nextPackage = packages.find(
              (item) => `${item.packageName}:${item.agent.id}` === nextKey,
            );
            setSelectedKey(nextKey);
            setSelectedLibrarySkillIds(nextPackage?.librarySkillIds ?? []);
            setRollbackLibrarySkillIds(null);
            setRollbackStartupModel(null);
            setModel(nextPackage?.startupModel ?? "");
            setLaunchPlain("");
            setPreview(null);
            setReceipt(null);
          }}
          aria-label={t("proxy.magpieAgent.selectAgent")}
        >
          {packages.length === 0 && (
            <option value="">{t("proxy.magpieAgent.noAgents")}</option>
          )}
          {packages.map((item) => {
            const key = `${item.packageName}:${item.agent.id}`;
            return (
              <option key={key} value={key}>
                {item.agent.name} · {item.packageName}@{item.packageVersion}
                {item.sourceKind === "ccSwitchProviderPlugin"
                  ? ` · ${t("proxy.magpieAgent.sourceProvider")}`
                  : item.sourceKind === "both"
                    ? ` · ${t("proxy.magpieAgent.sourceBoth")}`
                    : ` · ${t("proxy.magpieAgent.sourceMagpie")}`}
              </option>
            );
          })}
        </select>
        {selected && (
          <input
            className={fieldClassName}
            readOnly
            value={selected.agent.config}
            aria-label={t("proxy.magpieAgent.configPath")}
          />
        )}
      </div>
      <div className="grid gap-2 md:grid-cols-2">
        <input
          className={fieldClassName}
          value={gatewayUrl}
          onChange={(event) => setGatewayUrl(event.target.value)}
          placeholder={t("proxy.magpieAgent.gatewayUrlPlaceholder")}
          aria-label={t("proxy.magpieAgent.gatewayUrl")}
        />
        <input
          className={fieldClassName}
          value={gatewayV1}
          onChange={(event) => setGatewayV1(event.target.value)}
          placeholder={t("proxy.magpieAgent.gatewayV1Placeholder")}
          aria-label={t("proxy.magpieAgent.gatewayV1")}
        />
      </div>
      <div className="grid gap-2 md:grid-cols-2">
        <input
          className={fieldClassName}
          type="password"
          autoComplete="off"
          value={gatewayKey}
          onChange={(event) => setGatewayKey(event.target.value)}
          placeholder={t("proxy.magpieAgent.gatewayKey")}
          aria-label={t("proxy.magpieAgent.gatewayKey")}
        />
        <input
          className={fieldClassName}
          value={model}
          onChange={(event) => setModel(event.target.value)}
          placeholder={
            selected?.agent.startup?.model
              ? t("proxy.magpieAgent.startupModelTarget", {
                  path: selected.agent.startup.config,
                  field: selected.agent.startup.model,
                  defaultValue: "Startup model in {{path}} ({{field}})",
                })
              : selected?.agent.model
                ? t("proxy.magpieAgent.startupModelOptional", {
                    field: selected.agent.model,
                  })
                : t("proxy.magpieAgent.agentSelectsModel")
          }
          aria-label={t("proxy.magpieAgent.startupModel")}
        />
      </div>
      <label className="block space-y-1 text-xs text-fg-2">
        <span>{t("proxy.magpieAgent.modelListLabel")}</span>
        <textarea
          className={textAreaClassName}
          rows={3}
          value={modelsText}
          onChange={(event) => setModelsText(event.target.value)}
          spellCheck={false}
        />
      </label>
      <label className="block space-y-1 text-xs text-fg-2">
        <span>{t("proxy.magpieAgent.decisionModelListLabel")}</span>
        <textarea
          className={textAreaClassName}
          rows={2}
          value={decisionModelsText}
          onChange={(event) => setDecisionModelsText(event.target.value)}
          spellCheck={false}
        />
      </label>
      {selected &&
        (selected.agent.bin ||
          selected.agent.dir ||
          selected.agent.ua.length > 0 ||
          selected.agent.aliases.length > 0) && (
          <p className="break-words text-[11px] text-fg-3">
            {selected.agent.bin &&
              `${t("proxy.magpieAgent.binaryLabel")}: ${selected.agent.bin}`}
            {selected.agent.dir &&
              ` · ${t("proxy.magpieAgent.directoryLabel")}: ${selected.agent.dir}`}
            {selected.agent.ua.length > 0 &&
              ` · UA: ${selected.agent.ua.join(", ")}`}
            {selected.agent.aliases.length > 0 &&
              ` · ${t("proxy.magpieAgent.aliasesLabel")}: ${selected.agent.aliases.join(", ")}`}
          </p>
        )}
      {selected?.agent.notice && (
        <p className="text-xs text-fg-2">{selected.agent.notice}</p>
      )}
      {selected?.agent.startup && (
        <p className="break-all text-[11px] text-fg-3">
          {t("proxy.magpieAgent.startupTarget", {
            path: selected.agent.startup.config,
            field: selected.agent.startup.model,
            defaultValue:
              "The selected model is also written to {{field}} in {{path}}",
          })}
        </p>
      )}
      {selected?.agent.effort && (
        <section className="space-y-2 rounded-control border border-border bg-subtle p-3">
          <div className="space-y-1">
            <h3 className="text-sm font-medium text-fg-1">
              {t("proxy.magpieAgent.effortTitle", {
                defaultValue: "Per-Agent reasoning effort",
              })}
            </h3>
            <p className="text-xs text-fg-2">
              {t("proxy.magpieAgent.effortDescription", {
                defaultValue:
                  "When this Agent sends no explicit effort, CC Switch applies this choice to declared reasoning models. An effort sent by the Agent takes precedence.",
              })}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <select
              className={fieldClassName}
              value={effortDraft}
              disabled={busy || !selected.agent.ua.length}
              onChange={(event) => setEffortDraft(event.target.value)}
              aria-label={t("proxy.magpieAgent.effortTitle", {
                defaultValue: "Per-Agent reasoning effort",
              })}
            >
              <option value="">
                {t("proxy.magpieAgent.effortDefault", {
                  defaultValue: "Follow the Agent request",
                })}
              </option>
              {selectedEffortLevels.map((level) => (
                <option key={level} value={level}>
                  {level}
                </option>
              ))}
              {effortDraft && !selectedEffortLevels.includes(effortDraft) && (
                <option value={effortDraft}>{effortDraft}</option>
              )}
            </select>
            <Button
              type="button"
              variant="secondary"
              disabled={busy}
              onClick={() => void saveAgentEffort()}
            >
              {t("proxy.magpieAgent.effortSave", {
                defaultValue: "Save effort",
              })}
            </Button>
          </div>
          {!selected.agent.ua.length && (
            <p role="status" className="text-xs text-warning">
              {t("proxy.magpieAgent.effortUserAgentUnavailable", {
                defaultValue:
                  "This Agent does not declare User-Agent prefixes, so CC Switch cannot match its requests safely.",
              })}
            </p>
          )}
          {selected.agent.ua.length > 0 &&
            effortDraft === "" &&
            selectedEffortLevels.length === 0 && (
              <p role="status" className="text-xs text-fg-3">
                {t("proxy.magpieAgent.effortModelRequired", {
                  defaultValue:
                    "Add reasoning models and their effort levels to the model list first.",
                })}
              </p>
            )}
        </section>
      )}
      {selected?.startupSelectionError && (
        <p role="status" className="break-words text-xs text-warning">
          {t("proxy.magpieAgent.startupUnavailable", {
            error: selected.startupSelectionError,
            defaultValue: "The startup model file could not be read: {{error}}",
          })}
        </p>
      )}
      {(selected?.agent.effort || selected?.agent.wsl) && (
        <p role="status" className="text-xs text-warning">
          {[
            selected.agent.wsl &&
              t("proxy.magpieAgent.wslUnavailable", {
                defaultValue:
                  "This Agent declares WSL integration. WSL-specific Agent wiring is not available in CC Switch yet.",
              }),
          ]
            .filter(Boolean)
            .join(" ")}
        </p>
      )}
      {selected?.agent.library?.instructions && (
        <p className="break-all text-[11px] text-fg-3">
          {t("proxy.magpieAgent.libraryInstructionsTarget", {
            path: selected.agent.library.instructions,
          })}
        </p>
      )}
      {selected?.librarySelectionError && (
        <p role="status" className="break-words text-xs text-warning">
          {t("proxy.magpieAgent.librarySelectionError", {
            error: selected.librarySelectionError,
            defaultValue:
              "The saved Agent Skills selection could not be read: {{error}}",
          })}
        </p>
      )}
      {selected?.agent.library?.skills && (
        <section className="space-y-2 rounded-control border border-border bg-subtle p-3">
          <div className="space-y-1">
            <h3 className="text-sm font-medium text-fg-1">
              {t("proxy.magpieAgent.librarySkillsTitle", {
                defaultValue: "Skills for this Agent",
              })}
            </h3>
            <p className="break-all text-[11px] text-fg-3">
              {t("proxy.magpieAgent.librarySkillsTarget", {
                path: selected.agent.library.skills,
                defaultValue:
                  "Selected managed Skills will be copied to {{path}}",
              })}
            </p>
            <p className="text-xs text-fg-2">
              {t("proxy.magpieAgent.librarySkillsDescription", {
                defaultValue:
                  "Choose managed Skills for this Agent. Existing unmanaged files are kept, and manually edited projected files are preserved.",
              })}
            </p>
          </div>
          {skillLoadError ? (
            <p role="status" className="break-words text-xs text-warning">
              {skillLoadError}
            </p>
          ) : installedSkills.length === 0 ? (
            <p className="text-xs text-fg-3">
              {t("proxy.magpieAgent.librarySkillsEmpty", {
                defaultValue: "No managed Skills are installed.",
              })}
            </p>
          ) : null}
          <div className="max-h-48 space-y-1 overflow-y-auto">
            {installedSkills.map((skill) => (
              <label
                key={skill.id}
                className="flex items-start gap-2 rounded-control px-2 py-1 text-xs text-fg-2 hover:bg-surface"
              >
                <input
                  type="checkbox"
                  disabled={busy || Boolean(skillLoadError)}
                  checked={selectedLibrarySkillIds.includes(skill.id)}
                  onChange={(event) =>
                    setSelectedLibrarySkillIds((current) =>
                      event.target.checked
                        ? current.includes(skill.id)
                          ? current
                          : [...current, skill.id]
                        : current.filter((id) => id !== skill.id),
                    )
                  }
                  aria-label={t("proxy.magpieAgent.librarySkillToggle", {
                    name: skill.name,
                    defaultValue: "Project {{name}} to this Agent",
                  })}
                />
                <span className="min-w-0">
                  <span className="block text-fg-1">{skill.name}</span>
                  {skill.description && (
                    <span className="block break-words text-fg-3">
                      {skill.description}
                    </span>
                  )}
                </span>
              </label>
            ))}
            {selectedLibrarySkillIds
              .filter((id) => !installedSkills.some((skill) => skill.id === id))
              .map((id) => (
                <label
                  key={`missing-${id}`}
                  className="flex items-start gap-2 rounded-control px-2 py-1 text-xs text-warning"
                >
                  <input
                    type="checkbox"
                    checked
                    disabled={busy || Boolean(skillLoadError)}
                    onChange={() =>
                      setSelectedLibrarySkillIds((current) =>
                        current.filter((selectedId) => selectedId !== id),
                      )
                    }
                    aria-label={t(
                      "proxy.magpieAgent.libraryMissingSkillToggle",
                      {
                        id,
                        defaultValue:
                          "Remove missing Skill {{id}} from this Agent",
                      },
                    )}
                  />
                  <span>
                    {t("proxy.magpieAgent.libraryMissingSkill", {
                      id,
                      defaultValue: "Selected managed Skill is missing: {{id}}",
                    })}
                  </span>
                </label>
              ))}
          </div>
        </section>
      )}
      {selected?.agent.launch?.plain.length ? (
        <label className="block space-y-1 text-xs text-fg-2">
          <span>{t("proxy.magpieAgent.nativeCommandLabel")}</span>
          <select
            className={fieldClassName}
            value={launchPlain}
            onChange={(event) => setLaunchPlain(event.target.value)}
          >
            <option value="">
              {t("proxy.magpieAgent.gatewayLaunchOption")}
            </option>
            {selected.agent.launch.plain.map((argument) => (
              <option key={argument} value={argument}>
                {argument}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {selected && (
        <p className="break-all text-[11px] text-fg-3">
          {t("proxy.magpieAgent.descriptorPath", {
            path: selected.descriptorPath,
          })}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          variant="neutral"
          disabled={busy || !selected}
          onClick={() => void previewConfig()}
        >
          {t("proxy.magpieAgent.preview")}
        </Button>
        <Button
          disabled={busy || !preview || preview.changes.length === 0}
          onClick={() => void applyConfig()}
        >
          {t("proxy.magpieAgent.apply")}
        </Button>
        {receipt && (
          <Button
            variant="neutral"
            disabled={busy}
            onClick={() => void rollback()}
          >
            {t("proxy.magpieAgent.rollback")}
          </Button>
        )}
        {selected?.agent.launch && (
          <Button
            variant="neutral"
            disabled={
              busy ||
              (!launchPlain && !receipt && preview?.changes.length !== 0)
            }
            onClick={() => void launch()}
          >
            {t("proxy.magpieAgent.launchAgent")}
          </Button>
        )}
      </div>
      {error && <p className="break-words text-xs text-fg-2">{error}</p>}
      {receipt && (
        <p className="break-all text-xs text-fg-2">
          {t("proxy.magpieAgent.appliedBackup", {
            path:
              receipt.files
                ?.flatMap((file) => (file.backupPath ? [file.backupPath] : []))
                .join(", ") ||
              receipt.backupPath ||
              t("proxy.magpieAgent.newFileRollback"),
          })}
        </p>
      )}
      {preview && (
        <div className="space-y-2 rounded-panel border border-border bg-subtle p-3">
          <div className="break-all text-xs font-medium">
            {preview.agentName} → {preview.configPath}
          </div>
          <p className="text-xs text-fg-2">{preview.note}</p>
          {preview.unsupportedLibraryDestinations.length > 0 && (
            <p role="status" className="text-xs text-warning">
              {t("proxy.magpieAgent.libraryDestinationsUnavailable", {
                destinations: preview.unsupportedLibraryDestinations.join(", "),
              })}
            </p>
          )}
          {preview.changes.length === 0 ? (
            <p className="text-xs text-fg-2">
              {t("proxy.magpieAgent.configUnchanged")}
            </p>
          ) : (
            <div className="max-h-56 space-y-1 overflow-y-auto">
              {preview.changes.map((change, index) => (
                <div
                  key={`${change.path}-${index}`}
                  className="grid gap-1 border-t border-border/60 pt-1 text-xs md:grid-cols-[minmax(0,1fr)_1fr_1fr]"
                >
                  <code className="break-all">{change.path}</code>
                  <span className="break-all text-fg-3">
                    {change.before ?? t("proxy.magpieAgent.beforeUnset")}
                  </span>
                  <span className="break-all text-fg-1">
                    {change.after ?? t("proxy.magpieAgent.afterDeleted")}
                  </span>
                </div>
              ))}
            </div>
          )}
          {preview.ownModels.length > 0 && (
            <details className="text-xs">
              <summary>{t("proxy.magpieAgent.ownModels")}</summary>
              <pre className="mt-1 max-h-36 overflow-auto whitespace-pre-wrap rounded bg-surface p-2">
                {JSON.stringify(preview.ownModels, null, 2)}
              </pre>
            </details>
          )}
        </div>
      )}
    </div>
  );
}
