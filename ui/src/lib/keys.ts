// Keyboard shortcuts. Ctrl on Windows and Linux, Cmd on macOS.

export type KeyAction =
  | "undo"
  | "redo"
  | "select-all"
  | "remove"
  | "move-up"
  | "move-down"
  | "focus-up"
  | "focus-down"
  | "extend-up"
  | "extend-down"
  | "first"
  | "last"
  | "page-up"
  | "page-down"
  | "toggle"
  | "find"
  | "escape";

export interface KeyLike {
  key: string;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

export function isMac(platform: string): boolean {
  return /mac|iphone|ipad/i.test(platform);
}

/** Shortcuts that work anywhere except while typing in a text field. */
export function globalAction(e: KeyLike, mac: boolean): KeyAction | null {
  const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (!mod || e.altKey) return null;
  const k = e.key.toLowerCase();
  if (k === "z") return e.shiftKey ? "redo" : "undo";
  if (k === "y" && !mac && !e.shiftKey) return "redo";
  if (k === "f" && !e.shiftKey) return "find";
  return null;
}

/** Shortcuts while the track table has focus. */
export function tableAction(e: KeyLike, mac: boolean): KeyAction | null {
  const g = globalAction(e, mac);
  if (g) return g;
  const mod = mac ? e.metaKey : e.ctrlKey;
  switch (e.key) {
    case "ArrowUp":
      if (e.altKey && !mod) return "move-up";
      return e.shiftKey ? "extend-up" : "focus-up";
    case "ArrowDown":
      if (e.altKey && !mod) return "move-down";
      return e.shiftKey ? "extend-down" : "focus-down";
    case "Home":
      return "first";
    case "End":
      return "last";
    case "PageUp":
      return "page-up";
    case "PageDown":
      return "page-down";
    case "Delete":
      return "remove";
    case "Backspace":
      // The Mac "delete" key is Backspace.
      return mac && !e.altKey ? "remove" : null;
    case " ":
      return mod || e.altKey ? null : "toggle";
    case "Escape":
      return "escape";
  }
  if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "a") return "select-all";
  return null;
}
