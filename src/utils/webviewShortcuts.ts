export type ShortcutKeyEvent = Pick<
  KeyboardEvent,
  "key" | "ctrlKey" | "shiftKey" | "altKey"
>;

const BLOCKED_CTRL_KEYS = new Set([
  "r",
  "f",
  "p",
  "u",
  "s",
  "g",
  "+",
  "-",
  "0",
  "=",
]);

const BLOCKED_CTRL_SHIFT_KEYS = new Set(["i", "j", "c"]);

/**
 * Returns true when a keyboard shortcut should be suppressed in production
 * WebView builds to prevent browser reloads, printing, DevTools, or history
 * navigation (e.g., Alt+Left/Right causing blank views).
 */
export function shouldBlockWebviewShortcut(event: ShortcutKeyEvent): boolean {
  if (event.key === "F12" || event.key === "F5") {
    return true;
  }

  const key = event.key.toLowerCase();

  if (event.ctrlKey) {
    if (BLOCKED_CTRL_KEYS.has(key)) {
      return true;
    }
    if (event.shiftKey && BLOCKED_CTRL_SHIFT_KEYS.has(key)) {
      return true;
    }
  }

  if (event.altKey) {
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      return true;
    }
    if (event.shiftKey && key === "p") {
      return true;
    }
  }

  return false;
}
