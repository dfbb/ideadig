import { useSyncExternalStore } from "react";
import { Modal } from "../../components/Modal";
import type { TranslateFn } from "../../i18n";
import type { WikiPageSummary, WikiStructuralRepair } from "../../lib/types";
import type { WikiConsolidationController } from "./wikiConsolidationController";

interface WikiConsolidateModalProps {
  controller: WikiConsolidationController;
  pagesById: ReadonlyMap<string, WikiPageSummary>;
  onClose: () => void;
  onApply: () => void;
  t: TranslateFn;
}

export function WikiConsolidateModal({
  controller,
  pagesById,
  onClose,
  onApply,
  t,
}: WikiConsolidateModalProps) {
  const snapshot = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
    controller.getSnapshot
  );

  const scanning = snapshot.phase === "scanning";
  const applying = snapshot.phase === "applying";
  const plan = snapshot.plan;
  const selectedCount = snapshot.selectedRepairIds.size + snapshot.selectedGroupIds.size;

  const titleOf = (slug: string) => pagesById.get(slug)?.title ?? slug;

  const renderRepairLabel = (repair: WikiStructuralRepair) => {
    if (repair.kind === "move_slug") {
      return t("wiki.consolidate.repair.moveSlug", {
        from: repair.slug,
        to: repair.target_slug ?? repair.slug,
      });
    }
    if (repair.kind === "related_block") {
      return t("wiki.consolidate.repair.relatedBlock", { slug: titleOf(repair.slug) });
    }
    return t("wiki.consolidate.repair.duplicateLocator", { slug: titleOf(repair.slug) });
  };

  const semanticNotice =
    plan?.semantic_status === "embedder_unavailable"
      ? t("wiki.consolidate.semantic.embedderUnavailable")
      : plan?.semantic_status === "llm_failed"
        ? t("wiki.consolidate.semantic.llmFailed")
        : null;

  const showEmpty =
    !scanning &&
    plan !== null &&
    plan.semantic_status === "complete" &&
    plan.structural_repairs.length === 0 &&
    plan.merge_groups.length === 0;

  return (
    <Modal
      labelledBy="consolidate-wiki-title"
      dismissOnBackdrop={!applying}
      onDismiss={() => {
        if (!applying) onClose();
      }}
    >
      <div
        className="w-full max-w-[600px] rounded-[8px] border p-4 shadow-lg"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <h2 id="consolidate-wiki-title" className="mb-1 text-[14px] font-semibold">
          {t("wiki.consolidate.title")}
        </h2>
        <p className="mb-3 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
          {t("wiki.consolidate.desc")}
        </p>

        {snapshot.error && (
          <div
            role="alert"
            className="mb-3 rounded-[6px] border px-2.5 py-2 text-[12px]"
            style={{
              borderColor: "var(--danger)",
              color: "var(--danger)",
              backgroundColor: "var(--bg-subtle)",
            }}
          >
            {t("wiki.consolidate.error", { error: snapshot.error })}
          </div>
        )}

        {semanticNotice && (
          <div
            className="mb-3 rounded-[6px] border px-2.5 py-2 text-[12px]"
            style={{
              borderColor: "var(--border)",
              color: "var(--ink-secondary)",
              backgroundColor: "var(--bg-subtle)",
            }}
          >
            {semanticNotice}
          </div>
        )}

        <div className="scroll-region mb-3 max-h-[360px] space-y-3 overflow-y-auto pr-1">
          {scanning ? (
            <div className="py-6 text-center text-[12.5px]" style={{ color: "var(--ink-muted)" }}>
              {t("wiki.consolidate.scanning")}
            </div>
          ) : showEmpty ? (
            <div className="py-6 text-center text-[12.5px]" style={{ color: "var(--ink-muted)" }}>
              {t("wiki.consolidate.empty")}
            </div>
          ) : plan ? (
            <>
              {plan.structural_repairs.length > 0 && (
                <section className="space-y-1.5">
                  <h3
                    className="text-[11.5px] font-semibold"
                    style={{ color: "var(--ink-muted)" }}
                  >
                    {t("wiki.consolidate.repairs")}
                  </h3>
                  <div className="space-y-1">
                    {plan.structural_repairs.map((repair) => {
                      const title = pagesById.get(repair.slug)?.title;
                      return (
                        <label
                          key={repair.repair_id}
                          className="flex cursor-pointer items-start gap-2 rounded-[6px] border px-2.5 py-2 text-[12.5px]"
                          style={{
                            borderColor: "var(--border)",
                            backgroundColor: "var(--bg-canvas)",
                          }}
                        >
                          <input
                            type="checkbox"
                            className="mt-0.5 shrink-0"
                            disabled={applying}
                            checked={snapshot.selectedRepairIds.has(repair.repair_id)}
                            onChange={() => controller.toggleRepair(repair.repair_id)}
                          />
                          <span className="min-w-0 flex-1 space-y-0.5 [overflow-wrap:anywhere]">
                            {repair.kind === "move_slug" && title && title !== repair.slug && (
                              <div className="font-medium" style={{ color: "var(--ink)" }}>
                                {title}
                              </div>
                            )}
                            <div>{renderRepairLabel(repair)}</div>
                          </span>
                        </label>
                      );
                    })}
                  </div>
                </section>
              )}

              {plan.merge_groups.length > 0 && (
                <section className="space-y-1.5">
                  <h3
                    className="text-[11.5px] font-semibold"
                    style={{ color: "var(--ink-muted)" }}
                  >
                    {t("wiki.consolidate.merges")}
                  </h3>
                  <div className="space-y-1">
                    {plan.merge_groups.map((group) => {
                      const reasonText =
                        group.reason === "slug_collision"
                          ? t("wiki.consolidate.reason.slugCollision")
                          : group.rationale;
                      return (
                        <label
                          key={group.group_id}
                          className="flex cursor-pointer items-start gap-2 rounded-[6px] border px-2.5 py-2 text-[12.5px]"
                          style={{
                            borderColor: "var(--border)",
                            backgroundColor: "var(--bg-canvas)",
                          }}
                        >
                          <input
                            type="checkbox"
                            className="mt-0.5 shrink-0"
                            disabled={applying}
                            checked={snapshot.selectedGroupIds.has(group.group_id)}
                            onChange={() => controller.toggleGroup(group.group_id)}
                          />
                          <span className="min-w-0 flex-1 space-y-0.5 [overflow-wrap:anywhere]">
                            <div className="font-medium" style={{ color: "var(--ink)" }}>
                              {t("wiki.consolidate.mergeInto", {
                                canonical: titleOf(group.canonical_slug),
                                pages: group.merge_slugs.map(titleOf).join(", "),
                              })}
                            </div>
                            {reasonText && (
                              <div className="text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
                                {reasonText}
                              </div>
                            )}
                            {group.preview_summary && (
                              <div className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                                {group.preview_summary}
                              </div>
                            )}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                </section>
              )}
            </>
          ) : null}
        </div>

        <div className="flex items-center justify-end gap-2">
          <button
            type="button"
            disabled={applying}
            onClick={onClose}
            className="btn-base btn-secondary"
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            disabled={scanning || applying}
            onClick={() => void controller.scan()}
            className="btn-base btn-secondary"
          >
            {t("wiki.consolidate.rescan")}
          </button>
          <button
            type="button"
            disabled={scanning || applying || selectedCount === 0}
            onClick={onApply}
            className="btn-base btn-primary"
          >
            {applying
              ? t("wiki.consolidate.applying")
              : t("wiki.consolidate.apply", { count: selectedCount })}
          </button>
        </div>
      </div>
    </Modal>
  );
}
