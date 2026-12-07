import "@fontsource-variable/inter";
import "@fontsource-variable/jetbrains-mono";
import "./index.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { applyTheme } from "./hooks/useTheme";
import { ipc } from "./lib/ipc";

// A desktop app, not a web page: no browser context menu ("Reload", "Inspect") in release builds.
if (!import.meta.env.DEV) {
  window.addEventListener("contextmenu", (event) => event.preventDefault());
}

function render(): void {
  const container = document.getElementById("root");
  if (container) {
    createRoot(container).render(
      <StrictMode>
        <App />
      </StrictMode>,
    );
  }
}

// The saved theme comes from Rust. Wait for it a moment, so a light theme does not flash dark first; the app
// applies it later if it is slower than that.
const savedTheme = ipc.getPreferences().then((preferences) => applyTheme(preferences.theme));
const shortWait = new Promise<void>((resolve) => window.setTimeout(resolve, 300));
void Promise.race([savedTheme, shortWait])
  .catch(() => undefined)
  .finally(render);
