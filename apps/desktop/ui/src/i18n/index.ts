import {
  createContext,
  createElement,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { setActiveContentProfileLocale } from "../lib/contentProfiles";
import { getUiAppearance, onUiPrefsUpdated, updateUiAppearance } from "../lib/ipc";
import {
  LOCALE_STORAGE_KEY,
  createTranslator,
  defaultZhTranslator,
  detectBrowserLocale,
  formatDateTime,
  formatNumber,
  normalizeLocalePreference,
  type LocalePreference,
  type SupportedLocale,
  type TranslateFn,
} from "./core";

export {
  LOCALE_REGISTRY,
  LOCALE_STORAGE_KEY,
  createTranslator,
  defaultZhTranslator,
  detectBrowserLocale,
  formatBackendError,
  formatDateTime,
  formatMessage,
  formatNumber,
  localizeBackendMessage,
  normalizeLocalePreference,
  resolveEffectiveLocale,
  resolveStageLabel,
  resolveSystemLocale,
  type LocalePreference,
  type SupportedLocale,
  type TranslateFn,
  type TranslateParams,
  type TranslationKey,
} from "./core";

function readStoredPreference(): LocalePreference {
  try {
    if (typeof window === "undefined" || !window.localStorage) return "auto";
    return normalizeLocalePreference(window.localStorage.getItem(LOCALE_STORAGE_KEY));
  } catch {
    return "auto";
  }
}

function writeStoredPreference(pref: LocalePreference): void {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      window.localStorage.setItem(LOCALE_STORAGE_KEY, pref);
    }
  } catch {
    // ignore storage errors
  }
}

function syncDocumentLang(locale: SupportedLocale): void {
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.lang = locale;
  }
}

export interface I18nContextValue {
  locale: SupportedLocale;
  preference: LocalePreference;
  setPreference: (next: LocalePreference) => Promise<void>;
  t: TranslateFn;
  formatDateTime: (value: Date | number | string, options?: Intl.DateTimeFormatOptions) => string;
  formatNumber: (value: number, options?: Intl.NumberFormatOptions) => string;
}

const I18nContext = createContext<I18nContextValue>({
  locale: "zh-CN",
  preference: "auto",
  setPreference: async () => undefined,
  t: defaultZhTranslator,
  formatDateTime: (value, options) => formatDateTime("zh-CN", value, options),
  formatNumber: (value, options) => formatNumber("zh-CN", value, options),
});

export function I18nProvider({ children }: { children: ReactNode }) {
  const [preference, setPreferenceState] = useState<LocalePreference>(() => readStoredPreference());
  const [systemLocale, setSystemLocale] = useState<SupportedLocale>(() => detectBrowserLocale());
  const prefRef = useRef<LocalePreference>(preference);
  prefRef.current = preference;

  const locale: SupportedLocale = preference === "auto" ? systemLocale : preference;

  useEffect(() => {
    syncDocumentLang(locale);
    setActiveContentProfileLocale(locale);
  }, [locale]);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onLanguageChange = () => {
      if (prefRef.current === "auto") {
        setSystemLocale(detectBrowserLocale());
      }
    };
    window.addEventListener("languagechange", onLanguageChange);
    return () => window.removeEventListener("languagechange", onLanguageChange);
  }, []);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const applyBackendPreference = (raw: string | undefined) => {
      const normalized = normalizeLocalePreference(raw);
      writeStoredPreference(normalized);
      setPreferenceState(normalized);
      if (normalized === "auto") {
        setSystemLocale(detectBrowserLocale());
      }
    };
    getUiAppearance()
      .then((prefs) => {
        if (!disposed) applyBackendPreference(prefs.locale);
      })
      .catch(() => {
        // Keep localStorage/auto fallback when running before backend is ready.
      });
    onUiPrefsUpdated((prefs) => {
      if (!disposed) applyBackendPreference(prefs.locale);
    })
      .then((stop) => {
        if (disposed) stop();
        else unlisteners.push(stop);
      })
      .catch(() => {
        // ignore subscription errors
      });
    return () => {
      disposed = true;
      for (const stop of unlisteners) stop();
    };
  }, []);

  const setPreference = useCallback(async (next: LocalePreference) => {
    const prev = prefRef.current;
    const normalized = normalizeLocalePreference(next);
    prefRef.current = normalized;
    writeStoredPreference(normalized);
    setPreferenceState(normalized);
    const nextLocale = normalized === "auto" ? detectBrowserLocale() : normalized;
    if (normalized === "auto") {
      setSystemLocale(nextLocale);
    }
    syncDocumentLang(nextLocale);
    setActiveContentProfileLocale(nextLocale);
    try {
      await updateUiAppearance({ locale: normalized });
    } catch (err) {
      prefRef.current = prev;
      writeStoredPreference(prev);
      setPreferenceState(prev);
      const revertedLocale = prev === "auto" ? detectBrowserLocale() : prev;
      syncDocumentLang(revertedLocale);
      setActiveContentProfileLocale(revertedLocale);
      throw err;
    }
  }, []);

  const t = useMemo(() => createTranslator(locale), [locale]);
  const boundFormatDateTime = useCallback(
    (value: Date | number | string, options?: Intl.DateTimeFormatOptions) =>
      formatDateTime(locale, value, options),
    [locale]
  );
  const boundFormatNumber = useCallback(
    (value: number, options?: Intl.NumberFormatOptions) => formatNumber(locale, value, options),
    [locale]
  );

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      preference,
      setPreference,
      t,
      formatDateTime: boundFormatDateTime,
      formatNumber: boundFormatNumber,
    }),
    [locale, preference, setPreference, t, boundFormatDateTime, boundFormatNumber]
  );

  return createElement(I18nContext.Provider, { value }, children);
}

export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
