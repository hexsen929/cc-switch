import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  magpiePackageHtmlApi,
  type MagpieNpmPackageDetails,
} from "@/lib/api/magpiePackageHtml";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

interface MagpiePluginDetailsDialogProps {
  packageName: string | null;
  onOpenChange: (open: boolean) => void;
  onInstallRequest: (packageName: string, version: string) => void;
}

const NPM_NAME = /^(?:@[a-z0-9][a-z0-9._~-]*\/)?[a-z0-9][a-z0-9._~-]*$/;

export function MagpiePluginDetailsDialog({
  packageName,
  onOpenChange,
  onInstallRequest,
}: MagpiePluginDetailsDialogProps) {
  const { t } = useTranslation();
  const [details, setDetails] = useState<MagpieNpmPackageDetails | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    let current = true;
    setDetails(null);
    setError("");
    if (!packageName) {
      setLoading(false);
      return () => {
        current = false;
      };
    }
    if (!NPM_NAME.test(packageName) || packageName.length > 214) {
      setLoading(false);
      setError(t("providerPlugins.magpieOpenPluginInvalid"));
      return () => {
        current = false;
      };
    }
    setLoading(true);
    void magpiePackageHtmlApi
      .npmPackageDetails(packageName)
      .then((result) => {
        if (current) setDetails(result);
      })
      .catch(() => {
        if (current) setError(t("providerPlugins.magpieOpenPluginUnavailable"));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [packageName, t]);

  return (
    <Dialog open={packageName !== null} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-3xl" zIndex="top">
        <DialogHeader>
          <DialogTitle>
            {details?.name ??
              packageName ??
              t("providerPlugins.magpiePluginDetails")}
          </DialogTitle>
          <DialogDescription>
            {t("providerPlugins.magpiePluginDetailsDescription")}
          </DialogDescription>
        </DialogHeader>
        <div className="min-h-0 space-y-3 overflow-y-auto px-5 pb-2">
          {loading && (
            <p className="text-sm text-fg-2">
              {t("providerPlugins.magpiePluginDetailsLoading")}
            </p>
          )}
          {error && <p className="text-sm text-danger">{error}</p>}
          {details && (
            <>
              <div className="grid gap-2 rounded-panel border border-border bg-subtle p-3 text-sm sm:grid-cols-2">
                <p className="break-all">
                  <span className="font-medium">
                    {t("providerPlugins.packageVersion")}
                  </span>{" "}
                  {details.version ?? "—"}
                </p>
                <p className="break-all">
                  <span className="font-medium">
                    {t("providerPlugins.magpiePackagePublisher")}
                  </span>{" "}
                  {details.publisher ?? "—"}
                </p>
                <p className="break-all">
                  <span className="font-medium">
                    {t("providerPlugins.magpiePackageLicense")}
                  </span>{" "}
                  {details.license ?? "—"}
                </p>
                <p className="break-all">
                  <span className="font-medium">
                    {t("providerPlugins.magpiePackageRepository")}
                  </span>{" "}
                  {details.repository ?? "—"}
                </p>
                {details.description && (
                  <p className="sm:col-span-2">{details.description}</p>
                )}
                {details.homepage && (
                  <p className="break-all sm:col-span-2">
                    <span className="font-medium">
                      {t("providerPlugins.magpiePackageHomepage")}
                    </span>{" "}
                    {details.homepage}
                  </p>
                )}
              </div>
              {details.readme ? (
                <section className="space-y-1">
                  <h3 className="text-sm font-medium">
                    {t("providerPlugins.magpiePackageReadme")}
                  </h3>
                  {details.readmeTruncated && (
                    <p className="text-xs text-fg-2">
                      {t("providerPlugins.magpiePackageReadmeTruncated")}
                    </p>
                  )}
                  <pre className="max-h-[44vh] overflow-auto whitespace-pre-wrap rounded-panel border border-border bg-app p-3 font-mono text-xs leading-relaxed text-fg-1">
                    {details.readme}
                  </pre>
                </section>
              ) : (
                !loading && (
                  <p className="text-sm text-fg-2">
                    {t("providerPlugins.magpiePackageReadmeUnavailable")}
                  </p>
                )
              )}
            </>
          )}
        </div>
        <DialogFooter className="gap-2 border-t border-border px-5 pt-3">
          <Button variant="neutral" onClick={() => onOpenChange(false)}>
            {t("common.close")}
          </Button>
          {packageName && (
            <Button
              variant="solid"
              disabled={!details?.version}
              onClick={() =>
                details?.version &&
                onInstallRequest(packageName, details.version)
              }
            >
              {t("providerPlugins.magpieContinueToInstall")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
