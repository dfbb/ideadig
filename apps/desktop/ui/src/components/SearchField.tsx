import { useEffect, useRef, useState } from "react";
import { Search, X } from "lucide-react";
import { useI18n } from "../i18n";
import { formatShortcut, isPlatformMod } from "../lib/desktopShell";

interface SearchFieldProps {
  label: string;
  onSearch: (value: string) => void;
}

export function SearchField({ label, onSearch }: SearchFieldProps) {
  const { t } = useI18n();
  const input = useRef<HTMLInputElement>(null);
  const [value, setValue] = useState("");
  const [composing, setComposing] = useState(false);

  useEffect(() => {
    if (composing) return;
    const query = value.trim();
    if (!query) {
      onSearch("");
      return;
    }
    const timer = window.setTimeout(() => onSearch(query), 150);
    return () => window.clearTimeout(timer);
  }, [value, composing, onSearch]);

  useEffect(() => {
    const focusSearch = (e: KeyboardEvent) => {
      if (!isPlatformMod(e) || e.key.toLowerCase() !== "f" || e.altKey || e.shiftKey ||
          e.isComposing || document.querySelector('[aria-modal="true"]')) return;
      e.preventDefault();
      input.current?.focus();
      input.current?.select();
    };
    window.addEventListener("keydown", focusSearch);
    return () => window.removeEventListener("keydown", focusSearch);
  }, []);

  return (
    <div className="search-field relative flex items-center">
      <Search size={14} className="pointer-events-none absolute left-2.5" />
      <input
        ref={input}
        type="text"
        value={value}
        aria-label={label}
        placeholder={label}
        onCompositionStart={() => setComposing(true)}
        onCompositionEnd={() => setComposing(false)}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
          if (e.key === "Escape") {
            e.preventDefault();
            if (value) setValue("");
            else input.current?.blur();
          } else if (e.key === "Enter") {
            e.preventDefault();
            onSearch(value.trim());
            input.current?.blur();
          }
        }}
        spellCheck={false}
        autoComplete="off"
        className="input-desktop w-full"
      />
      {value ? (
        <button
          type="button"
          aria-label={t("chrome.search.clear")}
          title={t("chrome.search.clear")}
          className="btn-ghost absolute right-1 rounded p-1"
          onClick={() => { setValue(""); input.current?.focus(); }}
        >
          <X size={13} />
        </button>
      ) : (
        <span className="pointer-events-none absolute right-2 text-[11px]" aria-hidden="true">
          {formatShortcut("Mod+F")}
        </span>
      )}
    </div>
  );
}
