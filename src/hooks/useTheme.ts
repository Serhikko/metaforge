import { useCallback, useEffect, useRef, useState } from "react";
import { ipc } from "@/lib/ipc";

export type Theme = "dark" | "light";

export function applyTheme(theme: Theme): void {
  document.documentElement.classList.toggle("dark", theme === "dark");
  document.documentElement.style.colorScheme = theme;
}

/** The theme on screen: main.tsx applies the saved one before the first render when it arrives in time. */
function shownTheme(): Theme {
  return document.documentElement.classList.contains("dark") ? "dark" : "light";
}

/**
 * Dark is the default (ADR-006). Rust keeps the choice, because the incognito webview forgets localStorage
 * on every launch. A choice that cannot be saved still applies until the app closes.
 */
export function useTheme(): { theme: Theme; toggle: () => void } {
  const [theme, setTheme] = useState<Theme>(shownTheme);
  // A choice made before the saved theme arrived wins over it.
  const chosen = useRef(false);

  useEffect(() => {
    let disposed = false;
    ipc
      .getPreferences()
      .then((preferences) => {
        if (!disposed && !chosen.current) setTheme(preferences.theme);
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
    };
  }, []);

  useEffect(() => applyTheme(theme), [theme]);

  const toggle = useCallback(() => {
    chosen.current = true;
    const next: Theme = theme === "dark" ? "light" : "dark";
    setTheme(next);
    void ipc.setTheme(next).catch(() => undefined);
  }, [theme]);
  return { theme, toggle };
}
