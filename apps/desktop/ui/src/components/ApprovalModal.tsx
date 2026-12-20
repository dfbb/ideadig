import { useEffect } from "react";
import { ShieldAlert } from "lucide-react";
import type { PiApprovalRequestEvent } from "../lib/types";

interface ApprovalModalProps {
  request: PiApprovalRequestEvent | null;
  onRespond: (requestId: string, approved: boolean) => void;
}

export function ApprovalModal({ request, onRespond }: ApprovalModalProps) {
  useEffect(() => {
    if (!request) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onRespond(request.request_id, false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [request, onRespond]);

  if (!request) return null;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="approval-modal-title"
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ backgroundColor: "rgba(15, 17, 21, 0.45)" }}
    >
      <div
        className="w-full max-w-[460px] rounded-[8px] border p-4 shadow-lg"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <div className="mb-2 flex items-center gap-2">
          <ShieldAlert size={16} style={{ color: "var(--warning)" }} />
          <h2 id="approval-modal-title" className="font-semibold" style={{ fontSize: "14px" }}>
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
    </div>
  );
}
