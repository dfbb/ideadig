import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauriRuntime } from "./desktopShell";
import type { PreviewEventMap } from "./previewAdapter/store";

export type HostEventName = keyof PreviewEventMap;

export interface HostEventAdapter {
  isTauri(): boolean;
  listen<K extends HostEventName>(
    event: K,
    handler: (payload: PreviewEventMap[K]) => void
  ): Promise<UnlistenFn>;
  emit(event: string, payload?: unknown): Promise<void>;
}

interface NativeEventEntry {
  listeners: Set<(payload: unknown) => void>;
  unlistenPromise: Promise<UnlistenFn>;
  unlisten: UnlistenFn | null;
}

export interface HostEventHub {
  subscribe<K extends HostEventName>(
    event: K,
    handler: (payload: PreviewEventMap[K]) => void
  ): Promise<UnlistenFn>;
  emitPreview<K extends HostEventName>(event: K, payload: PreviewEventMap[K]): void;
  emitDraftState(dirty: boolean): Promise<void>;
  emitWidgetShowMain(): Promise<void>;
}

export function createHostEventHub(adapter: HostEventAdapter): HostEventHub {
  const nativeEntries = new Map<HostEventName, NativeEventEntry>();
  const previewListeners = new Map<HostEventName, Set<(payload: unknown) => void>>();

  function fanOut(set: Set<(payload: unknown) => void> | undefined, payload: unknown): void {
    if (!set) return;
    for (const handler of [...set]) {
      handler(payload);
    }
  }

  async function subscribe<K extends HostEventName>(
    event: K,
    handler: (payload: PreviewEventMap[K]) => void
  ): Promise<UnlistenFn> {
    const wrapped = (payload: unknown) => handler(payload as PreviewEventMap[K]);

    if (!adapter.isTauri()) {
      let set = previewListeners.get(event);
      if (!set) {
        set = new Set();
        previewListeners.set(event, set);
      }
      set.add(wrapped);
      let removed = false;
      return () => {
        if (removed) return;
        removed = true;
        set?.delete(wrapped);
        if (set && set.size === 0 && previewListeners.get(event) === set) {
          previewListeners.delete(event);
        }
      };
    }

    let entry = nativeEntries.get(event);
    if (!entry) {
      const listeners = new Set<(payload: unknown) => void>();
      const created: NativeEventEntry = {
        listeners,
        unlisten: null,
        unlistenPromise: Promise.resolve(() => {}),
      };
      created.unlistenPromise = adapter
        .listen(event, (payload) => fanOut(created.listeners, payload))
        .then((stop) => {
          created.unlisten = stop;
          if (created.listeners.size === 0) {
            if (nativeEntries.get(event) === created) {
              nativeEntries.delete(event);
            }
            stop();
          }
          return stop;
        })
        .catch((err) => {
          if (nativeEntries.get(event) === created) {
            nativeEntries.delete(event);
          }
          throw err;
        });
      entry = created;
      nativeEntries.set(event, entry);
    }

    const activeEntry = entry;
    activeEntry.listeners.add(wrapped);
    await activeEntry.unlistenPromise;

    let removed = false;
    return () => {
      if (removed) return;
      removed = true;
      activeEntry.listeners.delete(wrapped);
      if (activeEntry.listeners.size === 0 && nativeEntries.get(event) === activeEntry) {
        nativeEntries.delete(event);
        activeEntry.unlisten?.();
      }
    };
  }

  function emitPreview<K extends HostEventName>(event: K, payload: PreviewEventMap[K]): void {
    fanOut(previewListeners.get(event), payload);
  }

  async function emitDraftState(dirty: boolean): Promise<void> {
    if (!adapter.isTauri()) return;
    await adapter.emit("draft-state", dirty);
  }

  async function emitWidgetShowMain(): Promise<void> {
    if (!adapter.isTauri()) return;
    await adapter.emit("widget-show-main");
  }

  return { subscribe, emitPreview, emitDraftState, emitWidgetShowMain };
}

const defaultHostEventHub = createHostEventHub({
  isTauri: isTauriRuntime,
  listen: (event, handler) => listen(event, (ev) => handler(ev.payload as PreviewEventMap[typeof event])),
  emit: (event, payload) => (payload === undefined ? emit(event) : emit(event, payload)),
});

export const subscribeHostEvent = defaultHostEventHub.subscribe;
export const emitPreviewHostEvent = defaultHostEventHub.emitPreview;
export const emitDraftState = defaultHostEventHub.emitDraftState;
export const emitWidgetShowMain = defaultHostEventHub.emitWidgetShowMain;
