import { useCallback, useEffect, useRef, useState } from "react";
import { useI18n } from "../i18n";

export function useResizableWidth(
  storageKey: string,
  defaultWidth: number,
  minWidth: number,
  maxWidth: number
): [number, (deltaPx: number) => void, () => void] {
  const [width, setWidth] = useState<number>(() => {
    try {
      const raw = window.localStorage.getItem(storageKey);
      if (raw) {
        const parsed = Number(raw);
        if (Number.isFinite(parsed)) {
          return Math.min(maxWidth, Math.max(minWidth, Math.round(parsed)));
        }
      }
    } catch {
      // ignore storage errors
    }
    return defaultWidth;
  });

  useEffect(() => {
    try {
      window.localStorage.setItem(storageKey, String(width));
    } catch {
      // ignore storage errors
    }
  }, [storageKey, width]);

  const adjust = useCallback(
    (deltaPx: number) => {
      setWidth((prev) => Math.min(maxWidth, Math.max(minWidth, Math.round(prev + deltaPx))));
    },
    [minWidth, maxWidth]
  );

  const reset = useCallback(() => {
    setWidth(defaultWidth);
  }, [defaultWidth]);

  return [width, adjust, reset];
}

interface SplitHandleProps {
  onDragDelta: (deltaX: number) => void;
  onReset?: () => void;
  ariaLabel?: string;
}

export function SplitHandle({
  onDragDelta,
  onReset,
  ariaLabel,
}: SplitHandleProps) {
  const { t } = useI18n();
  const resolvedAriaLabel = ariaLabel ?? t("chrome.split.resizeAria");
  const draggingRef = useRef(false);
  const lastXRef = useRef(0);
  const [dragging, setDragging] = useState(false);

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    draggingRef.current = true;
    lastXRef.current = e.clientX;
    setDragging(true);
    e.currentTarget.setPointerCapture(e.pointerId);
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!draggingRef.current) return;
    const dx = e.clientX - lastXRef.current;
    if (dx !== 0) {
      lastXRef.current = e.clientX;
      onDragDelta(dx);
    }
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!draggingRef.current) return;
    draggingRef.current = false;
    setDragging(false);
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
  };

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={resolvedAriaLabel}
      title={resolvedAriaLabel}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerUp}
      onDoubleClick={onReset}
      className="split-handle shrink-0"
      data-dragging={dragging ? "true" : undefined}
    />
  );
}
