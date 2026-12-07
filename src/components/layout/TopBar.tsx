import { AlertTriangle, CheckCircle2, Loader2, Moon, Sun } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { visibleText } from "@/lib/visible-text";
import type { Theme } from "@/hooks/useTheme";
import type { ExifToolStatus } from "@/types/ipc";

function ExifToolBadge({ status }: { status: ExifToolStatus }) {
  switch (status.state) {
    case "checking":
      return (
        <Badge>
          <Loader2 className="animate-spin" /> Checking media engine
        </Badge>
      );
    case "ready":
      // A warning says something on this computer can change how ExifTool runs (Perl settings in the registry).
      return status.warning ? (
        <Badge tone="warning" title={visibleText(status.warning, 600)}>
          <AlertTriangle /> ExifTool {visibleText(status.version, 32)}: see warning
        </Badge>
      ) : (
        <Badge tone="success" title="Bundled ExifTool answered the startup check">
          <CheckCircle2 /> ExifTool {visibleText(status.version, 32)}
        </Badge>
      );
    case "missing":
      return (
        <Badge tone="warning" title="Run scripts/fetch-exiftool.ps1, then restart the app">
          <AlertTriangle /> ExifTool not installed
        </Badge>
      );
    case "failed":
      return (
        <Badge tone="danger" title={visibleText(status.reason, 400)}>
          <AlertTriangle /> ExifTool check failed
        </Badge>
      );
  }
}

export function TopBar({ theme, onToggleTheme, exiftool }: { theme: Theme; onToggleTheme: () => void; exiftool: ExifToolStatus }) {
  return (
    <header className="flex h-12 shrink-0 items-center justify-between border-b px-4">
      <div className="flex items-center gap-2">
        <span className="grid size-6 place-items-center rounded-md bg-primary text-xs font-semibold text-primary-foreground">M</span>
        <span className="text-sm font-semibold tracking-tight">MetaForge</span>
        <span className="text-xs text-muted-foreground">Preview</span>
      </div>
      <div className="flex items-center gap-2">
        <ExifToolBadge status={exiftool} />
        <Button variant="ghost" size="icon" onClick={onToggleTheme} aria-label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}>
          {theme === "dark" ? <Sun /> : <Moon />}
        </Button>
      </div>
    </header>
  );
}
