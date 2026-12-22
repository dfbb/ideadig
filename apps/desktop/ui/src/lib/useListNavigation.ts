import { useEffect, useLayoutEffect, useRef } from "react";
import { isEditableTarget } from "./desktopShell";

export function ignoreReaderKey(e: KeyboardEvent) {
  if (e.target instanceof HTMLElement && e.target.matches('[role="tab"]') &&
      (e.key === "Home" || e.key === "End")) return true;
  return e.defaultPrevented || e.isComposing || e.keyCode === 229 ||
    e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || isEditableTarget(e.target) ||
    !!document.querySelector('[aria-modal="true"]');
}

// 按屏幕上的顺序移动，跳过收起的分组。用键盘切换时让焦点跟随选中行。
export function useListNavigation(
  rows: readonly { id: string }[],
  selectedId: string | null,
  select: (id: string) => void
) {
  const list = useRef<HTMLDivElement>(null);
  const focusNext = useRef(false);
  const index = rows.findIndex((row) => row.id === selectedId);

  useLayoutEffect(() => {
    const row = list.current?.querySelector<HTMLElement>('.list-row[aria-selected="true"]');
    if (row) {
      if (focusNext.current) row.focus({ preventScroll: true });
      row.scrollIntoView({ block: "nearest" });
    }
    focusNext.current = false;
  }, [selectedId, index]);

  useEffect(() => {
    if (!list.current) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (!rows.length || ignoreReaderKey(e)) return;
      let next;
      switch (e.key) {
        case "j":
        case "ArrowDown": next = Math.min(rows.length - 1, index + 1); break;
        case "k":
        case "ArrowUp": next = Math.max(0, index - 1); break;
        case "Home": next = 0; break;
        case "End": next = rows.length - 1; break;
        default: return;
      }
      e.preventDefault();
      focusNext.current = next !== index;
      select(rows[next].id);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [index, rows, select]);
  return list;
}
