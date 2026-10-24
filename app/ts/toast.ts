import { $ } from "./dom.ts";

export type ToastKind = "info" | "success" | "error";

export function showToast(message: string, type: ToastKind = "info"): void {
  const container = $("toast-container");
  const toast = document.createElement("div");
  toast.className = `toast toast-${type}`;
  toast.innerText = message;
  container.appendChild(toast);
  setTimeout(() => {
    toast.style.opacity = "0";
    setTimeout(() => toast.remove(), 300);
  }, 3500);
}
