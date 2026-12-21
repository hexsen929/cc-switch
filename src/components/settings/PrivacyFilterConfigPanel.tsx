import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { settingsApi, type PrivacyFilterConfig } from "@/lib/api/settings";
import {
  providerPluginsApi,
  type MagpiePrivacyRulesDescriptor,
  type ProviderPluginRegistry,
} from "@/lib/api/providerPlugins";
import {
  SettingsCard,
  SettingsSwitchRow,
} from "@/components/settings/SettingsLayout";
import { Button } from "@/components/ui/button";

export function PrivacyFilterConfigPanel() {
  const { t } = useTranslation();
  const [config, setConfig] = useState<PrivacyFilterConfig>({
    enabled: false,
    filterToolResults: false,
    restoreReversible: false,
    magpieRulePluginId: "",
    magpieRuleCategories: {},
  });
  const [plugins, setPlugins] = useState<ProviderPluginRegistry>({
    plugins: {},
  });
  const [ruleDescriptor, setRuleDescriptor] =
    useState<MagpiePrivacyRulesDescriptor | null>(null);
  const [isDiscoveringRules, setIsDiscoveringRules] = useState(false);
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
