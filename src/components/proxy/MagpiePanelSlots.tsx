import { useEffect, useState } from "react";
import {
  magpiePackageHtmlApi,
  type MagpiePreparedPagePlugin,
} from "@/lib/api/magpiePackageHtml";
import {
  MagpiePackageViewer,
  type MagpiePageContext,
  type MagpiePanelSlot,
} from "@/components/proxy/MagpiePackageViewer";

interface MagpiePanelSlotsProps {
  slot: MagpiePanelSlot;
  context?: MagpiePageContext;
  className?: string;
}

/** Mounts enabled, approved Magpie panels in a real CC Switch page slot. */
export function MagpiePanelSlots({
  slot,
  context,
  className,
}: MagpiePanelSlotsProps) {
  const [entries, setEntries] = useState<MagpiePreparedPagePlugin[]>([]);

  useEffect(() => {
    let current = true;
    setEntries([]);
    void magpiePackageHtmlApi
      .preparedPagePlugins()
      .then((prepared) => {
        if (!current) return;
        setEntries(
          prepared.filter((entry) =>
            entry.extensions.panels.some((panel) => panel.slot === slot),
          ),
        );
      })
      .catch(() => {
        if (current) setEntries([]);
      });
    return () => {
      current = false;
    };
  }, [slot]);

  if (!entries.length) return null;
  return (
    <div className={className} data-magpie-panel-slot={slot}>
      {entries.map((entry) => (
        <MagpiePackageViewer
          key={`${entry.pluginId}:${slot}`}
          pluginId={entry.pluginId}
          extensions={entry.extensions}
          panelSlot={slot}
          context={context}
        />
      ))}
    </div>
  );
}
