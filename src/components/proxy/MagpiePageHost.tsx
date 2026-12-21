import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { MagpiePackageViewer } from "@/components/proxy/MagpiePackageViewer";
import type { MagpiePreparedPagePlugin } from "@/lib/api/magpiePackageHtml";
import { magpiePageTitle } from "@/lib/navigation";

export const MAGPIE_PAGE_IDLE_MS = 10 * 60 * 1000;

interface MagpiePageHostProps {
  plugins: MagpiePreparedPagePlugin[];
  activePluginId: string | null;
  onOpenPlugin?: (packageName: string) => boolean | void;
}

/** Keeps visited Page iframes hidden while they are idle, as Magpie does. */
export function MagpiePageHost({
  plugins,
  activePluginId,
  onOpenPlugin,
}: MagpiePageHostProps) {
  const { i18n } = useTranslation();
  const pages = plugins.filter((plugin) => plugin.extensions.page);
  const pageById = new Map(pages.map((plugin) => [plugin.pluginId, plugin]));
  const validActiveId =
    activePluginId && pageById.has(activePluginId) ? activePluginId : null;
  const lifecycleKey = pages
    .map((plugin) =>
      [
        plugin.pluginId,
        plugin.contentSha256,
        JSON.stringify(plugin.extensions.page),
      ].join(":"),
    )
    .join("|");

  const [mountedIds, setMountedIds] = useState<string[]>([]);
  const mountedRef = useRef(new Set<string>());
  const activeRef = useRef<string | null>(null);
  const pagesRef = useRef(pageById);
  const busyRef = useRef(new Set<string>());
  const timersRef = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const signaturesRef = useRef(new Map<string, string>());
  const pluginOpenTimesRef = useRef(new Map<string, number>());
  pagesRef.current = pageById;

  const clearTimer = (pluginId: string) => {
    const timer = timersRef.current.get(pluginId);
    if (timer !== undefined) clearTimeout(timer);
    timersRef.current.delete(pluginId);
  };

  const removeMounted = (pluginId: string) => {
    if (!mountedRef.current.delete(pluginId)) return;
    setMountedIds([...mountedRef.current]);
  };

  const scheduleIdleRelease = (pluginId: string) => {
    clearTimer(pluginId);
    const page = pagesRef.current.get(pluginId)?.extensions.page;
    if (!page || page.keepAlive || busyRef.current.has(pluginId)) return;
    const timer = setTimeout(() => {
      timersRef.current.delete(pluginId);
      if (activeRef.current !== pluginId && !busyRef.current.has(pluginId)) {
        removeMounted(pluginId);
      }
    }, MAGPIE_PAGE_IDLE_MS);
    timersRef.current.set(pluginId, timer);
  };

  useEffect(() => {
    const validIds = new Set(pageById.keys());
    const nextSignatures = new Map(
      pages.map((plugin) => [
        plugin.pluginId,
        `${plugin.contentSha256}:${JSON.stringify(plugin.extensions.page)}`,
      ]),
    );
    for (const [pluginId] of timersRef.current) {
      if (!validIds.has(pluginId)) clearTimer(pluginId);
    }
    for (const pluginId of [...mountedRef.current]) {
      if (
        !validIds.has(pluginId) ||
        (signaturesRef.current.has(pluginId) &&
          signaturesRef.current.get(pluginId) !== nextSignatures.get(pluginId))
      ) {
        removeMounted(pluginId);
      }
    }
    for (const pluginId of [...busyRef.current]) {
      if (!validIds.has(pluginId)) busyRef.current.delete(pluginId);
    }
    if (activeRef.current && !validIds.has(activeRef.current)) {
      activeRef.current = null;
    }
    if (validActiveId && !mountedRef.current.has(validActiveId)) {
      mountedRef.current.add(validActiveId);
      setMountedIds([...mountedRef.current]);
    }
    signaturesRef.current = nextSignatures;
  }, [lifecycleKey]);

  useEffect(() => {
    const previousId = activeRef.current;
    if (previousId !== validActiveId) {
      if (previousId) scheduleIdleRelease(previousId);
      activeRef.current = validActiveId;
    }
    if (validActiveId) {
      clearTimer(validActiveId);
      if (!mountedRef.current.has(validActiveId)) {
        mountedRef.current.add(validActiveId);
        setMountedIds([...mountedRef.current]);
      }
    }
  }, [validActiveId, lifecycleKey]);

  useEffect(
    () => () => {
      for (const timer of timersRef.current.values()) clearTimeout(timer);
      timersRef.current.clear();
    },
    [],
  );

  const reportBusy = (pluginId: string, busy: boolean) => {
    if (busy) {
      busyRef.current.add(pluginId);
      clearTimer(pluginId);
      return;
    }
    busyRef.current.delete(pluginId);
    if (activeRef.current !== pluginId) scheduleIdleRelease(pluginId);
  };

  const openPluginDetails = (sourcePluginId: string, packageName: string) => {
    const now = Date.now();
    const last = pluginOpenTimesRef.current.get(sourcePluginId);
    if (
      (last !== undefined && now - last < 1500) ||
      activeRef.current !== sourcePluginId
    ) {
      return false;
    }
    pluginOpenTimesRef.current.set(sourcePluginId, now);
    return onOpenPlugin?.(packageName) ?? true;
  };

  return (
    <div
      className={
        validActiveId
          ? "flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
          : "hidden"
      }
      aria-hidden={!validActiveId}
    >
      {pages
        .filter((plugin) => mountedIds.includes(plugin.pluginId))
        .map((plugin) => (
          <MagpiePackageViewer
            key={`${plugin.pluginId}:${plugin.contentSha256}:${JSON.stringify(plugin.extensions.page)}`}
            pluginId={plugin.pluginId}
            extensions={plugin.extensions}
            pageTitle={
              plugin.extensions.page
                ? magpiePageTitle(plugin.extensions.page, i18n.language)
                : undefined
            }
            pageMode
            visible={plugin.pluginId === validActiveId}
            onBusyChange={(busy) => reportBusy(plugin.pluginId, busy)}
            onOpenPlugin={(packageName) =>
              openPluginDetails(plugin.pluginId, packageName)
            }
          />
        ))}
    </div>
  );
}
