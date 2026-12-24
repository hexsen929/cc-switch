import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { providersApi } from "@/lib/api/providers";
import { settingsApi } from "@/lib/api/settings";
import {
  providerPluginsApi,
  type ProviderPluginBundle,
  type ProviderPluginCapability,
  type ProviderPluginRegistry,
  type ProviderPluginRuntimeInfo,
  type ProviderPluginRuntimeOption,
  type ProviderPluginMagpieExtensionsDiscovery,
} from "@/lib/api/providerPlugins";
import type { AppId } from "@/lib/api";
import type { MagpieAgentMenuAction } from "@/lib/api/magpiePackageHtml";
import type { Provider } from "@/types";
import {
  formatMagpieCallCost,
  formatMagpieCallTime,
  parseMagpieOutsideCalls,
  type MagpieOutsideCall,
} from "@/lib/magpieOutsideCalls";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { SettingsSwitchRow } from "@/components/settings/SettingsLayout";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";
import { PROXY_APP_IDS } from "@/config/appConfig";
import { SubscriptionQuotaView } from "@/components/SubscriptionQuotaFooter";
import { useQuotaDisplay } from "@/components/quota/useQuotaDisplay";
import type { SubscriptionQuota } from "@/types/subscription";
import { MagpiePackageViewer } from "@/components/proxy/MagpiePackageViewer";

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

type LoginSession = {
  id: string;
  url: string;
  instructions: string;
  method: "auto" | "code";
  opened: boolean;
  prompt?: {
    type: "text" | "select";
    label: string;
    placeholder: string;
    options?: Array<{ label: string; value: string }>;
  };
};

function safeAuthUrl(value: unknown): string {
  if (typeof value !== "string") return "";
  try {
    const url = new URL(value);
    const loopback =
      url.hostname === "localhost" ||
      url.hostname === "127.0.0.1" ||
      url.hostname === "[::1]";
    return !url.username &&
      !url.password &&
      (url.protocol === "https:" || (url.protocol === "http:" && loopback))
      ? url.toString()
      : "";
  } catch {
    return "";
  }
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function displayResult(value: unknown): string {
  return JSON.stringify(
    value,
    (key, item: unknown) =>
      /(?:secret|credential|password|token|api.?key|access.?key|refresh.?key|authorization.?code)/i.test(
        key,
      )
        ? "••••••••"
        : item,
    2,
  );
}

function packageSlug(source: string): string {
  const name = source
    .trim()
    .replace(/[/\\]+$/, "")
    .split(/[/\\]/)
    .pop()
    ?.split("@")[0];
  return (name || "provider-plugin")
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

function isLocalPackageSource(source: string): boolean {
  const value = source.trim();
  return (
    value.startsWith("file:") ||
    value.startsWith("~") ||
    value.startsWith("/") ||
    value.startsWith("\\\\") ||
    /^[A-Za-z]:[\\/]/.test(value)
  );
}

function pinnedNpmVersion(source: string): string | null {
  const value = source.trim();
  if (isLocalPackageSource(value)) return null;
  const match =
    /^(?:@[^/\s]+\/)?[^@\s/]+@(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)$/.exec(
      value,
    );
  return match?.[1] ?? null;
}

function bumpPackageSource(
  source: string,
  currentVersion: string,
  nextVersion: string,
): string {
  if (isLocalPackageSource(source)) return source;
  const suffix = `@${currentVersion}`;
  return source.endsWith(suffix)
    ? `${source.slice(0, -suffix.length)}@${nextVersion}`
    : source;
}

function nextPatch(version: string): string {
  const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(version);
  return match ? `${match[1]}.${match[2]}.${Number(match[3]) + 1}` : version;
}

export function ProviderPluginsPanel({
  magpiePackageInstallSource,
}: {
  magpiePackageInstallSource?: { packageName: string; version: string } | null;
}) {
  const { t, i18n } = useTranslation();
  const language = i18n.resolvedLanguage ?? i18n.language;
  const baseLanguage = language.split("-")[0];
  const optionText = (
    localized: Record<string, string> | undefined,
    fallback: string | undefined,
  ) => localized?.[language] ?? localized?.[baseLanguage] ?? fallback;
  const quotaDisplay = useQuotaDisplay();
  const [registry, setRegistry] = useState<Registry>({ plugins: {} });
  const [app, setApp] = useState<AppId>("claude");
  const [providers, setProviders] = useState<Record<string, Provider>>({});
  const [providerId, setProviderId] = useState("");
  const [pluginId, setPluginId] = useState("");
  const [installMode, setInstallMode] = useState<"package" | "json">("package");
  const [packageSource, setPackageSource] = useState("");
  const [packageId, setPackageId] = useState("");
  const [packageName, setPackageName] = useState("");
  const [packageVersion, setPackageVersion] = useState("1.0.0");
  const [packageRuntime, setPackageRuntime] = useState<"node" | "bun">("node");
  const [packageProvider, setPackageProvider] = useState("");
  const [packageBaseUrl, setPackageBaseUrl] = useState(
    "https://api.anthropic.com/v1",
  );
  const [providerHooksApproved, setProviderHooksApproved] = useState(true);
  const [magpieExtensionsApproved, setMagpieExtensionsApproved] =
    useState(true);
  const [bundleText, setBundleText] = useState("");
  const [approved, setApproved] = useState(false);
  const [gatewayHooksApproved, setGatewayHooksApproved] = useState(false);
  const [searchApproved, setSearchApproved] = useState(false);
  const [pluginToolsApproved, setPluginToolsApproved] = useState(false);
  const [bindingPermissionsConfirmed, setBindingPermissionsConfirmed] =
    useState(false);
  const [accountSettings, setAccountSettings] = useState("{}");
  const [pluginSettings, setPluginSettings] = useState("{}");
  const [runtimeInfo, setRuntimeInfo] =
    useState<ProviderPluginRuntimeInfo | null>(null);
  const [magpieDiscovery, setMagpieDiscovery] =
    useState<ProviderPluginMagpieExtensionsDiscovery | null>(null);
  const [activeMagpieAgentAction, setActiveMagpieAgentAction] = useState<{
    action: MagpieAgentMenuAction;
    agent: { id: string; name: string };
  } | null>(null);
  const [runtimeProviderId, setRuntimeProviderId] = useState("");
  const [runtimeAccountId, setRuntimeAccountId] = useState("");
  const [runtimeOptionValues, setRuntimeOptionValues] = useState<
    Record<string, boolean>
  >({});
  const [authMethod, setAuthMethod] = useState(0);
  const [authInputs, setAuthInputs] = useState<Record<string, string>>({});
  const [apiKey, setApiKey] = useState("");
  const [importText, setImportText] = useState("{}");
  const [loginSession, setLoginSession] = useState<LoginSession | null>(null);
  const [loginCode, setLoginCode] = useState("");
  const [loginBusy, setLoginBusy] = useState(false);
  const [cancelingLogin, setCancelingLogin] = useState(false);
  const [rollbackApprovals, setRollbackApprovals] = useState<
    Record<string, boolean>
  >({});
  const [capability, setCapability] = useState<Capability>("models");
  const [input, setInput] = useState('{"model":"example-model"}');
  const [output, setOutput] = useState("");
  const [outsideCalls, setOutsideCalls] = useState<MagpieOutsideCall[] | null>(
    null,
  );
  const [outsideCallsSinceDays, setOutsideCallsSinceDays] = useState(30);
  const [busy, setBusy] = useState(false);
  const selectionGeneration = useRef(0);
  const packageSourceInputRef = useRef<HTMLInputElement | null>(null);
  const rawLoginOutput = useRef<unknown>(null);
  const activeLogin = useRef<{
    plugin: string;
    card: string;
    app: AppId;
    provider: string;
    session: string;
  } | null>(null);

  useEffect(() => {
    if (!magpiePackageInstallSource) return;
    const { packageName: name, version } = magpiePackageInstallSource;
    setInstallMode("package");
    setPackageSource(`${name}@${version}`);
    setPackageId(packageSlug(name));
    setPackageName(name);
    setPackageVersion(version);
    setApproved(false);
    requestAnimationFrame(() => {
      packageSourceInputRef.current?.scrollIntoView?.({
        behavior: "smooth",
        block: "center",
      });
      packageSourceInputRef.current?.focus();
    });
  }, [magpiePackageInstallSource]);

  const bundle = useMemo<Bundle | null>(() => {
    if (installMode === "json") {
      try {
        const parsed = JSON.parse(bundleText) as Partial<Bundle>;
        return parsed.manifest?.id &&
          Array.isArray(parsed.manifest.capabilities)
          ? (parsed as Bundle)
          : null;
      } catch {
        return null;
      }
    }
    if (!packageSource.trim()) return null;
    const sourceVersion = pinnedNpmVersion(packageSource);
    if (!isLocalPackageSource(packageSource) && !sourceVersion) return null;
    let baseUrl: URL | undefined;
    if (providerHooksApproved || gatewayHooksApproved || searchApproved) {
      try {
        baseUrl = new URL(packageBaseUrl);
      } catch {
        return null;
      }
    }
    const capabilities: ProviderPluginCapability[] = [
      ...(providerHooksApproved
        ? (["login", "models", "transport", "quota"] as const)
        : []),
      ...(magpieExtensionsApproved
        ? (["agent", "page", "privacy"] as const)
        : []),
      ...(pluginToolsApproved ? (["tools"] as const) : []),
      ...(gatewayHooksApproved ? (["gatewayHooks"] as const) : []),
      ...(searchApproved ? (["search"] as const) : []),
    ];
    if (capabilities.length === 0) return null;
    return {
      manifest: {
        id: packageId.trim() || packageSlug(packageSource),
        name: packageName.trim() || packageSlug(packageSource),
        version: sourceVersion ?? packageVersion.trim(),
        api: "^1.0",
        ...(baseUrl ? { baseUrl: baseUrl.toString() } : {}),
        runtime: {
          package: {
            source: packageSource.trim(),
            runtime: packageRuntime,
            ...(packageProvider.trim()
              ? { providerId: packageProvider.trim() }
              : {}),
          },
        },
        capabilities,
        permissions: {
          processExecution: true,
          requestDataAccess: providerHooksApproved,
          gatewayHooks: gatewayHooksApproved,
          search: searchApproved,
          networkOrigins: [
            ...(baseUrl ? [baseUrl.origin] : []),
            ...(!isLocalPackageSource(packageSource)
              ? ["https://registry.npmjs.org"]
              : []),
          ],
          secretScopes: providerHooksApproved
            ? ["pluginAccounts", "pluginSettings"]
            : [],
        },
      },
      hooks: {},
    };
  }, [
    installMode,
    bundleText,
    packageSource,
    packageId,
    packageName,
    packageVersion,
    packageRuntime,
    packageProvider,
    pluginToolsApproved,
    providerHooksApproved,
    magpieExtensionsApproved,
    gatewayHooksApproved,
    searchApproved,
    packageBaseUrl,
  ]);
  const installed = Object.values(registry.plugins);
  const selectedPlugin = pluginId ? registry.plugins[pluginId] : undefined;
  const selectedCard = providers[providerId];
  const boundToPlugin = selectedCard?.meta?.gatewayPluginId === pluginId;
  const runtimeProvider = runtimeInfo?.providers.find(
    (item) => item.id === runtimeProviderId,
  );
  const providerRiskNote = runtimeProvider?.risk?.atRisk
    ? runtimeProvider.risk.note ||
      t("providerPlugins.magpieProviderRisk", {
        defaultValue:
          "This plugin's author warns that its vendor may suspend or ban an account it sees used outside the vendor's own apps. Use an account you can afford to lose.",
      })
    : "";
  const confirmProviderRiskBeforeFirstAccount = () => {
    if (!providerRiskNote) return true;
    if (runtimeProvider?.accounts?.some((account) => account.authenticated))
      return true;
    return window.confirm(providerRiskNote);
  };
  const checkinAccounts = runtimeProvider?.capabilities?.includes("checkin")
    ? (runtimeProvider.accounts ?? [])
    : [];
  const declaredCapabilities =
    selectedPlugin?.bundle.manifest.capabilities ?? [];
  const availableCapabilities =
    selectedPlugin?.bundle.manifest.runtime?.package &&
    runtimeInfo &&
    runtimeProvider
      ? declaredCapabilities.filter((item) =>
          runtimeProvider.capabilities?.includes(item),
        )
      : declaredCapabilities;
  const manualCapabilities = selectedPlugin?.bundle.manifest.runtime?.package
    ? availableCapabilities.filter(
        (item) =>
          item !== "transport" &&
          item !== "tools" &&
          item !== "agent" &&
          item !== "page" &&
          item !== "privacy",
      )
    : availableCapabilities;
  const activeCapability = manualCapabilities.includes(capability)
    ? capability
    : manualCapabilities[0];
  const effectiveRuntimeAccountId =
    runtimeAccountId ||
    selectedCard?.settingsConfig.pluginAccountId ||
    providerId;
  const runtimeSelectionSaved =
    !selectedPlugin?.bundle.manifest.runtime?.package ||
    !boundToPlugin ||
    (selectedCard?.settingsConfig.pluginProviderId === runtimeProviderId &&
      (selectedCard?.settingsConfig.pluginAccountId ?? providerId) ===
        effectiveRuntimeAccountId);
  const storedRuntimeOptions = record(
    record(selectedCard?.settingsConfig.pluginOptions)[runtimeProviderId],
  );
  const runtimeOptionsSaved = (runtimeProvider?.options ?? []).every(
    (option) =>
      (typeof storedRuntimeOptions[option.key] === "boolean"
        ? storedRuntimeOptions[option.key]
        : option.default) === runtimeOptionValues[option.key],
  );
  const authMethods = runtimeProvider?.methods ?? [];
  const selectedAuthMethod = authMethods[authMethod];
  const isApiKeyMethod = selectedAuthMethod?.type
    .toLowerCase()
    .startsWith("api");
  const storedQuota = selectedCard?.settingsConfig?.pluginQuota;
  const pluginQuota = Array.isArray(record(storedQuota).tiers)
    ? (storedQuota as SubscriptionQuota)
    : undefined;
  const operationBusy = busy || loginBusy;
  const rollbackNeedsGrant = (item: Registry["plugins"][string]) => {
    const requested = item.previousBundle?.manifest.permissions;
    if (!requested) return false;
    return (
      (requested.processExecution &&
        !item.grantedPermissions.processExecution) ||
      (requested.requestDataAccess &&
        !item.grantedPermissions.requestDataAccess) ||
      (requested.networkOrigins ?? []).some(
        (origin) => !item.grantedPermissions.networkOrigins.includes(origin),
      ) ||
      (requested.secretScopes ?? []).some(
        (scope) => !item.grantedPermissions.secretScopes.includes(scope),
      )
    );
  };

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
      .catch((error) => {
        if (active) {
          setProviders({});
          toast.error(String(error));
        }
      });
    return () => {
      active = false;
    };
  }, [app]);
  useEffect(() => {
    setApproved(false);
  }, [bundle]);
  useEffect(() => {
    selectionGeneration.current++;
    setLoginSession(null);
    setLoginCode("");
    setLoginBusy(false);
    setCancelingLogin(false);
    setAuthInputs({});
    setApiKey("");
    setOutsideCalls(null);
    setOutput("");
    rawLoginOutput.current = null;
    const previous = activeLogin.current;
    activeLogin.current = null;
    if (previous) {
      void providerPluginsApi
        .runHook(
          previous.plugin,
          "login",
          {
            operation: "cancel",
            session: previous.session,
            provider: previous.provider,
          },
          previous.app,
          previous.card,
        )
        .catch(() => undefined);
    }
    return () => {
      selectionGeneration.current++;
    };
  }, [app, pluginId, providerId, runtimeAccountId, runtimeProviderId]);
  useEffect(() => {
    setRuntimeInfo(null);
    setRuntimeProviderId("");
    setRuntimeAccountId("");
    setMagpieDiscovery(null);
  }, [pluginId]);
  useEffect(() => {
    if (!runtimeInfo?.providers.length) return;
    const saved = providers[providerId]?.settingsConfig?.pluginProviderId;
    const next =
      runtimeInfo.providers.find((item) => item.id === saved)?.id ??
      runtimeInfo.providers[0].id;
    setRuntimeProviderId((current) => (current === next ? current : next));
  }, [providers, providerId, runtimeInfo]);
  useEffect(() => {
    const saved = providers[providerId]?.settingsConfig?.pluginAccountId;
    setRuntimeAccountId(
      (typeof saved === "string" && saved ? saved : providerId) || "",
    );
  }, [providerId, providers]);
  useEffect(() => {
    const saved = record(
      record(providers[providerId]?.settingsConfig?.pluginOptions)[
        runtimeProviderId
      ],
    );
    const options = runtimeInfo?.providers.find(
      (item) => item.id === runtimeProviderId,
    )?.options;
    setRuntimeOptionValues(
      Object.fromEntries(
        (options ?? []).map((option) => [
          option.key,
          typeof saved[option.key] === "boolean"
            ? saved[option.key]
            : option.default,
        ]),
      ) as Record<string, boolean>,
    );
  }, [providers, providerId, runtimeInfo, runtimeProviderId]);
  useEffect(() => {
    setAuthMethod(0);
    setAuthInputs({});
    setApiKey("");
  }, [runtimeProviderId]);

  const updateRegistry = async (operation: () => Promise<Registry>) => {
    if (operationBusy) return;
    setBusy(true);
    try {
      const next = await operation();
      setRegistry(next);
      window.dispatchEvent(new Event("magpie-page-plugins-changed"));
      if (pluginId && !next.plugins[pluginId]) setPluginId("");
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const install = async () => {
    if (!bundle || operationBusy) return;
    const permissions = bundle.manifest.permissions;
    const needsApproval =
      permissions?.processExecution ||
      permissions?.requestDataAccess ||
      permissions?.gatewayHooks ||
      Boolean(permissions?.networkOrigins?.length) ||
      Boolean(permissions?.secretScopes?.length);
    if (needsApproval && !approved) {
      toast.error(t("providerPlugins.reviewPermissions"));
      return;
    }
    await updateRegistry(() =>
      registry.plugins[bundle.manifest.id]
        ? providerPluginsApi.update(bundle, approved)
        : providerPluginsApi.install(bundle, approved),
    );
  };
  const editInstalled = (existing: Registry["plugins"][string]) => {
    const manifest = existing.bundle.manifest;
    const pkg = manifest.runtime?.package;
    if (pkg) {
      setInstallMode("package");
      setPackageSource(
        bumpPackageSource(
          pkg.source,
          manifest.version,
          nextPatch(manifest.version),
        ),
      );
      setPackageId(manifest.id);
      setPackageName(manifest.name);
      setPackageVersion(nextPatch(manifest.version));
      setPackageRuntime(pkg.runtime);
      setPackageProvider(pkg.providerId ?? "");
      setPackageBaseUrl(manifest.baseUrl ?? "https://api.anthropic.com/v1");
      setProviderHooksApproved(
        ["login", "models", "transport", "quota"].some((capability) =>
          manifest.capabilities.includes(capability as Capability),
        ),
      );
      setMagpieExtensionsApproved(
        ["agent", "page", "privacy"].some((capability) =>
          manifest.capabilities.includes(capability as Capability),
        ),
      );
      setPluginToolsApproved(manifest.capabilities.includes("tools"));
      setGatewayHooksApproved(manifest.capabilities.includes("gatewayHooks"));
      setSearchApproved(manifest.capabilities.includes("search"));
    } else {
      setInstallMode("json");
      setBundleText(
        displayResult({
          ...existing.bundle,
          manifest: { ...manifest, version: nextPatch(manifest.version) },
        }),
      );
    }
    setApproved(false);
  };
  const discover = async () => {
    if (!pluginId || operationBusy) return;
    const generation = selectionGeneration.current;
    setBusy(true);
    try {
      const info = await providerPluginsApi.runtimeInfo(pluginId);
      if (generation !== selectionGeneration.current) return;
      setRuntimeInfo(info);
      const saved = selectedCard?.settingsConfig?.pluginProviderId;
      setRuntimeProviderId(
        info.providers.find((item) => item.id === saved)?.id ??
          info.providers.find(
            (item) =>
              item.id ===
              selectedPlugin?.bundle.manifest.runtime?.package?.providerId,
          )?.id ??
          info.providers[0]?.id ??
          "",
      );
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const discoverMagpieExtensions = async () => {
    if (!pluginId || operationBusy) return;
    const generation = selectionGeneration.current;
    setBusy(true);
    try {
      const report =
        await providerPluginsApi.discoverMagpieExtensions(pluginId);
      if (generation !== selectionGeneration.current) return;
      setMagpieDiscovery(report);
    } catch (error) {
      toast.error(String(error));
    } finally {
      if (generation === selectionGeneration.current) setBusy(false);
    }
  };
  const bind = async () => {
    if (!providerId || operationBusy) return;
    setBusy(true);
    try {
      await providerPluginsApi.bind(
        app,
        providerId,
        pluginId || null,
        bindingPermissionsConfirmed,
      );
      setProviders(await providersApi.getAll(app));
      toast.success(t("providerPlugins.providerBound"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const createCard = async () => {
    if (!pluginId || operationBusy) return;
    setBusy(true);
    try {
      const settings: unknown = JSON.parse(accountSettings);
      if (
        !settings ||
        typeof settings !== "object" ||
        Array.isArray(settings)
      ) {
        throw new Error(t("providerPlugins.accountObjectRequired"));
      }
      const id = await providerPluginsApi.createProviderCard(
        app,
        pluginId,
        {
          ...record(settings),
          ...(runtimeProviderId ? { pluginProviderId: runtimeProviderId } : {}),
          ...(runtimeProvider?.capabilities
            ? { pluginCapabilities: runtimeProvider.capabilities }
            : {}),
          ...(runtimeProviderId && runtimeProvider?.options?.length
            ? { pluginOptions: { [runtimeProviderId]: runtimeOptionValues } }
            : {}),
        },
        bindingPermissionsConfirmed,
      );
      setProviders(await providersApi.getAll(app));
      setProviderId(id);
      toast.success(t("providerPlugins.providerBound"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const saveRuntimeProviderForCard = async () => {
    if (
      !pluginId ||
      !providerId ||
      !runtimeProviderId ||
      !boundToPlugin ||
      operationBusy
    )
      return;
    const modelOptionsChanged = (runtimeProvider?.options ?? []).some(
      (option) =>
        option.filtersModels &&
        (typeof storedRuntimeOptions[option.key] === "boolean"
          ? storedRuntimeOptions[option.key]
          : option.default) !== runtimeOptionValues[option.key],
    );
    setBusy(true);
    try {
      await providerPluginsApi.bindAccountProvider(
        app,
        providerId,
        pluginId,
        runtimeProviderId,
        effectiveRuntimeAccountId,
        runtimeOptionValues,
      );
      if (modelOptionsChanged) {
        await providerPluginsApi.refreshModels(app, providerId, pluginId);
      }
      setProviders(await providersApi.getAll(app));
      toast.success(
        t(
          modelOptionsChanged
            ? "providerPlugins.modelsRefreshed"
            : "providerPlugins.providerSelectionSaved",
        ),
      );
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const savePluginSettings = async () => {
    if (!pluginId || operationBusy) return;
    setBusy(true);
    try {
      const settings: unknown = JSON.parse(pluginSettings);
      if (
        !settings ||
        typeof settings !== "object" ||
        Array.isArray(settings)
      ) {
        throw new Error(t("providerPlugins.settingsObjectRequired"));
      }
      setRegistry(await providerPluginsApi.saveSettings(pluginId, settings));
      toast.success(t("providerPlugins.settingsSaved"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const refreshRuntimeInfo = async (generation: number) => {
    if (!pluginId) return;
    try {
      const info = await providerPluginsApi.runtimeInfo(pluginId);
      if (generation === selectionGeneration.current) setRuntimeInfo(info);
    } catch (error) {
      if (generation === selectionGeneration.current) {
        toast.error(String(error));
      }
    }
  };
  const acceptLoginResult = async (raw: unknown, generation: number) => {
    if (generation !== selectionGeneration.current) return false;
    const result = record(raw);
    rawLoginOutput.current = raw;
    setOutput(displayResult(raw));
    const credentials = result.accountCredentials ?? result.credentials;
    const authenticated =
      result.authenticated === true ||
      (result.ok === true && Boolean(result.account));
    if (
      credentials &&
      typeof credentials === "object" &&
      !Array.isArray(credentials)
    ) {
      if (!bindingPermissionsConfirmed) return false;
      await providerPluginsApi.saveAccountSettings(
        app,
        providerId,
        pluginId,
        credentials,
        true,
      );
    } else if (!authenticated) {
      return false;
    }
    if (generation !== selectionGeneration.current) return false;
    activeLogin.current = null;
    setLoginSession(null);
    setLoginCode("");
    setApiKey("");
    setProviders(await providersApi.getAll(app));
    await refreshRuntimeInfo(generation);
    toast.success(t("providerPlugins.accountSaved"));
    return true;
  };
  const runLogin = (params: Record<string, unknown>) =>
    providerPluginsApi.runHook(
      pluginId,
      "login",
      {
        provider: runtimeProviderId || undefined,
        account: providerId,
        providerOptions: runtimeOptionValues,
        method: authMethod,
        inputs: authInputs,
        ...params,
      },
      app,
      providerId,
    );
  const finishLogin = async (
    session = loginSession,
    generation = selectionGeneration.current,
  ) => {
    if (!session || !providerId || !pluginId) return;
    setLoginBusy(true);
    try {
      const raw = await runLogin({
        operation: "callback",
        session: session.id,
        ...(session.method === "code" ? { code: loginCode } : {}),
      });
      const result = record(raw);
      if (
        generation === selectionGeneration.current &&
        result.pending === true &&
        result.session === session.id &&
        ((result.prompt && typeof result.prompt === "object") ||
          typeof result.url === "string")
      ) {
        const prompt =
          result.prompt && typeof result.prompt === "object"
            ? (result.prompt as Record<string, unknown>)
            : undefined;
        const options = Array.isArray(prompt?.options)
          ? prompt.options.flatMap((option) => {
              if (!option || typeof option !== "object") return [];
              const value = (option as { value?: unknown }).value;
              const label = (option as { label?: unknown }).label;
              return typeof value === "string" && typeof label === "string"
                ? [{ value, label }]
                : [];
            })
          : undefined;
        setLoginSession({
          ...session,
          url:
            typeof result.url === "string"
              ? safeAuthUrl(result.url)
              : session.url,
          instructions:
            typeof result.instructions === "string"
              ? result.instructions
              : session.instructions,
          method: result.method === "auto" ? "auto" : "code",
          prompt: prompt
            ? {
                type: prompt.type === "select" ? "select" : "text",
                label:
                  typeof prompt.label === "string"
                    ? prompt.label
                    : t("providerPlugins.authorizationCode"),
                placeholder:
                  typeof prompt.placeholder === "string"
                    ? prompt.placeholder
                    : "",
                ...(options?.length ? { options } : {}),
              }
            : undefined,
        });
        setLoginCode("");
        setOutput("");
        if (result.method === "auto") await finishLogin(session, generation);
        return;
      }
      await acceptLoginResult(raw, generation);
    } catch (error) {
      if (generation === selectionGeneration.current) setOutput(String(error));
    } finally {
      if (generation === selectionGeneration.current) setLoginBusy(false);
    }
  };
  const startLogin = async () => {
    if (
      operationBusy ||
      !pluginId ||
      !providerId ||
      !bindingPermissionsConfirmed ||
      !boundToPlugin ||
      Boolean(
        selectedPlugin?.bundle.manifest.runtime?.package && !runtimeProviderId,
      )
    )
      return;
    if (!confirmProviderRiskBeforeFirstAccount()) return;
    const generation = selectionGeneration.current;
    activeLogin.current = null;
    setLoginBusy(true);
    try {
      const raw = await runLogin({
        operation: isApiKeyMethod ? "apiKey" : "authorize",
        ...(isApiKeyMethod ? { key: apiKey } : {}),
      });
      if (generation !== selectionGeneration.current) return;
      if (isApiKeyMethod && (await acceptLoginResult(raw, generation))) return;
      if (await acceptLoginResult(raw, generation)) return;
      const result = record(raw);
      if (typeof result.session !== "string" || !result.session) return;
      const session: LoginSession = {
        id: result.session,
        url: safeAuthUrl(result.url),
        instructions:
          typeof result.instructions === "string" ? result.instructions : "",
        method: result.method === "auto" ? "auto" : "code",
        opened: result.opened === true,
        ...(result.prompt && typeof result.prompt === "object"
          ? {
              prompt: (() => {
                const prompt = result.prompt as Record<string, unknown>;
                const options = Array.isArray(prompt.options)
                  ? prompt.options.flatMap((option) => {
                      if (!option || typeof option !== "object") return [];
                      const value = (option as { value?: unknown }).value;
                      const label = (option as { label?: unknown }).label;
                      return typeof value === "string" &&
                        typeof label === "string"
                        ? [{ value, label }]
                        : [];
                    })
                  : undefined;
                return {
                  type:
                    prompt.type === "select"
                      ? ("select" as const)
                      : ("text" as const),
                  label:
                    typeof prompt.label === "string"
                      ? prompt.label
                      : t("providerPlugins.authorizationCode"),
                  placeholder:
                    typeof prompt.placeholder === "string"
                      ? prompt.placeholder
                      : "",
                  ...(options?.length ? { options } : {}),
                };
              })(),
            }
          : {}),
      };
      setLoginSession(session);
      activeLogin.current = {
        plugin: pluginId,
        card: providerId,
        app,
        provider: runtimeProviderId,
        session: session.id,
      };
      if (
        session.url &&
        !session.opened &&
        generation === selectionGeneration.current
      ) {
        await settingsApi
          .openExternal(session.url)
          .catch((error) => toast.error(String(error)));
      }
      if (session.method === "auto") await finishLogin(session, generation);
    } catch (error) {
      if (generation === selectionGeneration.current) setOutput(String(error));
    } finally {
      if (generation === selectionGeneration.current) setLoginBusy(false);
    }
  };
  const cancelLogin = async () => {
    const pending = activeLogin.current;
    if (!pending || cancelingLogin) return;
    selectionGeneration.current++;
    setCancelingLogin(true);
    try {
      await providerPluginsApi.runHook(
        pending.plugin,
        "login",
        {
          operation: "cancel",
          session: pending.session,
          provider: pending.provider,
        },
        pending.app,
        pending.card,
      );
      activeLogin.current = null;
      setLoginSession(null);
      setLoginCode("");
      rawLoginOutput.current = null;
    } catch (error) {
      setOutput(String(error));
    } finally {
      setLoginBusy(false);
      setCancelingLogin(false);
    }
  };
  const accountAction = async (
    operation:
      | "import"
      | "logout"
      | "refresh"
      | "checkin"
      | "calls"
      | "keepAlive",
  ) => {
    if (
      operationBusy ||
      !pluginId ||
      !providerId ||
      !bindingPermissionsConfirmed ||
      !boundToPlugin ||
      !runtimeSelectionSaved ||
      !runtimeOptionsSaved
    )
      return;
    if (operation === "import" && !confirmProviderRiskBeforeFirstAccount())
      return;
    const generation = selectionGeneration.current;
    setBusy(true);
    try {
      const params =
        operation === "import"
          ? { auth: JSON.parse(importText) as unknown }
          : operation === "calls"
            ? {
                since: Date.now() - outsideCallsSinceDays * 24 * 60 * 60 * 1000,
              }
            : {};
      const raw = await runLogin({ operation, ...params });
      if (operation === "logout") {
        if (generation !== selectionGeneration.current) return;
        setOutput(displayResult(raw));
        setProviders(await providersApi.getAll(app));
        await refreshRuntimeInfo(generation);
      } else if (operation === "calls") {
        if (generation === selectionGeneration.current) {
          setOutsideCalls(parseMagpieOutsideCalls(raw));
          setOutput("");
        }
      } else if (operation === "checkin" || operation === "keepAlive") {
        if (generation === selectionGeneration.current)
          setOutput(displayResult(raw));
      } else {
        await acceptLoginResult(raw, generation);
      }
    } catch (error) {
      if (generation === selectionGeneration.current) {
        if (operation === "calls") setOutsideCalls(null);
        setOutput(String(error));
      }
    } finally {
      if (generation === selectionGeneration.current) setBusy(false);
    }
  };
  const run = async () => {
    if (operationBusy || !pluginId || !activeCapability) return;
    if (
      activeCapability === "login" &&
      !confirmProviderRiskBeforeFirstAccount()
    )
      return;
    setBusy(true);
    try {
      const raw = await providerPluginsApi.runHook(
        pluginId,
        activeCapability,
        JSON.parse(input),
        app,
        providerId || undefined,
      );
      if (activeCapability === "login") rawLoginOutput.current = raw;
      setOutput(displayResult(raw));
    } catch (error) {
      setOutput(String(error));
    } finally {
      setBusy(false);
    }
  };
  const saveLoginOutput = async () => {
    if (
      operationBusy ||
      !providerId ||
      !pluginId ||
      !bindingPermissionsConfirmed
    )
      return;
    setBusy(true);
    try {
      const result = record(rawLoginOutput.current);
      const settings =
        result.accountCredentials ?? result.credentials ?? result;
      if (
        !settings ||
        typeof settings !== "object" ||
        Array.isArray(settings)
      ) {
        throw new Error(t("providerPlugins.accountObjectRequired"));
      }
      await providerPluginsApi.saveAccountSettings(
        app,
        providerId,
        pluginId,
        settings,
        true,
      );
      toast.success(t("providerPlugins.accountSaved"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const refreshModels = async () => {
    if (operationBusy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      setOutput(
        displayResult(
          await providerPluginsApi.refreshModels(app, providerId, pluginId),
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
  const refreshNativeSearchCapability = async () => {
    if (operationBusy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      const searches = await providerPluginsApi.refreshNativeSearchCapability(
        app,
        providerId,
        pluginId,
      );
      setOutput(displayResult({ searches }));
      setProviders(await providersApi.getAll(app));
      toast.success(t("providerPlugins.nativeSearchRefreshed"));
    } catch (error) {
      toast.error(String(error));
    } finally {
      setBusy(false);
    }
  };
  const refreshQuota = async () => {
    if (operationBusy || !pluginId || !providerId) return;
    setBusy(true);
    try {
      setOutput(
        displayResult(
          await providerPluginsApi.refreshQuota(app, providerId, pluginId),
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
  const exposeToolsToClient = async () => {
    if (operationBusy) return;
    setBusy(true);
    try {
      await providerPluginsApi.setToolsMcpForApp(app, true);
      toast.success(
        t("providerPlugins.toolsMcpAdded", { client: APP_DISPLAY_NAME[app] }),
      );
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
      <section
        className="space-y-2"
        aria-label={t("providerPlugins.installTitle")}
      >
        <p className="text-sm font-medium">
          {t("providerPlugins.installTitle")}
        </p>
        <select
          aria-label={t("providerPlugins.installMethod")}
          value={installMode}
          onChange={(event) =>
            setInstallMode(event.target.value as "package" | "json")
          }
        >
          <option value="package">{t("providerPlugins.packageInstall")}</option>
          <option value="json">{t("providerPlugins.advancedBundle")}</option>
        </select>
        {installMode === "package" ? (
          <div className="grid gap-2 sm:grid-cols-2">
            <Input
              ref={packageSourceInputRef}
              aria-label={t("providerPlugins.packageSource")}
              placeholder="@scope/provider-plugin@1.0.0 / /absolute/path"
              value={packageSource}
              onChange={(event) => setPackageSource(event.target.value)}
            />
            {packageSource.trim() &&
              !isLocalPackageSource(packageSource) &&
              !pinnedNpmVersion(packageSource) && (
                <p role="alert" className="text-xs text-danger sm:col-span-2">
                  {t("providerPlugins.packageSourcePinRequired")}
                </p>
              )}
            <select
              aria-label={t("providerPlugins.runtime")}
              value={packageRuntime}
              onChange={(event) =>
                setPackageRuntime(event.target.value as "node" | "bun")
              }
            >
              <option value="node">{t("providerPlugins.nodeRuntime")}</option>
              <option value="bun">{t("providerPlugins.bunRuntime")}</option>
            </select>
            <Input
              aria-label={t("providerPlugins.packageId")}
              placeholder={packageSlug(packageSource)}
              value={packageId}
              onChange={(event) => setPackageId(event.target.value)}
            />
            <Input
              aria-label={t("providerPlugins.packageName")}
              placeholder={packageSlug(packageSource)}
              value={packageName}
              onChange={(event) => setPackageName(event.target.value)}
            />
            <Input
              aria-label={t("providerPlugins.packageVersion")}
              value={pinnedNpmVersion(packageSource) ?? packageVersion}
              disabled={!isLocalPackageSource(packageSource)}
              onChange={(event) => setPackageVersion(event.target.value)}
            />
            <p className="text-xs text-fg-2 sm:col-span-2">
              {t("providerPlugins.packageRuntimeHint")}
            </p>
            <div className="space-y-2 sm:col-span-2">
              <label className="flex items-start gap-2 text-xs">
                <input
                  type="checkbox"
                  checked={providerHooksApproved}
                  onChange={(event) => {
                    setProviderHooksApproved(event.target.checked);
                    setApproved(false);
                  }}
                />
                <span>{t("providerPlugins.providerCapabilityPermission")}</span>
              </label>
              <label className="flex items-start gap-2 text-xs">
                <input
                  type="checkbox"
                  checked={magpieExtensionsApproved}
                  onChange={(event) => {
                    setMagpieExtensionsApproved(event.target.checked);
                    setApproved(false);
                  }}
                />
                <span>{t("providerPlugins.magpieExtensionsPermission")}</span>
              </label>
            </div>
            {providerHooksApproved && (
              <Input
                aria-label={t("providerPlugins.packageProvider")}
                value={packageProvider}
                onChange={(event) => setPackageProvider(event.target.value)}
              />
            )}
            {(providerHooksApproved ||
              gatewayHooksApproved ||
              searchApproved) && (
              <Input
                className="sm:col-span-2"
                aria-label={t("providerPlugins.packageBaseUrl")}
                value={packageBaseUrl}
                onChange={(event) => setPackageBaseUrl(event.target.value)}
              />
            )}
          </div>
        ) : (
          <Textarea
            aria-label={t("providerPlugins.advancedBundle")}
            rows={8}
            value={bundleText}
            onChange={(event) => setBundleText(event.target.value)}
            className="font-mono text-xs"
          />
        )}
        {bundle?.manifest.runtime?.package && (
          <label className="flex items-start gap-2 text-xs">
            <input
              type="checkbox"
              checked={searchApproved}
              onChange={(event) => {
                setSearchApproved(event.target.checked);
                setApproved(false);
              }}
            />
            <span>{t("providerPlugins.searchCapabilityPermission")}</span>
          </label>
        )}
        {bundle?.manifest.runtime?.package && (
          <label className="flex items-start gap-2 text-xs">
            <input
              type="checkbox"
              checked={pluginToolsApproved}
              onChange={(event) => {
                setPluginToolsApproved(event.target.checked);
                setApproved(false);
              }}
            />
            <span>{t("providerPlugins.toolsCapabilityPermission")}</span>
          </label>
        )}
        {bundle?.manifest.runtime?.package && (
          <label className="flex items-start gap-2 text-xs">
            <input
              type="checkbox"
              checked={gatewayHooksApproved}
              onChange={(event) => {
                setGatewayHooksApproved(event.target.checked);
                setApproved(false);
              }}
            />
            <span>{t("providerPlugins.gatewayHooksPermission")}</span>
          </label>
        )}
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
                ? `${t("providerPlugins.processExecution")} (${bundle.manifest.runtime.package?.source ?? bundle.manifest.runtime.command}) · `
                : ""}
              {bundle.manifest.permissions?.networkOrigins?.join(", ")} ·{" "}
              {bundle.manifest.permissions?.secretScopes?.join(", ")} ·{" "}
              {bundle.manifest.permissions?.requestDataAccess
                ? t("providerPlugins.requestData")
                : ""}{" "}
              {bundle.manifest.permissions?.gatewayHooks
                ? t("providerPlugins.gatewayHooksPermission")
                : ""}{" "}
              {bundle.manifest.capabilities.includes("search")
                ? t("providerPlugins.searchCapabilityPermission")
                : ""}{" "}
              · {t("providerPlugins.confirmPermissions")}
            </span>
          </label>
        )}
        <Button
          disabled={operationBusy || !bundle}
          onClick={() => void install()}
        >
          {bundle && registry.plugins[bundle.manifest.id]
            ? t("providerPlugins.update")
            : t("providerPlugins.install")}
        </Button>
      </section>
      <section
        className="space-y-2"
        aria-label={t("providerPlugins.installed")}
      >
        <p className="text-sm font-medium">{t("providerPlugins.installed")}</p>
        {installed.map((item) => (
          <div
            key={item.bundle.manifest.id}
            className="rounded-panel border border-border p-3"
          >
            <SettingsSwitchRow
              label={`${item.bundle.manifest.name} · ${item.bundle.manifest.version}`}
              description={`${item.bundle.manifest.runtime?.package?.source ?? item.bundle.manifest.capabilities.join(", ")} · ${item.contentSha256.slice(0, 12)}`}
              checked={item.enabled}
              onCheckedChange={(enabled) =>
                void updateRegistry(() =>
                  providerPluginsApi.setEnabled(
                    item.bundle.manifest.id,
                    enabled,
                  ),
                )
              }
            />
            <div className="flex flex-wrap gap-2">
              {selectedPlugin?.bundle.manifest.runtime?.package &&
                runtimeProvider?.capabilities?.includes("checkin") && (
                  <Button
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      !boundToPlugin ||
                      !bindingPermissionsConfirmed ||
                      !runtimeSelectionSaved ||
                      !runtimeOptionsSaved
                    }
                    onClick={() => void accountAction("checkin")}
                  >
                    {t("providerPlugins.checkin")}
                  </Button>
                )}
              {selectedPlugin?.bundle.manifest.runtime?.package &&
                runtimeProvider?.capabilities?.includes("calls") && (
                  <div className="flex flex-wrap items-center gap-2">
                    <label className="flex items-center gap-2 text-xs text-fg-2">
                      <span>{t("providerPlugins.outsideCallsSince")}</span>
                      <select
                        aria-label={t("providerPlugins.outsideCallsSince")}
                        className="rounded border border-border bg-surface px-2 py-1 text-fg-1"
                        value={outsideCallsSinceDays}
                        onChange={(event) => {
                          setOutsideCallsSinceDays(Number(event.target.value));
                          setOutsideCalls(null);
                        }}
                      >
                        {[7, 30, 90].map((days) => (
                          <option key={days} value={days}>
                            {t("providerPlugins.days", { count: days })}
                          </option>
                        ))}
                      </select>
                    </label>
                    <Button
                      variant="neutral"
                      disabled={
                        operationBusy ||
                        !boundToPlugin ||
                        !bindingPermissionsConfirmed ||
                        !runtimeSelectionSaved ||
                        !runtimeOptionsSaved
                      }
                      onClick={() => void accountAction("calls")}
                    >
                      {t("providerPlugins.outsideCalls")}
                    </Button>
                  </div>
                )}
              {selectedPlugin?.bundle.manifest.runtime?.package &&
                runtimeProvider?.capabilities?.includes("keepAlive") && (
                  <Button
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      !boundToPlugin ||
                      !bindingPermissionsConfirmed ||
                      !runtimeSelectionSaved ||
                      !runtimeOptionsSaved
                    }
                    onClick={() => void accountAction("keepAlive")}
                  >
                    {t("providerPlugins.keepAlive")}
                  </Button>
                )}
              <Button
                size="sm"
                variant="neutral"
                disabled={operationBusy}
                onClick={() => editInstalled(item)}
              >
                {t("providerPlugins.editUpdate")}
              </Button>
              {(item.previousBundle || item.previousVersion) && (
                <div className="space-y-1">
                  {rollbackNeedsGrant(item) && (
                    <label className="flex items-start gap-2 text-xs">
                      <input
                        type="checkbox"
                        checked={
                          rollbackApprovals[item.bundle.manifest.id] ?? false
                        }
                        onChange={(event) =>
                          setRollbackApprovals((current) => ({
                            ...current,
                            [item.bundle.manifest.id]: event.target.checked,
                          }))
                        }
                      />
                      <span>
                        {t("providerPlugins.rollbackPermissionReview")}
                      </span>
                    </label>
                  )}
                  <Button
                    size="sm"
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      (rollbackNeedsGrant(item) &&
                        !rollbackApprovals[item.bundle.manifest.id])
                    }
                    onClick={() =>
                      void updateRegistry(() =>
                        providerPluginsApi.rollback(
                          item.bundle.manifest.id,
                          rollbackApprovals[item.bundle.manifest.id] ?? false,
                        ),
                      )
                    }
                  >
                    {t("providerPlugins.rollback", {
                      version:
                        item.previousVersion ??
                        item.previousBundle?.manifest.version,
                    })}
                  </Button>
                </div>
              )}
              <Button
                size="sm"
                variant="neutral"
                disabled={operationBusy}
                onClick={() =>
                  void updateRegistry(() =>
                    providerPluginsApi.remove(item.bundle.manifest.id),
                  )
                }
              >
                {t("providerPlugins.remove")}
              </Button>
            </div>
          </div>
        ))}
        {installed.some(
          (item) =>
            item.enabled && item.bundle.manifest.capabilities.includes("tools"),
        ) && (
          <div className="space-y-2 border-t border-border pt-3">
            <p className="text-xs text-fg-2">
              {t("providerPlugins.toolsMcpNotice")}
            </p>
            <Button
              variant="neutral"
              disabled={operationBusy}
              onClick={() => void exposeToolsToClient()}
            >
              {t("providerPlugins.toolsMcpAdd", {
                client: APP_DISPLAY_NAME[app],
              })}
            </Button>
            <Button
              variant="ghost"
              disabled={operationBusy}
              onClick={() => {
                setBusy(true);
                void providerPluginsApi
                  .setToolsMcpForApp(app, false)
                  .then(() =>
                    toast.success(
                      t("providerPlugins.toolsMcpDisabled", {
                        client: APP_DISPLAY_NAME[app],
                      }),
                    ),
                  )
                  .catch((error) => toast.error(String(error)))
                  .finally(() => setBusy(false));
              }}
            >
              {t("providerPlugins.toolsMcpDisable", {
                client: APP_DISPLAY_NAME[app],
              })}
            </Button>
          </div>
        )}
      </section>
      <section className="space-y-3">
        <div className="grid gap-2 sm:grid-cols-3">
          <select
            aria-label={t("providerPlugins.client")}
            disabled={loginBusy}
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
            aria-label={t("providerPlugins.providerCard")}
            disabled={loginBusy}
            value={providerId}
            onChange={(event) => {
              setProviderId(event.target.value);
              setBindingPermissionsConfirmed(false);
              setOutput("");
            }}
          >
            <option value="">{t("providerPlugins.chooseCard")}</option>
            {Object.values(providers).map((provider) => (
              <option key={provider.id} value={provider.id}>
                {provider.name}
              </option>
            ))}
          </select>
          <select
            aria-label={t("providerPlugins.plugin")}
            disabled={loginBusy}
            value={pluginId}
            onChange={(event) => {
              const id = event.target.value;
              setPluginId(id);
              setBindingPermissionsConfirmed(false);
              setOutput("");
              setPluginSettings(
                JSON.stringify(
                  registry.plugins[id]?.settingsConfig ?? {},
                  null,
                  2,
                ),
              );
            }}
          >
            <option value="">{t("providerPlugins.unbound")}</option>
            {installed
              .filter((item) => item.enabled)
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
        {pluginId && (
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
        <div className="flex flex-wrap gap-2">
          <Button
            variant="neutral"
            disabled={operationBusy || !providerId}
            onClick={() => void bind()}
          >
            {t("providerPlugins.bind")}
          </Button>
          {selectedPlugin?.bundle.manifest.runtime?.package && (
            <>
              <Button
                variant="neutral"
                disabled={operationBusy}
                onClick={() => void discoverMagpieExtensions()}
              >
                {t("providerPlugins.magpieDiscover")}
              </Button>
              <Button
                variant="neutral"
                disabled={
                  operationBusy ||
                  !selectedPlugin.enabled ||
                  !selectedPlugin.grantedPermissions.processExecution
                }
                onClick={() => void discover()}
              >
                {t("providerPlugins.discover")}
              </Button>
            </>
          )}
        </div>
        {magpieDiscovery?.pluginId === pluginId && (
          <section className="space-y-2 rounded-panel border border-border p-3">
            <p className="text-sm font-medium">
              {t("providerPlugins.magpieExtensionsTitle")}
            </p>
            <p role="status" className="text-xs text-fg-2">
              {t(`providerPlugins.magpieStatus.${magpieDiscovery.status}`)}
              {magpieDiscovery.packageName
                ? ` · ${magpieDiscovery.packageName}${magpieDiscovery.packageVersion ? `@${magpieDiscovery.packageVersion}` : ""}`
                : ""}
            </p>
            {magpieDiscovery.message && (
              <p className="text-xs text-fg-2">{magpieDiscovery.message}</p>
            )}
            {magpieDiscovery.extensions && (
              <>
                <p className="text-xs text-warning">
                  {t("providerPlugins.magpieDiscoveryOnly")}
                </p>
                <div className="space-y-1 text-xs">
                  {magpieDiscovery.extensions.middleware && (
                    <p>
                      <strong>
                        {t("providerPlugins.magpieType.middleware")}
                      </strong>
                      {" · "}
                      {magpieDiscovery.extensions.middleware.relative}
                    </p>
                  )}
                  {magpieDiscovery.extensions.hooks && (
                    <p>
                      <strong>{t("providerPlugins.magpieType.hooks")}</strong>
                      {" · "}
                      {magpieDiscovery.extensions.hooks.relative}
                    </p>
                  )}
                  {magpieDiscovery.extensions.agent && (
                    <p>
                      <strong>{t("providerPlugins.magpieType.agent")}</strong>
                      {" · "}
                      {magpieDiscovery.extensions.agent.relative}
                    </p>
                  )}
                  {magpieDiscovery.extensions.page && (
                    <p>
                      <strong>{t("providerPlugins.magpieType.page")}</strong>
                      {" · "}
                      {optionText(
                        magpieDiscovery.extensions.page.titles,
                        magpieDiscovery.extensions.page.title,
                      ) || t("providerPlugins.magpieResourceNoTitle")}
                      {" · "}
                      {magpieDiscovery.extensions.page.file.relative}
                      {magpieDiscovery.extensions.page.replaces
                        ? ` · ${t("providerPlugins.magpieReplaces", { page: magpieDiscovery.extensions.page.replaces })}`
                        : ""}
                      {magpieDiscovery.extensions.page.service
                        ? ` · ${t("providerPlugins.magpieServicePort", { port: magpieDiscovery.extensions.page.service.port })}`
                        : ""}
                    </p>
                  )}
                  {magpieDiscovery.extensions.panels.map((panel, index) => (
                    <p key={`${panel.slot}-${panel.file.relative}-${index}`}>
                      <strong>{t("providerPlugins.magpieType.panel")}</strong>
                      {" · "}
                      {panel.slot}
                      {" · "}
                      {optionText(panel.titles, panel.title) ||
                        t("providerPlugins.magpieResourceNoTitle")}
                      {" · "}
                      {panel.file.relative}
                    </p>
                  ))}
                  {magpieDiscovery.extensions.actions.map((action) => (
                    <div
                      key={action.id}
                      className="flex flex-wrap items-center gap-2 text-xs"
                    >
                      <p>
                        <strong>
                          {t("providerPlugins.magpieType.action")}
                        </strong>
                        {" · "}
                        {action.menu}
                        {" · "}
                        {optionText(action.titles, action.title) || action.id}
                      </p>
                      {action.menu === "agent" && (
                        <Button
                          variant="ghost"
                          size="sm"
                          disabled={
                            operationBusy ||
                            !selectedPlugin?.enabled ||
                            !selectedPlugin.grantedPermissions
                              .processExecution ||
                            !magpieDiscovery?.extensions?.page
                          }
                          onClick={() =>
                            setActiveMagpieAgentAction({
                              action,
                              agent: { id: app, name: APP_DISPLAY_NAME[app] },
                            })
                          }
                        >
                          {t("providerPlugins.runMagpieAgentAction", {
                            agent: APP_DISPLAY_NAME[app],
                          })}
                        </Button>
                      )}
                    </div>
                  ))}
                  {magpieDiscovery.extensions.privacyModels && (
                    <p>
                      <strong>
                        {t("providerPlugins.magpieType.privacyModels")}
                      </strong>
                      {" · "}
                      {magpieDiscovery.extensions.privacyModels.launcher
                        .packageFile?.relative ??
                        t("providerPlugins.magpieExternalLauncher")}
                    </p>
                  )}
                  {magpieDiscovery.extensions.privacyRules && (
                    <div>
                      <p>
                        <strong>
                          {t("providerPlugins.magpieType.privacyRules")}
                        </strong>
                        {" · "}
                        {magpieDiscovery.extensions.privacyRules.launcher
                          .packageFile?.relative ??
                          t("providerPlugins.magpieExternalLauncher")}
                      </p>
                      <ul className="ml-4 list-disc">
                        {magpieDiscovery.extensions.privacyRules.categories.map(
                          (category) => (
                            <li key={category.id}>
                              {optionText(category.name.values, category.id) ||
                                category.id}
                              {` · ${category.label}`}
                              {category.enabledByDefault
                                ? ` · ${t("providerPlugins.magpieDefaultOn")}`
                                : ""}
                            </li>
                          ),
                        )}
                      </ul>
                    </div>
                  )}
                </div>
                {(magpieDiscovery.extensions.page ||
                  magpieDiscovery.extensions.panels.length > 0) &&
                  selectedPlugin?.enabled && (
                    <MagpiePackageViewer
                      pluginId={pluginId}
                      extensions={magpieDiscovery.extensions}
                    />
                  )}
                {activeMagpieAgentAction &&
                  selectedPlugin?.enabled &&
                  selectedPlugin.grantedPermissions.processExecution &&
                  magpieDiscovery.extensions.page && (
                    <Dialog
                      open={true}
                      onOpenChange={(open) => {
                        if (!open) setActiveMagpieAgentAction(null);
                      }}
                    >
                      <DialogContent className="max-w-5xl p-0" zIndex="top">
                        <DialogHeader>
                          <DialogTitle>
                            {optionText(
                              activeMagpieAgentAction.action.titles,
                              activeMagpieAgentAction.action.title,
                            ) || activeMagpieAgentAction.action.id}
                          </DialogTitle>
                          <DialogDescription>
                            {t("providerPlugins.magpieAgentActionContext", {
                              agent: activeMagpieAgentAction.agent.name,
                            })}
                          </DialogDescription>
                        </DialogHeader>
                        <div className="min-h-0 px-5 pb-5">
                          <MagpiePackageViewer
                            pluginId={pluginId}
                            extensions={magpieDiscovery.extensions}
                            action={{
                              id: activeMagpieAgentAction.action.id,
                              agent: activeMagpieAgentAction.agent,
                            }}
                            onActionResult={(success) => {
                              if (success) {
                                toast.success(
                                  t("providerPlugins.magpieActionComplete"),
                                );
                              } else {
                                toast.error(
                                  t("providerPlugins.magpieActionFailed"),
                                );
                              }
                            }}
                          />
                        </div>
                      </DialogContent>
                    </Dialog>
                  )}
              </>
            )}
          </section>
        )}
        {runtimeInfo && (
          <div className="space-y-2 rounded-panel border border-border p-3">
            <label className="space-y-1 text-xs">
              {t("providerPlugins.runtimeProvider")}
              <select
                aria-label={t("providerPlugins.runtimeProvider")}
                disabled={loginBusy}
                value={runtimeProviderId}
                onChange={(event) => setRuntimeProviderId(event.target.value)}
              >
                {runtimeInfo.providers.map((item) => (
                  <option key={item.id} value={item.id}>
                    {item.name ?? item.id}
                  </option>
                ))}
              </select>
            </label>
            {runtimeProvider?.risk?.atRisk && (
              <p
                role="status"
                className="rounded-control border border-warning/40 bg-warning/5 px-2 py-1.5 text-xs text-fg-2"
              >
                {providerRiskNote}
              </p>
            )}
            {runtimeProvider?.searches && (
              <p role="status" className="text-xs text-fg-2">
                {t("providerPlugins.magpieNativeSearch", {
                  defaultValue:
                    "This Provider says its upstream handles native web-search tools. Direct Chat requests preserve the client tool definition.",
                })}
              </p>
            )}
            {(runtimeProvider?.options?.length ?? 0) > 0 && (
              <fieldset className="space-y-2 pt-2">
                <legend className="text-xs font-medium">
                  {t("providerPlugins.runtimeOptions")}
                </legend>
                {runtimeProvider?.options?.map(
                  (option: ProviderPluginRuntimeOption) => {
                    const checked =
                      runtimeOptionValues[option.key] ?? option.default;
                    const label =
                      optionText(option.labels, option.label) ?? option.key;
                    const description = optionText(
                      option.descriptions,
                      option.description,
                    );
                    const confirm = optionText(option.confirms, option.confirm);
                    return (
                      <label
                        key={option.key}
                        className="flex items-start gap-2 text-xs"
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          disabled={operationBusy}
                          onChange={(event) => {
                            const enabled = event.target.checked;
                            if (
                              enabled &&
                              confirm &&
                              !window.confirm(confirm)
                            ) {
                              event.target.checked = false;
                              return;
                            }
                            setRuntimeOptionValues((current) => ({
                              ...current,
                              [option.key]: enabled,
                            }));
                          }}
                        />
                        <span className="space-y-0.5">
                          <span className="block">{label}</span>
                          {description && (
                            <span className="block text-fg-2">
                              {description}
                            </span>
                          )}
                          {checked && confirm && (
                            <span className="block text-warning">
                              {confirm}
                            </span>
                          )}
                          {checked && option.filtersModels && (
                            <span className="block text-fg-2">
                              {t("providerPlugins.runtimeOptionFiltersModels")}
                            </span>
                          )}
                        </span>
                      </label>
                    );
                  },
                )}
              </fieldset>
            )}
            {runtimeProvider?.accounts?.length ? (
              <label className="space-y-1 text-xs">
                {t("providerPlugins.runtimeAccount")}
                <select
                  aria-label={t("providerPlugins.runtimeAccount")}
                  disabled={loginBusy}
                  value={effectiveRuntimeAccountId}
                  onChange={(event) => setRuntimeAccountId(event.target.value)}
                >
                  <option value={providerId}>
                    {t("providerPlugins.thisCardAccount")}
                  </option>
                  {runtimeProvider.accounts.map((account) => (
                    <option key={account.id} value={account.id}>
                      {account.id}
                    </option>
                  ))}
                </select>
              </label>
            ) : null}
            {boundToPlugin && !runtimeSelectionSaved && (
              <p role="status" className="text-xs text-warning">
                {t("providerPlugins.saveProviderSelectionFirst")}
              </p>
            )}
            {runtimeProvider?.accounts?.length ? (
              <p className="text-xs text-fg-2">
                {t("providerPlugins.accountCount", {
                  count: runtimeProvider.accounts.filter(
                    (account) => account.authenticated,
                  ).length,
                })}
              </p>
            ) : null}
            {checkinAccounts.length > 0 && (
              <fieldset className="space-y-2 rounded-md border border-border p-2">
                <legend className="px-1 text-xs font-medium">
                  {t("providerPlugins.scheduledCheckin")}
                </legend>
                <p className="text-xs text-fg-2">
                  {t("providerPlugins.scheduledCheckinDescription")}
                </p>
                {checkinAccounts.map((account) => {
                  const checked =
                    selectedPlugin?.scheduledCheckinAccounts?.[
                      runtimeProviderId
                    ]?.includes(account.id) ?? false;
                  return (
                    <label
                      key={`${runtimeProviderId}:${account.id}`}
                      className="flex items-center gap-2 text-xs"
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        disabled={
                          operationBusy ||
                          !selectedPlugin?.enabled ||
                          !selectedPlugin.grantedPermissions.processExecution
                        }
                        onChange={(event) =>
                          void updateRegistry(() =>
                            providerPluginsApi.setScheduledCheckinAccount(
                              pluginId,
                              runtimeProviderId,
                              account.id,
                              event.target.checked,
                            ),
                          )
                        }
                      />
                      <span>{account.id}</span>
                    </label>
                  );
                })}
              </fieldset>
            )}
            {boundToPlugin && providerId && (
              <Button
                variant="neutral"
                disabled={
                  operationBusy ||
                  !runtimeProviderId ||
                  (runtimeSelectionSaved && runtimeOptionsSaved)
                }
                onClick={() => void saveRuntimeProviderForCard()}
              >
                {t("providerPlugins.saveProviderSelection")}
              </Button>
            )}
          </div>
        )}
        {pluginId && (
          <Button
            variant="neutral"
            disabled={
              operationBusy ||
              !bindingPermissionsConfirmed ||
              !runtimeSelectionSaved ||
              Boolean(
                selectedPlugin?.bundle.manifest.runtime?.package &&
                  !runtimeProviderId,
              )
            }
            onClick={() => void createCard()}
          >
            {t("providerPlugins.createCard")}
          </Button>
        )}
        {pluginId && providerId && availableCapabilities.includes("login") && (
          <div className="space-y-3 rounded-panel border border-border p-3">
            <p className="text-sm font-medium">
              {t("providerPlugins.accountLogin")}
            </p>
            {!boundToPlugin && (
              <p className="text-xs text-fg-2">
                {t("providerPlugins.bindBeforeLogin")}
              </p>
            )}
            {authMethods.length > 0 && (
              <select
                aria-label={t("providerPlugins.authMethod")}
                data-testid="provider-plugin-auth-method"
                disabled={loginBusy}
                value={authMethod}
                onChange={(event) => {
                  setAuthMethod(Number(event.target.value));
                  setAuthInputs({});
                  setApiKey("");
                }}
              >
                {authMethods.map((method, index) => (
                  <option key={`${method.label}-${index}`} value={index}>
                    {method.label}
                  </option>
                ))}
              </select>
            )}
            {(selectedAuthMethod?.prompts ?? []).map((prompt) => (
              <label key={prompt.key} className="block space-y-1 text-xs">
                <span>{prompt.label ?? prompt.message ?? prompt.key}</span>
                {prompt.options?.length ? (
                  <select
                    aria-label={prompt.label ?? prompt.message ?? prompt.key}
                    value={authInputs[prompt.key] ?? ""}
                    onChange={(event) =>
                      setAuthInputs((current) => ({
                        ...current,
                        [prompt.key]: event.target.value,
                      }))
                    }
                  >
                    <option value="">
                      {t("providerPlugins.chooseOption")}
                    </option>
                    {prompt.options.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                ) : (
                  <Input
                    aria-label={prompt.label ?? prompt.message ?? prompt.key}
                    type={prompt.type === "password" ? "password" : "text"}
                    placeholder={prompt.placeholder}
                    value={authInputs[prompt.key] ?? ""}
                    onChange={(event) =>
                      setAuthInputs((current) => ({
                        ...current,
                        [prompt.key]: event.target.value,
                      }))
                    }
                  />
                )}
              </label>
            ))}
            {isApiKeyMethod && (
              <Input
                aria-label={t("providerPlugins.apiKey")}
                type="password"
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                autoComplete="off"
              />
            )}
            <Button
              variant="neutral"
              disabled={
                operationBusy ||
                !boundToPlugin ||
                !bindingPermissionsConfirmed ||
                !runtimeSelectionSaved ||
                !runtimeOptionsSaved ||
                Boolean(
                  selectedPlugin?.bundle.manifest.runtime?.package &&
                    !runtimeProviderId,
                )
              }
              onClick={() => void startLogin()}
            >
              {isApiKeyMethod
                ? t("providerPlugins.saveApiKey")
                : t("providerPlugins.startLogin")}
            </Button>
            {loginSession && (
              <div className="space-y-2">
                {loginSession.instructions && (
                  <p className="whitespace-pre-wrap text-xs">
                    {loginSession.instructions}
                  </p>
                )}
                {loginSession.url && (
                  <Button
                    variant="neutral"
                    onClick={() =>
                      void settingsApi
                        .openExternal(loginSession.url)
                        .catch((error) => toast.error(String(error)))
                    }
                  >
                    {t("providerPlugins.openAuthorization")}
                  </Button>
                )}
                {loginSession.prompt?.type === "select" ? (
                  <label className="block space-y-1 text-xs">
                    <span>{loginSession.prompt.label}</span>
                    <select
                      aria-label={loginSession.prompt.label}
                      value={loginCode}
                      onChange={(event) => setLoginCode(event.target.value)}
                    >
                      <option value="">
                        {loginSession.prompt.placeholder}
                      </option>
                      {(loginSession.prompt.options ?? []).map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                    </select>
                  </label>
                ) : loginSession.prompt || loginSession.method === "code" ? (
                  <label className="block space-y-1 text-xs">
                    <span>
                      {loginSession.prompt?.label ??
                        t("providerPlugins.authorizationCode")}
                    </span>
                    <Textarea
                      aria-label={
                        loginSession.prompt?.label ??
                        t("providerPlugins.authorizationCode")
                      }
                      rows={2}
                      value={loginCode}
                      onChange={(event) => setLoginCode(event.target.value)}
                      placeholder={
                        loginSession.prompt?.placeholder ??
                        t("providerPlugins.authorizationCode")
                      }
                    />
                  </label>
                ) : (
                  <p role="status" className="text-xs text-fg-2">
                    {t("providerPlugins.waitingForLogin")}
                  </p>
                )}
                {(loginSession.method === "code" || loginSession.prompt) && (
                  <Button
                    variant="neutral"
                    disabled={
                      loginBusy ||
                      !bindingPermissionsConfirmed ||
                      (loginSession.prompt?.type === "select" && !loginCode)
                    }
                    onClick={() => void finishLogin()}
                  >
                    {t("providerPlugins.finishLogin")}
                  </Button>
                )}
                <Button
                  variant="neutral"
                  disabled={cancelingLogin}
                  onClick={() => void cancelLogin()}
                >
                  {t("providerPlugins.cancelLogin")}
                </Button>
              </div>
            )}
            <div className="flex flex-wrap gap-2">
              {selectedPlugin?.bundle.manifest.runtime?.package &&
                runtimeProvider?.capabilities?.includes("checkin") && (
                  <Button
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      !boundToPlugin ||
                      !bindingPermissionsConfirmed ||
                      !runtimeSelectionSaved ||
                      !runtimeOptionsSaved
                    }
                    onClick={() => void accountAction("checkin")}
                  >
                    {t("providerPlugins.checkin")}
                  </Button>
                )}
              {selectedPlugin?.bundle.manifest.runtime?.package &&
                runtimeProvider?.capabilities?.includes("keepAlive") && (
                  <Button
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      !boundToPlugin ||
                      !bindingPermissionsConfirmed ||
                      !runtimeSelectionSaved ||
                      !runtimeOptionsSaved
                    }
                    onClick={() => void accountAction("keepAlive")}
                  >
                    {t("providerPlugins.keepAlive")}
                  </Button>
                )}
              <Button
                variant="neutral"
                disabled={
                  operationBusy ||
                  !boundToPlugin ||
                  !bindingPermissionsConfirmed ||
                  !runtimeSelectionSaved ||
                  !runtimeOptionsSaved
                }
                onClick={() => void accountAction("refresh")}
              >
                {t("providerPlugins.refreshAccount")}
              </Button>
              <Button
                variant="neutral"
                disabled={
                  operationBusy ||
                  !boundToPlugin ||
                  !bindingPermissionsConfirmed ||
                  !runtimeSelectionSaved ||
                  !runtimeOptionsSaved
                }
                onClick={() => void accountAction("logout")}
              >
                {t("providerPlugins.logoutAccount")}
              </Button>
            </div>
            <details>
              <summary className="cursor-pointer text-xs">
                {t("providerPlugins.importAccount")}
              </summary>
              <div className="mt-2 space-y-2">
                <Textarea
                  aria-label={t("providerPlugins.importAccount")}
                  rows={4}
                  value={importText}
                  onChange={(event) => setImportText(event.target.value)}
                  className="font-mono text-xs"
                />
                <Button
                  variant="neutral"
                  disabled={
                    operationBusy ||
                    !boundToPlugin ||
                    !bindingPermissionsConfirmed ||
                    !runtimeSelectionSaved ||
                    !runtimeOptionsSaved
                  }
                  onClick={() => void accountAction("import")}
                >
                  {t("providerPlugins.importAccount")}
                </Button>
              </div>
            </details>
          </div>
        )}
        {pluginId && providerId && (
          <div className="space-y-2">
            <div className="flex flex-wrap gap-2">
              {availableCapabilities.includes("models") && (
                <Button
                  variant="neutral"
                  disabled={
                    operationBusy ||
                    !boundToPlugin ||
                    !runtimeSelectionSaved ||
                    !runtimeOptionsSaved
                  }
                  onClick={() => void refreshModels()}
                >
                  {t("providerPlugins.refreshModels")}
                </Button>
              )}
              {availableCapabilities.includes("models") &&
                runtimeProvider?.capabilities?.includes("transport") && (
                  <Button
                    variant="neutral"
                    disabled={
                      operationBusy ||
                      !boundToPlugin ||
                      !runtimeSelectionSaved ||
                      !runtimeOptionsSaved
                    }
                    onClick={() => void refreshNativeSearchCapability()}
                  >
                    {t("providerPlugins.refreshNativeSearch")}
                  </Button>
                )}
              {availableCapabilities.includes("quota") && (
                <Button
                  variant="neutral"
                  disabled={
                    operationBusy ||
                    !boundToPlugin ||
                    !runtimeSelectionSaved ||
                    !runtimeOptionsSaved
                  }
                  onClick={() => void refreshQuota()}
                >
                  {t("providerPlugins.refreshQuota")}
                </Button>
              )}
            </div>
            {pluginQuota && (
              <SubscriptionQuotaView
                quota={pluginQuota}
                loading={operationBusy}
                refetch={refreshQuota}
                appIdForExpiredHint={app}
                display={quotaDisplay}
              />
            )}
          </div>
        )}
        {selectedPlugin?.bundle.manifest.runtime?.package &&
          outsideCalls !== null && (
            <section
              aria-label={t("providerPlugins.outsideCallsTitle")}
              className="space-y-2 rounded-panel border border-border p-3"
            >
              <div className="flex flex-wrap items-start justify-between gap-2">
                <div className="min-w-0">
                  <h3 className="text-sm font-medium">
                    {t("providerPlugins.outsideCallsTitle")}
                  </h3>
                  <p className="break-all text-xs text-fg-2">
                    {t("providerPlugins.outsideCallsSource")}
                    {" · "}
                    {runtimeProvider?.name ?? runtimeProviderId}
                    {" · "}
                    {effectiveRuntimeAccountId}
                    {" · "}
                    {t("providerPlugins.outsideCallsWindow", {
                      days: outsideCallsSinceDays,
                    })}
                  </p>
                </div>
              </div>
              {outsideCalls.length === 0 ? (
                <p role="status" className="text-xs text-fg-2">
                  {t("providerPlugins.outsideCallsEmpty")}
                </p>
              ) : (
                <div className="max-h-80 overflow-auto rounded border border-border">
                  <table className="w-full min-w-[760px] text-left text-xs">
                    <thead className="sticky top-0 bg-surface text-fg-2">
                      <tr>
                        <th className="px-2 py-1.5 font-medium">
                          {t("providerPlugins.outsideCallsTime")}
                        </th>
                        <th className="px-2 py-1.5 font-medium">
                          {t("providerPlugins.outsideCallsModel")}
                        </th>
                        <th className="px-2 py-1.5 text-right font-medium">
                          {t("providerPlugins.outsideCallsInput")}
                        </th>
                        <th className="px-2 py-1.5 text-right font-medium">
                          {t("providerPlugins.outsideCallsOutput")}
                        </th>
                        <th className="px-2 py-1.5 text-right font-medium">
                          {t("providerPlugins.outsideCallsCache")}
                        </th>
                        <th className="px-2 py-1.5 text-right font-medium">
                          {t("providerPlugins.outsideCallsCost")}
                        </th>
                        <th className="px-2 py-1.5 font-medium">
                          {t("providerPlugins.outsideCallsDetails")}
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {outsideCalls.map((call) => (
                        <tr key={call.rid} className="border-t border-border">
                          <td className="whitespace-nowrap px-2 py-1.5">
                            {formatMagpieCallTime(
                              call.timestamp,
                              language || "en",
                            )}
                          </td>
                          <td
                            className="max-w-64 px-2 py-1.5"
                            title={call.model}
                          >
                            <div className="truncate">{call.model || "—"}</div>
                            {(call.kind !== undefined ||
                              call.status !== undefined ||
                              call.durationMs !== undefined) && (
                              <div className="space-x-1 text-fg-2">
                                {call.kind && (
                                  <span>
                                    {t("providerPlugins.outsideCallsKind", {
                                      kind: call.kind,
                                    })}
                                  </span>
                                )}
                                {call.status !== undefined && (
                                  <span>
                                    {t("providerPlugins.outsideCallsStatus", {
                                      status: call.status,
                                    })}
                                  </span>
                                )}
                                {call.durationMs !== undefined && (
                                  <span>
                                    {t("providerPlugins.outsideCallsDuration", {
                                      ms: call.durationMs.toLocaleString(
                                        language || "en",
                                      ),
                                    })}
                                  </span>
                                )}
                              </div>
                            )}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right">
                            {call.inputTokens.toLocaleString(language || "en")}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right">
                            {call.outputTokens.toLocaleString(language || "en")}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right">
                            <span
                              title={t(
                                "providerPlugins.outsideCallsCacheReadWrite",
                              )}
                            >
                              {call.cacheReadTokens.toLocaleString(
                                language || "en",
                              )}
                              {" / "}
                              {call.cacheWriteTokens.toLocaleString(
                                language || "en",
                              )}
                            </span>
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right">
                            {formatMagpieCallCost(call.cost, language || "en")}
                          </td>
                          <td
                            className="max-w-40 truncate px-2 py-1.5"
                            title={call.error || call.session}
                          >
                            {call.error || call.session || "—"}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>
          )}
        {output && (
          <pre
            aria-label={t("providerPlugins.result")}
            className="max-h-64 overflow-auto whitespace-pre-wrap rounded-panel border border-border p-3 text-xs"
          >
            {output}
          </pre>
        )}
      </section>
      {pluginId && (
        <details>
          <summary className="cursor-pointer text-sm font-medium">
            {t("providerPlugins.advancedActions")}
          </summary>
          <div className="mt-3 space-y-3">
            {selectedPlugin?.bundle.manifest.permissions?.secretScopes?.includes(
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
                  disabled={operationBusy}
                  onClick={() => void savePluginSettings()}
                >
                  {t("providerPlugins.savePluginSettings")}
                </Button>
              </div>
            )}
            <Textarea
              aria-label={t("providerPlugins.accountSettingsPlaceholder")}
              rows={4}
              value={accountSettings}
              onChange={(event) => setAccountSettings(event.target.value)}
              className="font-mono text-xs"
              placeholder={t("providerPlugins.accountSettingsPlaceholder")}
            />
            <p className="text-xs">{t("providerPlugins.runHook")}</p>
            <select
              aria-label={t("providerPlugins.runHook")}
              value={activeCapability ?? ""}
              onChange={(event) =>
                setCapability(event.target.value as Capability)
              }
            >
              {manualCapabilities.map((item) => (
                <option key={item} value={item}>
                  {item}
                </option>
              ))}
            </select>
            <Textarea
              aria-label={t("providerPlugins.hookInput")}
              rows={4}
              value={input}
              onChange={(event) => setInput(event.target.value)}
              className="font-mono text-xs"
            />
            <Button
              variant="neutral"
              disabled={operationBusy || !activeCapability}
              onClick={() => void run()}
            >
              {t("providerPlugins.run")}
            </Button>
            {activeCapability === "login" &&
              rawLoginOutput.current !== null && (
                <Button
                  variant="neutral"
                  disabled={
                    operationBusy || !providerId || !bindingPermissionsConfirmed
                  }
                  onClick={() => void saveLoginOutput()}
                >
                  {t("providerPlugins.saveLoginOutput")}
                </Button>
              )}
          </div>
        </details>
      )}
    </div>
  );
}
