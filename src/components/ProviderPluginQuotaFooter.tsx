import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppId } from "@/lib/api";
import type { Provider } from "@/types";
import type { SubscriptionQuota } from "@/types/subscription";
import {
  resolveDisplayUsage,
  type LastGoodSnapshot,
  type ProvidersQueryData,
} from "@/lib/query/queries";
import { useQuotaPolicy } from "@/lib/query/quotaPolicy";
import { extractErrorMessage } from "@/utils/errorUtils";
import { SubscriptionQuotaView } from "@/components/SubscriptionQuotaFooter";
import { useQuotaDisplay } from "@/components/quota/useQuotaDisplay";
import { providerPluginsApi } from "@/lib/api/providerPlugins";
import { settingsApi } from "@/lib/api/settings";
import { toast } from "@/lib/toast";

interface PluginQuotaAction {
  id: string;
  label: string;
  confirm?: string;
}

export const providerPluginQuotaKey = (
  appId: AppId,
  providerId: string,
  pluginId: string,
) => ["providerPlugin", "quota", appId, pluginId, providerId] as const;

interface ProviderPluginQuotaFooterProps {
  provider: Provider;
  appId: AppId;
  inline?: boolean;
  isCurrent?: boolean;
  autoQueryInterval?: number;
}

function standardQuota(value: unknown): SubscriptionQuota | undefined {
  if (!value || typeof value !== "object") return undefined;
  const quota = value as Partial<SubscriptionQuota>;
  if (
    typeof quota.success !== "boolean" ||
    ![
      "valid",
      "expired",
      "refresh_pending",
      "not_found",
      "parse_error",
    ].includes(quota.credentialStatus ?? "") ||
    !Array.isArray(quota.tiers) ||
    quota.tiers.some(
      (tier) =>
        !tier ||
        typeof tier.name !== "string" ||
        typeof tier.utilization !== "number" ||
        !Number.isFinite(tier.utilization),
    )
  ) {
    return undefined;
  }
  return quota as SubscriptionQuota;
}

/** Plugin accounts share the normal card quota view and manual-query policy.
 * Only the active card can poll. A successful query updates the saved-card
 * cache directly, so refreshing that cache never starts another quota call. */
export default function ProviderPluginQuotaFooter({
  provider,
  appId,
  inline = false,
  isCurrent = false,
  autoQueryInterval = 0,
}: ProviderPluginQuotaFooterProps) {
  const display = useQuotaDisplay();
  const [actionBusy, setActionBusy] = useState(false);
  const policy = useQuotaPolicy();
  const queryClient = useQueryClient();
  const pluginId = provider.meta?.gatewayPluginId?.trim() ?? "";
  const snapshot = standardQuota(provider.settingsConfig?.pluginQuota);
  const automatic =
    Boolean(pluginId) &&
    policy.autoAllowed &&
    isCurrent &&
    autoQueryInterval > 0;
  const interval = Math.max(autoQueryInterval, 1) * 60_000;
  const query = useQuery({
    queryKey: providerPluginQuotaKey(appId, provider.id, pluginId),
    enabled: automatic,
    initialData: snapshot,
    initialDataUpdatedAt: snapshot?.queriedAt ?? 0,
    staleTime: interval,
    refetchInterval: automatic ? interval : false,
    refetchIntervalInBackground: automatic,
    refetchOnWindowFocus: automatic,
    refetchOnReconnect: automatic,
    retry: false,
    queryFn: async () => {
      const result = await invoke<unknown>("refresh_provider_plugin_quota", {
        app: appId,
        providerId: provider.id,
        pluginId,
      });
      const quota = standardQuota(result);
      if (!quota) {
        throw new Error("Provider plugin returned an invalid quota result");
      }
      queryClient.setQueryData<ProvidersQueryData>(
        ["providers", appId],
        (current) => {
          const saved = current?.providers[provider.id];
          if (!current || !saved || saved.meta?.gatewayPluginId !== pluginId) {
            return current;
          }
          return {
            ...current,
            providers: {
              ...current.providers,
              [provider.id]: {
                ...saved,
                settingsConfig: {
                  ...saved.settingsConfig,
                  pluginQuota: quota,
                },
              },
            },
          };
        },
      );
      return quota;
    },
  });
  const scope = JSON.stringify([appId, pluginId, provider.id]);
  const previous = useRef<{
    scope: string;
    lastGood: LastGoodSnapshot<SubscriptionQuota> | null;
  }>({ scope, lastGood: null });
  if (previous.current.scope !== scope) {
    previous.current = { scope, lastGood: null };
  }
  const savedAt = snapshot?.queriedAt ?? 0;
  const liveAt = query.data?.queriedAt ?? query.dataUpdatedAt;
  const useSaved = snapshot !== undefined && savedAt > liveAt;
  const result = resolveDisplayUsage(
    useSaved ? snapshot : query.data,
    useSaved ? savedAt : query.dataUpdatedAt,
    previous.current.lastGood,
    Date.now(),
    { rejected: query.isError },
  );
  previous.current.lastGood = result.lastGood;
  const quota =
    result.data ??
    (query.isError
      ? {
          tool: pluginId,
          credentialStatus: "valid" as const,
          credentialMessage: null,
          success: false,
          tiers: [],
          extraUsage: null,
          error: extractErrorMessage(query.error) || null,
          queriedAt: null,
        }
      : undefined);
  const rawQuota = result.data ?? snapshot;
  const actions = Array.isArray(
    (rawQuota as (SubscriptionQuota & { actions?: unknown[] }) | undefined)
      ?.actions,
  )
    ? ((rawQuota as SubscriptionQuota & { actions: PluginQuotaAction[] })
        .actions ?? [])
    : [];
  const runAction = async (action: PluginQuotaAction) => {
    if (actionBusy || (action.confirm && !window.confirm(action.confirm)))
      return;
    setActionBusy(true);
    try {
      const result = await providerPluginsApi.runAccountAction(
        appId,
        provider.id,
        pluginId,
        action.id,
      );
      if (result.message) toast.success(result.message);
      if (result.url) await settingsApi.openExternal(result.url);
      await query.refetch();
    } catch (error) {
      toast.error(String(error));
    } finally {
      setActionBusy(false);
    }
  };

  return (
    <div className="space-y-2">
      <SubscriptionQuotaView
        quota={quota}
        loading={query.isFetching}
        refetch={query.refetch}
        idle={quota === undefined}
        inline={inline}
        display={display}
      />
      {actions.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {actions.slice(0, 4).map((action) => (
            <button
              key={action.id}
              type="button"
              className="rounded-control border border-border px-2 py-1 text-caption text-fg-2 hover:bg-surface-raised disabled:opacity-50"
              disabled={actionBusy || !provider.id}
              onClick={() => void runAction(action)}
            >
              {action.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
