// Desktop shell helpers enforcing desktop-native, desktop-keyboard, and window-chrome rules.

export type HostPlatform = "macos" | "windows" | "linux";
export type ThemePreference = "light" | "dark" | "system";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function detectHostPlatform(): HostPlatform {
  if (typeof navigator === "undefined") return "macos";
  const plat = (navigator.platform || "").toLowerCase();
  if (plat.includes("mac")) return "macos";
  if (plat.includes("win")) return "windows";
  return "linux";
}

let cachedPlatform: HostPlatform = detectHostPlatform();

export function getHostPlatform(): HostPlatform {
  return cachedPlatform;
}

// DK-01: Strictly one platform modifier (Command on macOS, Ctrl on Windows/Linux).
export function isPlatformMod(e: KeyboardEvent): boolean {
  if (cachedPlatform === "macos") {
    return e.metaKey && !e.ctrlKey;
  }
  return e.ctrlKey && !e.metaKey;
}

// DK-02: Platform-appropriate shortcut labels
export function formatShortcut(combo: string): string {
  if (cachedPlatform === "macos") {
    return combo
      .replace("Mod", "⌘")
      .replace("Shift", "⇧")
      .replace("Alt", "⌥")
      .replace(/\+/g, "");
  }
  return combo.replace("Mod", "Ctrl");
}

// DK-06: Skip plain-key shortcuts when typing inside inputs/textareas/contenteditable
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  return target.closest("input, textarea, select, [contenteditable='true']") !== null;
}

export function applyTheme(preference: ThemePreference): void {
  const root = document.documentElement;
  try {
    localStorage.setItem("ideadig-theme", preference);
  } catch {
    // ignore storage errors
  }
  const prefersDark =
    typeof window !== "undefined" &&
    window.matchMedia &&
    window.matchMedia("(prefers-color-scheme: dark)").matches;
  const useDark = preference === "dark" || (preference === "system" && prefersDark);
  root.classList.toggle("dark", useDark);
  root.style.backgroundColor = useDark ? "#151412" : "";

  if (isTauriRuntime()) {
    import("@tauri-apps/api/window")
      .then(({ getCurrentWindow }) =>
        getCurrentWindow().setTheme(preference === "system" ? null : useDark ? "dark" : "light")
      )
      .catch(() => {
        // Ignore if window theme capability is unavailable
      });
  }
}

// Initializes desktop-native & window-chrome listeners once at boot.
export function initDesktopShell(): () => void {
  cachedPlatform = detectHostPlatform();
  const root = document.documentElement;
  root.dataset.platform = cachedPlatform;
  root.dataset.windowFocused = "true";
  root.dataset.fullscreen = "false";

  const cleanups: Array<() => void> = [];

  // DN-18: Window focus state (Tauri window API with DOM fallback)
  const onFocus = () => {
    root.dataset.windowFocused = "true";
  };
  const onBlur = () => {
    root.dataset.windowFocused = "false";
  };
  window.addEventListener("focus", onFocus);
  window.addEventListener("blur", onBlur);
  cleanups.push(() => {
    window.removeEventListener("focus", onFocus);
    window.removeEventListener("blur", onBlur);
  });

  // Track Tauri native window focus & fullscreen state when inside Tauri
  if (isTauriRuntime()) {
    import("@tauri-apps/api/window")
      .then(async ({ getCurrentWindow }) => {
        const win = getCurrentWindow();
        try {
          const focused = await win.isFocused();
          root.dataset.windowFocused = focused ? "true" : "false";
          const fs = await win.isFullscreen();
          root.dataset.fullscreen = fs ? "true" : "false";
        } catch {
          // Ignore if capability not granted in preview
        }
        const unlistenFocus = await win.onFocusChanged(({ payload }) => {
          root.dataset.windowFocused = payload ? "true" : "false";
        });
        const unlistenResize = await win.onResized(async () => {
          try {
            const fs = await win.isFullscreen();
            root.dataset.fullscreen = fs ? "true" : "false";
          } catch {
            // ignore
          }
        });
        cleanups.push(unlistenFocus, unlistenResize);
      })
      .catch(() => {
        // Not inside Tauri window context
      });
  }

  // DN-06: Block browser context menu on app chrome inside Tauri, keep native copy/paste in inputs/selection
  const onContextMenu = (e: MouseEvent) => {
    if (!isTauriRuntime()) return;
    if (isEditableTarget(e.target)) return;
    if (window.getSelection()?.toString()) return;
    e.preventDefault();
  };
  document.addEventListener("contextmenu", onContextMenu);
  cleanups.push(() => document.removeEventListener("contextmenu", onContextMenu));

  // DN-08: Guard accidental browser reload/print/zoom keys inside Tauri
  const onKeyDown = (e: KeyboardEvent) => {
    if (!isTauriRuntime()) return;
    if (e.key === "F5") {
      e.preventDefault();
      return;
    }
    if (isPlatformMod(e) && !e.defaultPrevented) {
      const k = e.key.toLowerCase();
      if (k === "r" || k === "p" || k === "u" || k === "+" || k === "-" || k === "=") {
        e.preventDefault();
      }
    }
  };
  window.addEventListener("keydown", onKeyDown, { capture: false });
  cleanups.push(() => window.removeEventListener("keydown", onKeyDown));

  // DN-23: Document-level file drop guard so dropping a file never navigates the window
  const onDragOrDrop = (e: DragEvent) => {
    if (e.dataTransfer?.types.includes("Files") && !e.defaultPrevented) {
      e.preventDefault();
    }
  };
  document.addEventListener("dragover", onDragOrDrop);
  document.addEventListener("drop", onDragOrDrop);
  cleanups.push(() => {
    document.removeEventListener("dragover", onDragOrDrop);
    document.removeEventListener("drop", onDragOrDrop);
  });

  return () => {
    for (const fn of cleanups) {
      try {
        fn();
      } catch {
        // ignore cleanup errors
      }
    }
  };
}
