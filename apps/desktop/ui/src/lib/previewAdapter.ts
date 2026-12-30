import { createFeedHandlers } from "./previewAdapter/feedHandlers";
import { createKnowledgeHandlers } from "./previewAdapter/knowledgeHandlers";
import { createProfileHandlers } from "./previewAdapter/profileHandlers";
import { createSettingsHandlers } from "./previewAdapter/settingsHandlers";
import {
  createPreviewStore,
  type PreviewEventEmitter,
  type PreviewEventMap,
  type TransportAdapter,
} from "./previewAdapter/store";

export type { PreviewEventEmitter, PreviewEventMap, TransportAdapter };

export function createPreviewAdapter(emitLocalEvent: PreviewEventEmitter): TransportAdapter {
  const store = createPreviewStore(emitLocalEvent);
  return {
    ...createFeedHandlers(store),
    ...createKnowledgeHandlers(store),
    ...createProfileHandlers(store),
    ...createSettingsHandlers(store),
  };
}
