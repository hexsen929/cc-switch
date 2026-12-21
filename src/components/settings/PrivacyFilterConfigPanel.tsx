import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { settingsApi, type PrivacyFilterConfig } from "@/lib/api/settings";
import {
  providerPluginsApi,
  type MagpiePrivacyModelHello,
  type MagpiePrivacyRulesDescriptor,
  type ProviderPluginRegistry,
} from "@/lib/api/providerPlugins";
import {
  SettingsCard,
  SettingsSwitchRow,
} from "@/components/settings/SettingsLayout";
import { Button } from "@/components/ui/button";

interface MagpiePrivacyModelOption {
  id: string;
  name: string;
  path: string;
  revision?: string;
  minScore?: number;
}

function configuredModels(value: unknown): MagpiePrivacyModelOption[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (item): item is MagpiePrivacyModelOption =>
      !!item &&
      typeof item === "object" &&
      typeof item.id === "string" &&
      typeof item.name === "string" &&
      typeof item.path === "string",
  );
}

export function PrivacyFilterConfigPanel() {
  const { t } = useTranslation();
  const [config, setConfig] = useState<PrivacyFilterConfig>({
    enabled: false,
    filterToolResults: false,
    restoreReversible: false,
    magpieRulePluginId: "",
    magpieRuleCategories: {},
    magpieModelPluginId: "",
    magpieModelId: "",
  });
  const [plugins, setPlugins] = useState<ProviderPluginRegistry>({
    plugins: {},
  });
  const [ruleDescriptor, setRuleDescriptor] =
    useState<MagpiePrivacyRulesDescriptor | null>(null);
  const [isDiscoveringRules, setIsDiscoveringRules] = useState(false);
  const [modelDescriptor, setModelDescriptor] = useState(false);
  const [isDiscoveringModel, setIsDiscoveringModel] = useState(false);
  const [isSavingModels, setIsSavingModels] = useState(false);
  const [modelDraft, setModelDraft] = useState({
    id: "",
    name: "",
    path: "",
    revision: "",
    minScore: "0",
  });
  const [modelHello, setModelHello] = useState<MagpiePrivacyModelHello | null>(
    null,
  );
  const [isProbingModel, setIsProbingModel] = useState(false);
  const [isLoading, setIsLoading] = useState(true);

  useEffect(() => {
    settingsApi
      .getPrivacyFilterConfig()
      .then(setConfig)
      .catch((e) => console.error("Failed to load privacy filter config:", e))
      .finally(() => setIsLoading(false));
    providerPluginsApi
      .getRegistry()
      .then(setPlugins)
      .catch(() => undefined);
  }, []);

  const handleChange = async (updates: Partial<PrivacyFilterConfig>) => {
    const newConfig = { ...config, ...updates };
    setConfig(newConfig);
    try {
      await settingsApi.setPrivacyFilterConfig(newConfig);
    } catch (e) {
      console.error("Failed to save privacy filter config:", e);
      toast.error(String(e));
      setConfig(config);
    }
  };

  const selectedModelPlugin = plugins.plugins[config.magpieModelPluginId];
  const modelVersions = configuredModels(
    selectedModelPlugin?.settingsConfig.models,
  );
  const modelPlugins = Object.values(plugins.plugins).filter(
    (plugin) =>
      plugin.enabled &&
      plugin.grantedPermissions.processExecution &&
      plugin.bundle.manifest.capabilities.includes("privacy") &&
      !!plugin.bundle.manifest.runtime?.package,
  );

  const discoverSelectedRules = async () => {
    const id = config.magpieRulePluginId;
    if (!id || isDiscoveringRules) return;
    setIsDiscoveringRules(true);
    setRuleDescriptor(null);
    try {
      const discovery = await providerPluginsApi.discoverMagpieExtensions(id);
      if (!discovery.extensions?.privacyRules) {
        throw new Error(t("settings.advanced.privacyFilter.magpieRuleMissing"));
      }
      setRuleDescriptor(discovery.extensions.privacyRules);
    } catch (error) {
      toast.error(String(error));
    } finally {
      setIsDiscoveringRules(false);
    }
  };

  const discoverSelectedModel = async () => {
    const id = config.magpieModelPluginId;
    if (!id || isDiscoveringModel) return;
    setIsDiscoveringModel(true);
    setModelDescriptor(false);
    setModelHello(null);
    try {
      const discovery = await providerPluginsApi.discoverMagpieExtensions(id);
      if (!discovery.extensions?.privacyModels) {
        throw new Error(
          t("settings.advanced.privacyFilter.magpieModelMissing"),
        );
      }
      setModelDescriptor(true);
    } catch (error) {
      toast.error(String(error));
    } finally {
      setIsDiscoveringModel(false);
    }
  };

  const saveModelVersions = async (
    next: MagpiePrivacyModelOption[],
  ): Promise<boolean> => {
    const id = config.magpieModelPluginId;
    if (!id || isSavingModels) return false;
    setIsSavingModels(true);
    setModelHello(null);
    try {
      const registry = await providerPluginsApi.savePrivacyModels(id, next);
      setPlugins(registry);
      toast.success(t("settings.advanced.privacyFilter.magpieModelsSaved"));
      return true;
    } catch (error) {
      toast.error(String(error));
      return false;
    } finally {
      setIsSavingModels(false);
    }
  };

  const saveModelDraft = async () => {
    const id = modelDraft.id.trim();
    const name = modelDraft.name.trim();
    const path = modelDraft.path.trim();
    const minScore = Number(modelDraft.minScore);
    if (!id || !name || !path || !Number.isFinite(minScore)) {
      toast.error(t("settings.advanced.privacyFilter.magpieModelInvalid"));
      return;
    }
    if (modelVersions.some((item) => item.id === id)) {
      toast.error(t("settings.advanced.privacyFilter.magpieModelDuplicate"));
      return;
    }
    const next: MagpiePrivacyModelOption[] = [
      ...modelVersions,
      {
        id,
        name,
        path,
        ...(modelDraft.revision.trim()
          ? { revision: modelDraft.revision.trim() }
          : {}),
        ...(minScore !== 0 ? { minScore } : {}),
      },
    ];
    if (await saveModelVersions(next)) {
      setModelDraft({
        id: "",
        name: "",
        path: "",
        revision: "",
        minScore: "0",
      });
    }
  };

  const probeSelectedModel = async () => {
    if (
      !config.magpieModelPluginId ||
      !config.magpieModelId ||
      isProbingModel
    ) {
      return;
    }
    setIsProbingModel(true);
    setModelHello(null);
    try {
      const hello = await providerPluginsApi.probePrivacyModel(
        config.magpieModelPluginId,
        config.magpieModelId,
      );
      setModelHello(hello);
    } catch (error) {
      toast.error(String(error));
    } finally {
      setIsProbingModel(false);
    }
  };

  if (isLoading) return null;

  return (
    <SettingsCard>
      <SettingsSwitchRow
        label={t("settings.advanced.privacyFilter.enabled")}
        checked={config.enabled}
        onCheckedChange={(checked) => void handleChange({ enabled: checked })}
      />
      <label className="block space-y-1.5 pt-2 text-sm">
        <span>{t("settings.advanced.privacyFilter.magpieRulePlugin")}</span>
        <select
          className="h-9 w-full rounded-control border border-border bg-surface px-3 text-sm text-fg-1"
          value={config.magpieRulePluginId}
          disabled={!config.enabled}
          onChange={(event) => {
            setRuleDescriptor(null);
            void handleChange({
              magpieRulePluginId: event.target.value,
              magpieRuleCategories: {},
            });
          }}
        >
          <option value="">
            {t("settings.advanced.privacyFilter.magpieRuleNone")}
          </option>
          {Object.values(plugins.plugins)
            .filter(
              (plugin) =>
                plugin.enabled &&
                plugin.grantedPermissions.processExecution &&
                plugin.bundle.manifest.capabilities.includes("privacy"),
            )
            .map((plugin) => (
              <option
                key={plugin.bundle.manifest.id}
                value={plugin.bundle.manifest.id}
              >
                {plugin.bundle.manifest.name}
              </option>
            ))}
        </select>
        <Button
          variant="neutral"
          size="sm"
          disabled={
            !config.enabled || !config.magpieRulePluginId || isDiscoveringRules
          }
          onClick={() => void discoverSelectedRules()}
        >
          {isDiscoveringRules
            ? t("settings.advanced.privacyFilter.magpieRuleDiscovering")
            : t("settings.advanced.privacyFilter.magpieRuleDiscover")}
        </Button>
        {config.magpieRulePluginId && !ruleDescriptor && (
          <span className="block text-xs text-fg-2">
            {t("settings.advanced.privacyFilter.magpieRuleDiscoverHint")}
          </span>
        )}
      </label>
      <label className="block space-y-1.5 pt-2 text-sm">
        <span>{t("settings.advanced.privacyFilter.magpieModelPlugin")}</span>
        <select
          className="h-9 w-full rounded-control border border-border bg-surface px-3 text-sm text-fg-1"
          value={config.magpieModelPluginId}
          disabled={!config.enabled}
          onChange={(event) => {
            setModelDescriptor(false);
            setModelHello(null);
            void handleChange({
              magpieModelPluginId: event.target.value,
              magpieModelId: "",
            });
          }}
        >
          <option value="">
            {t("settings.advanced.privacyFilter.magpieModelNone")}
          </option>
          {modelPlugins.map((plugin) => (
            <option
              key={plugin.bundle.manifest.id}
              value={plugin.bundle.manifest.id}
            >
              {plugin.bundle.manifest.name}
            </option>
          ))}
        </select>
        <Button
          variant="neutral"
          size="sm"
          disabled={
            !config.enabled || !config.magpieModelPluginId || isDiscoveringModel
          }
          onClick={() => void discoverSelectedModel()}
        >
          {isDiscoveringModel
            ? t("settings.advanced.privacyFilter.magpieModelDiscovering")
            : t("settings.advanced.privacyFilter.magpieModelDiscover")}
        </Button>
        {config.magpieModelPluginId && !modelDescriptor && (
          <span className="block text-xs text-fg-2">
            {t("settings.advanced.privacyFilter.magpieModelDiscoverHint")}
          </span>
        )}
      </label>
      {modelDescriptor && selectedModelPlugin && (
        <div className="space-y-2 rounded-panel border border-border p-3">
          <label className="block space-y-1.5 text-sm">
            <span>
              {t("settings.advanced.privacyFilter.magpieModelVersion")}
            </span>
            <select
              className="h-9 w-full rounded-control border border-border bg-surface px-3 text-sm text-fg-1"
              value={config.magpieModelId}
              disabled={!config.enabled}
              onChange={(event) => {
                setModelHello(null);
                void handleChange({ magpieModelId: event.target.value });
              }}
            >
              <option value="">
                {t("settings.advanced.privacyFilter.magpieModelNone")}
              </option>
              {modelVersions.map((model) => (
                <option key={model.id} value={model.id}>
                  {model.name} ({model.id})
                </option>
              ))}
            </select>
          </label>
          <p className="text-xs text-fg-2">
            {t("settings.advanced.privacyFilter.magpieModelPathNotice")}
          </p>
          <div className="space-y-2">
            <label className="block space-y-1 text-xs">
              {t("settings.advanced.privacyFilter.magpieModelIdLabel")}
              <input
                className="h-9 w-full rounded-control border border-border bg-surface px-3 text-xs"
                value={modelDraft.id}
                onChange={(event) =>
                  setModelDraft((draft) => ({
                    ...draft,
                    id: event.target.value,
                  }))
                }
              />
            </label>
            <label className="block space-y-1 text-xs">
              {t("settings.advanced.privacyFilter.magpieModelName")}
              <input
                className="h-9 w-full rounded-control border border-border bg-surface px-3 text-xs"
                value={modelDraft.name}
                onChange={(event) =>
                  setModelDraft((draft) => ({
                    ...draft,
                    name: event.target.value,
                  }))
                }
              />
            </label>
            <label className="block space-y-1 text-xs">
              {t("settings.advanced.privacyFilter.magpieModelWeightsPath")}
              <input
                className="h-9 w-full rounded-control border border-border bg-surface px-3 font-mono text-xs"
                value={modelDraft.path}
                onChange={(event) =>
                  setModelDraft((draft) => ({
                    ...draft,
                    path: event.target.value,
                  }))
                }
              />
            </label>
            <div className="grid grid-cols-2 gap-2">
              <label className="block space-y-1 text-xs">
                {t("settings.advanced.privacyFilter.magpieModelRevision")}
                <input
                  className="h-9 w-full rounded-control border border-border bg-surface px-3 text-xs"
                  value={modelDraft.revision}
                  onChange={(event) =>
                    setModelDraft((draft) => ({
                      ...draft,
                      revision: event.target.value,
                    }))
                  }
                />
              </label>
              <label className="block space-y-1 text-xs">
                {t("settings.advanced.privacyFilter.magpieModelMinScore")}
                <input
                  className="h-9 w-full rounded-control border border-border bg-surface px-3 text-xs"
                  inputMode="decimal"
                  value={modelDraft.minScore}
                  onChange={(event) =>
                    setModelDraft((draft) => ({
                      ...draft,
                      minScore: event.target.value,
                    }))
                  }
                />
              </label>
            </div>
            <Button
              variant="neutral"
              size="sm"
              disabled={!config.enabled || isSavingModels}
              onClick={() => void saveModelDraft()}
            >
              {t("settings.advanced.privacyFilter.magpieModelAdd")}
            </Button>
          </div>
          {modelVersions.map((model) => (
            <div
              key={model.id}
              className="flex items-start justify-between gap-2 border-t border-border pt-2 text-xs"
            >
              <span className="min-w-0 break-all">
                <strong>{model.name}</strong> · {model.id}
                <br />
                {model.path}
              </span>
              <Button
                variant="neutral"
                size="sm"
                disabled={!config.enabled || isSavingModels}
                onClick={() => {
                  void saveModelVersions(
                    modelVersions.filter((item) => item.id !== model.id),
                  );
                  if (config.magpieModelId === model.id) {
                    void handleChange({ magpieModelId: "" });
                  }
                }}
              >
                {t("settings.advanced.privacyFilter.magpieModelRemove")}
              </Button>
            </div>
          ))}
          <Button
            variant="neutral"
            size="sm"
            disabled={
              !config.enabled || !config.magpieModelId || isProbingModel
            }
            onClick={() => void probeSelectedModel()}
          >
            {isProbingModel
              ? t("settings.advanced.privacyFilter.magpieModelProbing")
              : t("settings.advanced.privacyFilter.magpieModelProbe")}
          </Button>
          {modelHello && (
            <p className="text-xs text-fg-2">
              {modelHello.device} · {modelHello.gpu ? "GPU" : "CPU"} ·{" "}
              {modelHello.ms} ms
              {modelHello.gpuError ? ` · ${modelHello.gpuError}` : ""}
            </p>
          )}
        </div>
      )}
      {ruleDescriptor?.categories.map((category) => (
        <SettingsSwitchRow
          key={category.id}
          label={
            category.name.values.zh ?? category.name.values.en ?? category.id
          }
          description={
            category.summary.values.zh ?? category.summary.values.en ?? ""
          }
          checked={
            config.magpieRuleCategories[category.id] ??
            category.enabledByDefault
          }
          disabled={!config.enabled}
          onCheckedChange={(checked) =>
            void handleChange({
              magpieRuleCategories: {
                ...config.magpieRuleCategories,
                [category.id]: checked,
              },
            })
          }
        />
      ))}
      <SettingsSwitchRow
        label={t("settings.advanced.privacyFilter.filterToolResults")}
        description={t(
          "settings.advanced.privacyFilter.filterToolResultsDescription",
        )}
        checked={config.filterToolResults}
        disabled={!config.enabled}
        onCheckedChange={(checked) =>
          void handleChange({ filterToolResults: checked })
        }
      />
      <SettingsSwitchRow
        label={t("settings.advanced.privacyFilter.restoreReversible")}
        description={t(
          "settings.advanced.privacyFilter.restoreReversibleDescription",
        )}
        checked={config.restoreReversible}
        disabled={!config.enabled}
        onCheckedChange={(checked) =>
          void handleChange({ restoreReversible: checked })
        }
      />
    </SettingsCard>
  );
}
