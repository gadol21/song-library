// What the desktop app's window adds to the page (see src/desktop.rs)
interface Window {
  /** Commands to the native window; only in the desktop app */
  desktopWindow?: { send(command: string): void };
  /** The desktop shim (name kept from the Python app): saves an export with a native Save As dialog */
  pywebview?: { api: { save_export(folder: string, filename: string): Promise<string | false | undefined> } };
  /** Called by the desktop app when the window is maximized or restored */
  setWindowMaximized?: (maximized: boolean) => void;
}
