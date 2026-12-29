import { Modal } from "./Modal";
import { ShieldAlert } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../i18n";
import type { PiApprovalRequestEvent } from "../lib/types";

interface ApprovalModalProps {
  request: PiApprovalRequestEvent | null;
  onRespond: (requestId: string, approved: boolean) => void;
}

export function ApprovalModal({ request, onRespond }: ApprovalModalProps) {
  const { t } = useI18n();
  if (!request) return null;

  const [requestBefore, requestAfter = ""] = t("chrome.approval.requestTool", {
    tool: "\u0000",
  }).split("\u0000");
  const localizedReason = request.reason ? localizeBackendMessage(request.reason, t) : "";

  return (
    <Modal labelledBy="approval-modal-title" onDismiss={() => onRespond(request.request_id, false)}>
      <div
        className="w-full max-w-[460px] rounded-[8px] border p-4 shadow-lg"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <div className="mb-2 flex items-center gap-2">
          <ShieldAlert size={16} style={{ color: "var(--warning)" }} />
          <h2 id="approval-modal-title" className="text-[14px] font-semibold">
            {t("chrome.approval.title")}
          </h2>
        </div>

        <p className="mb-3 text-[13px]" style={{ color: "var(--ink-secondary)" }}>
          {requestBefore}
          <code className="selectable font-mono">{request.tool_name}</code>
          {requestAfter}
          {localizedReason}
        </p>

        <pre
          className="selectable mb-4 max-h-[180px] overflow-auto rounded-[5px] border p-2.5 text-[12px]"
          style={{
            backgroundColor: "var(--bg-canvas)",
            borderColor: "var(--border)",
            fontFamily: "var(--font-mono)",
          }}
        >
          {request.args_preview}
        </pre>

        <div className="flex items-center justify-end gap-2">
          <button
            type="button"
            onClick={() => onRespond(request.request_id, false)}
            className="btn-base btn-secondary"
          >
            {t("chrome.approval.deny")}
          </button>
          <button
            type="button"
            onClick={() => onRespond(request.request_id, true)}
            className="btn-base btn-primary"
          >
            {t("chrome.approval.allow")}
          </button>
        </div>
      </div>
    </Modal>
  );
}
