import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Copy, Mail, RefreshCw, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input, fieldClass } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";
import { APP_IDS_WITH, type AppIdWith } from "@/config/appSpecs";
import { copyText } from "@/lib/clipboard";
import { toast } from "@/lib/toast";
import type { McpServer } from "@/types";
import { V7ConfirmDialog, V7Dialog } from "./formBits";

type Client = AppIdWith<"mcp">;
type Config = {
  enabled: boolean;
  retentionDays: number;
  disabledTools: string[];
};
type View = { config: Config; endpoint: string | null; running: boolean };
type Channel = {
  folder: string;
  name: string;
  messages: number;
  last_id: number;
  last: string;
};
type Message = {
  id: number;
  at: string;
  agent: string;
  as?: string;
  reply_to?: number;
  text: string;
};
type Page = { messages: Message[]; has_older: boolean };
const tools = ["list_channels", "post", "read", "wait"];

export function MailboxDialog({
  server,
  appIds,
  onClose,
}: {
  server?: McpServer;
  appIds: readonly Client[];
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const query = useQueryClient();
  const [inbox, setInbox] = useState(false);
  const [busy, setBusy] = useState(false);
  const [draft, setDraft] = useState<Config>();
  const [confirm, setConfirm] = useState<"save" | "install" | null>(null);
  const [clients, setClients] = useState(() =>
    APP_IDS_WITH.mcp.filter((app) => server?.apps[app]),
  );
  const status = useQuery({
    queryKey: ["mailbox", "status"],
    queryFn: () => invoke<View>("get_mailbox_config"),
    gcTime: 0,
    refetchOnWindowFocus: false,
    retry: false,
  });
  const config = draft ?? status.data?.config;
  const save = async (install: boolean) => {
    if (!config || busy) return;
    setBusy(true);
    setConfirm(null);
    try {
      const updated = await invoke<View>("set_mailbox_config", { config });
      query.setQueryData(["mailbox", "status"], updated);
      setDraft(undefined);
      if (install) {
        try {
          await invoke("add_mailbox_to_apps", { apps: clients });
        } catch (reason) {
          toast.error(t("mailbox.installFailed", { error: String(reason) }));
          return;
        } finally {
          await query.invalidateQueries({ queryKey: ["mcp"] });
        }
      }
      toast.success(t(install ? "mailbox.installed" : "mailbox.saved"));
    } catch (reason) {
      toast.error(String(reason));
    } finally {
      setBusy(false);
    }
  };
  const submit = (mode: "save" | "install") => {
    if (
      config &&
      status.data &&
      config.retentionDays < status.data.config.retentionDays
    )
      setConfirm(mode);
    else void save(mode === "install");
  };
  const invalid =
    !config ||
    !Number.isInteger(config.retentionDays) ||
    config.retentionDays < 1 ||
    config.retentionDays > 365 ||
    (config.enabled && !status.data?.endpoint);
  const address = status.data?.endpoint;
  return (
    <V7Dialog
      open
      width={620}
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
      describedBy
    >
      <div className="flex items-center gap-2">
        <Mail className="h-5 w-5" />
        <DialogTitle className="flex-1 text-section">
          {t("mailbox.title")}
        </DialogTitle>
        <Button
          type="button"
          variant="neutral"
          size="compact"
          disabled={busy}
          onClick={() => setInbox(!inbox)}
        >
          {t(inbox ? "common.settings" : "mailbox.inbox")}
        </Button>
      </div>
      <DialogDescription className="m-0 text-caption text-fg-2">
        {t("mailbox.help")}
      </DialogDescription>
      <div className="flex min-h-0 flex-auto flex-col gap-4 overflow-y-auto overscroll-contain px-1 text-body">
        {inbox ? (
          <Inbox busy={busy} onBusy={setBusy} />
        ) : !config ? (
          status.isError ? (
            <p role="alert">
              {String(status.error)}{" "}
              <Button variant="neutral" onClick={() => void status.refetch()}>
                {t("common.retry")}
              </Button>
            </p>
          ) : (
            t("common.loading")
          )
        ) : (
          <>
            <div className="flex items-center justify-between gap-3">
              <label htmlFor="mailbox-enabled" className="font-semibold">
                {t("mailbox.enable")}
              </label>
              <Switch
                id="mailbox-enabled"
                aria-label={t("mailbox.enable")}
                checked={config.enabled}
                disabled={busy}
                onCheckedChange={(enabled) => setDraft({ ...config, enabled })}
              />
            </div>
            {address ? (
              <div className="flex items-center gap-2 rounded-panel bg-subtle px-3 py-2 text-caption">
                <div className="min-w-0 flex-1">
                  <p className="text-fg-2">
                    {t(
                      !status.data?.config.enabled
                        ? "mailbox.off"
                        : status.data.running
                          ? "mailbox.online"
                          : "mailbox.stopped",
                    )}
                  </p>
                  <code className="select-text break-all">{address}</code>
                </div>
                <Button
                  type="button"
                  size="icon-compact"
                  variant="quiet"
                  aria-label={t("common.copy")}
                  onClick={() =>
                    void copyText(address).then(
                      () => toast.success(t("mailbox.copied")),
                      (reason) => toast.error(String(reason)),
                    )
                  }
                >
                  <Copy className="h-4 w-4" />
                </Button>
              </div>
            ) : (
              <p role="alert" className="text-danger">
                {t("mailbox.loopback")}
              </p>
            )}
            <label className="flex items-center justify-between gap-3">
              {t("mailbox.retention")}
              <Input
                type="number"
                min={1}
                max={365}
                className="w-24"
                aria-label={t("mailbox.retention")}
                value={config.retentionDays || ""}
                disabled={busy}
                onChange={(e) =>
                  setDraft({ ...config, retentionDays: Number(e.target.value) })
                }
              />
            </label>
            <fieldset disabled={busy} className="space-y-2">
              <legend className="font-semibold">{t("mailbox.tools")}</legend>
              <div className="flex flex-wrap gap-x-5 gap-y-2">
                {tools.map((name) => (
                  <label
                    key={name}
                    className="flex items-center gap-1.5 font-mono text-caption"
                  >
                    <input
                      type="checkbox"
                      checked={!config.disabledTools.includes(name)}
                      onChange={(e) =>
                        setDraft({
                          ...config,
                          disabledTools: e.target.checked
                            ? config.disabledTools.filter((x) => x !== name)
                            : [...config.disabledTools, name],
                        })
                      }
                    />
                    {name}
                  </label>
                ))}
              </div>
            </fieldset>
            <fieldset
              disabled={busy || !config.enabled}
              className="space-y-2 border-t border-border pt-2"
            >
              <legend className="font-semibold">{t("mailbox.clients")}</legend>
              <p className="text-caption text-fg-2">
                {t("mailbox.clientHint")}
              </p>
              <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
                {appIds.map((app) => (
                  <label
                    key={app}
                    className="flex items-center gap-1.5 text-caption"
                  >
                    <input
                      type="checkbox"
                      checked={clients.includes(app)}
                      onChange={(e) =>
                        setClients(
                          e.target.checked
                            ? [...clients, app]
                            : clients.filter((x) => x !== app),
                        )
                      }
                    />
                    {APP_DISPLAY_NAME[app]}
                  </label>
                ))}
              </div>
            </fieldset>
          </>
        )}
      </div>
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="quiet" disabled={busy} onClick={onClose}>
          {t("common.close")}
        </Button>
        {!inbox && (
          <>
            <Button
              type="button"
              variant="neutral"
              disabled={busy || invalid}
              onClick={() => submit("save")}
            >
              {t("common.save")}
            </Button>
            <Button
              type="button"
              variant="solid"
              disabled={busy || invalid || !config?.enabled || !clients.length}
              onClick={() => submit("install")}
            >
              {t("mailbox.install")}
            </Button>
          </>
        )}
      </div>
      <V7ConfirmDialog
        open={!!confirm}
        title={t("mailbox.retention")}
        body={t("mailbox.shorten", { days: config?.retentionDays })}
        confirmLabel={t("common.confirm")}
        onCancel={() => setConfirm(null)}
        onConfirm={() => void save(confirm === "install")}
      />
    </V7Dialog>
  );
}

const channelKey = (item: Channel) => JSON.stringify([item.folder, item.name]);

function Inbox({
  busy,
  onBusy,
}: {
  busy: boolean;
  onBusy: (busy: boolean) => void;
}) {
  const { t } = useTranslation();
  const query = useQueryClient();
  const [selection, setSelection] = useState("");
  const [before, setBefore] = useState<number | null>(null);
  const [deletion, setDeletion] = useState<{
    channel: Channel;
    id: number | null;
  } | null>(null);
  const channels = useQuery({
    queryKey: ["mailbox", "channels"],
    queryFn: () => invoke<Channel[]>("list_mailbox_channels"),
    gcTime: 0,
    refetchOnWindowFocus: false,
    retry: false,
  });
  const current =
    channels.data?.find((item) => channelKey(item) === selection) ??
    channels.data?.[0];
  const page = useQuery({
    queryKey: ["mailbox", "messages", current?.folder, current?.name, before],
    queryFn: () =>
      invoke<Page>("read_mailbox_channel", {
        folder: current?.folder,
        channel: current?.name,
        before,
      }),
    enabled: !!current,
    gcTime: 0,
    refetchOnWindowFocus: false,
    retry: false,
  });
  const refresh = async () => {
    setBefore(null);
    await Promise.all([
      channels.refetch(),
      query.invalidateQueries({ queryKey: ["mailbox", "messages"] }),
    ]);
  };
  const remove = async () => {
    if (!deletion || busy) return;
    const { channel, id } = deletion;
    onBusy(true);
    try {
      await invoke("delete_mailbox_messages", {
        folder: channel.folder,
        channel: channel.name,
        id,
        through: id ?? channel.last_id,
      });
      setDeletion(null);
      await refresh();
    } catch (reason) {
      toast.error(String(reason));
    } finally {
      onBusy(false);
    }
  };
  const rows = page.data?.messages ?? [];
  return (
    <>
      <div className="flex items-center gap-2">
        <select
          className={fieldClass + " h-control min-w-0 flex-1"}
          aria-label={t("mailbox.channel")}
          value={current ? channelKey(current) : ""}
          disabled={busy || !current}
          onChange={(e) => {
            setBefore(null);
            setSelection(e.target.value);
          }}
        >
          {channels.data?.map((item) => (
            <option key={channelKey(item)} value={channelKey(item)}>
              {item.name} ·{" "}
              {item.folder.startsWith("project:")
                ? t("mailbox.projectScope", {
                    name: item.folder.slice("project:".length),
                  })
                : item.folder || t("mailbox.shared")}{" "}
              ({item.messages})
            </option>
          ))}
        </select>
        <Button
          type="button"
          variant="quiet"
          size="icon-compact"
          aria-label={t("common.refresh")}
          disabled={busy || channels.isFetching || page.isFetching}
          onClick={() => void refresh()}
        >
          <RefreshCw className="h-4 w-4" />
        </Button>
        <Button
          type="button"
          variant="neutral"
          size="compact"
          disabled={busy || !current}
          onClick={() => current && setDeletion({ channel: current, id: null })}
        >
          {t("mailbox.clear")}
        </Button>
      </div>
      {channels.isError || page.isError ? (
        <p role="alert">{String(channels.error ?? page.error)}</p>
      ) : channels.isLoading || page.isLoading ? (
        t("common.loading")
      ) : !rows.length ? (
        <p className="py-6 text-center text-fg-2">{t("mailbox.empty")}</p>
      ) : null}
      {current &&
        rows.map((msg) => (
          <article key={msg.id} className="rounded-panel bg-subtle px-3 py-2">
            <div className="flex items-center gap-2 text-caption text-fg-2">
              <span className="flex-1 break-all">
                #{msg.id} · {msg.agent}
                {msg.as && " / " + msg.as}
                {msg.reply_to && " ↩ #" + msg.reply_to}
              </span>
              <time dateTime={msg.at}>{new Date(msg.at).toLocaleString()}</time>
              <Button
                variant="quiet"
                size="icon-compact"
                aria-label={t("mailbox.deleteOne", { id: msg.id })}
                disabled={busy}
                onClick={() => setDeletion({ channel: current, id: msg.id })}
              >
                <Trash2 className="h-4 w-4" />
              </Button>
            </div>
            <p className="m-0 select-text whitespace-pre-wrap [overflow-wrap:anywhere]">
              {msg.text}
            </p>
          </article>
        ))}
      <div className="flex gap-2">
        {page.data?.has_older && rows.length > 0 && (
          <Button
            variant="neutral"
            size="compact"
            onClick={() => setBefore(rows[0].id)}
          >
            {t("mailbox.older")}
          </Button>
        )}
        {before !== null && (
          <Button
            variant="neutral"
            size="compact"
            onClick={() => setBefore(null)}
          >
            {t("mailbox.latest")}
          </Button>
        )}
      </div>
      {deletion && (
        <V7ConfirmDialog
          open
          title={
            deletion.id === null
              ? t("mailbox.clear")
              : t("mailbox.deleteOne", { id: deletion.id })
          }
          body={t("mailbox.confirmDelete", {
            channel: deletion.channel.name,
            folder: deletion.channel.folder || t("mailbox.shared"),
          })}
          confirmLabel={t("common.delete")}
          pending={busy}
          onCancel={() => setDeletion(null)}
          onConfirm={() => void remove()}
        />
      )}
    </>
  );
}
