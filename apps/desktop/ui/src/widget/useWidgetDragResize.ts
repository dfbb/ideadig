import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { moveDesktopWidget, resizeDesktopWidget } from "../lib/ipc";

const DRAG_THRESHOLD_PX = 4;

interface ActiveResize {
  pointerId: number;
  startScreenX: number;
  startScreenY: number;
  startW: number;
  startH: number;
  latestW: number;
  latestH: number;
}

interface ActiveDrag {
  pointerId: number;
  dragSeq: number;
  startScreenX: number;
  startScreenY: number;
  latestDx: number;
  latestDy: number;
  moved: boolean;
}

export function useWidgetDragResize(
  cardRef: RefObject<HTMLDivElement | null>,
  minWidth: number,
  minHeight: number
) {
  const [dragging, setDragging] = useState(false);
  const [resizing, setResizing] = useState(false);

  const dragStateRef = useRef<ActiveDrag | null>(null);
  const dragRafRef = useRef<number | null>(null);
  const dragSeqCounterRef = useRef<number>((Date.now() % 1_000_000_000) + 1);
  const suppressClickRef = useRef(false);
  const suppressClickTimerRef = useRef<number | null>(null);
  const resizeStateRef = useRef<ActiveResize | null>(null);
  const resizeRafRef = useRef<number | null>(null);
  const resizeQueueRef = useRef<Promise<void>>(Promise.resolve());

  useEffect(() => {
    return () => {
      if (dragRafRef.current !== null) {
        cancelAnimationFrame(dragRafRef.current);
        dragRafRef.current = null;
      }
      if (suppressClickTimerRef.current !== null) {
        window.clearTimeout(suppressClickTimerRef.current);
        suppressClickTimerRef.current = null;
      }
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
    };
  }, []);

  const enqueueMove = useCallback((dragSeq: number, dx: number, dy: number, persist: boolean) => {
    const next = resizeQueueRef.current.then(() =>
      moveDesktopWidget({ drag_seq: dragSeq, dx, dy, persist }).then(
        () => undefined,
        () => undefined
      )
    );
    resizeQueueRef.current = next;
  }, []);

  const finalizeActiveDrag = useCallback(
    (pointerId?: number) => {
      const state = dragStateRef.current;
      if (!state || (pointerId !== undefined && state.pointerId !== pointerId)) return;
      const card = cardRef.current;
      if (card && card.hasPointerCapture(state.pointerId)) {
        try {
          card.releasePointerCapture(state.pointerId);
        } catch {
          // Ignore if pointer capture was already released
        }
      }
      if (dragRafRef.current !== null) {
        cancelAnimationFrame(dragRafRef.current);
        dragRafRef.current = null;
      }
      const { moved, dragSeq, latestDx, latestDy } = state;
      dragStateRef.current = null;
      if (moved) {
        setDragging(false);
        enqueueMove(dragSeq, latestDx, latestDy, true);
        if (suppressClickTimerRef.current !== null) {
          window.clearTimeout(suppressClickTimerRef.current);
        }
        suppressClickTimerRef.current = window.setTimeout(() => {
          suppressClickRef.current = false;
          suppressClickTimerRef.current = null;
        }, 0);
      }
    },
    [cardRef, enqueueMove]
  );

  // Window-level pointer listeners so starting a drag 1px from any edge never drops tracking
  useEffect(() => {
    const onWindowPointerMove = (e: PointerEvent) => {
      const state = dragStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      if ((e.buttons & 1) === 0) {
        finalizeActiveDrag(e.pointerId);
        return;
      }
      const dx = Math.round(e.screenX - state.startScreenX);
      const dy = Math.round(e.screenY - state.startScreenY);
      if (!state.moved) {
        if (Math.hypot(dx, dy) < DRAG_THRESHOLD_PX) return;
        state.moved = true;
        suppressClickRef.current = true;
        const card = cardRef.current;
        if (card && !card.hasPointerCapture(e.pointerId)) {
          try {
            card.setPointerCapture(e.pointerId);
          } catch {
            // Continue tracking via window listener if pointer left viewport before capture
          }
        }
        setDragging(true);
      }
      state.latestDx = dx;
      state.latestDy = dy;
      if (dragRafRef.current === null) {
        dragRafRef.current = requestAnimationFrame(() => {
          dragRafRef.current = null;
          const active = dragStateRef.current;
          if (!active || !active.moved) return;
          enqueueMove(active.dragSeq, active.latestDx, active.latestDy, false);
        });
      }
    };

    const onWindowPointerEnd = (e: PointerEvent) => {
      finalizeActiveDrag(e.pointerId);
    };

    const onWindowBlur = () => {
      finalizeActiveDrag();
    };

    window.addEventListener("pointermove", onWindowPointerMove);
    window.addEventListener("pointerup", onWindowPointerEnd);
    window.addEventListener("pointercancel", onWindowPointerEnd);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      window.removeEventListener("pointermove", onWindowPointerMove);
      window.removeEventListener("pointerup", onWindowPointerEnd);
      window.removeEventListener("pointercancel", onWindowPointerEnd);
      window.removeEventListener("blur", onWindowBlur);
    };
  }, [cardRef, enqueueMove, finalizeActiveDrag]);

  const handleCardPointerDown = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || e.ctrlKey || resizeStateRef.current) return;
    if (suppressClickTimerRef.current !== null) {
      window.clearTimeout(suppressClickTimerRef.current);
      suppressClickTimerRef.current = null;
    }
    suppressClickRef.current = false;
    const nextSeq = (dragSeqCounterRef.current % 2_000_000_000) + 1;
    dragSeqCounterRef.current = nextSeq;
    dragStateRef.current = {
      pointerId: e.pointerId,
      dragSeq: nextSeq,
      startScreenX: e.screenX,
      startScreenY: e.screenY,
      latestDx: 0,
      latestDy: 0,
      moved: false,
    };
  }, []);

  const handleCardClickCapture = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (!suppressClickRef.current) return;
    suppressClickRef.current = false;
    if (suppressClickTimerRef.current !== null) {
      window.clearTimeout(suppressClickTimerRef.current);
      suppressClickTimerRef.current = null;
    }
    e.preventDefault();
    e.stopPropagation();
  }, []);

  const enqueueResize = useCallback((width: number, height: number, persist: boolean) => {
    const next = resizeQueueRef.current.then(() =>
      resizeDesktopWidget({ width, height, persist }).then(
        () => undefined,
        () => undefined
      )
    );
    resizeQueueRef.current = next;
  }, []);

  const handleResizePointerDown = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    resizeStateRef.current = {
      pointerId: e.pointerId,
      startScreenX: e.screenX,
      startScreenY: e.screenY,
      startW: window.innerWidth,
      startH: window.innerHeight,
      latestW: window.innerWidth,
      latestH: window.innerHeight,
    };
    setResizing(true);
  }, []);

  const handleResizePointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      const state = resizeStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      e.stopPropagation();
      const dx = e.screenX - state.startScreenX;
      const dy = e.screenY - state.startScreenY;
      state.latestW = Math.max(minWidth, Math.round(state.startW + dx));
      state.latestH = Math.max(minHeight, Math.round(state.startH + dy));
      if (resizeRafRef.current === null) {
        resizeRafRef.current = requestAnimationFrame(() => {
          resizeRafRef.current = null;
          const active = resizeStateRef.current;
          if (!active) return;
          enqueueResize(active.latestW, active.latestH, false);
        });
      }
    },
    [minWidth, minHeight, enqueueResize]
  );

  const finishResize = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      const state = resizeStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      e.stopPropagation();
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId);
      }
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
      const finalW = state.latestW;
      const finalH = state.latestH;
      resizeStateRef.current = null;
      setResizing(false);
      enqueueResize(finalW, finalH, true);
    },
    [enqueueResize]
  );

  const cancelDrag = useCallback(() => {
    dragStateRef.current = null;
  }, []);

  return {
    dragging,
    resizing,
    suppressClickRef,
    cancelDrag,
    handleCardPointerDown,
    handleCardClickCapture,
    handleResizePointerDown,
    handleResizePointerMove,
    finishResize,
  };
}
