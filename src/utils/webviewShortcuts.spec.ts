import { describe, expect, it } from "vitest";
import {
  shouldBlockWebviewShortcut,
  type ShortcutKeyEvent,
} from "./webviewShortcuts";

function makeKey(
  key: string,
  modifiers: Partial<Pick<ShortcutKeyEvent, "ctrlKey" | "shiftKey" | "altKey">> = {},
): ShortcutKeyEvent {
  return {
    key,
    ctrlKey: modifiers.ctrlKey ?? false,
    shiftKey: modifiers.shiftKey ?? false,
    altKey: modifiers.altKey ?? false,
  };
}

describe("shouldBlockWebviewShortcut", () => {
  it("blocks Alt+ArrowLeft and Alt+ArrowRight navigation shortcuts", () => {
    expect(shouldBlockWebviewShortcut(makeKey("ArrowLeft", { altKey: true }))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("ArrowRight", { altKey: true }))).toBe(true);
  });

  it("blocks existing production WebView shortcuts", () => {
    expect(shouldBlockWebviewShortcut(makeKey("F5"))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("F12"))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("p", { ctrlKey: true }))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("R", { ctrlKey: true }))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("I", { ctrlKey: true, shiftKey: true }))).toBe(true);
    expect(shouldBlockWebviewShortcut(makeKey("P", { altKey: true, shiftKey: true }))).toBe(true);
  });

  it("does not block normal editing and navigation keys", () => {
    expect(shouldBlockWebviewShortcut(makeKey("ArrowLeft"))).toBe(false);
    expect(shouldBlockWebviewShortcut(makeKey("ArrowRight"))).toBe(false);
    expect(shouldBlockWebviewShortcut(makeKey("Enter"))).toBe(false);
    expect(shouldBlockWebviewShortcut(makeKey("a"))).toBe(false);
    expect(shouldBlockWebviewShortcut(makeKey("c", { ctrlKey: true }))).toBe(false);
  });
});
