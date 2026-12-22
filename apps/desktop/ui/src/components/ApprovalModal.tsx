import { Modal } from "./Modal";
import { ShieldAlert } from "lucide-react";
import type { PiApprovalRequestEvent } from "../lib/types";

interface ApprovalModalProps {
  request: PiApprovalRequestEvent | null;
  onRespond: (requestId: string, approved: boolean) => void;
}

export function ApprovalModal({ request, onRespond }: ApprovalModalProps) {
  if (!request) return null;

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
            Pi Agent 工具执行确认
          </h2>
        </div>

        <p className="mb-3 text-[13px]" style={{ color: "var(--ink-secondary)" }}>
          会话请求调用工具 <code className="selectable font-mono">{request.tool_name}</code>。{request.reason}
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
            拒绝执行
          </button>
          <button
            type="button"
            onClick={() => onRespond(request.request_id, true)}
            className="btn-base btn-primary"
          >
            允许本次执行
          </button>
        </div>
      </div>
    </Modal>
  );
}
