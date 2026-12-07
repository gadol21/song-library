import { $ } from "./dom.ts";
import { sendTelemetryEvent } from "./telemetry.ts";

// ==================== SELF-UPDATE (desktop app only) ====================
// The desktop app checks in the background at startup whether a newer exe is published. This asks for the answer and, if
// there is one, offers it; "not now" only closes the dialog (it comes back at the next start).
/** What /__desktop/update/status answers */
interface UpdateStatus {
  state: "idle" | "checking" | "available" | "downloading" | "installing" | "failed";
  size?: number;
  done: number;
  published?: string | null;
  error?: string | null;
}

export function setupUpdateCheck(): void {
  if (!(window.pywebview && window.pywebview.api)) return; // the desktop shim: no updates in a browser
  const modal = $("update-modal");
  const text = $("update-text");
  const progress = $("update-progress");
  const progressText = $("update-progress-text");
  const errorBox = $("update-error");
  const installBtn = $("update-install");
  const dismissBtn = $("update-dismiss");
  const baseText = text.textContent;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const status = async (method = "GET", path = "status"): Promise<UpdateStatus> => {
    const res = await fetch("/__desktop/update/" + path, { method });
    if (!res.ok) throw new Error("HTTP " + res.status);
    return res.json();
  };
  // Numbers and units keep their order inside Hebrew text (isolated left-to-right runs)
  const ltr = (t: string) => "\u2066" + t + "\u2069";
  const mb = (bytes: number) => (bytes / 1048576).toFixed(1);

  function render(st: UpdateStatus) {
    const busy = st.state === "downloading" || st.state === "installing";
    installBtn.disabled = busy;
    dismissBtn.disabled = busy;
    progress.hidden = !busy;
    if (st.state === "downloading") {
      progressText.textContent = st.size ? `מוריד... ${ltr(`${mb(st.done)} / ${mb(st.size)} MB`)}` : `מוריד... ${ltr(`${mb(st.done)} MB`)}`;
    } else if (st.state === "installing") {
      progressText.textContent = "מתקין ופותח מחדש...";
    }
    errorBox.hidden = !st.error;
    errorBox.textContent = st.error ? `העדכון נכשל: ${st.error}` : "";
    installBtn.textContent = st.error ? "נסה שוב" : "הורד והתקן";
    const when = st.published ? new Date(st.published) : null;
    const details = [];
    if (when && !isNaN(when.getTime())) details.push("פורסמה ב-" + ltr(when.toLocaleString("he-IL", { dateStyle: "short", timeStyle: "short" })));
    if (st.size) details.push(ltr(mb(st.size) + " MB"));
    text.textContent = baseText + (details.length ? ` (${details.join(", ")})` : "");
  }

  async function follow(): Promise<void> {
    clearTimeout(timer);
    try {
      const st = await status();
      render(st);
      if (st.state === "downloading" || st.state === "installing") timer = setTimeout(follow, 400);
    } catch (e) {
      // The app is restarting: the page is about to go away
      progress.hidden = false;
      progressText.textContent = "מפעיל מחדש...";
      timer = setTimeout(follow, 1000);
    }
  }

  dismissBtn.addEventListener("click", () => {
    modal.classList.remove("active");
    sendTelemetryEvent({ event_type: "app_update", action: "dismiss", status: "ok" });
  });
  installBtn.addEventListener("click", async () => {
    errorBox.hidden = true;
    try {
      render(await status("POST", "install"));
    } catch (e) {
      errorBox.hidden = false;
      errorBox.textContent = "העדכון נכשל: " + (e as Error).message;
      return;
    }
    follow();
  });

  // The check runs in the background: ask until it has an answer (about a minute at most)
  (async () => {
    for (let i = 0; i < 40; i++) {
      let st: UpdateStatus;
      try {
        st = await status();
      } catch (e) {
        return;
      }
      if (st.state === "available") {
        render(st);
        modal.classList.add("active");
        return;
      }
      if (st.state !== "checking" && !(st.state === "idle" && i < 5)) return;
      await new Promise((resolve) => setTimeout(resolve, 1500));
    }
  })();
}
