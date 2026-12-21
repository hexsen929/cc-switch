import { useEffect, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  magpieAgentApi,
  type MagpieAgentApplyReceipt,
  type MagpieAgentConnectInput,
  type MagpieAgentDiscoveryResult,
  type MagpieAgentPackage,
  type MagpieAgentPreview,
} from "@/lib/api/magpieAgent";

const fieldClassName =
  "h-control w-full rounded-control border border-border bg-surface px-3 text-body text-fg-1";
const textAreaClassName =
  "w-full rounded-control border border-border bg-surface px-3 py-2 font-mono text-xs text-fg-1";

export function MagpieAgentPanel() {
  const [pluginsRoot, setPluginsRoot] = useState("");
  const [packages, setPackages] = useState<MagpieAgentPackage[]>([]);
  const [notices, setNotices] = useState<string[]>([]);
  const [selectedKey, setSelectedKey] = useState("");
  const [gatewayUrl, setGatewayUrl] = useState("");
  const [gatewayV1, setGatewayV1] = useState("");
  const [gatewayKey, setGatewayKey] = useState("");
  const [model, setModel] = useState("");
  const [modelsText, setModelsText] = useState("[]");
  const [preview, setPreview] = useState<MagpieAgentPreview | null>(null);
  const [receipt, setReceipt] = useState<MagpieAgentApplyReceipt | null>(null);
  const [busy, setBusy] = useState(false);
  const [packagePreparationConfirmed, setPackagePreparationConfirmed] =
    useState(false);
  const [error, setError] = useState("");

  const selected = useMemo(
    () =>
      packages.find(
        (item) => `${item.packageName}:${item.agent.id}` === selectedKey,
      ) ?? null,
    [packages, selectedKey],
  );

  const discover = async () => {
    setBusy(true);
    setError("");
    setPreview(null);
    try {
      const found = await magpieAgentApi.discover(pluginsRoot);
      setPackages(found);
      setNotices([]);
      setSelectedKey((current) =>
        found.some((item) => `${item.packageName}:${item.agent.id}` === current)
          ? current
          : found[0]
            ? `${found[0].packageName}:${found[0].agent.id}`
            : "",
      );
    } catch (cause) {
      setError(String(cause));
      setPackages([]);
      setSelectedKey("");
    } finally {
      setBusy(false);
    }
  };

  const discoverProviderPackages = async () => {
    setBusy(true);
    setError("");
    setPreview(null);
    setReceipt(null);
    try {
      const found: MagpieAgentDiscoveryResult =
        await magpieAgentApi.discoverWithProviderPackages(
          pluginsRoot,
          packagePreparationConfirmed,
        );
      setPackages(found.agents);
      setNotices(found.notices);
      setSelectedKey((current) =>
        found.agents.some(
          (item) => `${item.packageName}:${item.agent.id}` === current,
        )
          ? current
          : found.agents[0]
            ? `${found.agents[0].packageName}:${found.agents[0].agent.id}`
            : "",
      );
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    void discover();
    // The first discovery uses Magpie's documented default install path.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const buildInput = (): MagpieAgentConnectInput => {
    if (!selected) throw new Error("请先选择已安装的 Agent 插件");
    let models: Array<{ id: string; name: string; [key: string]: unknown }>;
    try {
      const parsed: unknown = JSON.parse(modelsText);
      if (
        !Array.isArray(parsed) ||
        parsed.length > 512 ||
        parsed.some(
          (item) =>
            !item ||
            typeof item !== "object" ||
            !("id" in item) ||
            typeof (item as { id?: unknown }).id !== "string" ||
            !(item as { id: string }).id.trim() ||
            ("name" in item &&
              typeof (item as { name?: unknown }).name !== "string"),
        )
      ) {
        throw new Error("模型必须是最多 512 项的 [{id, name?}] 数组");
      }
      models = parsed.map((item) => {
        const model = item as Record<string, unknown> & {
          id: string;
          name?: string;
        };
        return {
          ...model,
          id: model.id.trim(),
          name: typeof model.name === "string" ? model.name.trim() : "",
        };
      });
    } catch (cause) {
      throw new Error(`模型列表 JSON 无效：${String(cause)}`);
    }
    return {
      agentId: selected.agent.id,
      packageName: selected.packageName,
      pluginsRoot: pluginsRoot.trim(),
      packageRoot: selected.providerPluginId ? selected.packageRoot : "",
      providerPluginId: selected.providerPluginId ?? "",
      gateway: {
        url: gatewayUrl.trim(),
        v1: gatewayV1.trim(),
        key: gatewayKey,
      },
      model: model.trim(),
      models,
    };
  };

  const previewConfig = async () => {
    setBusy(true);
    setError("");
    setReceipt(null);
    try {
      const next = await magpieAgentApi.preview(buildInput());
      setPreview(next);
    } catch (cause) {
      setError(String(cause));
      setPreview(null);
    } finally {
      setBusy(false);
    }
  };

  const applyConfig = async () => {
    if (!preview) return;
    setBusy(true);
    setError("");
    try {
      const next = await magpieAgentApi.apply(buildInput(), preview.planToken);
      setReceipt(next);
      setPreview(null);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const rollback = async () => {
    if (!receipt) return;
    setBusy(true);
    setError("");
    try {
      await magpieAgentApi.rollback(receipt);
      setReceipt(null);
      setError("已恢复到 Apply 前的配置。");
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <p className="text-xs text-fg-2">
        发现 Magpie 已安装的 <code>magpie.agent</code> 包。预览和 Apply
        只处理当前用户 home 内的纯 JSON 配置；Apply
        前会检查预览是否过期并创建原文件备份。自定义目录仅用于 Magpie
        已安装插件；不会安装任意 npm 包。
      </p>
      <div className="grid gap-2 md:grid-cols-[1fr_auto]">
        <input
          className={fieldClassName}
          value={pluginsRoot}
          onChange={(event) => setPluginsRoot(event.target.value)}
          placeholder="Magpie plugins/node_modules（可留空使用默认路径）"
          aria-label="Magpie 插件目录"
        />
        <Button
          variant="neutral"
          disabled={busy}
          onClick={() => void discover()}
        >
          重新发现
        </Button>
      </div>
      <label className="flex items-start gap-2 rounded-control border border-warning/40 bg-warning/5 p-2 text-xs text-fg-2">
        <input
          type="checkbox"
          checked={packagePreparationConfirmed}
          onChange={(event) =>
            setPackagePreparationConfirmed(event.target.checked)
          }
        />
        <span>
          我确认准备 CC Switch 已安装且已授权进程执行的 Provider 包。尚未缓存的
          npm 包可能运行其安装生命周期脚本，脚本以当前用户权限执行。
        </span>
      </label>
      <Button
        variant="neutral"
        disabled={busy || !packagePreparationConfirmed}
        onClick={() => void discoverProviderPackages()}
      >
        发现 CC Switch Provider 包中的 Agent
      </Button>
      {notices.length > 0 && (
        <ul className="list-inside list-disc space-y-1 text-xs text-fg-2">
          {notices.map((notice, index) => (
            <li key={`${index}-${notice}`}>{notice}</li>
          ))}
        </ul>
      )}
      <div className="grid gap-2 md:grid-cols-2">
        <select
          className={fieldClassName}
          value={selectedKey}
          onChange={(event) => {
            setSelectedKey(event.target.value);
            setPreview(null);
            setReceipt(null);
          }}
          aria-label="Magpie Agent"
        >
          {packages.length === 0 && <option value="">没有发现 Agent 包</option>}
          {packages.map((item) => {
            const key = `${item.packageName}:${item.agent.id}`;
            return (
              <option key={key} value={key}>
                {item.agent.name} · {item.packageName}@{item.packageVersion}
                {item.sourceKind === "ccSwitchProviderPlugin"
                  ? " · CC Switch Provider"
                  : item.sourceKind === "both"
                    ? " · Magpie + CC Switch"
                    : " · Magpie"}
              </option>
            );
          })}
        </select>
        {selected && (
          <input
            className={fieldClassName}
            readOnly
            value={selected.agent.config}
            aria-label="Agent 配置文件"
          />
        )}
      </div>
      <div className="grid gap-2 md:grid-cols-2">
        <input
          className={fieldClassName}
          value={gatewayUrl}
          onChange={(event) => setGatewayUrl(event.target.value)}
          placeholder="网关地址，例如 http://127.0.0.1:3425"
          aria-label="网关地址"
        />
        <input
          className={fieldClassName}
          value={gatewayV1}
          onChange={(event) => setGatewayV1(event.target.value)}
          placeholder="/v1 地址（留空则由网关地址加 /v1）"
          aria-label="OpenAI v1 地址"
        />
      </div>
      <div className="grid gap-2 md:grid-cols-2">
        <input
          className={fieldClassName}
          type="password"
          autoComplete="off"
          value={gatewayKey}
          onChange={(event) => setGatewayKey(event.target.value)}
          placeholder="网关 Key"
          aria-label="网关 Key"
        />
        <input
          className={fieldClassName}
          value={model}
          onChange={(event) => setModel(event.target.value)}
          placeholder={
            selected?.agent.model
              ? `启动模型（可选；字段 ${selected.agent.model}）`
              : "此 Agent 在自身的模型列表里选模型"
          }
          aria-label="启动模型"
        />
      </div>
      <label className="block space-y-1 text-xs text-fg-2">
        <span>
          传给 connect() 的模型列表 JSON（可带 context、output、images、efforts
          等字段）
        </span>
        <textarea
          className={textAreaClassName}
          rows={3}
          value={modelsText}
          onChange={(event) => setModelsText(event.target.value)}
          spellCheck={false}
        />
      </label>
      {selected?.agent.notice && (
        <p className="text-xs text-fg-2">{selected.agent.notice}</p>
      )}
      {selected && (
        <p className="break-all text-[11px] text-fg-3">
          Descriptor: {selected.descriptorPath}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          variant="neutral"
          disabled={busy || !selected}
          onClick={() => void previewConfig()}
        >
          预览配置
        </Button>
        <Button
          disabled={busy || !preview || preview.changes.length === 0}
          onClick={() => void applyConfig()}
        >
          安全应用
        </Button>
        {receipt && (
          <Button
            variant="neutral"
            disabled={busy}
            onClick={() => void rollback()}
          >
            回滚本次应用
          </Button>
        )}
      </div>
      {error && <p className="break-words text-xs text-fg-2">{error}</p>}
      {receipt && (
        <p className="break-all text-xs text-fg-2">
          已应用。备份：{receipt.backupPath ?? "原文件不存在；回滚会删除新文件"}
        </p>
      )}
      {preview && (
        <div className="space-y-2 rounded-panel border border-border bg-subtle p-3">
          <div className="break-all text-xs font-medium">
            {preview.agentName} → {preview.configPath}
          </div>
          <p className="text-xs text-fg-2">{preview.note}</p>
          {preview.changes.length === 0 ? (
            <p className="text-xs text-fg-2">配置已经是预期状态，无需写入。</p>
          ) : (
            <div className="max-h-56 space-y-1 overflow-y-auto">
              {preview.changes.map((change, index) => (
                <div
                  key={`${change.path}-${index}`}
                  className="grid gap-1 border-t border-border/60 pt-1 text-xs md:grid-cols-[minmax(0,1fr)_1fr_1fr]"
                >
                  <code className="break-all">{change.path}</code>
                  <span className="break-all text-fg-3">
                    {change.before ?? "(未设置)"}
                  </span>
                  <span className="break-all text-fg-1">
                    {change.after ?? "(删除)"}
                  </span>
                </div>
              ))}
            </div>
          )}
          {preview.ownModels.length > 0 && (
            <details className="text-xs">
              <summary>Agent 自有模型（own）</summary>
              <pre className="mt-1 max-h-36 overflow-auto whitespace-pre-wrap rounded bg-surface p-2">
                {JSON.stringify(preview.ownModels, null, 2)}
              </pre>
            </details>
          )}
        </div>
      )}
    </div>
  );
}
