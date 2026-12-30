import { useI18n } from "../../i18n";
import type {
  AppStatus,
  SettingsConfig,
  StorageDirectoriesStatus,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../../lib/types";
import type { StorageAppearanceTab } from "./settingsState";
import { AppearanceTab } from "./storage/AppearanceTab";
import { StorageDirectoriesTab } from "./storage/StorageDirectoriesTab";

interface StorageAppearanceSubviewProps {
  activeTab: StorageAppearanceTab;
  onTabChange: (tab: StorageAppearanceTab) => void;
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  status?: AppStatus | null;
  storageDirs: StorageDirectoriesStatus | null;
  loadingStorageDirs: boolean;
  pickingStorageDir: boolean;
  editingStoragePathOpen: boolean;
  editingStoragePath: string;
  switchingDir: boolean;
  pendingRestartNotice: string | null;
  restartingApp: boolean;
  newCorpusDir: string;
  newSkillDir: string;
  pickingCorpusDir: boolean;
  pickingSkillDir: boolean;
  saving: boolean;
  appearance: UiPrefsConfig | null;
  uiFontCustomOpen: boolean;
  uiFontCustomDraft: string;
  widgetFontCustomOpen: boolean;
  widgetFontCustomDraft: string;
  widgetIntervalDraft: string;
  onRefreshStorageDirs: () => void;
  onPickStorageDir: () => void;
  onToggleEditStoragePath: (open: boolean, initialValue?: string) => void;
  onChangeEditingStoragePath: (value: string) => void;
  onOpenStorageSwitchModal: (rawTargetPath: string | null) => void;
  onRestartApp: () => void;
  onChangeNewCorpusDir: (value: string) => void;
  onPickCorpusDir: () => void;
  onAddCorpusDir: (rawPath: string) => void;
  onRemoveCorpusDir: (idx: number) => void;
  onChangeNewSkillDir: (value: string) => void;
  onPickSkillDir: () => void;
  onAddSkillDir: (rawPath: string) => void;
  onRemoveSkillDir: (idx: number) => void;
  onApplyAppearancePatch: (
    patch: UiAppearanceUpdateRequest,
    successMessage?: string
  ) => Promise<void>;
  onChangeUiFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetIntervalDraft: (raw: string) => void;
  onBlurWidgetIntervalDraft: () => void;
  onNotify?: (msg: string) => void;
}

export function StorageAppearanceSubview({
  activeTab,
  onTabChange,
  settings,
  loadingSettings,
  status = null,
  ...rest
}: StorageAppearanceSubviewProps) {
  const { t } = useI18n();

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label={t("settingsCore.storage.tabsAria")}>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "corpus"}
            onClick={() => onTabChange("corpus")}
            className="segmented-item"
          >
            {t("settingsCore.storage.tabCorpus")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "appearance"}
            onClick={() => onTabChange("appearance")}
            className="segmented-item"
          >
            {t("settingsCore.storage.tabAppearance")}
          </button>
        </div>
      </div>

      {activeTab === "corpus" && !settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings
            ? t("settingsCore.storage.loadingSettings")
            : t("settingsCore.storage.noSettings")}
        </div>
      )}
      {activeTab === "corpus" && settings && (
        <StorageDirectoriesTab settings={settings} status={status} {...rest} />
      )}
      {activeTab === "appearance" && <AppearanceTab {...rest} />}
    </div>
  );
}
