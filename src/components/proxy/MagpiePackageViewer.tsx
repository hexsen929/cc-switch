import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { settingsApi } from "@/lib/api/settings";
import { copyText } from "@/lib/clipboard";
import type { MagpiePackageExtensions } from "@/lib/api/providerPlugins";
import {
  magpiePackageHtmlApi,
  type MagpieActionContext,
  type MagpiePluginHtmlDocument,
} from "@/lib/api/magpiePackageHtml";

interface MagpiePackageViewerProps {
  pluginId: string;
  extensions: MagpiePackageExtensions;
  action?: MagpieActionContext;
  onActionResult?: (success: boolean) => void;
  panelSlot?: MagpiePanelSlot;
  context?: MagpiePageContext;
  pageMode?: boolean;
  visible?: boolean;
  onBusyChange?: (busy: boolean) => void;
  pageTitle?: string;
  onOpenPlugin?: (packageName: string) => boolean | void;
}

export type MagpiePanelSlot = "agents" | "usage" | "settings" | "provider";

export interface MagpiePageContext {
  provider?: { id: string; name: string };
  agent?: { id: string; name: string };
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

function isolatedDocument(
  document: MagpiePluginHtmlDocument,
  context?: MagpiePageContext,
): string {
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
  const hostContext = JSON.stringify(context ?? {}).replace(/</g, "\\u003c");
  const bridge = `<script>(()=>{
    const queued=[];
    let listener=null;
    const themed=[];
    const visibility=[];
    let next=0;
    const hostContext=${hostContext};
    const unavailable=async()=>{throw new Error("Magpie page APIs are unavailable in this preview")};
    const finish=(requestId,success)=>parent.postMessage({magpie:1,event:"actionResult",requestId,success},"*");
    const invoke=(fn,data,requestId)=>{
      try{Promise.resolve(fn(data)).then(()=>finish(requestId,true),()=>finish(requestId,false))}
      catch{finish(requestId,false)}
    };
    const call=(method,params,userActivated=false)=>new Promise((resolve,reject)=>{
      const id=String(++next);
      const activation=userActivated===true&&navigator.userActivation?.isActive===true;
      const send=()=>parent.postMessage({magpie:1,event:"request",id,method,params,userActivated:activation},"*");
      const handler=(event)=>{
        if(event.source!==parent||event.data?.magpie!==1||event.data?.event!=="response"||event.data?.id!==id)return;
        removeEventListener("message",handler);
        clearInterval(retry);
        clearTimeout(deadline);
        if(event.data.error)reject(new Error(String(event.data.error)));else resolve(event.data.result);
      };
      addEventListener("message",handler);
      // The child can emit hello before the parent iframe load event installs
      // its listener. Retry the same id so that startup cannot hang on a lost
      // first postMessage. Replies clear both timers before settling.
      const retry=setInterval(send,250);
      const deadline=setTimeout(()=>{
        removeEventListener("message",handler);
        clearInterval(retry);
        reject(new Error("Magpie page host did not answer"));
      },30_000);
      send();
    });
    const api={
      context:{},service:"",visible:true,
      theme:{dark:false,lang:"en",tokens:{},wall:false},
      ready:null,
      onAction(fn){
        if(typeof fn!=="function")return;
        listener=fn;
        for(const item of queued.splice(0))invoke(fn,item.data,item.requestId);
      },
      onTheme(fn){if(typeof fn==="function")themed.push(fn)},
      onVisibility(fn){if(typeof fn==="function")visibility.push(fn)},
      busy(on){parent.postMessage({magpie:1,method:"busy",params:{busy:!!on}},"*")},
      options:{get:()=>call("options.get"),set:(options)=>call("options.set",{options})},
      read:(name,params)=>call("read",{name,params}),open:(url)=>call("url.open",{url},true),copy:(text)=>call("text.copy",{text},true),
      openPlugin:(name)=>{
        if(!api.visible)return Promise.reject(new Error("Magpie plugins can only be opened while the page is visible"));
        return call("plugin.open",{name});
      },
      image:{
        copy:async(png)=>call("image.copy",{png:await pngDataUrl(png)}),
        save:async(png,name)=>call("image.save",{png:await pngDataUrl(png),name})
      }
    };
    function pngDataUrl(blob){
      if(!(blob instanceof Blob)||blob.type.toLowerCase()!=="image/png")return Promise.reject(new Error("Magpie image API expects a PNG Blob"));
      return new Promise((resolve,reject)=>{
        const reader=new FileReader();
        reader.onload=()=>typeof reader.result==="string"?resolve(reader.result):reject(new Error("Could not encode the PNG image"));
        reader.onerror=()=>reject(new Error("Could not read the PNG image"));
        reader.readAsDataURL(blob);
      });
    }
    function encodeBase64(bytes){let binary="";for(let i=0;i<bytes.length;i+=8192)binary+=String.fromCharCode(...bytes.subarray(i,i+8192));return btoa(binary)}
    function decodeBase64(value){const binary=atob(value||"");const bytes=new Uint8Array(binary.length);for(let i=0;i<binary.length;i++)bytes[i]=binary.charCodeAt(i);return bytes}
    window.fetch=async(input,init)=>{
      if(!api.service)throw new Error("Magpie page service is unavailable");
      const service=new URL(api.service);
      const raw=input instanceof Request?input.url:String(input);
      const url=new URL(raw,service);
      const servicePath=service.pathname.endsWith("/")?service.pathname:service.pathname+"/";
      if(url.origin!==service.origin||!(url.pathname===service.pathname||url.pathname.startsWith(servicePath)))throw new Error("Magpie page fetch is limited to its declared local service");
      const request=input instanceof Request?new Request(input,init):new Request(url.href,init);
      const requestBody=request.method==="GET"||request.method==="HEAD"?new Uint8Array():new Uint8Array(await request.clone().arrayBuffer());
      const response=await call("service.fetch",{url:url.href,method:request.method,headers:Object.fromEntries(request.headers.entries()),body:encodeBase64(requestBody)});
      if(!response||typeof response.status!=="number"||typeof response.body!=="string")throw new Error("Magpie page service returned an invalid response");
      const responseBody=decodeBase64(response.body);
      return new Response(responseBody.length?responseBody:null,{status:response.status,headers:response.headers||{}});
    };
    Object.defineProperty(window,"magpie",{value:api,configurable:false,writable:false});
    addEventListener("message",event=>{
      if(event.source!==parent||event.data?.magpie!==1)return;
      if(event.data.event==="theme"){
        api.theme=event.data.data||api.theme;for(const fn of themed){try{fn(api.theme)}catch{}};return;
      }
      if(event.data.event==="visibility"){
        api.visible=event.data.data?.visible!==false;for(const fn of visibility){try{fn(api.visible)}catch{}};return;
      }
      if(event.data.method==="size")return;
      if(event.data.event!=="action"||typeof event.data?.requestId!=="string")return;
      const item={data:event.data.data,requestId:event.data.requestId};
      if(listener)invoke(listener,item.data,item.requestId);else queued.push(item);
    });
    api.ready=call("hello").then((ready)=>{
      if(!ready||typeof ready!=="object")throw new Error("Magpie page host returned an invalid ready response");
      api.context=ready.context||{};api.service=ready.service||"";api.visible=ready.visible!==false;
      api.theme=ready.theme||api.theme;
      if(api.theme?.dark) document.documentElement.dataset.theme="dark";
      return api.theme;
    });
    const startMeasure=()=>{
      if(typeof ResizeObserver!=="function")return;
      new ResizeObserver(()=>parent.postMessage({magpie:1,method:"size",params:{height:Math.ceil(document.documentElement.getBoundingClientRect().height)}},"*")).observe(document.documentElement);
    };
    if(document.readyState==="loading")addEventListener("DOMContentLoaded",startMeasure,{once:true});else startMeasure();
    const reportSize=()=>parent.postMessage({magpie:1,method:"size",params:{height:Math.ceil(document.documentElement.getBoundingClientRect().height)}},"*");
    const observeSize=()=>{if(typeof ResizeObserver!=="function")return;new ResizeObserver(reportSize).observe(document.documentElement);reportSize()};
    if(document.readyState==="loading")addEventListener("DOMContentLoaded",observeSize,{once:true});else observeSize();
    addEventListener("message",event=>{
      if(event.source===parent&&event.data?.magpie===1&&event.data?.event==="measure")reportSize();
    });
  })();</script>`;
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
  context,
  onActionResult,
  panelSlot,
  pageMode,
  visible = true,
  onBusyChange,
  onOpenPlugin,
}: {
  pluginId: string;
  item: ViewItem;
  action?: MagpieActionContext;
  context?: MagpiePageContext;
  onActionResult?: (success: boolean) => void;
  panelSlot?: MagpiePanelSlot;
  pageMode?: boolean;
  visible?: boolean;
  onBusyChange?: (busy: boolean) => void;
  onOpenPlugin?: (packageName: string) => boolean | void;
}) {
  const { t } = useTranslation();
  const [document, setDocument] = useState<MagpiePluginHtmlDocument | null>(
    null,
  );
  const [error, setError] = useState("");
  const [panelHeight, setPanelHeight] = useState(180);
  const frameRef = useRef<HTMLIFrameElement | null>(null);
  const requestId = useId();
  const pendingResultListener = useRef<((event: MessageEvent) => void) | null>(
    null,
  );
  const pendingRequestListener = useRef<((event: MessageEvent) => void) | null>(
    null,
  );
  const pendingBridgeRequests = useRef(new Set<string>());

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

  useEffect(
    () => () => {
      if (pendingResultListener.current) {
        window.removeEventListener("message", pendingResultListener.current);
        pendingResultListener.current = null;
      }
      if (pendingRequestListener.current) {
        window.removeEventListener("message", pendingRequestListener.current);
        pendingRequestListener.current = null;
      }
    },
    [],
  );

  useEffect(() => {
    const frame = frameRef.current;
    const target = frame?.contentWindow;
    if (!document || !target) return;
    const readTheme = () => ({
      dark:
        globalThis.document.documentElement.classList.contains("dark") ||
        globalThis.document.documentElement.dataset.theme === "dark",
      lang: globalThis.document.documentElement.lang || "en",
      tokens: (() => {
        const computed = getComputedStyle(globalThis.document.documentElement);
        const variables = {
          bg: "--bg-app",
          card: "--bg-card",
          line: "--border-strong",
          fg: "--text-1",
          muted: "--text-2",
          accent: "--action-text",
          "accent-soft": "--action-soft",
        };
        return Object.fromEntries(
          Object.entries(variables)
            .map(([name, cssName]) => [
              name,
              computed.getPropertyValue(cssName).trim(),
            ])
            .filter(([, value]) => !!value),
        );
      })(),
      wall: false,
    });
    const reportTheme = () => {
      target.postMessage({ magpie: 1, event: "theme", data: readTheme() }, "*");
    };
    const themeObserver = new MutationObserver(reportTheme);
    themeObserver.observe(globalThis.document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "style", "lang", "data-theme"],
    });
    const reportVisible = (visible: boolean) => {
      target.postMessage(
        { magpie: 1, event: "visibility", data: { visible } },
        "*",
      );
    };
    let intersects = true;
    const reportCombinedVisibility = () => {
      reportVisible(
        globalThis.document.visibilityState !== "hidden" && intersects,
      );
    };
    const intersection =
      typeof IntersectionObserver === "function"
        ? new IntersectionObserver((entries) => {
            intersects = entries.some((entry) => entry.isIntersecting);
            reportCombinedVisibility();
          })
        : null;
    if (intersection && frame) intersection.observe(frame);
    globalThis.document.addEventListener(
      "visibilitychange",
      reportCombinedVisibility,
    );
    reportTheme();
    reportCombinedVisibility();
    return () => {
      themeObserver.disconnect();
      intersection?.disconnect();
      globalThis.document.removeEventListener(
        "visibilitychange",
        reportCombinedVisibility,
      );
    };
  }, [document, pluginId, item.relative]);

  useEffect(() => {
    const target = frameRef.current?.contentWindow;
    if (!document || !target || !pageMode) return;
    target.postMessage(
      { magpie: 1, event: "visibility", data: { visible } },
      "*",
    );
  }, [document, pageMode, visible]);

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
      ref={frameRef}
      className={
        panelSlot
          ? "w-full bg-transparent"
          : pageMode
            ? "h-full min-h-0 w-full bg-transparent"
            : "h-[min(72vh,720px)] min-h-[320px] w-full bg-white"
      }
      style={
        panelSlot
          ? { height: panelHeight }
          : pageMode
            ? { width: "100%", height: "100%" }
            : undefined
      }
      title={item.title}
      srcDoc={isolatedDocument(document, context)}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      onLoad={(event) => {
        const frame = event.currentTarget;
        if (pendingRequestListener.current) {
          window.removeEventListener("message", pendingRequestListener.current);
          pendingRequestListener.current = null;
        }
        const receiveRequest = async (message: MessageEvent<unknown>) => {
          if (
            message.source !== frame.contentWindow ||
            !message.data ||
            typeof message.data !== "object"
          )
            return;
          const envelope = message.data as {
            magpie?: unknown;
            method?: unknown;
            params?: unknown;
            userActivated?: unknown;
          };
          if (
            envelope.magpie === 1 &&
            envelope.method === "busy" &&
            pageMode &&
            envelope.params &&
            typeof envelope.params === "object" &&
            typeof (envelope.params as { busy?: unknown }).busy === "boolean"
          ) {
            onBusyChange?.((envelope.params as { busy: boolean }).busy);
            return;
          }
          if (
            envelope.magpie === 1 &&
            envelope.method === "size" &&
            envelope.params &&
            typeof envelope.params === "object" &&
            typeof (envelope.params as { height?: unknown }).height === "number"
          ) {
            setPanelHeight(
              Math.min(
                1200,
                Math.max(
                  120,
                  Math.ceil((envelope.params as { height: number }).height),
                ),
              ),
            );
            return;
          }
          const request = message.data as {
            magpie?: unknown;
            event?: unknown;
            id?: unknown;
            method?: unknown;
            params?: unknown;
            userActivated?: unknown;
          };
          if (
            request.magpie !== 1 ||
            request.event !== "request" ||
            typeof request.id !== "string" ||
            typeof request.method !== "string"
          )
            return;
          if (request.method === "url.open" || request.method === "text.copy") {
            if (
              request.userActivated !== true ||
              globalThis.navigator.userActivation?.isActive !== true ||
              !globalThis.document.hasFocus() ||
              globalThis.document.visibilityState === "hidden" ||
              globalThis.document.activeElement !== frame ||
              (pageMode && !visible)
            ) {
              frame.contentWindow?.postMessage(
                {
                  magpie: 1,
                  event: "response",
                  id: request.id,
                  error:
                    "Magpie page APIs require a visible page and a user action",
                },
                "*",
              );
              return;
            }
            const params =
              request.params && typeof request.params === "object"
                ? (request.params as Record<string, unknown>)
                : {};
            let safeUrl: string | null = null;
            if (
              request.method === "url.open" &&
              typeof params.url === "string"
            ) {
              try {
                const url = new URL(params.url);
                if (
                  url.href.length <= 4096 &&
                  (url.protocol === "http:" || url.protocol === "https:") &&
                  !url.username &&
                  !url.password
                ) {
                  safeUrl = url.href;
                }
              } catch {
                safeUrl = null;
              }
            }
            const operation =
              request.method === "url.open"
                ? safeUrl
                  ? settingsApi.openExternal(safeUrl)
                  : Promise.reject(new Error("Magpie page URL is invalid"))
                : typeof params.text === "string" &&
                    params.text.length <= 1_000_000
                  ? copyText(params.text)
                  : Promise.reject(new Error("Magpie page text is invalid"));
            void operation
              .then((result) => {
                frame.contentWindow?.postMessage(
                  {
                    magpie: 1,
                    event: "response",
                    id: request.id,
                    result: result ?? { ok: true },
                  },
                  "*",
                );
              })
              .catch((reason: unknown) => {
                frame.contentWindow?.postMessage(
                  {
                    magpie: 1,
                    event: "response",
                    id: request.id,
                    error: String(reason),
                  },
                  "*",
                );
              });
            return;
          }
          if (request.method === "plugin.open") {
            const name =
              request.params && typeof request.params === "object"
                ? (request.params as Record<string, unknown>).name
                : undefined;
            if (
              !pageMode ||
              !visible ||
              globalThis.document.visibilityState === "hidden" ||
              !globalThis.document.hasFocus() ||
              globalThis.document.activeElement !== frame ||
              typeof name !== "string" ||
              name.length > 214 ||
              !/^(?:@[a-z0-9][a-z0-9._~-]*\/)?[a-z0-9][a-z0-9._~-]*$/.test(name)
            ) {
              frame.contentWindow?.postMessage(
                {
                  magpie: 1,
                  event: "response",
                  id: request.id,
                  error:
                    "Magpie plugin details are unavailable for this request",
                },
                "*",
              );
              return;
            }
            if (onOpenPlugin?.(name) === false) {
              frame.contentWindow?.postMessage(
                {
                  magpie: 1,
                  event: "response",
                  id: request.id,
                  error: "Magpie plugin details could not be opened",
                },
                "*",
              );
              return;
            }
            frame.contentWindow?.postMessage(
              {
                magpie: 1,
                event: "response",
                id: request.id,
                result: { opened: true },
              },
              "*",
            );
            return;
          }
          if (pendingBridgeRequests.current.has(request.id)) return;
          pendingBridgeRequests.current.add(request.id);
          const post = (result?: unknown, error?: unknown) => {
            pendingBridgeRequests.current.delete(request.id as string);
            frame.contentWindow?.postMessage(
              {
                magpie: 1,
                event: "response",
                id: request.id,
                ...(error ? { error: String(error) } : { result }),
              },
              "*",
            );
          };
          if (request.method === "hello") {
            const readyContext = action
              ? "provider" in action
                ? { provider: action.provider }
                : { agent: action.agent }
              : context;
            try {
              const hello = await magpiePackageHtmlApi.call(
                pluginId,
                "hello",
                {},
              );
              post({
                context: readyContext ?? {},
                service:
                  hello && typeof hello === "object" && "service" in hello
                    ? String(hello.service ?? "")
                    : "",
                visible: true,
                theme: {
                  dark: globalThis.document.documentElement.classList.contains(
                    "dark",
                  ),
                  lang: globalThis.document.documentElement.lang || "en",
                  tokens: {},
                  wall: false,
                },
              });
            } catch (reason) {
              post(undefined, reason);
            }
            return;
          }
          const params =
            request.params && typeof request.params === "object"
              ? (request.params as Record<string, unknown>)
              : {};
          void magpiePackageHtmlApi
            .call(pluginId, request.method, params)
            .then((result) => post(result))
            .catch((reason: unknown) => post(undefined, reason));
        };
        window.addEventListener("message", receiveRequest);
        pendingRequestListener.current = receiveRequest;
        frame.contentWindow?.postMessage({ magpie: 1, event: "measure" }, "*");
        if (!action) return;
        const receiveResult = (message: MessageEvent<unknown>) => {
          if (
            message.source !== frame.contentWindow ||
            !message.data ||
            typeof message.data !== "object"
          ) {
            return;
          }
          const result = message.data as {
            magpie?: unknown;
            event?: unknown;
            requestId?: unknown;
            success?: unknown;
          };
          if (
            result.magpie !== 1 ||
            result.event !== "actionResult" ||
            result.requestId !== requestId ||
            typeof result.success !== "boolean"
          ) {
            return;
          }
          window.removeEventListener("message", receiveResult);
          pendingResultListener.current = null;
          onActionResult?.(result.success);
        };
        pendingResultListener.current = receiveResult;
        window.addEventListener("message", receiveResult);
        // The sandbox intentionally gives the page an opaque origin. Send
        // only the action id and target identity, never credentials or config.
        frame.contentWindow?.postMessage(
          { magpie: 1, event: "action", requestId, data: action },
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
 * Menu actions receive a bounded context and report only success or failure.
 */
export function MagpiePackageViewer({
  pluginId,
  extensions,
  action,
  onActionResult,
  panelSlot,
  context,
  pageMode = false,
  visible = true,
  onBusyChange,
  pageTitle,
  onOpenPlugin,
}: MagpiePackageViewerProps) {
  const { t } = useTranslation();
  const items: ViewItem[] = [
    ...(!panelSlot && extensions.page
      ? [
          {
            key: "page",
            title:
              pageTitle ||
              extensions.page.title ||
              t("proxy.magpieAgent.pluginPage"),
            slot: "page",
            relative: extensions.page.file.relative,
          },
        ]
      : []),
    ...extensions.panels
      .filter((panel) => !pageMode && (!panelSlot || panel.slot === panelSlot))
      .map((panel, index) => ({
        key: `panel-${index}-${panel.slot}`,
        title:
          panel.title ||
          t("proxy.magpieAgent.panelTitle", { slot: panel.slot }),
        slot: panel.slot,
        relative: panel.file.relative,
      })),
  ];
  const [selectedKey, setSelectedKey] = useState(
    panelSlot ? (items[0]?.key ?? "") : action ? "page" : (items[0]?.key ?? ""),
  );
  useEffect(() => {
    setSelectedKey(
      panelSlot
        ? (items[0]?.key ?? "")
        : action && items.some((item) => item.key === "page")
          ? "page"
          : (items[0]?.key ?? ""),
    );
  }, [
    pluginId,
    action?.id,
    panelSlot,
    items.map((item) => item.key).join("|"),
  ]);
  if (!items.length) return null;
  const selected = items.find((item) => item.key === selectedKey) ?? items[0];

  if (pageMode) {
    const page = items.find((item) => item.key === "page");
    if (!page) return null;
    return (
      <section
        className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
        style={visible ? undefined : { display: "none" }}
        aria-hidden={!visible}
      >
        <PackageFrame
          key={`${pluginId}:${page.key}:route`}
          pluginId={pluginId}
          item={page}
          context={context}
          pageMode
          visible={visible}
          onBusyChange={onBusyChange}
          onOpenPlugin={onOpenPlugin}
        />
      </section>
    );
  }

  if (panelSlot) {
    return (
      <section className="min-w-0 overflow-hidden rounded-panel border border-border bg-surface">
        <PackageFrame
          key={`${pluginId}:${selected.key}:slot:${panelSlot}`}
          pluginId={pluginId}
          item={selected}
          action={action}
          context={context}
          onActionResult={onActionResult}
          panelSlot={panelSlot}
        />
      </section>
    );
  }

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
        context={context}
        onActionResult={onActionResult}
        panelSlot={panelSlot}
      />
      <p className="text-[11px] text-fg-3">
        {t("proxy.magpieAgent.previewLimit")}
      </p>
    </section>
  );
}
