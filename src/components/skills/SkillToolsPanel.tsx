import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Plus, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input, fieldClass } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  skillToolsApi,
  type SkillTool,
  type SkillToolCheck,
  type SkillToolSource,
  type SkillToolUninstallPlan,
  type DiscoveredSkillTool,
} from "@/lib/api/skillTools";
import type { InstalledSkill } from "@/lib/api/skills";
import { extractErrorMessage } from "@/utils/errorUtils";
import { toast } from "@/lib/toast";

const QUERY_KEY = ["skill-tools"];
const sourceNames = {
  npm: "npm",
  brew: "Homebrew",
  pipx: "pipx",
  uv: "uv",
  command: "",
};

const emptyRecord = (): SkillTool => ({
  id: "",
  name: "",
  executable: "",
  versionArgs: ["--version"],
  linkedSkills: [],
  source: { kind: "npm", package: "", manager: "", allowScripts: [] },
});

const lines = (value: string) =>
  value.split("\n").filter((line) => line.length > 0);

export function SkillToolsPanel({
  skills,
  onBusyChange,
}: {
  skills: InstalledSkill[];
  onBusyChange?: (busy: boolean) => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const records = useQuery({
    queryKey: QUERY_KEY,
    queryFn: skillToolsApi.list,
  });
  const discovery = useQuery({
    queryKey: [
      "skill-tool-discovery",
      skills
        .map((skill) => skill.directory)
        .sort()
        .join("\n"),
    ],
    queryFn: skillToolsApi.discover,
    staleTime: 60_000,
    refetchOnWindowFocus: false,
  });
  const [checks, setChecks] = useState<Record<string, SkillToolCheck>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [busyId, setBusyId] = useState<string | null>(null);
  const busyRef = useRef(false);
  const [editing, setEditing] = useState<SkillTool | null>(null);
  const [confirmation, setConfirmation] = useState<{
    kind: "remove" | "update" | "uninstall";
    record: SkillTool;
    plan?: SkillToolUninstallPlan;
  } | null>(null);
  const [output, setOutput] = useState<string | null>(null);
  const [outputAction, setOutputAction] = useState<"update" | "uninstall">(
    "update",
  );
  const busy = busyId !== null || editing !== null || confirmation !== null;

  useEffect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  }, [busy, onBusyChange]);

  const operate = async (id: string, action: () => Promise<void>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusyId(id);
    setErrors((previous) => ({ ...previous, [id]: "" }));
    try {
      await action();
    } catch (error) {
      const message = extractErrorMessage(error) || String(error);
      setErrors((previous) => ({ ...previous, [id]: message }));
      toast.error(message);
    } finally {
      busyRef.current = false;
      setBusyId(null);
    }
  };

  const checkOne = (record: SkillTool) =>
    operate(record.id, async () => {
      const result = await skillToolsApi.check(record.id);
      setChecks((previous) => ({ ...previous, [record.id]: result }));
    });

  const applyConfirmation = async () => {
    if (!confirmation) return;
    const { kind, record } = confirmation;
    setConfirmation(null);
    await operate(record.id, async () => {
      if (kind === "remove") {
        await skillToolsApi.remove(record.id);
        await client.invalidateQueries({ queryKey: QUERY_KEY });
        setChecks((previous) => {
          const next = { ...previous };
          delete next[record.id];
          return next;
        });
        toast.success(t("skillTools.removed"));
      } else {
        const uninstalling = kind === "uninstall";
        if (uninstalling && !confirmation.plan)
          throw new Error(t("skillTools.planMissing"));
        const result = uninstalling
          ? await skillToolsApi.uninstall(confirmation.plan!)
          : await skillToolsApi.update(record.id);
        setChecks((previous) => ({ ...previous, [record.id]: result.check }));
        setOutputAction(uninstalling ? "uninstall" : "update");
        setOutput(result.output);
        toast.success(
          uninstalling
            ? t("skillTools.uninstalled")
            : t("skillTools.updated", { version: result.check.currentVersion }),
        );
      }
      void client.invalidateQueries({ queryKey: ["skill-tool-discovery"] });
    });
  };

  const managed = (tool: DiscoveredSkillTool) =>
    records.data?.some(
      (record) =>
        record.id === tool.managedId ||
        record.executable === tool.executablePath,
    ) ?? false;
  const discovered =
    discovery.data?.tools.filter((tool) => !managed(tool)) ?? [];
  const addDiscovered = (tool: DiscoveredSkillTool) =>
    void operate(`discovery:${tool.executablePath ?? tool.name}`, async () => {
      if (!tool.suggestedRecord) return;
      await skillToolsApi.save(tool.suggestedRecord);
      await client.invalidateQueries({ queryKey: QUERY_KEY });
      void client.invalidateQueries({ queryKey: ["skill-tool-discovery"] });
      toast.success(t("skillTools.added"));
    });

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 px-6 py-4">
        <p className="max-w-3xl text-body text-fg-2">
          {t("skillTools.description")}
        </p>
        <div className="flex shrink-0 gap-2">
          <Button
            variant="neutral"
            size="regular"
            disabled={busy || discovery.isFetching}
            onClick={() => void discovery.refetch()}
          >
            {discovery.isFetching ? (
              <Loader2 className="h-4 w-4 animate-spin" />
            ) : (
              <RefreshCw className="h-4 w-4" />
            )}
            {t("skillTools.scan")}
          </Button>
          <Button
            variant="neutral"
            size="regular"
            disabled={busy}
            onClick={() => setEditing(emptyRecord())}
          >
            <Plus className="h-4 w-4" />
            {t("skillTools.add")}
          </Button>
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-auto px-6 pb-6">
        {records.isLoading && <p role="status">{t("common.loading")}</p>}
        {records.isError && (
          <div role="alert" className="space-y-2">
            <p>{extractErrorMessage(records.error)}</p>
            <Button variant="neutral" onClick={() => void records.refetch()}>
              {t("common.retry")}
            </Button>
          </div>
        )}
        {records.data?.length === 0 &&
          !discovery.isPending &&
          discovered.length === 0 && (
            <p className="rounded-panel border border-border p-6 text-body text-fg-2">
              {t("skillTools.empty")}
            </p>
          )}
        <section
          aria-label={t("skillTools.discoveredTitle")}
          className="mb-4 space-y-3"
        >
          <h2 className="text-section font-medium">
            {t("skillTools.discoveredTitle")}
          </h2>
          {discovery.isPending && (
            <p role="status" className="text-body text-fg-2">
              {t("skillTools.scanning")}
            </p>
          )}
          {discovery.isError && (
            <p role="alert" className="text-body text-danger">
              {extractErrorMessage(discovery.error)}
            </p>
          )}
          {discovery.data && (
            <p className="text-caption text-fg-3">
              {t("skillTools.scanSummary", {
                count: discovery.data.scannedSkills,
                tools: discovery.data.tools.length,
              })}
            </p>
          )}
          {discovery.data?.warnings.map((warning) => (
            <p key={warning} className="text-caption text-warning-text">
              {warning}
            </p>
          ))}
          {discovered.map((tool) => (
            <article
              key={tool.executablePath ?? `missing:${tool.name}`}
              aria-label={tool.name}
              className="rounded-panel border border-border bg-surface p-4"
            >
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 space-y-1">
                  <h3 className="text-section font-medium">{tool.name}</h3>
                  <p className="text-caption text-fg-2">
                    {t("skillTools.linked", {
                      names: tool.linkedSkills.join(", "),
                    })}
                  </p>
                  <p className="text-caption text-fg-3">
                    {t(`skillTools.owners.${tool.owner}`)}
                  </p>
                  {tool.executablePath && (
                    <p className="break-all font-mono text-caption text-fg-3">
                      {tool.executablePath}
                    </p>
                  )}
                  {tool.ownerPath && (
                    <p className="break-all font-mono text-caption text-fg-3">
                      {tool.ownerPath}
                    </p>
                  )}
                </div>
                {tool.suggestedRecord ? (
                  <Button
                    variant="neutral"
                    size="compact"
                    disabled={busy}
                    onClick={() => addDiscovered(tool)}
                  >
                    {t("skillTools.manage")}
                  </Button>
                ) : !["application", "bundled", "system", "missing"].includes(
                    tool.owner,
                  ) && tool.executablePath ? (
                  <Button
                    variant="neutral"
                    size="compact"
                    disabled={busy}
                    onClick={() =>
                      setEditing({
                        ...emptyRecord(),
                        name: tool.name,
                        executable: tool.executablePath!,
                        linkedSkills: tool.linkedSkills,
                      })
                    }
                  >
                    {t("skillTools.configure")}
                  </Button>
                ) : null}
              </div>
            </article>
          ))}
        </section>
        {(records.data?.length ?? 0) > 0 && (
          <h2 className="mb-3 text-section font-medium">
            {t("skillTools.managedTitle")}
          </h2>
        )}
        <div className="space-y-3">
          {records.data?.map((record) => {
            const status = checks[record.id];
            const rowBusy = busyId === record.id;
            const error = errors[record.id];
            return (
              <section
                key={record.id}
                aria-label={record.name}
                className="rounded-panel border border-border bg-surface p-4"
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0 space-y-1">
                    <h3 className="text-section font-medium">{record.name}</h3>
                    <p className="break-all font-mono text-caption text-fg-2">
                      {record.executable}
                    </p>
                    <p className="text-caption text-fg-3">
                      {record.source.kind === "command"
                        ? t("skillTools.command")
                        : sourceNames[record.source.kind]}
                      {"package" in record.source &&
                        ` · ${record.source.package}`}
                    </p>
                    {record.linkedSkills.length > 0 && (
                      <p className="text-caption text-fg-2">
                        {t("skillTools.linked", {
                          names: record.linkedSkills.join(", "),
                        })}
                      </p>
                    )}
                  </div>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      variant="neutral"
                      size="compact"
                      disabled={busy}
                      onClick={() => void checkOne(record)}
                    >
                      {rowBusy ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <RefreshCw className="h-3.5 w-3.5" />
                      )}
                      {t("skillTools.check")}
                    </Button>
                    <Button
                      variant={status?.updateAvailable ? "solid" : "neutral"}
                      size="compact"
                      disabled={busy}
                      onClick={() =>
                        setConfirmation({ kind: "update", record })
                      }
                    >
                      {t(
                        status && !status.executablePath
                          ? "skillTools.install"
                          : "skillTools.update",
                      )}
                    </Button>
                    <Button
                      variant="quiet"
                      size="compact"
                      disabled={
                        busy ||
                        (status !== undefined && !status.executablePath) ||
                        (record.source.kind === "command" && !record.uninstall)
                      }
                      title={
                        record.source.kind === "command" && !record.uninstall
                          ? t("skillTools.uninstallUnavailable")
                          : undefined
                      }
                      onClick={() =>
                        void operate(record.id, async () => {
                          const plan = await skillToolsApi.planUninstall(
                            record.id,
                          );
                          setConfirmation({ kind: "uninstall", record, plan });
                        })
                      }
                    >
                      {t("skillTools.uninstall")}
                    </Button>
                    <Button
                      variant="quiet"
                      size="compact"
                      disabled={busy}
                      onClick={() => setEditing(structuredClone(record))}
                    >
                      {t("common.edit")}
                    </Button>
                    <Button
                      variant="quiet"
                      size="compact"
                      disabled={busy}
                      onClick={() =>
                        setConfirmation({ kind: "remove", record })
                      }
                    >
                      {t("skillTools.remove")}
                    </Button>
                  </div>
                </div>
                <div className="mt-3 space-y-1 text-body" aria-live="polite">
                  {rowBusy ? (
                    <p role="status">{t("skillTools.running")}</p>
                  ) : status ? (
                    <>
                      <p>
                        {t("skillTools.versions", {
                          current: status.currentVersion ?? "—",
                          latest: status.latestVersion ?? "—",
                        })}
                        {status.updateAvailable && (
                          <span className="ms-2 text-warning-text">
                            {t("skills.updateAvailable")}
                          </span>
                        )}
                      </p>
                      {status.executablePath && (
                        <p className="break-all font-mono text-caption text-fg-3">
                          {status.executablePath}
                        </p>
                      )}
                      {status.currentError && (
                        <p className="break-words text-caption text-danger">
                          {status.currentError}
                        </p>
                      )}
                      {status.latestError && (
                        <p className="break-words text-caption text-danger">
                          {t("skillTools.latestFailed", {
                            error: status.latestError,
                          })}
                        </p>
                      )}
                    </>
                  ) : (
                    <p className="text-caption text-fg-3">
                      {t("skillTools.unchecked")}
                    </p>
                  )}
                  {error && (
                    <p
                      role="alert"
                      className="whitespace-pre-wrap break-words text-caption text-danger"
                    >
                      {error}
                    </p>
                  )}
                </div>
              </section>
            );
          })}
        </div>
      </div>
      {editing && (
        <ToolEditor
          record={editing}
          skills={skills}
          onClose={() => setEditing(null)}
          onSave={async (record) => {
            const saved = await skillToolsApi.save(record);
            setChecks((previous) => {
              const next = { ...previous };
              delete next[saved.id];
              return next;
            });
            await client.invalidateQueries({ queryKey: QUERY_KEY });
            void client.invalidateQueries({
              queryKey: ["skill-tool-discovery"],
            });
            setEditing(null);
          }}
        />
      )}
      <Dialog
        open={confirmation !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmation(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {t(
                confirmation?.kind === "remove"
                  ? "skillTools.removeTitle"
                  : confirmation?.kind === "uninstall"
                    ? "skillTools.uninstallTitle"
                    : "skillTools.updateTitle",
                { name: confirmation?.record.name },
              )}
            </DialogTitle>
            <DialogDescription>
              {t(
                confirmation?.kind === "remove"
                  ? "skillTools.removeDescription"
                  : confirmation?.kind === "uninstall"
                    ? "skillTools.uninstallDescription"
                    : "skillTools.updateDescription",
              )}
            </DialogDescription>
          </DialogHeader>
          {confirmation?.kind === "update" && (
            <pre className="mx-6 overflow-auto whitespace-pre-wrap break-all rounded-control bg-subtle p-3 text-caption">
              {commandPreview(confirmation.record)}
            </pre>
          )}
          {confirmation?.kind === "uninstall" && confirmation.plan && (
            <div className="mx-6 min-h-0 space-y-2 overflow-auto text-body">
              <p className="break-all font-mono text-caption">
                {confirmation.plan.executablePath}
              </p>
              <pre className="overflow-auto whitespace-pre-wrap break-all rounded-control bg-subtle p-3 text-caption">
                {[confirmation.plan.program, ...confirmation.plan.args]
                  .map((arg) => JSON.stringify(arg))
                  .join(" ")}
              </pre>
              {confirmation.plan.affectedSkills.length > 0 && (
                <p>
                  {t("skillTools.affectedSkills", {
                    names: confirmation.plan.affectedSkills.join(", "),
                  })}
                </p>
              )}
              {confirmation.plan.otherRecords.length > 0 && (
                <p>
                  {t("skillTools.sharedRecords", {
                    names: confirmation.plan.otherRecords.join(", "),
                  })}
                </p>
              )}
            </div>
          )}
          <DialogFooter>
            <Button variant="neutral" onClick={() => setConfirmation(null)}>
              {t("common.cancel")}
            </Button>
            <Button variant="solid" onClick={() => void applyConfirmation()}>
              {t(
                confirmation?.kind === "remove"
                  ? "skillTools.remove"
                  : confirmation?.kind === "uninstall"
                    ? "skillTools.uninstall"
                    : "common.confirm",
              )}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <Dialog
        open={output !== null}
        onOpenChange={(open) => {
          if (!open) setOutput(null);
        }}
      >
        <DialogContent className="max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t("skillTools.output")}</DialogTitle>
            <DialogDescription>
              {t(
                outputAction === "uninstall"
                  ? "skillTools.uninstallVerified"
                  : "skillTools.verified",
              )}
            </DialogDescription>
          </DialogHeader>
          <pre className="mx-6 min-h-0 overflow-auto whitespace-pre-wrap break-all rounded-control bg-subtle p-3 text-caption">
            {output}
          </pre>
          <DialogFooter>
            <Button variant="neutral" onClick={() => setOutput(null)}>
              {t("common.close")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function commandPreview(record: SkillTool): string {
  const source = record.source;
  if (source.kind === "command")
    return [source.program, ...source.args]
      .map((part) => JSON.stringify(part))
      .join(" ");
  return `${source.manager || sourceNames[source.kind]} · ${source.package}`;
}

function ToolEditor({
  record,
  skills,
  onSave,
  onClose,
}: {
  record: SkillTool;
  skills: InstalledSkill[];
  onSave: (record: SkillTool) => Promise<void>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(record);
  const [versionArgs, setVersionArgs] = useState(record.versionArgs.join("\n"));
  const [updateArgs, setUpdateArgs] = useState(
    record.source.kind === "command" ? record.source.args.join("\n") : "",
  );
  const [uninstallProgram, setUninstallProgram] = useState(
    record.uninstall?.program ?? "",
  );
  const [uninstallArgs, setUninstallArgs] = useState(
    record.uninstall?.args.join("\n") ?? "",
  );
  const [saving, setSaving] = useState(false);
  const [allowScripts, setAllowScripts] = useState(
    record.source.kind === "npm" ? record.source.allowScripts.join(",") : "",
  );
  const [error, setError] = useState("");
  const savingRef = useRef(false);
  const changeSource = (kind: SkillToolSource["kind"]) => {
    const source: SkillToolSource =
      kind === "command"
        ? { kind, program: draft.executable, args: [], repository: "" }
        : kind === "npm"
          ? { kind, package: draft.executable, manager: "", allowScripts: [] }
          : { kind, package: draft.executable, manager: "" };
    setDraft({ ...draft, source, uninstall: undefined });
    setUpdateArgs("");
    setAllowScripts("");
    setUninstallProgram("");
    setUninstallArgs("");
  };
  const patchSource = (patch: Partial<SkillToolSource>) =>
    setDraft({
      ...draft,
      source: { ...draft.source, ...patch } as SkillToolSource,
    });
  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    try {
      await onSave({
        ...draft,
        name: draft.name.trim(),
        executable: draft.executable.trim(),
        versionArgs: lines(versionArgs),
        uninstall:
          draft.source.kind === "command" && uninstallProgram.trim()
            ? { program: uninstallProgram.trim(), args: lines(uninstallArgs) }
            : undefined,
        source:
          draft.source.kind === "command"
            ? { ...draft.source, args: lines(updateArgs) }
            : draft.source.kind === "npm"
              ? {
                  ...draft.source,
                  allowScripts: allowScripts
                    .split(",")
                    .map((v) => v.trim())
                    .filter(Boolean),
                }
              : draft.source,
      });
    } catch (failure) {
      setError(extractErrorMessage(failure) || String(failure));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !saving) onClose();
      }}
    >
      <DialogContent className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            {t(record.id ? "skillTools.edit" : "skillTools.add")}
          </DialogTitle>
          <DialogDescription>
            {t("skillTools.editorDescription")}
          </DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(event) => void submit(event)}
          className="flex min-h-0 flex-auto flex-col"
        >
          <fieldset
            disabled={saving}
            className="min-h-0 space-y-4 overflow-auto px-6 pb-3"
          >
            <div className="grid grid-cols-2 gap-3">
              <label className="space-y-1 text-body">
                {t("skillTools.name")}
                <Input
                  required
                  value={draft.name}
                  onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                  placeholder="agent-desktop"
                />
              </label>
              <label className="space-y-1 text-body">
                {t("skillTools.executable")}
                <Input
                  required
                  value={draft.executable}
                  onChange={(e) =>
                    setDraft({ ...draft, executable: e.target.value })
                  }
                  placeholder="agent-desktop"
                />
              </label>
            </div>
            <label className="block space-y-1 text-body">
              {t("skillTools.source")}
              <select
                className={`${fieldClass} h-control`}
                value={draft.source.kind}
                onChange={(e) =>
                  changeSource(e.target.value as SkillToolSource["kind"])
                }
              >
                {Object.entries(sourceNames).map(([kind, name]) => (
                  <option key={kind} value={kind}>
                    {name || t("skillTools.command")}
                  </option>
                ))}
              </select>
            </label>
            {draft.source.kind === "command" ? (
              <>
                <label className="block space-y-1 text-body">
                  {t("skillTools.updateProgram")}
                  <Input
                    required
                    value={draft.source.program}
                    onChange={(e) => patchSource({ program: e.target.value })}
                  />
                </label>
                <label className="block space-y-1 text-body">
                  {t("skillTools.updateArgs")}
                  <Textarea
                    value={updateArgs}
                    onChange={(e) => setUpdateArgs(e.target.value)}
                    placeholder={"self\nupdate"}
                  />
                </label>
                <label className="block space-y-1 text-body">
                  {t("skillTools.repository")}
                  <Input
                    value={draft.source.repository}
                    onChange={(e) =>
                      patchSource({ repository: e.target.value.trim() })
                    }
                    placeholder="owner/repository"
                  />
                </label>
                <label className="block space-y-1 text-body">
                  {t("skillTools.uninstallProgram")}
                  <Input
                    required={uninstallArgs.trim().length > 0}
                    value={uninstallProgram}
                    onChange={(e) => setUninstallProgram(e.target.value)}
                  />
                </label>
                <label className="block space-y-1 text-body">
                  {t("skillTools.uninstallArgs")}
                  <Textarea
                    value={uninstallArgs}
                    onChange={(e) => setUninstallArgs(e.target.value)}
                  />
                </label>
              </>
            ) : (
              <>
                <label className="block space-y-1 text-body">
                  {t("skillTools.package")}
                  <Input
                    required
                    value={draft.source.package}
                    onChange={(e) =>
                      patchSource({ package: e.target.value.trim() })
                    }
                    placeholder="agent-desktop"
                  />
                </label>
                <label className="block space-y-1 text-body">
                  {t("skillTools.manager")}
                  <Input
                    value={draft.source.manager}
                    onChange={(e) => patchSource({ manager: e.target.value })}
                    placeholder={draft.source.kind}
                  />
                </label>
                {draft.source.kind === "npm" && (
                  <label className="block space-y-1 text-body">
                    {t("skillTools.allowScripts")}
                    <Input
                      value={allowScripts}
                      onChange={(e) => setAllowScripts(e.target.value)}
                    />
                  </label>
                )}
              </>
            )}
            <label className="block space-y-1 text-body">
              {t("skillTools.versionArgs")}
              <Textarea
                required
                value={versionArgs}
                onChange={(e) => setVersionArgs(e.target.value)}
                className="min-h-[60px]"
              />
            </label>
            <p className="text-caption text-fg-3">{t("skillTools.argsHint")}</p>
            {skills.length > 0 && (
              <div className="space-y-2 text-body">
                <p>{t("skillTools.linkSkills")}</p>
                <div className="flex max-h-28 flex-wrap gap-x-4 gap-y-2 overflow-auto">
                  {Array.from(
                    new Set([
                      ...skills.map((skill) => skill.directory),
                      ...draft.linkedSkills,
                    ]),
                  ).map((name) => (
                    <label key={name} className="flex items-center gap-1.5">
                      <input
                        type="checkbox"
                        className="ui-checkbox"
                        checked={draft.linkedSkills.includes(name)}
                        onChange={(e) =>
                          setDraft({
                            ...draft,
                            linkedSkills: e.target.checked
                              ? [...draft.linkedSkills, name]
                              : draft.linkedSkills.filter((s) => s !== name),
                          })
                        }
                      />
                      {name}
                    </label>
                  ))}
                </div>
              </div>
            )}
            {error && (
              <p role="alert" className="text-caption text-danger">
                {error}
              </p>
            )}
          </fieldset>
          <DialogFooter>
            <Button
              type="button"
              variant="neutral"
              disabled={saving}
              onClick={onClose}
            >
              {t("common.cancel")}
            </Button>
            <Button type="submit" variant="solid" disabled={saving}>
              {saving && <Loader2 className="h-4 w-4 animate-spin" />}
              {t("common.save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
