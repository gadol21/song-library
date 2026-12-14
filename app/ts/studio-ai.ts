import {
  AI_DIALOG_KARAOKE,
  AI_DIALOG_LYRICS,
  AI_DIALOG_REMATCH,
  AI_DIALOG_SINGER,
  AI_DIALOG_TIMING,
  hideAiModal,
  renderAiCost,
  renderAiWarnings,
  renderForcedAlignmentQuality,
  renderTranscriptionUsage,
  setAiDialogText,
  showAiError,
  showAiProgress,
  showAiResult,
  updateAiProgress,
} from "./ai-dialog.ts";
import { errorDetail, sendJson } from "./api.ts";
import { $, icon } from "./dom.ts";
import { formatTime, formatVideoLength } from "./format.ts";
import { NO_HTML, SafeHtml, html } from "./html.ts";
import { hasActionableAudit } from "./lyrics-audit.ts";
import { openLyricsAuditModal, setupLyricsAuditDialog } from "./lyrics-audit-dialog.ts";
import { studio } from "./state.ts";
import {
  WORD_LEAD_SECONDS,
  showSourceTab,
  studioHasKaraoke,
  studioHasReusableTranscript,
  studioHasSinger,
  updateAudioUi,
  updateTimingHint,
  updateTimingLock,
} from "./studio-audio.ts";
import { cutToSave } from "./studio-cut.ts";
import { openStudioDrawer } from "./studio-drawer.ts";
import { recordStudioChange } from "./studio-history.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { saveCurrentSong, scheduleSongSave } from "./studio-song.ts";
import { maybeAutoGenerateBackground, updateSongThemeUi } from "./studio-theme.ts";
import { renderVersesList } from "./studio-verses.ts";
import { openForcedAlignmentReview, refreshForcedAlignmentReview } from "./forced-alignment-review-dialog.ts";
import { isGoodForcedAlignmentChosen } from "./transcript-review.ts";
import { refreshTranscriptReview } from "./transcript-review-dialog.ts";
import {
  applyRetiming,
  applyTimings,
  expandMinifiedVerses,
  findMinifiedVerses,
  formatQualitySummary,
  insertSuggestedRepeats,
  positionAfterInsertions,
} from "./timing-results.ts";
import type { ForcedAlignmentQuality, SuggestedRepeat, TimingSource, TimingVersions, VerseTiming } from "./timing-results.ts";
import { sendTimingFeedback } from "./telemetry.ts";
import { showToast } from "./toast.ts";
import type { AiCost, ForcedAlignmentHealth, FoundVideo, Line, LyricsAudit, TranscriptionUsage, Verse } from "./types.ts";
import { syncVersesFromLyrics } from "./verse-sync.ts";
import { firstUntimedVerseIndex, isVerseTimed } from "./verses.ts";
import { importVideo } from "./video-import.ts";

// The studio's AI and search features: automatic word timing, finding lyrics, finding a karaoke or singer version on YouTube.

/** What /api/ai/time-words answers */
interface TimingResponse {
  detail?: string;
  attempt_id?: string;
  timings: VerseTiming[];
  lines?: (Line[] | null)[];
  warnings: string[];
  /** The verse texts that were timed */
  verses?: string[];
  inserted?: { index: number }[];
  suggested_repeats?: SuggestedRepeat[];
  transcript?: unknown;
  reused_transcript?: boolean;
  reused_scribe?: boolean;
  timing_source?: TimingSource;
  timing_versions?: TimingVersions;
  fa_health?: ForcedAlignmentHealth;
  lyrics_audit?: LyricsAudit;
  audit_cost?: AiCost;
  forced_alignment_quality?: ForcedAlignmentQuality;
  usage?: TranscriptionUsage;
  cost?: AiCost;
}

/** Repeat suggestions from the last automatic timing, while the result dialog is open */
let pendingRepeats: { sentTexts: string[]; items: SuggestedRepeat[] } | null = null;

function renderSuggestedRepeats(repeats: readonly SuggestedRepeat[]): SafeHtml {
  if (!repeats.length) return NO_HTML;
  const hasExpand = repeats.some((r) => r.replace_verse !== undefined && r.replace_verse !== null);
  const allExpand = repeats.every((r) => r.replace_verse !== undefined && r.replace_verse !== null);
  const title = allExpand
    ? "נמצאו בתים מקוצרים שהמשכם נשמע בהקלטה (המילים לא שונו):"
    : hasExpand
      ? "נשמעו בהקלטה חזרות או המשכים של בתים מקוצרים שאינם כתובים במילים (המילים לא שונו):"
      : "נשמעו בהקלטה חזרות שאינן כתובות במילים (המילים לא שונו):";
  const allLabel = hasExpand ? `החל הכל (${repeats.length})` : `הוסף הכל (${repeats.length})`;
  const addAll =
    repeats.length > 1
      ? html`<button type="button" class="btn btn-sm btn-secondary" data-add-repeat="all">${icon("plus")}<span>${allLabel}</span></button>`
      : "";
  return html`
    <div class="ai-repeat-suggestions">
      <div class="ai-repeat-head">
        <div class="ai-repeat-title">${icon("alert")}<span>${title}</span></div>
        ${addAll}
      </div>
      ${repeats.map((r, i) => {
        const isExpand = r.replace_verse !== undefined && r.replace_verse !== null;
        return html`
          <div class="ai-repeat-item">
            <span>${r.message}</span>
            <button type="button" class="btn btn-sm btn-secondary" data-add-repeat="${i}">${icon("plus")}<span>${isExpand ? "הרחב" : "הוסף"}</span></button>
          </div>`;
      })}
      <small class="ai-repeat-hint">אם מדובר בתמלול שגוי, התעלם מהצעה זו — המילים שלך נשארו כפי שכתבת.</small>
    </div>`;
}

const TIMING_SOURCE_LABELS: Record<TimingSource, string> = {
  forced_alignment: "התאמה ישירה",
  scribe: "תמלול (Scribe)",
};

/** Clears the cached alternative timing versions and any stale lyrics audit (e.g. when audio, lyrics, or song changes) */
export function clearTimingVersions(): void {
  const hadQuality = studio.forcedAlignmentQuality !== null;
  studio.timingVersions = null;
  studio.activeTimingSource = null;
  studio.recommendedTimingSource = null;
  studio.pendingLyricsAudit = null;
  studio.forcedAlignmentQuality = null;
  updateTimingSourceUi();
  if (hadQuality) renderVersesList();
}

/** Shows the Forced Alignment / Scribe switcher bar whenever both versions are available */
export function updateTimingSourceUi(): void {
  const bar = $("timing-source-bar");
  const versions = studio.timingVersions;
  const available = !!(versions?.forced_alignment && versions?.scribe && studio.activeTimingSource);
  bar.hidden = !available;
  const pill = $("timing-quality-pill");
  const reviewBtn = $("btn-review-alignment");
  reviewBtn.hidden = !studio.forcedAlignmentQuality;
  if (!available) {
    pill.hidden = true;
    return;
  }
  const active = studio.activeTimingSource!;
  const forcedBtn = $("btn-source-forced");
  const scribeBtn = $("btn-source-scribe");
  forcedBtn.classList.toggle("active", active === "forced_alignment");
  forcedBtn.setAttribute("aria-pressed", String(active === "forced_alignment"));
  scribeBtn.classList.toggle("active", active === "scribe");
  scribeBtn.setAttribute("aria-pressed", String(active === "scribe"));
  const quality = studio.forcedAlignmentQuality;
  if (quality) {
    const summary = formatQualitySummary(quality);
    pill.hidden = false;
    pill.className = `timing-quality-pill ${summary.level} clickable`;
    pill.textContent = summary.label;
    pill.title = `${summary.detail} (לחץ לבדיקת התאמה אוטומטית)`;
  } else {
    pill.hidden = true;
  }
  const rec = studio.recommendedTimingSource;
  $("timing-source-note").textContent = rec ? `מומלץ אוטומטית: ${TIMING_SOURCE_LABELS[rec]}` : "";
}

/** Instantly switches between the Forced Alignment and Scribe v2 timing results with zero API calls */
function switchTimingSource(source: TimingSource): void {
  const version = studio.timingVersions?.[source];
  if (!version || studio.activeTimingSource === source) return;
  const previousSource = studio.activeTimingSource;
  const currentTexts = studio.verses.map((v) => v.text);
  const textsChanged = version.verses.length !== currentTexts.length || version.verses.some((t, i) => t !== currentTexts[i]);
  if (textsChanged) {
    $("song-raw-lyrics").value = version.verses.join("\n\n");
    syncVersesFromLyrics();
  }
  applyTimings(studio.verses, version.timings, version.lines);
  studio.activeTimingSource = source;
  sendTimingFeedback("source_switched", {
    from: previousSource,
    to: source,
    recommended: studio.recommendedTimingSource,
  });
  studio.selectedWord = null;
  studio.expandedVerseId = null;
  studio.tapProgress = null;
  studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
  updateTimingSourceUi();
  void refreshTranscriptReview();
  recordStudioChange();
  scheduleSongSave(true);
  showToast(`הוחלף לתזמון לפי ${TIMING_SOURCE_LABELS[source]}`, "info");
}

// Shared by every AI timing option: checks, progress dialog, applying the result, showing the cost.
// sendRequest(verseTexts) must return the fetch Response of the option's API call.
async function runAiTiming(
  progressMessage: string,
  sendRequest: (verseTexts: string[]) => Promise<Response>,
  rematch = false,
  skipConfirm = false,
): Promise<void> {
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  if (studio.verses.length === 0) {
    showToast("נא להוסיף מילים לפני התזמון האוטומטי", "error");
    return;
  }
  if (!skipConfirm && studio.verses.some(isVerseTimed) && !confirm("התזמונים הקיימים יוחלפו בתזמון האוטומטי. להמשיך?")) {
    return;
  }

  pendingRepeats = null;
  const sentTexts = studio.verses.map((v) => v.text);
  setAiDialogText(rematch ? AI_DIALOG_REMATCH : AI_DIALOG_TIMING);
  showAiProgress(progressMessage);
  try {
    const res = await sendRequest(sentTexts);
    const data: TimingResponse = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "התזמון האוטומטי נכשל");

    if (data.attempt_id) {
      studio.lastTimingAttemptId = data.attempt_id;
    }
    const notes = [...data.warnings];
    const edited = studio.verses.length !== sentTexts.length || studio.verses.some((v, i) => v.text !== sentTexts[i]);
    let timed = 0;
    if (!edited) {
      timed = applyTimings(studio.verses, data.timings, data.lines);
      if (data.timing_versions?.forced_alignment && data.timing_versions?.scribe) {
        studio.timingVersions = data.timing_versions;
        studio.activeTimingSource = data.timing_source ?? "scribe";
        studio.recommendedTimingSource = studio.activeTimingSource;
        studio.forcedAlignmentQuality = data.forced_alignment_quality ?? null;
      } else {
        studio.timingVersions = null;
        studio.activeTimingSource = null;
        studio.recommendedTimingSource = null;
        studio.forcedAlignmentQuality = null;
      }
      updateTimingSourceUi();
    } else {
      notes.push("המילים שונו בזמן התזמון, ולכן התוצאה לא הוחלה");
      clearTimingVersions();
    }
    if (data.transcript) {
      studio.transcript = data.transcript;
      const faChosen = !edited && isGoodForcedAlignmentChosen(data.timing_source ?? null, data.timing_source ?? null, data.forced_alignment_quality ?? null);
      studio.transcriptFresh = !edited && !faChosen;
      updateTimingHint();
    }
    if (timed > 0) {
      studio.timingNeeded = false;
      updateTimingLock();
    }
    studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
    studio.tapProgress = null;
    renderVersesList();
    updateLivePreview($("studio-audio").currentTime);
    if (timed > 0) recordStudioChange();
    if (timed > 0 || data.transcript) scheduleSongSave(true);

    // Layer 2 follow-up: if Layer 1 flagged a mismatch and no cached audit came back yet, update the progress message
    // so the user knows why it's taking a few extra seconds, then run /api/ai/audit-lyrics automatically.
    let audit = data.lyrics_audit;
    if (!edited && data.fa_health?.mismatch_detected && !audit) {
      updateAiProgress("נראה שחלק מהמילים לא תואמות להקלטה — בודק מה מושר בפועל...", "התזמון כבר נשמר; בדיקת המילים ב-AI לוקחת בדרך כלל כ-15–30 שניות.");
      try {
        const auditForm = new FormData();
        auditForm.append("verses", JSON.stringify(sentTexts));
        auditForm.append("flagged_verses", JSON.stringify(data.fa_health.flagged_verses));
        const title = $("song-title").value.trim();
        const artist = $("song-artist").value.trim();
        if (title) auditForm.append("title", title);
        if (artist) auditForm.append("artist", artist);
        if (data.attempt_id) auditForm.append("attempt_id", data.attempt_id);
        const karaokeUrl = studio.youtubeUrl || studio.song?.youtube_url || "";
        const singerUrl = studio.singerUrl || studio.song?.singer_youtube_url || "";
        if (karaokeUrl) auditForm.append("karaoke_youtube_url", karaokeUrl);
        if (singerUrl) auditForm.append("singer_youtube_url", singerUrl);
        if (studio.singerFile) auditForm.append("singer_audio", studio.singerFile, studio.singerFile.name || "singer.mp3");
        if (studio.transcript) auditForm.append("cached_transcript", JSON.stringify(studio.transcript));
        if (studio.song?.id) auditForm.append("song_id", studio.song.id);
        const auditRes = await fetch("/api/ai/audit-lyrics", { method: "POST", body: auditForm });
        if (auditRes.ok) {
          const auditData: { lyrics_audit?: LyricsAudit; lyrics_audit_lyrics_sha256?: string } = await auditRes.json().catch(() => ({}));
          if (auditData.lyrics_audit) {
            audit = auditData.lyrics_audit;
            // Cache inside studio.transcript and save so repeated runs never re-bill Gemini
            if (studio.transcript && typeof studio.transcript === "object") {
              const tObj = studio.transcript as Record<string, unknown>;
              tObj.lyrics_audit = audit;
              if (auditData.lyrics_audit_lyrics_sha256) {
                tObj.lyrics_audit_lyrics_sha256 = auditData.lyrics_audit_lyrics_sha256;
              }
              scheduleSongSave(true);
            }
          }
        }
      } catch {
        // Non-fatal: timings are already saved; fall through to the regular timing summary
      }
    }

    const stillUnedited = studio.verses.length === sentTexts.length && studio.verses.every((v, i) => v.text === sentTexts[i]);
    const hasAudit = stillUnedited && hasActionableAudit(audit);
    studio.pendingLyricsAudit = hasAudit ? { sentTexts, audit: audit! } : null;
    void refreshTranscriptReview(true);
    void refreshForcedAlignmentReview(true);

    const repeats = !edited && Array.isArray(data.suggested_repeats) ? data.suggested_repeats : [];
    if (repeats.length > 0) pendingRepeats = { sentTexts, items: repeats };

    // Streamlined flow #1: when Layer 1+2 found concrete lyrics mismatches, hand straight off to the approval modal
    if (hasAudit) {
      hideAiModal();
      openLyricsAuditModal();
      return;
    }

    // Streamlined flow #2: when Forced Alignment matched cleanly (or Gemini cleared a Layer 1 false alarm) with no warnings or repeats, auto-close with a toast
    const cleanMatch =
      !edited &&
      timed === sentTexts.length &&
      data.timing_source === "forced_alignment" &&
      notes.length === 0 &&
      repeats.length === 0 &&
      (!data.fa_health?.mismatch_detected || audit?.overall_match === "exact");
    if (cleanMatch) {
      hideAiModal();
      showToast(`תוזמנו ${timed} בתים בהצלחה`, "success");
      return;
    }

    if (!edited && data.fa_health?.mismatch_detected && !audit && data.fa_health.flagged_verses.length > 0) {
      const nums = data.fa_health.flagged_verses.map((v) => v + 1).join(", ");
      notes.unshift(`נראה שהמילים בבתים ${nums} לא תואמות במלואן להקלטה הזו.`);
    }

    const usageBlock = data.reused_transcript
      ? html`<p class="ai-note">גרסת הזמר והמילים לא השתנו, ולכן השתמשנו בתמלול ובהתאמה הקיימים מהמטמון (ללא קריאת API וללא עלות נוספת).</p>`
      : data.cost
        ? renderAiCost(data.cost)
        : renderTranscriptionUsage(data.usage);
    const sourceNote =
      data.timing_source === "forced_alignment"
        ? "התזמון מבוסס על התאמה ישירה למילים (Forced Alignment) לאחר שרוב המילים תוזמנו בהצלחה."
        : "התזמון מבוסס על תמלול של גרסת הזמר.";
    const switchHint =
      studio.timingVersions?.forced_alignment && studio.timingVersions?.scribe
        ? " אפשר להחליף בכל רגע בין ההתאמה הישירה לתמלול (Scribe) בסרגל שמעל התצוגה המקדימה."
        : "";

    showAiResult(html`
      <p class="result-status success">${icon("check-circle")} תוזמנו ${timed} מתוך ${sentTexts.length} בתים</p>
      ${renderForcedAlignmentQuality(edited ? undefined : data.forced_alignment_quality)}
      ${renderAiWarnings(notes)}
      ${renderSuggestedRepeats(repeats)}
      <p class="ai-note">${sourceNote}${switchHint} כל מילה מודגשת ${WORD_LEAD_SECONDS} שניות לפני שהזמר שר אותה. מומלץ להאזין ולכוון בתים בגרירה או עם ‎-0.5 / +0.5‎ לפי הצורך. כדי לכוון מילה אחת, לחץ עליה בסרגל המילים שמעל ציר הזמן.</p>
      ${usageBlock}
    `);
  } catch (err) {
    showAiError(err);
  }
}

async function applySuggestedRepeats(target: string): Promise<void> {
  const pending = pendingRepeats;
  if (!pending) return;
  syncVersesFromLyrics();
  const unchanged = studio.verses.length === pending.sentTexts.length && studio.verses.every((v, i) => v.text === pending.sentTexts[i]);
  if (!unchanged) {
    showToast("המילים שונו מאז התזמון, לא ניתן להוסיף את החזרה אוטומטית", "error");
    return;
  }
  const chosen = target === "all" ? pending.items : [pending.items[Number(target)]].filter((r): r is SuggestedRepeat => !!r);
  if (chosen.length === 0) return;
  sendTimingFeedback("suggested_repeats_applied", { target, count: chosen.length });
  pendingRepeats = null;
  const nextTexts = insertSuggestedRepeats(pending.sentTexts, chosen);
  $("song-raw-lyrics").value = nextTexts.join("\n\n");
  syncVersesFromLyrics();
  await autoTimeWords(true);
}

// ---------- Automatic timing of the words ----------
export function setupAutoTiming(): void {
  $("btn-ai-timing").addEventListener("click", () => void autoTimeWords());
  $("btn-source-forced").addEventListener("click", () => switchTimingSource("forced_alignment"));
  $("btn-source-scribe").addEventListener("click", () => switchTimingSource("scribe"));
  $("timing-quality-pill").addEventListener("click", () => void openForcedAlignmentReview());
  $("btn-timing-unlock").addEventListener("click", () => {
    studio.timingNeeded = false;
    updateTimingLock();
    recordStudioChange();
  });
  $("song-raw-lyrics").addEventListener("input", () => {
    clearTimingVersions();
    updateTimingHint();
    void refreshTranscriptReview();
  });
  setupLyricsAuditDialog({
    onApproveRetime: async () => {
      await autoTimeWords(true);
    },
    onClose: () => {
      void refreshTranscriptReview();
    },
  });
  // The dialog shared by every AI feature
  $("ai-modal-close").addEventListener("click", () => {
    pendingRepeats = null;
    $("ai-timing-modal").classList.remove("active");
  });
  $("ai-modal-result").addEventListener("click", (e) => {
    const targetEl = e.target as Element;
    if (targetEl.closest("[data-open-fa-review]")) {
      pendingRepeats = null;
      $("ai-timing-modal").classList.remove("active");
      void openForcedAlignmentReview();
      return;
    }
    const btn = targetEl.closest<HTMLElement>("[data-add-repeat]");
    if (!btn) return;
    void applySuggestedRepeats(btn.dataset.addRepeat!);
  });
  updateTimingSourceUi();
  updateAudioUi();
}

/** Says why the words cannot be timed yet (and shows it), or that they can */
function timingPrerequisitesMissing(): boolean {
  if (!studioHasSinger()) {
    openStudioDrawer("audio");
    showToast("חסרה גרסה עם זמר. הוסף אותה במגירת השמע.", "error");
    return true;
  }
  if (studio.singerRecorded && studio.recordingStale) {
    openStudioDrawer("audio");
    showToast("ההקלטה נעשתה על גרסת קריוקי אחרת. הקלט שוב על הגרסה הנוכחית.", "error");
    return true;
  }
  if (studio.audioMode === "two_versions" && !studioHasKaraoke()) {
    openStudioDrawer("audio");
    showToast('חסרה גרסת קריוקי. הוסף אותה, או עבור ל"גרסת זמר בלבד".', "error");
    return true;
  }
  return false;
}

async function autoTimeWords(skipConfirm = false): Promise<void> {
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  if (studio.verses.length === 0) {
    openStudioDrawer("lyrics");
    showToast("נא להוסיף מילים לפני התזמון האוטומטי", "error");
    return;
  }
  if (timingPrerequisitesMissing()) return;
  if (cutToSave()) {
    if (studio.convertingVideoSong) {
      showToast('לחץ קודם "החל חיתוך" או בטל את החיתוך לפני התזמון האוטומטי', "error");
      return;
    }
    const saved = await saveCurrentSong(false, { applyCut: true, validate: false });
    if (!saved) return;
  }
  if (!skipConfirm) {
    const verseTexts = studio.verses.map((v) => v.text);
    const minified = findMinifiedVerses(verseTexts);
    if (minified.length > 0) {
      const prompt =
        minified.length === 1
          ? `בית ${minified[0].target_verse + 1} נראה מקוצר ("${minified[0].short_text}") — קיצור כזה פוגע בהתאמה הישירה.\nלהרחיב אותו אוטומטית למילות בית ${minified[0].source_verse + 1} המלאות לפני התזמון?`
          : `נמצאו ${minified.length} בתים מקוצרים (${minified.map((m) => `בית ${m.target_verse + 1}`).join(", ")}) — קיצור כזה פוגע בהתאמה הישירה.\nלהרחיב אותם אוטומטית למילים המלאות לפני התזמון?`;
      if (confirm(prompt)) {
        const expanded = expandMinifiedVerses(verseTexts, minified);
        $("song-raw-lyrics").value = expanded.join("\n\n");
        syncVersesFromLyrics();
        recordStudioChange();
      }
    }
  }
  const rematch = studioHasReusableTranscript();
  const progress = rematch ? "מתאים את המילים לתמלול הקיים..." : "מתמלל את גרסת הזמר ומתזמן כל מילה...";
  return runAiTiming(
    progress,
    (verseTexts) => {
      const form = new FormData();
      form.append("verses", JSON.stringify(verseTexts));
      const title = $("song-title").value.trim();
      const artist = $("song-artist").value.trim();
      if (title) form.append("title", title);
      if (artist) form.append("artist", artist);
      appendTimingAudio(form);
      return fetch("/api/ai/time-words", { method: "POST", body: form });
    },
    rematch,
    skipConfirm,
  );
}

// The recordings the server times from: the singer version, and the karaoke version it is lined up with
function appendTimingAudio(form: FormData): void {
  if (studio.singerFile) form.append("singer_audio", studio.singerFile, studio.singerFile.name || "singer.mp3");
  form.append("audio_mode", studio.audioMode);
  // Made from the singer version (or about to be): one timeline. Otherwise the server lines the two up.
  if (studio.singerRecorded) {
    form.append("same_timeline", "1"); // sung along with the karaoke version: nothing to line up
    form.append("singer_recorded", "1");
  } else if (studio.audioMode === "singer_only" && (studio.karaokeDerived || !studioHasKaraoke())) {
    form.append("karaoke_from_singer", "1");
  } else if (studio.karaokeFile) {
    form.append("karaoke_audio", studio.karaokeFile, studio.karaokeFile.name || "karaoke.mp3");
  }
  const karaokeUrl = studio.youtubeUrl || studio.song?.youtube_url || "";
  const singerUrl = studio.singerUrl || studio.song?.singer_youtube_url || "";
  if (karaokeUrl) form.append("karaoke_youtube_url", karaokeUrl);
  if (singerUrl) form.append("singer_youtube_url", singerUrl);
  if (studio.transcript) form.append("cached_transcript", JSON.stringify(studio.transcript));
  if (studio.song && studio.song.id) form.append("song_id", studio.song.id); // the saved recordings
}

// Time one verse's words again. Only the piece of the recording around the verse is transcribed (the verse's own
// time, or the gap between its timed neighbours when it has none), so it is quick and costs a few seconds of audio.
const RETIME_PADDING_SECONDS = 1.5;
let retimeBusy = false;
export async function retimeVerseWithAi(verse: Verse): Promise<void> {
  if (retimeBusy) return;
  syncVersesFromLyrics(); // apply any edit still waiting for the delay
  if (!studio.verses.includes(verse)) return;
  if (timingPrerequisitesMissing()) return;
  const idx = studio.verses.indexOf(verse);
  const audio = $("studio-audio");
  const prev = studio.verses.slice(0, idx).reverse().find(isVerseTimed);
  const next = studio.verses.slice(idx + 1).find(isVerseTimed);
  let from: number, to: number;
  if (isVerseTimed(verse)) {
    from = verse.start_time! - RETIME_PADDING_SECONDS;
    to = (typeof verse.end_time === "number" ? verse.end_time : verse.start_time! + 10) + RETIME_PADDING_SECONDS;
  } else {
    from = prev ? (typeof prev.end_time === "number" ? prev.end_time : prev.start_time!) : 0;
    to = next ? next.start_time! + RETIME_PADDING_SECONDS : Number.isFinite(audio.duration) ? audio.duration : NaN;
  }
  const windowed = Number.isFinite(from) && Number.isFinite(to) && to > from;
  const sentText = verse.text;

  retimeBusy = true;
  setAiDialogText(AI_DIALOG_TIMING);
  showAiProgress(`מתמלל ומתזמן מחדש את בית ${idx + 1}...`);
  try {
    const form = new FormData();
    // Without a usable window the whole song is timed and this verse's share is taken
    form.append("verses", JSON.stringify(windowed ? [sentText] : studio.verses.map((v) => v.text)));
    const title = $("song-title").value.trim();
    const artist = $("song-artist").value.trim();
    if (title) form.append("title", title);
    if (artist) form.append("artist", artist);
    if (studio.lastTimingAttemptId) form.append("parent_attempt_id", studio.lastTimingAttemptId);
    if (windowed) {
      form.append("window_start", String(Math.max(0, from)));
      form.append("window_end", String(to));
    }
    appendTimingAudio(form);
    const res = await fetch("/api/ai/time-words", { method: "POST", body: form });
    const data: TimingResponse = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.detail || "התזמון האוטומטי נכשל");

    // Repeats the lyrics leave out come back as extra verses; this verse is further down by the ones inserted before it
    const at = windowed ? 0 : positionAfterInsertions(idx, data.inserted || []);
    const timing = data.timings[at];
    const notes = [...data.warnings];
    const current = studio.verses.indexOf(verse);
    if (current < 0 || verse.text !== sentText) {
      notes.push("הבית שונה בזמן התזמון, ולכן התוצאה לא הוחלה");
    } else if (!timing || timing.start_time === null) {
      notes.push(`לא נמצאו מילים של בית ${idx + 1} בהקלטת הזמר, ולכן התזמון שלו לא שונה`);
    } else {
      applyRetiming(studio.verses, verse, { start_time: timing.start_time, end_time: timing.end_time }, data.lines && data.lines[at]);
      if (studio.selectedWord && studio.selectedWord.verseId === verse.id) studio.selectedWord = null;
      studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
      studio.tapProgress = null;
      renderVersesList();
      updateLivePreview(audio.currentTime);
      recordStudioChange();
      scheduleSongSave(true);
      notes.push(`בית ${idx + 1} תוזמן מחדש (${formatTime(verse.start_time!)}). אפשר להאזין ולכוון מילים בסרגל המילים שמעל ציר הזמן.`);
    }
    if (data.transcript) {
      studio.transcript = data.transcript;
      updateTimingHint();
    }
    showAiResult(html`
      ${renderAiWarnings(notes)}
      ${data.reused_transcript ? html`<p class="ai-note">גרסת הזמר לא השתנתה, ולכן השתמשנו בתמלול הקיים (ללא תמלול מחדש וללא עלות נוספת).</p>` : renderTranscriptionUsage(data.usage)}
    `);
  } catch (err) {
    showAiError(err);
  } finally {
    retimeBusy = false;
  }
}

// ---------- AI lyrics search (Gemini + Google Search) ----------
export function updateAiLyricsButton(): void {
  const ready = !!($("song-title").value.trim() && $("song-artist").value.trim());
  $("btn-ai-lyrics").disabled = !ready;
  $("ai-lyrics-hint").hidden = ready;
  $("btn-ai-karaoke").disabled = !ready;
  $("ai-karaoke-hint").hidden = ready;
  $("btn-ai-singer").disabled = !ready;
  $("ai-singer-hint").hidden = ready;
}

/** The searches for a version of the song: its button and its box for a special request */
const VERSION_SEARCHES = {
  karaoke: { button: "btn-ai-karaoke", request: "karaoke-request", link: "karaoke-url", linkButton: "btn-karaoke-url", box: "source-karaoke" },
  singer: { button: "btn-ai-singer", request: "singer-request", link: "singer-url", linkButton: "btn-singer-url", box: "source-singer" },
} as const;

export function setupAiLyrics(): void {
  for (const id of ["song-title", "song-artist"] as const) {
    $(id).addEventListener("input", updateAiLyricsButton);
  }
  $("btn-ai-lyrics").addEventListener("click", findLyricsWithAi);
  for (const target of ["karaoke", "singer"] as const) {
    const search = VERSION_SEARCHES[target];
    $(search.button).addEventListener("click", () => findVersion(target));
    $(search.request).addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        if (!$(search.button).disabled) findVersion(target);
      }
    });
  }
  // Choosing a found video puts its link in the link box of the version it was searched for, and downloads it (or selects it for AI prepare / batch row)
  $("ai-modal-result").addEventListener("click", (e) => {
    const btn = (e.target as Element).closest<HTMLElement>("[data-source-url]");
    if (!btn) return;
    const target = btn.dataset.sourceTarget as SearchTarget;
    const url = btn.dataset.sourceUrl!;
    const chosenTitle = btn.dataset.sourceTitle || "";
    if (target === "import") {
      $("ai-timing-modal").classList.remove("active");
      $("import-url").value = url;
      showSourceTab("source-import", "link");
      importVideo({ url });
      return;
    }
    if (target === "ai-prep-karaoke" || target === "ai-prep-singer") {
      const isSinger = target === "ai-prep-singer";
      const linkInput = $(isSinger ? "ai-prep-singer-url" : "ai-prep-karaoke-url");
      linkInput.value = url;
      linkInput.dataset.pickedTitle = chosenTitle;
      $("ai-timing-modal").classList.remove("active");
      showSourceTab(isSinger ? "source-ai-prep-singer" : "source-ai-prep-karaoke", "link");
      linkInput.dispatchEvent(new Event("input", { bubbles: true }));
      return;
    }
    if (target === "custom-karaoke" || target === "custom-singer") {
      $("ai-timing-modal").classList.remove("active");
      const cb = pendingCustomPick;
      pendingCustomPick = null;
      cb?.({ url, title: chosenTitle });
      return;
    }
    const search = VERSION_SEARCHES[target];
    $(search.link).value = url;
    $("ai-timing-modal").classList.remove("active");
    showSourceTab(search.box, "link");
    $(search.linkButton).click();
  });
  updateAiLyricsButton();
}

/** What a found video's button feeds: Studio audio box, video import, Add Song with AI, or a batch row override */
export type SearchTarget = "karaoke" | "singer" | "import" | "ai-prep-karaoke" | "ai-prep-singer" | "custom-karaoke" | "custom-singer";

let pendingCustomPick: ((video: { url: string; title: string }) => void) | null = null;

function renderKaraokeChoice(video: FoundVideo, primary: boolean, target: SearchTarget): SafeHtml {
  const isPickOnly = target === "ai-prep-karaoke" || target === "ai-prep-singer" || target === "custom-karaoke" || target === "custom-singer";
  const label = isPickOnly ? "בחר" : target === "import" ? "ייבא" : "הורד";
  const btnIcon = isPickOnly ? icon("check") : icon("download");
  const details = [video.channel, video.duration ? formatVideoLength(video.duration) : "", video.views ? `${video.views.toLocaleString("en-US")} צפיות` : ""]
    .filter(Boolean)
    .join(" · ");
  return html`
    <div class="karaoke-choice">
      <div>
        <a href="${video.url}" target="_blank" rel="noopener" dir="auto">${video.title}</a>
        <small dir="auto">${details}</small>
      </div>
      <button type="button" class="btn btn-sm ${primary ? "btn-primary" : "btn-secondary"}" data-source-url="${video.url}" data-source-target="${target}" data-source-title="${video.title}">${btnIcon}<span>${label}</span></button>
    </div>`;
}

async function runVersionSearch(title: string, artist: string, request: string, singer: boolean, target: SearchTarget): Promise<void> {
  if (!title || !artist) return;
  setAiDialogText(singer ? AI_DIALOG_SINGER : AI_DIALOG_KARAOKE);
  showAiProgress(`מחפש ביוטיוב ${singer ? "את הקליפ של הזמר המקורי" : "גרסת קריוקי"} של "${title}" של ${artist}...`);
  try {
    const res = await sendJson(singer ? "/api/ai/find-singer" : "/api/ai/find-karaoke", "POST", { title, artist, request });
    if (!res.ok) throw new Error(await errorDetail(res, "החיפוש נכשל"));
    const data: { video: FoundVideo; alternatives: FoundVideo[]; reason?: string; candidate_count: number } = await res.json();

    const others = data.alternatives.length
      ? html`<p class="ai-note">גרסאות נוספות שמתאימות:</p>${data.alternatives.map((v) => renderKaraokeChoice(v, false, target))}`
      : "";
    showAiResult(html`
      <p class="result-status success">${icon("check-circle")} ${singer ? "נמצא הקליפ של הזמר המקורי" : "נמצאה גרסת קריוקי"}</p>
      ${renderKaraokeChoice(data.video, true, target)}
      ${data.reason ? html`<p class="ai-note">${data.reason}</p>` : ""}
      ${others}
      <p class="ai-note">נבדקו ${data.candidate_count} תוצאות חיפוש ביוטיוב. החיפוש חינם.</p>
    `);
  } catch (err) {
    showAiError(err);
  }
}

// Searches YouTube (no AI, by name and views) for the karaoke version ("karaoke" / "ai-prep-karaoke") or the original
// recording with the singer ("singer" / "ai-prep-singer"), or for a video to import as it is ("import")
export async function findVersion(target: Exclude<SearchTarget, "custom-karaoke" | "custom-singer">): Promise<void> {
  const importing = target === "import";
  const isAiPrep = target === "ai-prep-karaoke" || target === "ai-prep-singer";
  const title = $(importing ? "import-title" : isAiPrep ? "ai-prep-title" : "song-title").value.trim();
  const artist = $(importing ? "import-artist" : isAiPrep ? "ai-prep-artist" : "song-artist").value.trim();
  const singer = target === "singer" || target === "ai-prep-singer";
  const request = $(
    importing
      ? "import-request"
      : target === "ai-prep-singer"
        ? "ai-prep-singer-request"
        : target === "ai-prep-karaoke"
          ? "ai-prep-karaoke-request"
          : singer
            ? "singer-request"
            : "karaoke-request",
  ).value.trim();
  pendingCustomPick = null;
  await runVersionSearch(title, artist, request, singer, target);
}

/** Searches YouTube for a specific song/artist (used by Phase 2 bulk-add rows) and delivers the chosen video via callback. */
export async function findVersionWithCallback(opts: {
  kind: "karaoke" | "singer";
  title: string;
  artist: string;
  request?: string;
  onPick: (video: { url: string; title: string }) => void;
}): Promise<void> {
  const title = opts.title.trim();
  const artist = opts.artist.trim();
  if (!title || !artist) return;
  pendingCustomPick = opts.onPick;
  await runVersionSearch(title, artist, (opts.request ?? "").trim(), opts.kind === "singer", opts.kind === "singer" ? "custom-singer" : "custom-karaoke");
}

async function findLyricsWithAi(): Promise<void> {
  const title = $("song-title").value.trim();
  const artist = $("song-artist").value.trim();
  if (!title || !artist) return;
  const box = $("song-raw-lyrics");
  if (box.value.trim() && !confirm("המילים הקיימות יוחלפו במילים שנמצאו. להמשיך?")) return;

  setAiDialogText(AI_DIALOG_LYRICS);
  showAiProgress(`מחפש ב-Google את המילים של "${title}" של ${artist}...`);
  try {
    const res = await sendJson("/api/ai/find-lyrics", "POST", { title, artist });
    if (!res.ok) throw new Error(await errorDetail(res, "חיפוש המילים נכשל"));
    const data: { lyrics: string; source_url?: string; cost: AiCost } = await res.json();

    box.value = data.lyrics;
    clearTimingVersions();
    syncVersesFromLyrics();
    updateSongThemeUi();
    recordStudioChange();
    scheduleSongSave(true);
    const autoBgStarted = maybeAutoGenerateBackground({ title, artist, lyrics: data.lyrics });
    showAiResult(html`
      <p class="result-status success">${icon("check-circle")} נמצאו מילים (${studio.verses.length} בתים)</p>
      ${data.source_url ? html`<p class="ai-note">מקור: <span dir="ltr">${new URL(data.source_url).hostname.replace(/^www\./, "")}</span></p>` : ""}
      <p class="ai-note">Gemini מצא את הדף בחיפוש בגוגל והעתיק ממנו את המילים. מומלץ לעבור עליהן לפני השימוש.</p>
      ${autoBgStarted ? html`<p class="ai-note">יוצר כעת תמונת רקע מותאמת למילים ברקע — אפשר לסגור ולהמשיך לעבוד, והרקע יופיע אוטומטית.</p>` : ""}
      ${renderAiCost(data.cost)}
    `);
  } catch (err) {
    showAiError(err);
  }
}
