import { X } from "lucide-react";
import { useI18n, type TranslationKey } from "../i18n";
import { formatShortcut } from "../lib/desktopShell";
import { Modal } from "./Modal";

interface ShortcutHelpModalProps {
  open: boolean;
  onClose: () => void;
}

interface ShortcutRow {
  keys: string[];
  labelKey: TranslationKey;
  range?: boolean;
}

const GROUP_DEFS: Array<{ titleKey: TranslationKey; items: ShortcutRow[] }> = [
  {
    titleKey: "chrome.shortcuts.group.global",
    items: [
      { keys: ["Mod+K"], labelKey: "chrome.shortcuts.item.openPalette" },
      { keys: ["Mod+1", "Mod+5"], labelKey: "chrome.shortcuts.item.switchWorkspaces", range: true },
      { keys: ["Mod+,"], labelKey: "chrome.shortcuts.item.openSettings" },
      { keys: ["Mod+\\"], labelKey: "chrome.shortcuts.item.toggleSidebar" },
      { keys: ["Mod+["], labelKey: "chrome.shortcuts.item.navBack" },
      { keys: ["Mod+]"], labelKey: "chrome.shortcuts.item.navForward" },
      { keys: ["Mod+F"], labelKey: "chrome.shortcuts.item.focusSearch" },
      { keys: ["?"], labelKey: "chrome.shortcuts.item.toggleHelp" },
    ],
  },
  {
    titleKey: "chrome.shortcuts.group.feed",
    items: [
      { keys: ["J", "↓"], labelKey: "chrome.shortcuts.item.nextArticle" },
      { keys: ["K", "↑"], labelKey: "chrome.shortcuts.item.prevArticle" },
      { keys: ["N"], labelKey: "chrome.shortcuts.item.nextUnread" },
      { keys: ["U"], labelKey: "chrome.shortcuts.item.toggleUnread" },
      { keys: ["Z"], labelKey: "chrome.shortcuts.item.toggleZen" },
      { keys: ["1", "2", "3", "4"], labelKey: "chrome.shortcuts.item.feedback" },
      { keys: ["S"], labelKey: "chrome.shortcuts.item.bookmark" },
      { keys: ["M"], labelKey: "chrome.shortcuts.item.toggleRead" },
      { keys: ["C"], labelKey: "chrome.shortcuts.item.copyLink" },
      { keys: ["T"], labelKey: "chrome.shortcuts.item.toggleTranslate" },
      { keys: ["O"], labelKey: "chrome.shortcuts.item.openBrowser" },
      { keys: ["A"], labelKey: "chrome.shortcuts.item.askChat" },
      { keys: ["W"], labelKey: "chrome.shortcuts.item.sendStudio" },
      { keys: ["I"], labelKey: "chrome.shortcuts.item.viewFilterLog" },
    ],
  },
  {
    titleKey: "chrome.shortcuts.group.wikiChat",
    items: [
      { keys: ["↑", "↓"], labelKey: "chrome.shortcuts.item.wikiNav" },
      { keys: ["Mod+N"], labelKey: "chrome.shortcuts.item.newChatStudio" },
      { keys: ["/"], labelKey: "chrome.shortcuts.item.slashSkill" },
      { keys: ["@"], labelKey: "chrome.shortcuts.item.mentionRef" },
      { keys: ["Enter"], labelKey: "chrome.shortcuts.item.sendMessage" },
      { keys: ["Esc"], labelKey: "chrome.shortcuts.item.abortModal" },
    ],
  },
  {
    titleKey: "chrome.shortcuts.group.studioProfile",
    items: [
      { keys: ["Mod+S"], labelKey: "chrome.shortcuts.item.saveDraft" },
      { keys: ["Enter"], labelKey: "chrome.shortcuts.item.submitInline" },
      { keys: ["Mod+Enter"], labelKey: "chrome.shortcuts.item.submitStance" },
      { keys: ["Esc"], labelKey: "chrome.shortcuts.item.cancelInline" },
    ],
  },
];

function formatKeyToken(token: string): string {
  if (token.includes("Mod+")) return formatShortcut(token);
  return token;
}

export function ShortcutHelpModal({ open, onClose }: ShortcutHelpModalProps) {
  const { t } = useI18n();
  if (!open) return null;
  return (
    <Modal labelledBy="shortcut-help-title" onDismiss={onClose} dismissOnBackdrop>
      <div
        tabIndex={-1}
        autoFocus
        className="w-full max-w-[700px] overflow-hidden rounded-[8px] border shadow-xl outline-none"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border-strong)",
        }}
      >
        <div
          className="flex items-center justify-between gap-2 border-b px-4 py-2.5"
          style={{ borderColor: "var(--border)" }}
        >
          <div className="min-w-0">
            <h2 id="shortcut-help-title" className="truncate text-[14px] font-semibold">
              {t("shell.menu.openShortcuts")}
            </h2>
            <p className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
              {t("chrome.shortcuts.subtitle")}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="btn-base btn-ghost btn-sm shrink-0"
            aria-label={t("chrome.shortcuts.closeAria")}
          >
            <X size={14} />
          </button>
        </div>

        <div className="scroll-region grid max-h-[540px] grid-cols-1 items-start gap-3.5 p-4 sm:grid-cols-2">
          {GROUP_DEFS.map((group) => (
            <section
              key={group.titleKey}
              className="rounded-[6px] border p-3"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
              }}
            >
              <h3
                className="mb-2 text-[12px] font-semibold"
                style={{ color: "var(--ink)" }}
              >
                {t(group.titleKey)}
              </h3>
              <ul className="m-0 list-none space-y-1.5 p-0 text-[12px]">
                {group.items.map((item) => (
                  <li
                    key={item.labelKey}
                    className="flex items-center justify-between gap-2"
                  >
                    <span className="min-w-0" style={{ color: "var(--ink-secondary)" }}>
                      {t(item.labelKey)}
                    </span>
                    <span className="flex shrink-0 items-center gap-1">
                      {item.keys.map((k, idx) => (
                        <span key={k} className="inline-flex items-center gap-1">
                          {idx > 0 && (
                            <span className="text-[10px]" style={{ color: "var(--ink-muted)" }}>
                              {item.range ? "–" : "/"}
                            </span>
                          )}
                          <kbd className="kbd-hint">{formatKeyToken(k)}</kbd>
                        </span>
                      ))}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </div>
      </div>
    </Modal>
  );
}
