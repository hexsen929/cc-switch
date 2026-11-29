import React from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { queryClient } from "./lib/query/queryClient";
import { IntentRoutingPanel } from "./components/proxy/IntentRoutingPanel";
import i18n, { i18nReady } from "./i18n";
import "./index.css";

const params = new URLSearchParams(location.search);
const width = Number(params.get("width") ?? "600");
document.documentElement.classList.toggle("dark", params.has("dark"));
document.documentElement.dataset.density = params.has("comfortable") ? "comfortable" : "compact";
const providers = Object.fromEntries([
  ["a", "https://4router.net/v1", "claude-opus-4-6"],
  ["b", "备用供应商 · 工作区网关 · 香港地区 · 兼容 Anthropic Messages", "claude-sonnet-4-6"],
].map(([id, name, model])=>[id, {id,name,settingsConfig:{env:{ANTHROPIC_MODEL:model,ANTHROPIC_AUTH_TOKEN:"fixture",ANTHROPIC_BASE_URL:"https://fixture.invalid/v1"}}}]));
const config = {
  enabled:true, rules:[{id:"one",name:"",enabled:true,matcher:{type:"intent",intent:"background"},targetProviderId:"a",model:"claude-opus-4-6"}],
  smart:{enabled:true,orderedOnly:true,prompt:"",timeoutMs:1800,
    classifiers:[{providerId:"a",model:"claude-opus-4-6"}],
    categories:[{description:"简单提问",targets:[{providerId:"a",model:"claude-opus-4-6"}]},{description:"排查故障",targets:[{providerId:"b",model:"claude-sonnet-4-6"}]}],
    members:[{providerId:"a",model:"claude-opus-4-6"},{providerId:"b",model:"claude-sonnet-4-6"}]}
};
mockWindows("main");
mockIPC((cmd) => {
  if (cmd==="get_providers") return providers;
  if (cmd==="get_current_provider") return "a";
  if (cmd==="get_intent_routing_config") return config;
  if (cmd==="fetch_models_for_config") return [{id:"claude-opus-4-6",ownedBy:"fixture"},{id:"selected-test-model",ownedBy:"fixture"}];
  if (cmd==="set_intent_routing_config") return true;
  return null;
});
await i18nReady; await i18n.changeLanguage("zh");
const root=document.querySelector("#root") as HTMLElement;
// Match the border and p-5 gutter of the actual card in RoutingSection.
// Width in the test is the space available to the editor inside that card.
root.style.width = (width+42)+"px"; root.style.margin = "12px auto";
root.className="min-w-0 space-y-4 rounded-panel border border-border bg-surface p-5";
createRoot(root).render(<QueryClientProvider client={queryClient}><IntentRoutingPanel appType="claude"/></QueryClientProvider>);
