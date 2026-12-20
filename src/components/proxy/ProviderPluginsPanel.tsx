import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { providersApi } from "@/lib/api/providers";
import {
  providerPluginsApi,
  type ProviderPluginBundle,
  type ProviderPluginCapability,
  type ProviderPluginRegistry,
} from "@/lib/api/providerPlugins";
import type { AppId } from "@/lib/api";
import type { Provider } from "@/types";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { SettingsSwitchRow } from "@/components/settings/SettingsLayout";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";
import { PROXY_APP_IDS } from "@/config/appConfig";
import { SubscriptionQuotaView } from "@/components/SubscriptionQuotaFooter";
import { useQuotaDisplay } from "@/components/quota/useQuotaDisplay";
import type { SubscriptionQuota } from "@/types/subscription";

const PROVIDER_PLUGIN_APPS: AppId[] = [
  "claude",
  "claude-desktop",
  "codex",
  "gemini",
  "grokbuild",
  "agy",
  "opencode",
  "openclaw",
  "hermes",
];
const PROXY_APP_ID_SET = new Set<string>(PROXY_APP_IDS);

type Capability = ProviderPluginCapability;
type Bundle = ProviderPluginBundle;
type Registry = ProviderPluginRegistry;

function safeAuthUrl(value: unknown): string {
  if (typeof value !== "string") return "";
  try {
    const url = new URL(value);
    const loopback =
      url.hostname === "localhost" ||
      url.hostname === "127.0.0.1" ||
      url.hostname === "[::1]";
    return url.protocol === "https:" || (url.protocol === "http:" && loopback)
      ? url.toString()
      : "";
  } catch {
    return "";
  }
}

export function ProviderPluginsPanel() {
  const { t } = useTranslation();
  const quotaDisplay = useQuotaDisplay();
  const [registry, setRegistry] = useState<Registry>({ plugins: {} });
  const [app, setApp] = useState<AppId>("claude");
  const [providers, setProviders] = useState<Record<string, Provider>>({});
  const [providerId, setProviderId] = useState("");
  const [bundleText, setBundleText] = useState("");
  const [approved, setApproved] = useState(false);
  const [pluginId, setPluginId] = useState("");
  const [bindingPermissionsConfirmed, setBindingPermissionsConfirmed] =
    useState(false);
  const [accountSettings, setAccountSettings] = useState("{}");
  const [pluginSettings, setPluginSettings] = useState("{}");
  const [loginSession, setLoginSession] = useState("");
  const [loginUrl, setLoginUrl] = useState("");
  const [loginCode, setLoginCode] = useState("");
  const [capability, setCapability] = useState<Capability>("models");
  const [input, setInput] = useState('{"model":"example-model"}');
  const [output, setOutput] = useState("");
  const [busy, setBusy] = useState(false);
  const bundle = useMemo(() => {
    try {
      const parsed = JSON.parse(bundleText) as Partial<Bundle>;
      const manifest = parsed?.manifest;
      return manifest?.id && Array.isArray(manifest.capabilities)
        ? (parsed as Bundle)
        : null;
    } catch {
      return null;
    }
  }, [bundleText]);
  const installed = Object.values(registry.plugins);
  const selectedPlugin = pluginId ? registry.plugins[pluginId] : undefined;
  const storedQuota = providers[providerId]?.settingsConfig?.pluginQuota;
  const pluginQuota =
    storedQuota &&
    typeof storedQuota === "object" &&
    "tiers" in storedQuota &&
    Array.isArray(storedQuota.tiers)
      ? (storedQuota as SubscriptionQuota)
      : undefined;
  const availableCapabilities =
    selectedPlugin?.bundle.manifest.capabilities ?? [];
  const activeCapability = availableCapabilities.includes(capability)
    ? capability
    : availableCapabilities[0];

  useEffect(() => {
    void providerPluginsApi
      .getRegistry()
      .then(setRegistry)
      .catch((error) => toast.error(String(error)));
  }, []);
  useEffect(() => {
    let active = true;
    void providersApi
      .getAll(app)
      .then((list) => {
        if (!active) return;
        setProviders(list);
        setProviderId((current) =>
          list[current] ? current : (Object.keys(list)[0] ?? ""),
        );
      })
      .catch(() => {
        if (active) setProviders({});
      });
    return () => {
      active = false;
    };
  }, [app]);
  useEffect(() => {
    setLoginSession("");
    setLoginUrl("");
    setLoginCode("");
  }, [app, pluginId, providerId]);

  const updateRegistry = async (operation: () => Promise<Registry>) => {
    if (busy) return;
    setBusy(true);
    try {
      setRegistry(await operation());
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const install = () => {
    if (!bundle) return;
    const requestsPermission =
      Boolean(bundle.manifest.permissions?.processExecution) ||
      Boolean(bundle.manifest.permissions?.requestDataAccess) ||
      (bundle.manifest.permissions?.networkOrigins?.length ?? 0) > 0 ||
      (bundle.manifest.permissions?.secretScopes?.length ?? 0) > 0;
    if (requestsPermission && !approved) {
      toast.error(t("providerPlugins.reviewPermissions"));
      return;
    }
    const existing = registry.plugins[bundle.manifest.id];
    void updateRegistry(() =>
      existing
        ? providerPluginsApi.update(bundle, approved)
        : providerPluginsApi.install(bundle, approved),
    );
  };
  const bind = async () => {
    if (busy || !providerId) return;
    setBusy(true);
    try {
      await providerPluginsApi.bind(
        app,
        providerId,
        pluginId || null,
        bindingPermissionsConfirmed,
      );
      setProviders(await providersApi.getAll(app));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const createCard = async () => {
    if (busy || !pluginId) return;
    setBusy(true);
    try {
      const id = await providerPluginsApi.createProviderCard(
        app,
        pluginId,
        JSON.parse(accountSettings),
        bindingPermissionsConfirmed,
      );
      const next = await providersApi.getAll(app);
      setProviders(next);
      setProviderId(id);
      toast.success(t("providerPlugins.providerBound"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const saveLoginOutput = async () => {
    if (busy || !pluginId || !providerId || !bindingPermissionsConfirmed) {
      return;
    }
    setBusy(true);
    try {
      const result = JSON.parse(output) as Record<string, unknown> | null;
      if (!result || typeof result !== "object" || Array.isArray(result)) {
        throw new Error(
          "Login output must be a JSON object with account settings",
        );
      }
      const settings = result.accountCredentials ?? result;
      await providerPluginsApi.saveAccountSettings(
        app,
        providerId,
        pluginId,
        settings,
        bindingPermissionsConfirmed,
      );
      toast.success(t("providerPlugins.accountSaved"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const savePluginSettings = async () => {
    if (busy || !pluginId) return;
    setBusy(true);
    try {
      const settings = JSON.parse(pluginSettings) as unknown;
      if (
        !settings ||
        typeof settings !== "object" ||
        Array.isArray(settings)
      ) {
        throw new Error("Plugin settings must be a JSON object");
      }
      setRegistry(await providerPluginsApi.saveSettings(pluginId, settings));
      toast.success(t("providerPlugins.settingsSaved"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const run = async () => {
    if (busy || !pluginId || !activeCapability) return;
    setBusy(true);
    try {
      setOutput(
        JSON.stringify(
          await providerPluginsApi.runHook(
            pluginId,
            activeCapability,
            JSON.parse(input),
            app,
            providerId || undefined,
          ),
          null,
          2,
        ),
      );
    } catch (error) {
      setOutput(String(error));
    } finally {
      setBusy(false);
    }
  };
  const startLogin = async () => {
    if (busy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      const rawResult = await providerPluginsApi.runHook(
        pluginId,
        "login",
        { operation: "authorize", providerId },
        app,
        providerId,
      );
      const result =
        rawResult && typeof rawResult === "object" && !Array.isArray(rawResult)
          ? (rawResult as Record<string, unknown>)
          : {};
      setOutput(JSON.stringify(result, null, 2));
      setLoginSession(typeof result.session === "string" ? result.session : "");
      setLoginUrl(safeAuthUrl(result.url));
    } catch (error) {
      setOutput(String(error));
    } finally {
      setBusy(false);
    }
  };
  const finishLogin = async () => {
    if (busy || !pluginId || !providerId || !loginSession) return;
    setBusy(true);
    try {
      const rawResult = await providerPluginsApi.runHook(
        pluginId,
        "login",
        { operation: "callback", session: loginSession, code: loginCode },
        app,
        providerId,
      );
      const result =
        rawResult && typeof rawResult === "object" && !Array.isArray(rawResult)
          ? (rawResult as Record<string, unknown>)
          : {};
      setOutput(JSON.stringify(result, null, 2));
      const credentials = result.accountCredentials ?? result.credentials;
      if (
        credentials &&
        typeof credentials === "object" &&
        !Array.isArray(credentials) &&
        bindingPermissionsConfirmed
      ) {
        await providerPluginsApi.saveAccountSettings(
          app,
          providerId,
          pluginId,
          credentials,
          true,
        );
        toast.success(t("providerPlugins.accountSaved"));
        setLoginSession("");
        setLoginUrl("");
        setLoginCode("");
      }
    } catch (error) {
      setOutput(String(error));
    } finally {
      setBusy(false);
    }
  };
  const cancelLogin = async () => {
    if (busy || !pluginId || !providerId || !loginSession) return;
    setBusy(true);
    try {
      await providerPluginsApi.runHook(
        pluginId,
        "login",
        { operation: "cancel", session: loginSession },
        app,
        providerId,
      );
      setLoginSession("");
      setLoginUrl("");
      setLoginCode("");
    } catch (error) {
      setOutput(String(error));
    } finally {
      setBusy(false);
    }
  };
  const refreshModels = async () => {
    if (busy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      setOutput(
        JSON.stringify(
          await providerPluginsApi.refreshModels(app, providerId, pluginId),
          null,
          2,
        ),
      );
      setProviders(await providersApi.getAll(app));
      toast.success(t("providerPlugins.modelsRefreshed"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const refreshQuota = async () => {
    if (busy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      setOutput(
        JSON.stringify(
          await providerPluginsApi.refreshQuota(app, providerId, pluginId),
          null,
          2,
        ),
      );
      setProviders(await providersApi.getAll(app));
      toast.success(t("providerPlugins.quotaRefreshed"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-4">
      <div className="rounded-panel border border-warning/40 bg-warning/5 p-3 text-xs text-fg-2">
        {t("providerPlugins.notice")}
      </div>
      <div className="space-y-2">
        <p className="text-sm font-medium">
          {t("providerPlugins.installTitle")}
        </p>
        <Textarea
          rows={8}
          value={bundleText}
          onChange={(event) => {
            setBundleText(event.target.value);
            setApproved(false);
          }}
          className="font-mono text-xs"
        />
        {bundle && (
          <label className="flex items-start gap-2 text-xs">
            <input
              type="checkbox"
              checked={approved}
              onChange={(event) => setApproved(event.target.checked)}
            />
            <span>
              {bundle.manifest.name} ·{" "}
              {bundle.manifest.runtime
                ? `${t("providerPlugins.processExecution")} (${bundle.manifest.runtime.command}) · `
                : ""}
              {bundle.manifest.permissions?.networkOrigins?.join(", ") ||
                "no network"}{" "}
              ·{" "}
              {bundle.manifest.permissions?.secretScopes?.join(", ") ||
                "no secrets"}{" "}
              {bundle.manifest.permissions?.requestDataAccess
                ? t("providerPlugins.requestData")
                : ""}{" "}
              · {t("providerPlugins.confirmPermissions")}
            </span>
          </label>
        )}
        <Button disabled={busy || !bundle} onClick={install}>
          {bundle && registry.plugins[bundle.manifest.id]
            ? t("providerPlugins.update")
            : t("providerPlugins.install")}
        </Button>
      </div>
      <div className="space-y-2">
        <p className="text-sm font-medium">{t("providerPlugins.installed")}</p>
        {installed.map((item) => (
          <div
            key={item.bundle.manifest.id}
            className="rounded-panel border border-border p-3"
          >
            <SettingsSwitchRow
              label={
                item.bundle.manifest.name + " · " + item.bundle.manifest.version
              }
              description={
                item.bundle.manifest.capabilities.join(", ") +
                " · " +
                item.grantedPermissions.networkOrigins.join(", ") +
                " · " +
                item.contentSha256.slice(0, 12)
              }
              checked={item.enabled}
              onCheckedChange={(checked) =>
                void updateRegistry(() =>
                  providerPluginsApi.setEnabled(
                    item.bundle.manifest.id,
                    checked,
                  ),
                )
              }
            />
            <Button
              size="sm"
              variant="neutral"
              disabled={busy}
              onClick={() =>
                void updateRegistry(() =>
                  providerPluginsApi.remove(item.bundle.manifest.id),
                )
              }
            >
              {t("providerPlugins.remove")}
            </Button>
          </div>
        ))}
      </div>
      <div className="grid gap-2 sm:grid-cols-3">
        <select
          value={app}
          onChange={(event) => {
            setApp(event.target.value as AppId);
            setBindingPermissionsConfirmed(false);
            setOutput("");
          }}
        >
          {PROVIDER_PLUGIN_APPS.filter((id) => PROXY_APP_ID_SET.has(id)).map(
            (id) => (
              <option key={id} value={id}>
                {APP_DISPLAY_NAME[id]}
              </option>
            ),
          )}
        </select>
        <select
          value={providerId}
          onChange={(event) => {
            setProviderId(event.target.value);
            setBindingPermissionsConfirmed(false);
            setOutput("");
          }}
        >
          {Object.values(providers).map((provider) => (
            <option key={provider.id} value={provider.id}>
              {provider.name}
            </option>
          ))}
        </select>
        <select
          value={pluginId}
          onChange={(event) => {
            const nextPluginId = event.target.value;
            setPluginId(nextPluginId);
            setBindingPermissionsConfirmed(false);
            setOutput("");
            setPluginSettings(
              JSON.stringify(
                registry.plugins[nextPluginId]?.settingsConfig ?? {},
                null,
                2,
              ),
            );
            const nextCapabilities =
              registry.plugins[nextPluginId]?.bundle.manifest.capabilities ??
              [];
            if (nextCapabilities[0]) setCapability(nextCapabilities[0]);
          }}
        >
          <option value="">{t("providerPlugins.unbound")}</option>
          {installed
            .filter(
              (item) =>
                item.enabled &&
                item.bundle.manifest.capabilities.includes("transport"),
            )
            .map((item) => (
              <option
                key={item.bundle.manifest.id}
                value={item.bundle.manifest.id}
              >
                {item.bundle.manifest.name}
              </option>
            ))}
        </select>
      </div>
      {pluginId &&
        (registry.plugins[pluginId]?.bundle.manifest.permissions
          ?.requestDataAccess ||
          registry.plugins[
            pluginId
          ]?.bundle.manifest.permissions?.secretScopes?.includes(
            "pluginAccounts",
          )) && (
          <label className="flex items-start gap-2 text-xs">
            <input
              type="checkbox"
              checked={bindingPermissionsConfirmed}
              onChange={(event) =>
                setBindingPermissionsConfirmed(event.target.checked)
              }
            />
            <span>{t("providerPlugins.confirmBindingSecrets")}</span>
          </label>
        )}
      {pluginId &&
        registry.plugins[
          pluginId
        ]?.bundle.manifest.permissions?.secretScopes?.includes(
          "pluginSettings",
        ) && (
          <div className="space-y-2">
            <Textarea
              rows={4}
              value={pluginSettings}
              onChange={(event) => setPluginSettings(event.target.value)}
              className="font-mono text-xs"
              placeholder={t("providerPlugins.pluginSettingsPlaceholder")}
            />
            <Button
              variant="neutral"
              disabled={busy}
              onClick={() => void savePluginSettings()}
            >
              {t("providerPlugins.savePluginSettings")}
            </Button>
          </div>
        )}
      <Button
        variant="neutral"
        disabled={busy || !providerId}
        onClick={() => void bind()}
      >
        {t("providerPlugins.bind")}
      </Button>
      {pluginId &&
        (registry.plugins[pluginId]?.bundle.manifest.permissions?.secretScopes
          ?.length ?? 0) > 0 && (
          <Textarea
            rows={4}
            value={accountSettings}
            onChange={(event) => setAccountSettings(event.target.value)}
            className="font-mono text-xs"
            placeholder={t("providerPlugins.accountSettingsPlaceholder")}
          />
        )}
      <Button
        variant="neutral"
        disabled={busy || !pluginId}
        onClick={() => void createCard()}
      >
        {t("providerPlugins.createCard")}
      </Button>
      {pluginId && providerId && (
        <div className="flex flex-wrap gap-2">
          {availableCapabilities.includes("models") && (
            <Button
              variant="neutral"
              disabled={busy}
              onClick={() => void refreshModels()}
            >
              {t("providerPlugins.refreshModels")}
            </Button>
          )}
          {availableCapabilities.includes("quota") && (
            <div className="space-y-2">
              <Button
                variant="neutral"
                disabled={busy}
                onClick={() => void refreshQuota()}
              >
                {t("providerPlugins.refreshQuota")}
              </Button>
              {pluginQuota && (
                <SubscriptionQuotaView
                  quota={pluginQuota}
                  loading={busy}
                  refetch={refreshQuota}
                  appIdForExpiredHint={app}
                  display={quotaDisplay}
                />
              )}
            </div>
          )}
        </div>
      )}
      {pluginId && (
        <div className="space-y-2 border-t border-border pt-3">
          <p className="text-sm font-medium">{t("providerPlugins.runHook")}</p>
          {availableCapabilities.includes("login") && (
            <div className="space-y-2 rounded-panel border border-border p-3">
              <Button
                variant="neutral"
                disabled={busy || !providerId}
                onClick={() => void startLogin()}
              >
                {t("providerPlugins.startLogin")}
              </Button>
              {loginUrl && (
                <p className="break-all text-xs">
                  {t("providerPlugins.loginUrl")}{" "}
                  <a href={loginUrl} target="_blank" rel="noreferrer">
                    {loginUrl}
                  </a>
                </p>
              )}
              {loginSession && (
                <div className="space-y-2">
                  <Textarea
                    rows={2}
                    value={loginCode}
                    onChange={(event) => setLoginCode(event.target.value)}
                    placeholder={t("providerPlugins.authorizationCode")}
                  />
                  <Button
                    variant="neutral"
                    disabled={busy || !bindingPermissionsConfirmed}
                    onClick={() => void finishLogin()}
                  >
                    {t("providerPlugins.finishLogin")}
                  </Button>
                  <Button
                    variant="neutral"
                    disabled={busy}
                    onClick={() => void cancelLogin()}
                  >
                    {t("providerPlugins.cancelLogin")}
                  </Button>
                </div>
              )}
            </div>
          )}
          <select
            value={activeCapability ?? ""}
            onChange={(event) =>
              setCapability(event.target.value as Capability)
            }
          >
            {availableCapabilities.map((item) => (
              <option key={item} value={item}>
                {item}
              </option>
            ))}
          </select>
          <Textarea
            rows={4}
            value={input}
            onChange={(event) => setInput(event.target.value)}
            className="font-mono text-xs"
          />
          <Button
            variant="neutral"
            disabled={busy || !activeCapability}
            onClick={() => void run()}
          >
            {t("providerPlugins.run")}
          </Button>
          {output && (
            <div className="space-y-2">
              <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded-panel border border-border p-3 text-xs">
                {output}
              </pre>
              {activeCapability === "login" &&
                pluginId &&
                providerId &&
                registry.plugins[
                  pluginId
                ]?.bundle.manifest.permissions?.secretScopes?.includes(
                  "pluginAccounts",
                ) && (
                  <Button
                    variant="neutral"
                    disabled={busy || !bindingPermissionsConfirmed}
                    onClick={() => void saveLoginOutput()}
                  >
                    {t("providerPlugins.saveLoginOutput")}
                  </Button>
                )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
