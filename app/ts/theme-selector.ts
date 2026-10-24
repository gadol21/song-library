import { $ } from "./dom.ts";
import { saveUiSettings } from "./ui-settings.ts";

// The page's look is the data-theme attribute on <html>. The server writes the saved theme (default: original)
// into the page as it sends it, so the first paint is right; this keeps the menu in sync and saves choices.

const THEMES = ["original", "dark", "light"];
const DEFAULT_THEME = "original";

function currentTheme(): string {
  return document.documentElement.dataset.theme || DEFAULT_THEME;
}

function applyTheme(theme: string): void {
  if (!THEMES.includes(theme)) theme = DEFAULT_THEME;
  document.documentElement.dataset.theme = theme;
  document.querySelectorAll<HTMLElement>("[data-theme-option]").forEach((item) => {
    item.setAttribute("aria-checked", String(item.dataset.themeOption === theme));
  });
  saveUiSettings({ theme });
}

export function setupThemeSelector(): void {
  const btn = $("btn-theme");
  const menu = $("theme-menu");
  const closeMenu = () => {
    menu.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };

  document.querySelectorAll<HTMLElement>("[data-theme-option]").forEach((item) => {
    const option = item.dataset.themeOption!;
    item.setAttribute("aria-checked", String(option === currentTheme()));
    item.addEventListener("click", () => {
      applyTheme(option);
      closeMenu();
    });
  });
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    menu.hidden = !menu.hidden;
    btn.setAttribute("aria-expanded", String(!menu.hidden));
  });
  document.addEventListener("click", (e) => {
    if (!menu.hidden && !menu.contains(e.target as Node)) closeMenu();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeMenu();
  });
}
