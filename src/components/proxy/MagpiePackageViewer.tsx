import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { MagpiePackageExtensions } from "@/lib/api/providerPlugins";
import {
  magpiePackageHtmlApi,
  type MagpiePluginHtmlDocument,
} from "@/lib/api/magpiePackageHtml";

interface MagpiePackageViewerProps {
  pluginId: string;
  extensions: MagpiePackageExtensions;
  action?: {
    id: string;
    provider: { id: string; name: string };
  };
}

interface ViewItem {
  key: string;
  title: string;
  slot: string;
  relative: string;
}

function escapeAttribute(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

function isolatedDocument(document: MagpiePluginHtmlDocument): string {
  const rawBase = convertFileSrc(document.assetDirectory);
  const baseUrl = rawBase.endsWith("/") ? rawBase : `${rawBase}/`;
  const assetOrigin = new URL(baseUrl).origin;
  const policy = [
    "default-src 'none'",
    `base-uri ${assetOrigin}`,
    `script-src ${assetOrigin} 'unsafe-inline'`,
    `style-src ${assetOrigin} 'unsafe-inline'`,
    `img-src ${assetOrigin} data: blob:`,
    `font-src ${assetOrigin} data:`,
    `media-src ${assetOrigin} data: blob:`,
    "connect-src 'none'",
    "form-action 'none'",
    "frame-src 'none'",
    "object-src 'none'",
    "worker-src 'none'",
  ].join("; ");
  const bridge = `<script>(()=>{const queued=[];let listener=null;const api={context:{},service:"",visible:true,theme:{dark:false,lang:"en",tokens:{},wall:false},ready:Promise.resolve({dark:false,lang:"en",tokens:{},wall:false}),onAction(fn){if(typeof fn!=="function")return;listener=fn;for(const data of queued.splice(0)){try{Promise.resolve(fn(data)).catch(()=>{})}catch{}}},onTheme(){},onVisibility(){},busy(){},options:{get:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},set:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")}},read:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},open:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},copy:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},openPlugin:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},image:{copy:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")},save:async()=>{throw new Error("Magpie page APIs are unavailable in this preview")}}};Object.defineProperty(window,"magpie",{value:api,configurable:false,writable:false});addEventListener("message",event=>{if(event.source!==parent||event.data?.magpie!==1||event.data?.event!=="action")return;const data=event.data.data;if(listener){try{Promise.resolve(listener(data)).catch(()=>{})}catch{}}else queued.push(data)})})();</script>`;
  const guard = `<meta http-equiv="Content-Security-Policy" content="${escapeAttribute(policy)}"><base href="${escapeAttribute(baseUrl)}">${bridge}`;
  const headOpen = /<head\b[^>]*>/i.exec(document.html);
  if (headOpen && headOpen.index !== undefined) {
    const insertion = headOpen.index + headOpen[0].length;
    return `${document.html.slice(0, insertion)}${guard}${document.html.slice(insertion)}`;
  }
  return `<!doctype html><html><head>${guard}</head><body>${document.html}</body></html>`;
}

function PackageFrame({
  pluginId,
  item,
  action,
}: {
  pluginId: string;
  item: ViewItem;
  action?: { id: string; provider: { id: string; name: string } };
}) {
  const { t } = useTranslation();
  const [document, setDocument] = useState<MagpiePluginHtmlDocument | null>(
    null,
  );
  const [error, setError] = useState("");

  useEffect(() => {
    let current = true;
    setDocument(null);
    setError("");
    void magpiePackageHtmlApi
      .load(pluginId, item.relative)
      .then((loaded) => {
        if (current) setDocument(loaded);
      })
      .catch((reason: unknown) => {
        if (current) setError(String(reason));
      });
    return () => {
      current = false;
    };
  }, [pluginId, item.relative]);

  if (error) {
    return <p className="p-3 text-xs text-danger">{error}</p>;
  }
  if (!document) {
    return (
      <p className="p-3 text-xs text-fg-2">
        {t("proxy.magpieAgent.pageLoading")}
      </p>
    );
  }
  return (
    <iframe
      className="h-[min(72vh,720px)] min-h-[320px] w-full bg-white"
      title={item.title}
      srcDoc={isolatedDocument(document)}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      onLoad={(event) => {
        if (!action) return;
        // The sandbox intentionally gives the page an opaque origin. Send
        // only the Magpie action id and Provider identity, never credentials.
        event.currentTarget.contentWindow?.postMessage(
          {
            magpie: 1,
            event: "action",
            data: { id: action.id, provider: action.provider },
          },
          "*",
        );
      }}
    />
  );
}

/**
 * Displays declared page and panel files in sandboxed iframes. The iframe can
 * run package JavaScript, but cannot share the Tauri origin, submit forms,
 * open popups, navigate its top-level window, or send network requests.
 */
export function MagpiePackageViewer({
  pluginId,
  extensions,
  action,
}: MagpiePackageViewerProps) {
  const { t } = useTranslation();
  const items: ViewItem[] = [
    ...(extensions.page
      ? [
          {
            key: "page",
            title: extensions.page.title || t("proxy.magpieAgent.pluginPage"),
            slot: "page",
            relative: extensions.page.file.relative,
          },
        ]
      : []),
    ...extensions.panels.map((panel, index) => ({
      key: `panel-${index}-${panel.slot}`,
      title:
        panel.title || t("proxy.magpieAgent.panelTitle", { slot: panel.slot }),
      slot: panel.slot,
      relative: panel.file.relative,
    })),
  ];
  const [selectedKey, setSelectedKey] = useState(
    action ? "page" : (items[0]?.key ?? ""),
  );
  useEffect(() => {
    setSelectedKey(
      action && items.some((item) => item.key === "page")
        ? "page"
        : (items[0]?.key ?? ""),
    );
  }, [pluginId, action?.id, items.map((item) => item.key).join("|")]);
  if (!items.length) return null;
  const selected = items.find((item) => item.key === selectedKey) ?? items[0];

  return (
    <section className="space-y-2 rounded-panel border border-border p-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-xs font-medium">
          {t("proxy.magpieAgent.pagePreview")}
        </span>
        <select
          className="h-8 min-w-0 flex-1 rounded-control border border-border bg-surface px-2 text-xs text-fg-1"
          aria-label={t("proxy.magpieAgent.pageOrPanel")}
          value={selected.key}
          onChange={(event) => setSelectedKey(event.target.value)}
        >
          {items.map((item) => (
            <option key={item.key} value={item.key}>
              {item.title} · {item.slot}
            </option>
          ))}
        </select>
      </div>
      <PackageFrame
        key={`${pluginId}:${selected.key}:${action?.id ?? ""}`}
        pluginId={pluginId}
        item={selected}
        action={action}
      />
      <p className="text-[11px] text-fg-3">
        {t("proxy.magpieAgent.previewLimit")}
      </p>
    </section>
  );
}
