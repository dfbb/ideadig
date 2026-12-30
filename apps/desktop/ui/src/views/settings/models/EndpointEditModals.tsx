import { AlertTriangle, KeyRound } from "lucide-react";
import { Modal } from "../../../components/Modal";
import { useI18n, type TranslateFn } from "../../../i18n";
import { hasUrlOriginChanged } from "../settingsState";

export type EndpointSlot = "external_llm" | "external_asr" | "local_llm" | "local_asr";

export interface EndpointEditDraft {
  slot: EndpointSlot;
  baseUrl: string;
  model: string;
  apiKeyInput: string;
}

export interface DeeplxEditDraft {
  urlsText: string;
  tokenInput: string;
}

const DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_OPENROUTER_LLM_MODEL = "qwen/qwen4-35b-a3b:floor";
const DEFAULT_OPENROUTER_ASR_MODEL = "cohere/transcribe-2-nano:floor";

export function getEndpointMeta(t: TranslateFn): Record<
  EndpointSlot,
  {
    title: string;
    urlLabel: string;
    modelLabel: string;
    keyLabel: string;
    urlPlaceholder: string;
    modelPlaceholder: string;
    keyPlaceholder: string;
    unconfiguredKeyHint: string;
    savedMessage: string;
  }
> {
  return {
    external_llm: {
      title: t("settingsSub.models.endpoint.externalLlm.title"),
      urlLabel: "Base URL",
      modelLabel: t("settingsSub.models.endpoint.modelLabel"),
      keyLabel: "LLM API Key",
      urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
      modelPlaceholder: DEFAULT_OPENROUTER_LLM_MODEL,
      keyPlaceholder: t("settingsSub.models.endpoint.externalLlm.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.card.unconfigured"),
      savedMessage: t("settingsSub.models.endpoint.externalLlm.savedMessage"),
    },
    external_asr: {
      title: t("settingsSub.models.endpoint.externalAsr.title"),
      urlLabel: "ASR Base URL",
      modelLabel: t("settingsSub.models.endpoint.asrModelLabel"),
      keyLabel: "OpenRouter ASR API Key",
      urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
      modelPlaceholder: DEFAULT_OPENROUTER_ASR_MODEL,
      keyPlaceholder: t("settingsSub.models.endpoint.externalAsr.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.externalAsr.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.externalAsr.savedMessage"),
    },
    local_llm: {
      title: t("settingsSub.models.endpoint.localLlm.title"),
      urlLabel: "Base URL",
      modelLabel: t("settingsSub.models.endpoint.modelLabel"),
      keyLabel: t("settingsSub.models.endpoint.localLlmKeyLabel"),
      urlPlaceholder: t("settingsSub.models.endpoint.localLlm.urlPlaceholder"),
      modelPlaceholder: t("settingsSub.models.endpoint.localLlm.modelPlaceholder"),
      keyPlaceholder: t("settingsSub.models.endpoint.localLlm.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.localLlm.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.localLlm.savedMessage"),
    },
    local_asr: {
      title: t("settingsSub.models.endpoint.localAsr.title"),
      urlLabel: "ASR Base URL",
      modelLabel: t("settingsSub.models.endpoint.asrModelLabel"),
      keyLabel: t("settingsSub.models.endpoint.localAsrKeyLabel"),
      urlPlaceholder: t("settingsSub.models.endpoint.localAsr.urlPlaceholder"),
      modelPlaceholder: t("settingsSub.models.endpoint.localAsr.modelPlaceholder"),
      keyPlaceholder: t("settingsSub.models.endpoint.localAsr.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.localAsr.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.localAsr.savedMessage"),
    },
  };
}

export interface EndpointEditModalsProps {
  editingEndpoint: EndpointEditDraft | null;
  editingDeeplx: DeeplxEditDraft | null;
  deeplxTokenConfigured: boolean;
  savingModal: boolean;
  getSlotSavedState: (slot: EndpointSlot) => { baseUrl: string; model: string; keyConfigured: boolean };
  onChangeEndpoint: (updater: EndpointEditDraft | null | ((prev: EndpointEditDraft | null) => EndpointEditDraft | null)) => void;
  onChangeDeeplx: (updater: DeeplxEditDraft | null | ((prev: DeeplxEditDraft | null) => DeeplxEditDraft | null)) => void;
  onSubmitEndpoint: () => void;
  onSubmitDeeplx: () => void;
}

export function EndpointEditModals({
  editingEndpoint,
  editingDeeplx,
  deeplxTokenConfigured,
  savingModal,
  getSlotSavedState,
  onChangeEndpoint,
  onChangeDeeplx,
  onSubmitEndpoint,
  onSubmitDeeplx,
}: EndpointEditModalsProps) {
  const { t } = useI18n();
  const endpointMeta = getEndpointMeta(t);

  return (
    <>
      {/* Model Endpoint Edit Confirmation Modal */}
      {editingEndpoint && (() => {
        const meta = endpointMeta[editingEndpoint.slot];
        const savedSlot = getSlotSavedState(editingEndpoint.slot);
        const willDropKey =
          savedSlot.keyConfigured &&
          !editingEndpoint.apiKeyInput.trim() &&
          hasUrlOriginChanged(savedSlot.baseUrl, editingEndpoint.baseUrl);
        return (
          <Modal
            labelledBy="endpoint-config-modal-title"
            dismissOnBackdrop
            onDismiss={() => {
              if (!savingModal) onChangeEndpoint(null);
            }}
          >
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void onSubmitEndpoint();
              }}
              className="w-full max-w-[500px] rounded-[8px] border p-4 shadow-lg"
              style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
            >
              <h2 id="endpoint-config-modal-title" className="mb-3 text-[14px] font-semibold">
                {t("settingsSub.models.modal.editTitle", { title: meta.title })}
              </h2>
              <div className="space-y-3 text-[12px]">
                <label className="block">
                  {meta.urlLabel}
                  <input
                    type="text"
                    autoFocus
                    disabled={savingModal}
                    value={editingEndpoint.baseUrl}
                    onChange={(e) =>
                      onChangeEndpoint((prev) =>
                        prev ? { ...prev, baseUrl: e.target.value } : prev
                      )
                    }
                    spellCheck={false}
                    placeholder={meta.urlPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                <label className="block">
                  {meta.modelLabel}
                  <input
                    type="text"
                    disabled={savingModal}
                    value={editingEndpoint.model}
                    onChange={(e) =>
                      onChangeEndpoint((prev) =>
                        prev ? { ...prev, model: e.target.value } : prev
                      )
                    }
                    spellCheck={false}
                    placeholder={meta.modelPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                <label className="block">
                  <span className="flex items-center gap-1.5">
                    <KeyRound size={12} />
                    <span>
                      {t("settingsSub.models.modal.keyLabelWithHint", {
                        label: meta.keyLabel,
                        hint: savedSlot.keyConfigured
                          ? t("settingsSub.models.modal.keySavedHint")
                          : meta.unconfiguredKeyHint,
                      })}
                    </span>
                  </span>
                  <input
                    type="password"
                    disabled={savingModal}
                    value={editingEndpoint.apiKeyInput}
                    onChange={(e) =>
                      onChangeEndpoint((prev) =>
                        prev ? { ...prev, apiKeyInput: e.target.value } : prev
                      )
                    }
                    autoComplete="off"
                    placeholder={meta.keyPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                {willDropKey && (
                  <div
                    className="flex items-start gap-2 rounded-[5px] border px-2.5 py-2 text-[11.5px]"
                    style={{
                      borderColor: "var(--warning)",
                      backgroundColor: "var(--warning-soft)",
                      color: "var(--warning)",
                    }}
                  >
                    <AlertTriangle size={13} className="mt-0.5 shrink-0" />
                    <span>{t("settingsSub.models.modal.originChangedWarning")}</span>
                  </div>
                )}
              </div>
              <div className="mt-4 flex items-center justify-end gap-2">
                <button
                  type="button"
                  disabled={savingModal}
                  onClick={() => onChangeEndpoint(null)}
                  className="btn-base btn-secondary btn-sm"
                >
                  {t("common.cancel")}
                </button>
                <button
                  type="submit"
                  disabled={savingModal}
                  className="btn-base btn-primary btn-sm"
                >
                  {savingModal
                    ? t("settingsSub.models.modal.saving")
                    : t("settingsSub.models.modal.confirmSave")}
                </button>
              </div>
            </form>
          </Modal>
        );
      })()}

      {/* DeepLX Edit Confirmation Modal */}
      {editingDeeplx && (
        <Modal
          labelledBy="deeplx-config-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!savingModal) onChangeDeeplx(null);
          }}
        >
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void onSubmitDeeplx();
            }}
            className="w-full max-w-[500px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <h2 id="deeplx-config-modal-title" className="mb-3 text-[14px] font-semibold">
              {t("settingsSub.models.deeplxModal.title")}
            </h2>
            <div className="space-y-3 text-[12px]">
              <label className="block">
                {t("settingsSub.models.deeplxModal.urlsLabel")}
                <textarea
                  rows={3}
                  autoFocus
                  disabled={savingModal}
                  value={editingDeeplx.urlsText}
                  onChange={(e) =>
                    onChangeDeeplx((prev) =>
                      prev ? { ...prev, urlsText: e.target.value } : prev
                    )
                  }
                  spellCheck={false}
                  placeholder="https://deeplx.example.com/translate"
                  className="textarea-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block">
                <span className="flex items-center gap-1.5">
                  <KeyRound size={12} />
                  <span>
                    {t("settingsSub.models.modal.keyLabelWithHint", {
                      label: "DeepLX Token",
                      hint: deeplxTokenConfigured
                        ? t("settingsSub.models.modal.keySavedHint")
                        : t("settingsSub.models.deeplxModal.tokenHintUnconfigured"),
                    })}
                  </span>
                </span>
                <input
                  type="password"
                  disabled={savingModal}
                  value={editingDeeplx.tokenInput}
                  onChange={(e) =>
                    onChangeDeeplx((prev) =>
                      prev ? { ...prev, tokenInput: e.target.value } : prev
                    )
                  }
                  autoComplete="off"
                  placeholder={t("settingsSub.models.deeplxModal.tokenPlaceholder")}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <div className="mt-4 flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={savingModal}
                onClick={() => onChangeDeeplx(null)}
                className="btn-base btn-secondary btn-sm"
              >
                {t("common.cancel")}
              </button>
              <button
                type="submit"
                disabled={savingModal}
                className="btn-base btn-primary btn-sm"
              >
                {savingModal
                  ? t("settingsSub.models.modal.saving")
                  : t("settingsSub.models.modal.confirmSave")}
              </button>
            </div>
          </form>
        </Modal>
      )}
    </>
  );
}
