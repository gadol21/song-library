import { $ } from "./dom.ts";

export type ToastKind = "info" | "success" | "error";

export function showToast(message: string, type: ToastKind = "info", replaceKey?: string): void {
  const container = $("toast-container");
  if (replaceKey) {
    for (const existing of container.querySelectorAll<HTMLElement>(".toast")) {
      if (existing.dataset.toastKey === replaceKey) existing.remove();
    }
  }
  const toast = document.createElement("div");
  toast.className = `toast toast-${type}`;
  if (replaceKey) toast.dataset.toastKey = replaceKey;
  toast.innerText = message;
  container.appendChild(toast);
  setTimeout(() => {
    toast.style.opacity = "0";
    setTimeout(() => toast.remove(), 300);
  }, 3500);
}
