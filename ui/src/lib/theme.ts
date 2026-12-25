// Light and dark mode: follows the system unless the user picks one in
// Settings › Appearance. The choice is kept in this computer's local
// storage only.

export type ThemeChoice = "system" | "light" | "dark";

const KEY = "qfo.theme";

export function loadTheme(): ThemeChoice {
  try {
    const v = localStorage.getItem(KEY);
    return v === "light" || v === "dark" ? v : "system";
  } catch {
    return "system";
  }
}

export function saveTheme(t: ThemeChoice): void {
  try {
    if (t === "system") localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, t);
  } catch {
    // Storage can be unavailable; the choice then lasts for this session.
  }
}

/** The theme to show for a choice and the system preference. */
export function resolveTheme(choice: ThemeChoice, systemDark: boolean): "light" | "dark" {
  return choice === "system" ? (systemDark ? "dark" : "light") : choice;
}

export function applyTheme(choice: ThemeChoice): void {
  const dark = window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? true;
  const t = resolveTheme(choice, dark);
  const root = document.documentElement;
  root.classList.toggle("dark", t === "dark");
  root.classList.toggle("light", t === "light");
}
