import type { NotifyFn } from "../../App";
import { Modal } from "../../components/Modal";
import { formatBackendError, type TranslateFn } from "../../i18n";
import { formatShortcut } from "../../lib/desktopShell";

interface WikiUploadModalProps {
  uploading: boolean;
  uploadFileName: string;
  uploadContent: string;
  hasDraft: boolean;
  onFileNameChange: (value: string) => void;
  onContentChange: (value: string) => void;
  onUploadingChange: (value: boolean) => void;
  onClearDraft: () => void;
  onClose: () => void;
  onSubmit: () => void;
  onNotify: NotifyFn;
  t: TranslateFn;
}

export function WikiUploadModal({
  uploading,
  uploadFileName,
  uploadContent,
  hasDraft,
  onFileNameChange,
  onContentChange,
  onUploadingChange,
  onClearDraft,
  onClose,
  onSubmit,
  onNotify,
  t,
}: WikiUploadModalProps) {
  return (
    <Modal
      labelledBy="upload-doc-title"
      dismissOnBackdrop={!uploading}
      onDismiss={() => { if (!uploading) onClose(); }}
    >
      <div
        className="w-full max-w-[540px] rounded-[8px] border p-4 shadow-lg"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
        onDragOver={(e) => e.preventDefault()}
        onDrop={async (e) => {
          e.preventDefault();
          if (uploading) return;
          const file = e.dataTransfer.files?.[0];
          if (!file) return;
          try {
            const text = await file.text();
            onFileNameChange(file.name);
            onContentChange(text);
          } catch (err) {
            onNotify(
              t("wiki.notify.readDropFileFailed", {
                error: formatBackendError(err, t),
              }),
              true
            );
          }
        }}
      >
        <h2 id="upload-doc-title" className="mb-1 text-[14px] font-semibold">
          {t("wiki.upload.title")}
        </h2>
        <p className="mb-3 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
          {t("wiki.upload.desc")}
        </p>

        <div className="mb-2.5 flex items-center gap-2">
          <input
            type="text"
            aria-label={t("wiki.upload.fileNameAria")}
            disabled={uploading}
            value={uploadFileName}
            onChange={(e) => onFileNameChange(e.target.value)}
            placeholder={t("wiki.upload.fileNamePlaceholder")}
            spellCheck={false}
            autoComplete="off"
            className="input-desktop flex-1"
          />
          <label className="btn-base btn-secondary focus-within:outline-2 focus-within:outline-[var(--accent)]">
            <span>{t("wiki.upload.chooseFile")}</span>
            <input
              type="file"
              disabled={uploading}
              accept=".md,.txt"
              className="sr-only"
              onChange={async (e) => {
                const file = e.target.files?.[0];
                if (!file) return;
                onUploadingChange(true);
                try {
                  const text = await file.text();
                  onFileNameChange(file.name);
                  onContentChange(text);
                } catch (err) {
                  onNotify(
                    t("wiki.notify.readFileFailed", {
                      error: formatBackendError(err, t),
                    }),
                    true
                  );
                } finally {
                  onUploadingChange(false);
                }
              }}
            />
          </label>
        </div>

        <textarea
          aria-label={t("wiki.upload.contentAria")}
          disabled={uploading}
          value={uploadContent}
          onChange={(e) => onContentChange(e.target.value)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !uploading) {
              e.preventDefault();
              onSubmit();
            }
          }}
          rows={8}
          placeholder={t("wiki.upload.contentPlaceholder", { shortcut: formatShortcut("Mod+Enter") })}
          className="textarea-desktop mb-3 w-full resize-y"
        />

        <div className="flex items-center justify-between gap-2">
          <div>
            {hasDraft && (
              <button
                type="button"
                disabled={uploading}
                onClick={onClearDraft}
                className="btn-base btn-ghost btn-sm"
                style={{ color: "var(--danger)" }}
              >
                {t("wiki.upload.clearDraft")}
              </button>
            )}
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={uploading}
              onClick={onClose}
              className="btn-base btn-secondary"
            >
              {hasDraft ? t("wiki.upload.continueLater") : t("common.cancel")}
            </button>
            <button
              type="button"
              disabled={uploading || !uploadFileName.trim() || !uploadContent.trim()}
              onClick={onSubmit}
              className="btn-base btn-primary"
            >
              {uploading ? t("wiki.upload.submitting") : t("wiki.upload.submit")}
            </button>
          </div>
        </div>
      </div>
    </Modal>
  );
}
