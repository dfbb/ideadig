import { useEffect, useMemo, useState } from "react";
import { listContentProfiles } from "./ipc";

interface CachedProfileEntry {
  id: string;
  name: string;
  display_name: string;
  display_names?: Record<string, string | undefined>;
}

let cachedEntries: CachedProfileEntry[] | null = null;
let inflightPromise: Promise<CachedProfileEntry[]> | null = null;
let cacheVersion = 0;
let activeLocale = "zh-CN";
const listeners = new Set<() => void>();

function notifyListeners(): void {
  for (const listener of listeners) {
    listener();
  }
}

export function resolveContentProfileDisplayName(
  profile: CachedProfileEntry,
  locale: string
): string {
  const map = profile.display_names;
  const pick = (key: string): string | undefined => {
    const val = map?.[key];
    return typeof val === "string" && val.trim().length > 0 ? val : undefined;
  };
  const exact = pick(locale);
  if (exact) return exact;
  if (locale === "zh-TW") {
    return pick("zh-Hant") ?? pick("zh") ?? profile.display_name ?? profile.name ?? profile.id;
  }
  if (locale === "zh-CN") {
    return pick("zh-Hans") ?? pick("zh") ?? profile.display_name ?? profile.name ?? profile.id;
  }
  if (locale === "en") {
    return pick("en") ?? (profile.name || profile.display_name || profile.id);
  }
  return profile.name || profile.display_name || profile.id;
}

function projectEntries(
  entries: CachedProfileEntry[] | null,
  locale: string
): Record<string, string> {
  if (!entries) return {};
  const next: Record<string, string> = {};
  for (const profile of entries) {
    next[profile.id] = resolveContentProfileDisplayName(profile, locale);
  }
  return next;
}

function fetchProfileEntries(): Promise<CachedProfileEntry[]> {
  if (cachedEntries) return Promise.resolve(cachedEntries);
  if (inflightPromise) return inflightPromise;

  const requestVersion = cacheVersion;
  inflightPromise = listContentProfiles()
    .then((state) => {
      const next: CachedProfileEntry[] = state.profiles.map((profile) => ({
        id: profile.id,
        name: profile.name,
        display_name: profile.display_name,
        display_names: profile.display_names,
      }));
      if (cacheVersion === requestVersion) {
        cachedEntries = next;
      }
      return next;
    })
    .finally(() => {
      if (cacheVersion === requestVersion) {
        inflightPromise = null;
      }
    });

  return inflightPromise;
}

export function setActiveContentProfileLocale(locale: string): void {
  if (!locale || activeLocale === locale) return;
  activeLocale = locale;
  notifyListeners();
}

export function invalidateContentProfileNames(): void {
  cacheVersion += 1;
  cachedEntries = null;
  inflightPromise = null;
  notifyListeners();
}

export function useContentProfileNames(locale?: string): Record<string, string> {
  const [entries, setEntries] = useState<CachedProfileEntry[] | null>(() => cachedEntries);
  const [version, setVersion] = useState(cacheVersion);
  const [globalLocale, setGlobalLocale] = useState(activeLocale);

  useEffect(() => {
    const onChange = () => {
      setVersion(cacheVersion);
      setGlobalLocale(activeLocale);
    };
    listeners.add(onChange);
    return () => {
      listeners.delete(onChange);
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    fetchProfileEntries()
      .then((list) => {
        if (!cancelled) setEntries(list);
      })
      .catch(() => {
        // Keep last known map when profile listing fails.
      });
    return () => {
      cancelled = true;
    };
  }, [version]);

  const effectiveLocale = locale ?? globalLocale;
  return useMemo(() => projectEntries(entries, effectiveLocale), [entries, effectiveLocale]);
}
