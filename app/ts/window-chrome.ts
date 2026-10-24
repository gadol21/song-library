import { $one } from "./dom.ts";
import { raw, setHtml } from "./html.ts";

// ==================== WINDOW CHROME (desktop app only) ====================
// The desktop window has no Windows title bar: the header is the title bar. Empty parts of it drag the window (double click
// maximizes), the buttons at the top right minimize / maximize / close, and thin strips along the edges resize it. The
// commands go to the native window (desktop.rs `window_command`).
export function setupWindowChrome(): void {
  const win = window.desktopWindow;
  const header = document.querySelector("header");
  if (!win || !header) return;
  document.documentElement.classList.add("desktop-window");

  const icons = {
    minimize: raw('<svg viewBox="0 0 10 10"><path d="M0 5h10" /></svg>'),
    maximize: raw('<svg viewBox="0 0 10 10"><rect x="0.5" y="0.5" width="9" height="9" /></svg>'),
    restore: raw('<svg viewBox="0 0 10 10"><path d="M2.5 2.5v-2h7v7h-2M0.5 2.5h7v7h-7z" /></svg>'),
    close: raw('<svg viewBox="0 0 10 10"><path d="M0 0l10 10M10 0L0 10" /></svg>'),
  };
  const labels = { minimize: "מזעור", maximize: "הגדלה", close: "סגירה" };
  const controls = document.createElement("div");
  controls.className = "window-controls";
  for (const name of ["minimize", "maximize", "close"] as const) {
    const button = document.createElement("button");
    button.className = "window-control window-" + name;
    button.title = labels[name];
    setHtml(button, icons[name]);
    button.addEventListener("click", () => win.send(name));
    controls.appendChild(button);
  }
  header.appendChild(controls);

  window.setWindowMaximized = (maximized) => {
    document.documentElement.classList.toggle("window-maximized", maximized);
    const button = $one(".window-maximize", controls);
    setHtml(button, maximized ? icons.restore : icons.maximize);
    button.title = maximized ? "שחזור" : labels.maximize;
  };

  const onBackground = (event: MouseEvent) => !(event.target as Element).closest("a, button, input, select, textarea");
  // The first press hands the mouse to the native window drag, which swallows the release, so the browser never reports a
  // double click: it is recognized here from two presses close in time and place instead.
  let lastPress = { time: 0, x: 0, y: 0 };
  header.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || !onBackground(event)) return;
    const now = performance.now();
    const again = now - lastPress.time < 500 && Math.hypot(event.screenX - lastPress.x, event.screenY - lastPress.y) < 6;
    lastPress = again ? { time: 0, x: 0, y: 0 } : { time: now, x: event.screenX, y: event.screenY };
    win.send(again ? "maximize" : "drag");
  });

  for (const edge of ["n", "s", "e", "w", "ne", "nw", "se", "sw"]) {
    const strip = document.createElement("div");
    strip.className = "resize-edge resize-" + edge;
    strip.addEventListener("mousedown", (event) => {
      if (event.button === 0) win.send("resize:" + edge);
    });
    document.body.appendChild(strip);
  }
}
