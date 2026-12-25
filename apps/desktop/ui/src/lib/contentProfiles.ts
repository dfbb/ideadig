import { useEffect, useState } from "react";
import { listContentProfiles } from "./ipc";

let cachedNames: Record<string, string> | null = null;
let inflightPromise: Promise<Record<string, string>> | null = null;
let cacheVersion = 0;
const listeners = new Set<() => void>();

function fetchProfileNames(): Promise<Record<string, string>> {
  if (cachedNames) return Promise.resolve(cachedNames);
  if (inflightPromise) return inflightPromise;

  const requestVersion = cacheVersion;
  inflightPromise = listContentProfiles()
    .then((state) => {
      const next: Record<string, string> = {};
      for (const profile of state.profiles) {
        next[profile.id] = profile.display_name || profile.name || profile.id;
      }
      if (cacheVersion === requestVersion) {
        cachedNames = next;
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

export function invalidateContentProfileNames(): void {
  cacheVersion += 1;
  cachedNames = null;
  inflightPromise = null;
  for (const listener of listeners) {
    listener();
  }
}

export function useContentProfileNames(): Record<string, string> {
  const [names, setNames] = useState<Record<string, string>>(() => cachedNames ?? {});
  const [version, setVersion] = useState(cacheVersion);

  useEffect(() => {
    const onInvalidate = () => setVersion(cacheVersion);
    listeners.add(onInvalidate);
    return () => {
      listeners.delete(onInvalidate);
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    fetchProfileNames()
      .then((map) => {
        if (!cancelled) setNames(map);
      })
      .catch(() => {
        // Keep last known map when profile listing fails.
      });
    return () => {
      cancelled = true;
    };
  }, [version]);

  return names;
}
