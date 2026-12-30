export interface AutoSaveMeta {
  successMessage?: string;
  errorMessage?: string;
}

export interface SerializedAutoSavePendingState {
  debouncing: boolean;
  savingCount: number;
}

export interface SerializedAutoSaveOptions<T> {
  debounceMs: number;
  getDraft?: () => T | null;
  validate: (value: T) => boolean;
  normalize?: (value: T) => T;
  persist: (payload: T) => Promise<T>;
  onDraftChange: (value: T) => void;
  onPendingChange?: (state: SerializedAutoSavePendingState) => void;
  onSuccess: (ctx: { saved: T; isLatest: boolean; meta?: AutoSaveMeta }) => void;
  onError: (ctx: { error: unknown; isLatest: boolean; meta?: AutoSaveMeta }) => void;
  onDisposeFlush?: (payload: T) => void;
}

export interface SerializedAutoSaveQueue<T> {
  schedule(next: T): void;
  commit(next: T, meta?: AutoSaveMeta): Promise<boolean>;
  flush(): Promise<boolean>;
  dispose(): void;
  getVersion(): number;
}

export function createSerializedAutoSave<T>(
  options: SerializedAutoSaveOptions<T>
): SerializedAutoSaveQueue<T> {
  let version = 0;
  let latestDraft: T | null = null;
  let debouncing = false;
  let savingCount = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let queue: Promise<boolean> = Promise.resolve(true);

  const emitPending = () => {
    options.onPendingChange?.({ debouncing, savingCount });
  };

  const clearTimer = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };

  const toPayload = (value: T): T => (options.normalize ? options.normalize(value) : value);
  const readLatestDraft = (): T | null => (options.getDraft ? options.getDraft() : latestDraft);

  const commit = async (next: T, meta?: AutoSaveMeta): Promise<boolean> => {
    clearTimer();
    debouncing = false;
    emitPending();

    const editVersion = ++version;
    latestDraft = next;
    options.onDraftChange(next);

    if (!options.validate(next)) {
      return false;
    }

    const payload = toPayload(next);
    savingCount += 1;
    emitPending();

    const run = queue.then(async () => {
      try {
        const saved = await options.persist(payload);
        options.onSuccess({ saved, isLatest: editVersion === version, meta });
        return true;
      } catch (error) {
        options.onError({ error, isLatest: editVersion === version, meta });
        return false;
      } finally {
        savingCount = Math.max(0, savingCount - 1);
        emitPending();
      }
    });

    queue = run.then(
      (ok) => ok,
      () => false
    );
    return run;
  };

  const schedule = (next: T): void => {
    version += 1;
    latestDraft = next;
    options.onDraftChange(next);
    clearTimer();

    if (!options.validate(next)) {
      debouncing = false;
      emitPending();
      return;
    }

    debouncing = true;
    emitPending();
    timer = setTimeout(() => {
      timer = null;
      if (!debouncing) return;
      const draft = readLatestDraft();
      if (draft === null) {
        debouncing = false;
        emitPending();
        return;
      }
      void commit(draft);
    }, options.debounceMs);
  };

  const flush = (): Promise<boolean> => {
    clearTimer();
    if (debouncing) {
      const draft = readLatestDraft();
      if (draft !== null) {
        return commit(draft);
      }
      debouncing = false;
      emitPending();
    }
    return queue;
  };

  const dispose = (): void => {
    clearTimer();
    if (debouncing) {
      debouncing = false;
      const draft = readLatestDraft();
      if (draft !== null && options.validate(draft)) {
        options.onDisposeFlush?.(toPayload(draft));
      }
    }
  };

  return {
    schedule,
    commit,
    flush,
    dispose,
    getVersion: () => version,
  };
}
