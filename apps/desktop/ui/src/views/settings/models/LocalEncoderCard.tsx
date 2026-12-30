import { AlertTriangle, CheckCircle2, Cpu } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import type { ApiConnectivityResult } from "../../../lib/types";

export interface LocalEncoderCardProps {
  connectivity: ApiConnectivityResult | null;
}

export function LocalEncoderCard({ connectivity }: LocalEncoderCardProps) {
  const { t } = useI18n();
  return (
      <section
        className="space-y-2 rounded-[6px] border p-4"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5">
            <Cpu size={14} style={{ color: "var(--accent)" }} />
            <h3 className="text-[13px] font-semibold">
              {t("settingsSub.models.embedder.title")}
            </h3>
          </div>
          {connectivity && (
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium tabular-nums"
              style={{
                borderColor: connectivity.embedder_ok ? "var(--success)" : "var(--danger)",
                backgroundColor: connectivity.embedder_ok
                  ? "var(--success-soft)"
                  : "var(--danger-soft)",
                color: connectivity.embedder_ok ? "var(--success)" : "var(--danger)",
              }}
            >
              {connectivity.embedder_ok ? <CheckCircle2 size={11} /> : <AlertTriangle size={11} />}
              <span>
                {connectivity.embedder_ok
                  ? t("settingsSub.models.embedder.ready")
                  : t("settingsSub.models.embedder.error")}
                {connectivity.embedder_latency_ms !== null
                  ? ` · ${connectivity.embedder_latency_ms}ms`
                  : ""}
              </span>
            </span>
          )}
        </div>
        <p className="text-[12px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
          {t("settingsSub.models.embedder.descPrefix")}
          <code className="font-mono text-[11.5px]">blink-multilingual-64M-int8</code>
          {t("settingsSub.models.embedder.descMid")}
          <strong>{t("shell.pipeline.stage.vector_prefilter")}</strong>
          {t("settingsSub.models.embedder.descSuffix")}
        </p>
        {connectivity && (
          <div
            className="selectable rounded-[4px] border px-2.5 py-1.5 font-mono text-[11.5px]"
            style={{
              borderColor: "var(--border)",
              backgroundColor: "var(--bg-surface)",
              color: "var(--ink-secondary)",
            }}
          >
            {localizeBackendMessage(connectivity.embedder_message, t)}
          </div>
        )}
      </section>
  );
}
