// Settings modal dialog & Google Colab GPU connection controls.

import { $ } from "./dom.ts";
import { showToast } from "./toast.ts";

interface ColabRuntimeStatus {
  active: boolean;
  phase: "idle" | "starting" | "ready" | "stopping";
  name: string | null;
  gpu: string | null;
  in_flight_jobs: number;
  active_leases: number;
  last_error: string | null;
}

interface ColabStatusResponse {
  has_client: boolean;
  project_id: string | null;
  connected: boolean;
  subscription_tier: string | null;
  eligible_gpus: string[];
  refresh_token_expires_days: number | null;
  login_pending: boolean;
  last_error: string | null;
  runtime: ColabRuntimeStatus;
}

let pollTimer: ReturnType<typeof setInterval> | null = null;
let lastConnected = false;

function formatTier(tier: string | null): string {
  switch (tier) {
    case "SUBSCRIPTION_TIER_PRO_PLUS":
      return "Colab Pro+";
    case "SUBSCRIPTION_TIER_PRO":
      return "Colab Pro";
    case "SUBSCRIPTION_TIER_FREE":
      return "Colab Free";
    default:
      return tier ? tier.replace(/^SUBSCRIPTION_TIER_/, "") : "";
  }
}

function renderStatus(st: ColabStatusResponse): void {
  const badge = $("colab-status-badge");
  const meta = $("colab-meta");
  const metaTier = $("colab-meta-tier");
  const metaGpus = $("colab-meta-gpus");
  const metaProject = $("colab-meta-project");
  const runtimeBar = $("colab-runtime-bar");
  const runtimeText = $("colab-runtime-text");
  const expiryWarn = $("colab-expiry-warning");
  const errMsg = $("colab-error-msg");
  const connectBtn = $("colab-connect-btn");
  const connectBtnText = $("colab-connect-btn-text");
  const uploadPrimaryBtn = $("colab-upload-primary-btn");
  const replaceClientBtn = $("colab-replace-client-btn");
  const disconnectBtn = $("colab-disconnect-btn");
  const helpDetails = $("colab-setup-help");

  const headerPill = $("header-colab-pill");
  const headerText = $("header-colab-text");

  // Badge + primary action buttons
  badge.classList.remove("colab-badge-ok", "colab-badge-pending");
  if (st.connected) {
    badge.textContent = "מחובר";
    badge.classList.add("colab-badge-ok");
    connectBtn.hidden = true;
    uploadPrimaryBtn.hidden = true;
    replaceClientBtn.hidden = false;
    disconnectBtn.hidden = false;
    helpDetails.open = false;
  } else if (st.login_pending) {
    badge.textContent = "ממתין להתחברות בדפדפן...";
    badge.classList.add("colab-badge-pending");
    connectBtn.hidden = false;
    connectBtnText.textContent = "פתח שוב חלון התחברות";
    uploadPrimaryBtn.hidden = true;
    replaceClientBtn.hidden = false;
    disconnectBtn.hidden = true;
  } else if (st.has_client) {
    badge.textContent = "מוכן לחיבור";
    connectBtn.hidden = false;
    connectBtnText.textContent = "חבר את Google Colab";
    uploadPrimaryBtn.hidden = true;
    replaceClientBtn.hidden = false;
    disconnectBtn.hidden = true;
  } else {
    badge.textContent = "לא מוגדר";
    connectBtn.hidden = true;
    uploadPrimaryBtn.hidden = false;
    replaceClientBtn.hidden = true;
    disconnectBtn.hidden = true;
  }

  // Account metadata
  const tierLabel = formatTier(st.subscription_tier);
  const gpusLabel = st.eligible_gpus.length > 0 ? `GPU זמינים: ${st.eligible_gpus.join(", ")}` : "";
  const projLabel = st.project_id ? `פרויקט: ${st.project_id}` : "";
  metaTier.textContent = tierLabel;
  metaTier.hidden = !tierLabel;
  metaGpus.textContent = gpusLabel;
  metaGpus.hidden = !gpusLabel;
  metaProject.textContent = projLabel;
  metaProject.hidden = !projLabel;
  meta.hidden = !tierLabel && !gpusLabel && !projLabel;

  // 7-day Testing token warning
  if (st.connected && st.refresh_token_expires_days !== null && st.refresh_token_expires_days <= 8) {
    expiryWarn.textContent = `לתשומת לבך: הטוקן שהתקבל יפוג בעוד כ-${st.refresh_token_expires_days} ימים (מצב Testing ב-Google Cloud). כדי למנוע פקיעה, הגדר Audience: Personal או Publish app.`;
    expiryWarn.hidden = false;
  } else {
    expiryWarn.hidden = true;
  }

  // Errors
  const combinedErr = st.last_error || st.runtime.last_error;
  if (combinedErr) {
    errMsg.textContent = combinedErr;
    errMsg.hidden = false;
  } else {
    errMsg.hidden = true;
  }

  // Live runtime indicator (both inside Settings dialog and compact header pill)
  const rt = st.runtime;
  if (rt.active || rt.phase === "stopping") {
    const gpuName = rt.gpu || "GPU";
    const statusLabel =
      rt.phase === "starting"
        ? "מפעיל שרת Colab GPU..."
        : rt.phase === "stopping"
          ? "עוצר שרת Colab GPU..."
          : rt.in_flight_jobs > 0
            ? `Colab ${gpuName} פעיל (${rt.in_flight_jobs} משימות)`
            : `Colab ${gpuName} מוכן`;
    runtimeText.textContent = statusLabel;
    runtimeBar.hidden = false;
    headerText.textContent = rt.phase === "starting" ? "מפעיל Colab..." : rt.phase === "stopping" ? "עוצר Colab..." : `Colab ${gpuName}`;
    headerPill.hidden = false;
  } else {
    runtimeBar.hidden = true;
    headerPill.hidden = true;
  }

  // Notify when browser OAuth finishes
  if (!lastConnected && st.connected && pollTimer !== null) {
    showToast("Google Colab חובר בהצלחה!", "success");
  }
  lastConnected = st.connected;

  // Poll while OAuth browser login is pending or runtime is transitioning
  const needsPoll = st.login_pending || rt.phase === "starting" || rt.phase === "stopping";
  if (needsPoll && pollTimer === null) {
    pollTimer = setInterval(() => {
      void refreshColabStatus();
    }, 1500);
  } else if (!needsPoll && pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

export async function refreshColabStatus(): Promise<void> {
  try {
    const res = await fetch("/api/colab/status");
    if (!res.ok) return;
    const data = (await res.json()) as ColabStatusResponse;
    renderStatus(data);
  } catch {
    // Non-fatal
  }
}

function openSettingsDialog(): void {
  const dialog = $("settings-dialog");
  void refreshColabStatus();
  if (!dialog.open) {
    dialog.showModal();
  }
}

export function setupSettingsDialog(): void {
  const dialog = $("settings-dialog");
  const openBtn = $("btn-settings");
  const headerPill = $("header-colab-pill");
  const closeBtn = $("settings-close-btn");
  const fileInput = $("colab-client-file");
  const uploadPrimaryBtn = $("colab-upload-primary-btn");
  const replaceClientBtn = $("colab-replace-client-btn");
  const connectBtn = $("colab-connect-btn");
  const disconnectBtn = $("colab-disconnect-btn");
  const stopBtn = $("colab-stop-btn");

  openBtn.addEventListener("click", openSettingsDialog);
  headerPill.addEventListener("click", openSettingsDialog);
  closeBtn.addEventListener("click", () => dialog.close());

  // Fallback light-dismiss for browsers without native <dialog closedby="any">
  if (!("closedBy" in HTMLDialogElement.prototype)) {
    const outside = (e: PointerEvent): boolean => {
      const r = dialog.getBoundingClientRect();
      return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
    };
    let pressedOutside = false;
    dialog.addEventListener("pointerdown", (e) => {
      pressedOutside = outside(e);
    });
    dialog.addEventListener("pointerup", (e) => {
      if (pressedOutside && outside(e)) dialog.close();
    });
  }

  const pickClientFile = () => {
    fileInput.value = "";
    fileInput.click();
  };
  uploadPrimaryBtn.addEventListener("click", pickClientFile);
  replaceClientBtn.addEventListener("click", pickClientFile);

  fileInput.addEventListener("change", async () => {
    const file = fileInput.files?.[0];
    if (!file) return;
    try {
      const text = await file.text();
      const res = await fetch("/api/colab/client", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ client_json: text }),
      });
      const data = await res.json();
      if (!res.ok) {
        showToast(data.detail || "שמירת קובץ ה-OAuth נכשלה", "error");
        return;
      }
      renderStatus(data as ColabStatusResponse);
      showToast("קובץ ה-OAuth נשמר — כעת לחץ על 'חבר את Google Colab'", "success");
    } catch {
      showToast("לא ניתן לקרוא את הקובץ שנבחר", "error");
    }
  });

  connectBtn.addEventListener("click", async () => {
    connectBtn.disabled = true;
    try {
      const res = await fetch("/api/colab/connect", { method: "POST" });
      const data = await res.json();
      if (!res.ok) {
        showToast(data.detail || "פתיחת ההתחברות נכשלה", "error");
        return;
      }
      if (data.status) renderStatus(data.status as ColabStatusResponse);
      if (typeof data.auth_url === "string" && data.auth_url) {
        window.open(data.auth_url, "_blank", "noopener");
      }
    } catch {
      showToast("שגיאה בפתיחת ההתחברות ל-Google Colab", "error");
    } finally {
      connectBtn.disabled = false;
    }
  });

  disconnectBtn.addEventListener("click", async () => {
    disconnectBtn.disabled = true;
    try {
      const res = await fetch("/api/colab/disconnect", { method: "POST" });
      if (res.ok) {
        const data = (await res.json()) as ColabStatusResponse;
        renderStatus(data);
        showToast("Google Colab נותק", "info");
      }
    } finally {
      disconnectBtn.disabled = false;
    }
  });

  stopBtn.addEventListener("click", async () => {
    stopBtn.disabled = true;
    try {
      const res = await fetch("/api/colab/stop", { method: "POST" });
      if (res.ok) {
        const data = (await res.json()) as ColabStatusResponse;
        renderStatus(data);
        showToast("שרת ה-Colab GPU נעצר", "info");
      }
    } finally {
      stopBtn.disabled = false;
    }
  });

  // Initial silent check so header pill reflects any active runtime on page load
  void refreshColabStatus();
}
