import { $, icon } from "./dom.ts";
import { formatTime } from "./format.ts";
import { NO_HTML, SafeHtml, html } from "./html.ts";
import { studio } from "./state.ts";
import { updateTimingSourceUi } from "./studio-ai.ts";
import { recordStudioChange } from "./studio-history.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { scheduleSongSave } from "./studio-song.ts";
import { renderVersesList } from "./studio-verses.ts";
import {
  applyVerseTimingFromVersion,
  applyWordTimingFromVersion,
  countWordStatuses,
  detectVerseTimingState,
  detectWordTimingSource,
  formatConfidenceLabel,
  formatQualitySummary,
  versePlayableRange,
  verseQualityBadge,
} from "./timing-results.ts";
import type {
  ForcedAlignmentQuality,
  ForcedAlignmentVerseQuality,
  ForcedAlignmentWordQuality,
  TimingSource,
  TimingVersions,
  VerseTimingState,
  WordTimingSource,
} from "./timing-results.ts";
import { showToast } from "./toast.ts";
import { firstUntimedVerseIndex } from "./verses.ts";
import { clearVerseTiming } from "./word-editor.ts";
import { verseHasWords } from "./words.ts";

// The "בדיקת התאמה אוטומטית" dialog: shows Forced Alignment quality verse-by-verse and word-by-word
// in the same visual style as "בדיקת תמלול", letting the user listen to Forced Alignment vs Scribe
// on any spot and swap individual problem verses to Scribe (or clear collapsed extra verses).

interface SelectedWordKey {
  v: number;
  l: number;
  w: number;
}

interface StoredReviewPayload {
  timing_source?: TimingSource;
  forced_alignment_quality?: ForcedAlignmentQuality;
  timing_versions?: TimingVersions;
}

let selected: SelectedWordKey | null = null;
/** Words switched to Scribe whose start_time was clamped by a neighboring word (keyed as "v:l:w") */
const clampedScribeKeys = new Set<string>();
let fetched: { songId: string; data: StoredReviewPayload | null } | null = null;
let playTimer: ReturnType<typeof setTimeout> | undefined;
let singerAudio: HTMLAudioElement | null = null;
let singerSource: { file: File | null; url: string; objectUrl: boolean } | null = null;
let cancelPendingPlay: (() => void) | null = null;
let playSeq = 0;

function sameKey(a: SelectedWordKey | null, b: SelectedWordKey): boolean {
  return !!a && a.v === b.v && a.l === b.l && a.w === b.w;
}

function wordKey(v: number, l: number, w: number): string {
  return `${v}:${l}:${w}`;
}

function clearClampedKeysForVerse(vi: number): void {
  const prefix = `${vi}:`;
  for (const k of clampedScribeKeys) {
    if (k.startsWith(prefix)) clampedScribeKeys.delete(k);
  }
}

/** Shows or hides #btn-review-alignment; when a saved song is loaded, fetches its stored review once */
export async function refreshForcedAlignmentReview(forgetStored = false): Promise<void> {
  if (forgetStored) {
    fetched = null;
    clampedScribeKeys.clear();
    releaseSingerAudio();
  }
  const button = $("btn-review-alignment");
  if (studio.forcedAlignmentQuality) {
    button.hidden = false;
    return;
  }
  const song = studio.song;
  if (!song || !song.has_transcript || studio.singerFile) {
    button.hidden = true;
    return;
  }
  if (fetched?.songId !== song.id) {
    try {
      const res = await fetch(`/api/songs/${encodeURIComponent(song.id)}/forced-alignment-review`);
      fetched = { songId: song.id, data: res.ok ? ((await res.json()) as StoredReviewPayload) : null };
    } catch {
      fetched = { songId: song.id, data: null };
    }
  }
  const data = fetched.data;
  if (!data?.forced_alignment_quality) {
    button.hidden = true;
    return;
  }
  if (studio.song?.id !== song.id) return;
  studio.forcedAlignmentQuality = data.forced_alignment_quality;
  if (!studio.timingVersions && data.timing_versions?.forced_alignment && data.timing_versions?.scribe) {
    studio.timingVersions = data.timing_versions;
    studio.recommendedTimingSource = data.timing_source ?? "scribe";
    studio.activeTimingSource = studio.activeTimingSource ?? studio.recommendedTimingSource;
    updateTimingSourceUi();
    renderVersesList();
  }
  button.hidden = false;
}

export function setupForcedAlignmentReview(): void {
  $("btn-review-alignment").addEventListener("click", () => void openForcedAlignmentReview());
  $("fa-review-close").addEventListener("click", closeDialog);
  $("fa-review-done").addEventListener("click", closeDialog);
  $("fa-filter-issues").addEventListener("change", () => {
    selected = null;
    render();
  });
  const body = $("fa-review-body");
  body.addEventListener("click", onClick);
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if (!$("fa-review-modal").classList.contains("active")) return;
    if (selected) {
      selected = null;
      render();
    } else {
      closeDialog();
    }
  });
}

export async function openForcedAlignmentReview(): Promise<void> {
  if (!studio.forcedAlignmentQuality) {
    await refreshForcedAlignmentReview();
  }
  if (!studio.forcedAlignmentQuality) {
    showToast("אין נתוני התאמה ישירה לשיר הזה. הרץ קודם תזמון מילים אוטומטי.", "error");
    return;
  }
  selected = null;
  const hasIssues = studio.forcedAlignmentQuality.verses.some((v) => v.status !== "good");
  // When a long song has only a few issues, default the filter off so the user sees the full overview first
  $("fa-filter-issues").checked = false;
  $("fa-filter-issues").disabled = !hasIssues;
  $("fa-review-modal").classList.add("active");
  ensureSingerAudio();
  render();
}

function closeDialog(): void {
  stopPlayback();
  $("fa-review-modal").classList.remove("active");
  selected = null;
}

// ---------- Playback & verse actions ----------

function stopPlayback(): void {
  playSeq++;
  clearTimeout(playTimer);
  cancelPendingPlay?.();
  cancelPendingPlay = null;
  if (singerAudio) singerAudio.pause();
}

function releaseSingerAudio(): void {
  stopPlayback();
  if (singerAudio) {
    singerAudio.removeAttribute("src");
    singerAudio.load();
    singerAudio = null;
  }
  if (singerSource?.objectUrl) URL.revokeObjectURL(singerSource.url);
  singerSource = null;
}

/** Returns a cached <audio> element for the song's singer recording (in-memory file or saved /singer), or null if unavailable */
function ensureSingerAudio(): HTMLAudioElement | null {
  const file = studio.singerFile;
  if (file) {
    if (singerSource?.file === file && singerAudio) return singerAudio;
    releaseSingerAudio();
    const url = URL.createObjectURL(file);
    singerSource = { file, url, objectUrl: true };
    singerAudio = new Audio(url);
    singerAudio.preload = "auto";
    return singerAudio;
  }
  const song = studio.song;
  if (song?.has_singer) {
    const url = `/api/songs/${encodeURIComponent(song.id)}/singer?v=${Math.floor(song.updated_at || 0)}`;
    if (singerSource && !singerSource.objectUrl && singerSource.url === url && singerAudio) return singerAudio;
    releaseSingerAudio();
    singerSource = { file: null, url, objectUrl: false };
    singerAudio = new Audio(url);
    singerAudio.preload = "auto";
    return singerAudio;
  }
  releaseSingerAudio();
  return null;
}

function playElementClip(audio: HTMLAudioElement, start: number, end: number | null, seq: number): void {
  const from = Math.max(0, start - 0.15);
  const durMs = end !== null && end > start ? Math.max(1200, (end - start + 0.8) * 1000) : 2200;

  const startPlaying = () => {
    if (seq !== playSeq) return;
    audio.currentTime = from;
    void audio
      .play()
      .then(() => {
        if (seq !== playSeq) {
          audio.pause();
          return;
        }
        clearTimeout(playTimer);
        playTimer = setTimeout(() => {
          if (seq === playSeq) audio.pause();
        }, durMs);
      })
      .catch(() => undefined);
  };

  if (audio.readyState >= HTMLMediaElement.HAVE_METADATA) {
    startPlaying();
    return;
  }
  const onReady = () => {
    cleanup();
    startPlaying();
  };
  const onError = () => {
    cleanup();
    if (seq === playSeq) showToast("לא ניתן לטעון את גרסת הזמר להשמעה", "error");
  };
  const cleanup = () => {
    audio.removeEventListener("loadedmetadata", onReady);
    audio.removeEventListener("error", onError);
    if (cancelPendingPlay === cleanup) cancelPendingPlay = null;
  };
  cancelPendingPlay = cleanup;
  audio.addEventListener("loadedmetadata", onReady, { once: true });
  audio.addEventListener("error", onError, { once: true });
  audio.load();
}

function playClip(start: number, end: number | null): void {
  stopPlayback();
  const studioAudio = $("studio-audio");
  const singer = ensureSingerAudio();
  const seq = playSeq;
  if (singer) {
    studioAudio.pause();
    // Quality timestamps are on the karaoke timeline (karaoke = singer + offset_seconds)
    const offset = studio.forcedAlignmentQuality?.offset_seconds ?? 0;
    const singerStart = Math.max(0, start - offset);
    const singerEnd = end !== null ? Math.max(0, end - offset) : null;
    playElementClip(singer, singerStart, singerEnd, seq);
    return;
  }
  if (!studioAudio.src) {
    showToast("אין קובץ שמע טעון בנגן", "error");
    return;
  }
  playElementClip(studioAudio, start, end, seq);
}

function verseHasTiming(vi: number, source: TimingSource): boolean {
  const version = studio.timingVersions?.[source];
  if (!version || vi >= version.timings.length) return false;
  return version.timings[vi]?.start_time !== null && version.timings[vi]?.start_time !== undefined;
}

function effectiveWordSource(vi: number, li: number, wi: number): WordTimingSource {
  const detected = detectWordTimingSource(studio.verses[vi], vi, li, wi, studio.timingVersions);
  if (detected === "custom" && clampedScribeKeys.has(wordKey(vi, li, wi))) return "scribe";
  return detected;
}

function applyTimingSourceToWord(vi: number, li: number, wi: number, source: TimingSource): void {
  const ok = applyWordTimingFromVersion(studio.verses, vi, li, wi, studio.timingVersions, source);
  if (!ok) {
    showToast(source === "scribe" ? "אין תזמון Scribe זמין למילה זו" : "אין תזמון התאמה ישירה זמין למילה זו", "error");
    return;
  }
  const key = wordKey(vi, li, wi);
  if (source === "scribe" && detectWordTimingSource(studio.verses[vi], vi, li, wi, studio.timingVersions) === "custom") {
    clampedScribeKeys.add(key);
  } else {
    clampedScribeKeys.delete(key);
  }
  const wordText = studio.verses[vi]?.lines?.[li]?.words?.[wi]?.text ?? "";
  studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
  selected = null;
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
  recordStudioChange();
  scheduleSongSave(true);
  render();
  showToast(source === "scribe" ? `המילה "${wordText}" הוחלפה לתזמון לפי Scribe` : `המילה "${wordText}" הוחזרה להתאמה ישירה`, "success");
}

function applyTimingSourceToVerse(vi: number, source: TimingSource): void {
  const verse = studio.verses[vi];
  const ok = applyVerseTimingFromVersion(studio.verses, vi, studio.timingVersions, source);
  if (!ok || !verse) {
    showToast(source === "scribe" ? "אין תזמון Scribe זמין לבית זה" : "אין תזמון התאמה ישירה זמין לבית זה", "error");
    return;
  }
  clearClampedKeysForVerse(vi);
  if (studio.selectedWord?.verseId === verse.id) studio.selectedWord = null;
  if (studio.expandedVerseId === verse.id) studio.expandedVerseId = null;
  studio.nextUntimedIndex = firstUntimedVerseIndex(studio.verses);
  selected = null;
  renderVersesList();
  updateLivePreview($("studio-audio").currentTime);
  recordStudioChange();
  scheduleSongSave(true);
  render();
  showToast(source === "scribe" ? `בית ${vi + 1} הוחלף לתזמון לפי Scribe` : `בית ${vi + 1} הוחזר להתאמה ישירה`, "success");
}

function clearVerseInReview(vi: number): void {
  const verse = studio.verses[vi];
  if (!verse) return;
  clearClampedKeysForVerse(vi);
  clearVerseTiming(verse);
  selected = null;
  render();
}

// ---------- Drawing ----------

function wordKind(w: ForcedAlignmentWordQuality): "ok" | "warn" | "bad" {
  if (w.status === "ok") return "ok";
  if (w.status === "mismatch" || w.status === "low_confidence") return "warn";
  return "bad";
}

function wordSubLabel(w: ForcedAlignmentWordQuality): string {
  if (w.status === "collapsed") return "נדחס";
  if (w.status === "stretched") return "נמתח";
  if (w.status === "unheard") return w.fa_start !== null ? formatTime(w.fa_start) : "לא זוהה";
  return w.fa_start !== null ? formatTime(w.fa_start) : "חסר";
}

function confidenceBadgeHtml(w: ForcedAlignmentWordQuality, medianLoss: number | null | undefined): SafeHtml {
  const label = formatConfidenceLabel(w.confidence);
  if (!label || !w.confidence) return NO_HTML;
  const pillCls = w.confidence === "high" ? "tr-pill-ok" : w.confidence === "medium" ? "tr-pill-warn" : "tr-pill-fix";
  const detail =
    typeof w.loss === "number" && typeof medianLoss === "number"
      ? html`<span class="fa-conf-detail">(<bdi dir="ltr">loss ${w.loss.toFixed(2)}</bdi> · חציון השיר <bdi dir="ltr">${medianLoss.toFixed(2)}</bdi>)</span>`
      : typeof w.loss === "number"
        ? html`<span class="fa-conf-detail">(<bdi dir="ltr">loss ${w.loss.toFixed(2)}</bdi>)</span>`
        : NO_HTML;
  return html`<div class="fa-conf-row">
    <span class="tr-pill ${pillCls}">ביטחון התאמה: ${label}</span>
    ${detail}
  </div>`;
}

function inspectorHtml(vi: number, li: number, wi: number, w: ForcedAlignmentWordQuality, medianLoss: number | null | undefined): SafeHtml {
  const title =
    w.status === "mismatch"
      ? `פער בזמן מול התמלול: "${w.text}"`
      : w.status === "low_confidence"
        ? `ביטחון התאמה נמוך: "${w.text}"`
        : w.status === "collapsed"
          ? `המילה נדחסה או חסרה: "${w.text}"`
          : w.status === "stretched"
            ? `המילה נמתחה על פער ארוך: "${w.text}"`
            : w.status === "unheard"
              ? `לא זוהתה שירה בחלון זה: "${w.text}"`
              : `מילה תקינה: "${w.text}"`;
  const parts: string[] = [];
  if (w.fa_start !== null) {
    const spanStr = w.status === "stretched" && w.fa_end !== null && w.fa_end > w.fa_start ? ` (${(w.fa_end - w.fa_start).toFixed(1)}s)` : "";
    parts.push(`התאמה ישירה: ${formatTime(w.fa_start)}${spanStr}`);
  } else {
    parts.push("התאמה ישירה: נדחס / לא תוזמן");
  }
  if (w.scribe_start !== null) {
    const delta = w.fa_start !== null ? Math.abs(w.fa_start - w.scribe_start) : null;
    const deltaStr = delta !== null && delta >= 0.05 ? ` (פער ${delta.toFixed(1)}s)` : "";
    parts.push(`Scribe: ${formatTime(w.scribe_start)}${deltaStr}`);
  }

  const verse = studio.verses[vi];
  const wordSource = effectiveWordSource(vi, li, wi);
  const verseState = detectVerseTimingState(verse, vi, studio.timingVersions, clampedScribeKeys);
  const curStart = verse?.lines?.[li]?.words?.[wi]?.start_time;
  const faStart = studio.timingVersions?.forced_alignment?.lines?.[vi]?.[li]?.words?.[wi]?.start_time;
  const scStart = studio.timingVersions?.scribe?.lines?.[vi]?.[li]?.words?.[wi]?.start_time;
  const hasWords = verse !== undefined && verseHasWords(verse);
  const canWordScribe =
    hasWords && typeof scStart === "number" && wordSource !== "scribe" && typeof curStart === "number" && Math.abs(curStart - scStart) >= 0.015;
  const canWordFa =
    hasWords && typeof faStart === "number" && wordSource !== "forced_alignment" && typeof curStart === "number" && Math.abs(curStart - faStart) >= 0.015;

  const canVerseScribe = verseHasTiming(vi, "scribe") && verseState !== "scribe";
  const canVerseFa = verseHasTiming(vi, "forced_alignment") && verseState !== "forced_alignment";
  const canClear = verse?.start_time !== null && verse?.start_time !== undefined;

  return html`<div class="tr-box" data-box>
    <h4>${title}</h4>
    <div class="tr-box-heard">${parts.join(" · ")}</div>
    ${wordSource === "scribe" ? html`<div class="fa-conf-row"><span class="tr-pill tr-pill-ok">${icon("check")} מתוזמן כעת לפי Scribe</span></div>` : NO_HTML}
    ${confidenceBadgeHtml(w, medianLoss)}
    <div class="tr-box-ok fa-box-play">
      ${w.fa_start !== null ? html`<button type="button" class="btn btn-secondary btn-sm" data-play-start="${w.fa_start}" data-play-end="${w.fa_end ?? ""}">${icon("play")} השמע (התאמה ישירה)</button>` : NO_HTML}
      ${w.scribe_start !== null ? html`<button type="button" class="btn btn-secondary btn-sm" data-play-start="${w.scribe_start}" data-play-end="${w.scribe_end ?? ""}">${icon("play")} השמע (Scribe)</button>` : NO_HTML}
    </div>
    ${
      canWordScribe || canWordFa
        ? html`<div class="tr-box-ok fa-box-word-actions">
            ${canWordScribe ? html`<button type="button" class="btn btn-primary btn-sm" data-word-source="scribe" data-v="${vi}" data-l="${li}" data-w="${wi}">השתמש בתזמון Scribe למילה זו</button>` : NO_HTML}
            ${canWordFa ? html`<button type="button" class="btn btn-primary btn-sm" data-word-source="forced_alignment" data-v="${vi}" data-l="${li}" data-w="${wi}">החזר מילה זו להתאמה ישירה</button>` : NO_HTML}
          </div>`
        : NO_HTML
    }
    ${
      canVerseScribe || canVerseFa || canClear
        ? html`<div class="tr-box-more">
            <span>פעולות על בית ${vi + 1}:</span>
            ${canVerseScribe ? html`<button type="button" class="btn btn-secondary btn-sm" data-use-source="scribe" data-verse="${vi}">החלף בית ל-Scribe</button>` : NO_HTML}
            ${canVerseFa ? html`<button type="button" class="btn btn-secondary btn-sm" data-use-source="forced_alignment" data-verse="${vi}">החזר בית להתאמה ישירה</button>` : NO_HTML}
            ${canClear ? html`<button type="button" class="btn btn-secondary btn-sm" data-clear-verse="${vi}">נקה תזמון לבית</button>` : NO_HTML}
          </div>`
        : NO_HTML
    }
  </div>`;
}

function wordTooltip(w: ForcedAlignmentWordQuality): string {
  const label = formatConfidenceLabel(w.confidence);
  if (!label) return "";
  return typeof w.loss === "number" ? `ביטחון התאמה: ${label} (loss ${w.loss.toFixed(2)})` : `ביטחון התאמה: ${label}`;
}

function wordHtml(vi: number, li: number, wi: number, w: ForcedAlignmentWordQuality, medianLoss: number | null | undefined): SafeHtml {
  const isSel = sameKey(selected, { v: vi, l: li, w: wi });
  const wordSource = effectiveWordSource(vi, li, wi);
  const usingScribe = wordSource === "scribe";
  const kind = usingScribe ? "ok" : wordKind(w);
  const medCls = !usingScribe && w.status === "ok" && w.confidence === "medium" ? " fa-conf-med" : "";
  const scribeCls = usingScribe ? " fa-word-scribe" : "";
  const tip = usingScribe ? "מתוזמן כעת לפי Scribe (לחץ להחזרה להתאמה ישירה)" : wordTooltip(w);
  const curStart = studio.verses[vi]?.lines?.[li]?.words?.[wi]?.start_time;
  const subLabel = usingScribe
    ? w.scribe_start !== null
      ? formatTime(w.scribe_start)
      : typeof curStart === "number"
        ? formatTime(curStart)
        : wordSubLabel(w)
    : wordSubLabel(w);
  const under = usingScribe
    ? html`<div class="tr-note" dir="ltr">Scribe</div>`
    : w.status === "mismatch" && w.scribe_start !== null
      ? html`<div class="tr-note" dir="ltr">Scribe ${formatTime(w.scribe_start)}</div>`
      : w.status === "low_confidence"
        ? html`<div class="tr-note">ביטחון נמוך</div>`
        : w.status === "unheard"
          ? html`<div class="tr-note">לא זוהה</div>`
          : NO_HTML;
  return html`<div class="tr-w tr-${kind}${isSel ? " sel" : ""}">
    <div class="tr-chips">
      <button type="button" class="tr-c${medCls}${scribeCls}" title="${tip}" data-word-v="${vi}" data-word-l="${li}" data-word-w="${wi}">
        <span>${w.text}</span>
        <small>${subLabel}</small>
      </button>
    </div>
    ${under}
    ${isSel ? inspectorHtml(vi, li, wi, w, medianLoss) : NO_HTML}
  </div>`;
}

function verseStatusPill(v: ForcedAlignmentVerseQuality, verseState: VerseTimingState): SafeHtml {
  if (verseState === "scribe") return html`<span class="tr-pill tr-pill-ok">${icon("check")} הוחלף ל-Scribe</span>`;
  if (verseState === "cleared") return html`<span class="tr-pill tr-pill-warn">תזמון הבית נוקה</span>`;
  if (verseState === "mixed") {
    let scribeCount = 0;
    let unresolvedCount = 0;
    for (let li = 0; li < (v.lines?.length ?? 0); li++) {
      const line = v.lines![li]!;
      for (let wi = 0; wi < line.length; wi++) {
        const isScribe = effectiveWordSource(v.verse, li, wi) === "scribe";
        if (isScribe) scribeCount++;
        else if (line[wi]!.status !== "ok") unresolvedCount++;
      }
    }
    const scribeLabel = scribeCount === 1 ? "מילה 1 מ-Scribe" : `${scribeCount} מילים מ-Scribe`;
    if (unresolvedCount === 0) {
      return html`<span class="tr-pill tr-pill-ok">${icon("check")} ${scribeLabel}</span>`;
    }
    const badge = verseQualityBadge(v);
    const issuePill = badge
      ? html`<span class="tr-pill ${badge.kind === "unfitted" ? "tr-pill-fix" : "tr-pill-warn"}" title="${badge.title}">${badge.text}</span>`
      : NO_HTML;
    return html`${issuePill}<span class="tr-pill tr-pill-ok">${scribeLabel}</span>`;
  }
  const badge = verseQualityBadge(v);
  if (!badge) return html`<span class="tr-pill tr-pill-ok">${icon("check")} הותאם היטב</span>`;
  const cls = badge.kind === "unfitted" ? "tr-pill-fix" : "tr-pill-warn";
  return html`<span class="tr-pill ${cls}" title="${badge.title}">${badge.text}</span>`;
}

function render(): void {
  const quality = studio.forcedAlignmentQuality;
  if (!quality) return;
  const body = $("fa-review-body");
  const scroll = body.scrollTop;
  const counts = countWordStatuses(quality);
  const summary = formatQualitySummary(quality);

  $("fa-review-summary").innerHTML = html`
    <span class="tr-pill tr-pill-ok">${counts.ok} תקינות</span>
    ${counts.mismatch > 0 ? html`<span class="tr-pill tr-pill-warn">${counts.mismatch} בפער מול תמלול</span>` : NO_HTML}
    ${counts.lowConfidence > 0 ? html`<span class="tr-pill tr-pill-warn">${counts.lowConfidence} בביטחון נמוך</span>` : NO_HTML}
    ${counts.bad > 0 ? html`<span class="tr-pill tr-pill-fix">${counts.bad} לא הותאמו</span>` : NO_HTML}
  `.value;

  $("fa-review-footer-note").textContent = summary.detail;

  const onlyIssues = $("fa-filter-issues").checked;
  const versesToShow = onlyIssues ? quality.verses.filter((v) => v.status !== "good") : quality.verses;

  if (versesToShow.length === 0) {
    body.innerHTML = html`<div class="list-empty">כל הבתים הותאמו היטב ללא בעיות!</div>`.value;
    return;
  }

  const blocks = versesToShow.map((v) => {
    const unfittedLineSet = new Set(v.unfitted_lines.map((l) => l.line));
    const lines = v.lines ?? [];
    const verse = studio.verses[v.verse];
    const play = versePlayableRange(v, verse);
    const hasIssue = v.status !== "good";
    const verseState = detectVerseTimingState(verse, v.verse, studio.timingVersions, clampedScribeKeys);
    const canUseScribe = (hasIssue || verseState === "cleared" || verseState === "mixed") && verseHasTiming(v.verse, "scribe") && verseState !== "scribe";
    const canUseFa = verseState !== "forced_alignment" && verseHasTiming(v.verse, "forced_alignment");
    const canClear = v.status === "unfitted" && verse?.start_time !== null && verse?.start_time !== undefined;

    return html`<div class="tr-verse">
      <div class="tr-verse-head">
        <b>בית ${v.verse + 1}</b>
        ${verseStatusPill(v, verseState)}
        <span class="tr-spacer"></span>
        <div class="fa-verse-actions">
          ${play ? html`<button type="button" class="btn btn-secondary btn-sm" data-play-start="${play.start}" data-play-end="${play.end ?? ""}">${icon("play")}<span>השמע</span></button>` : NO_HTML}
          ${canUseScribe ? html`<button type="button" class="btn btn-secondary btn-sm" data-use-source="scribe" data-verse="${v.verse}">החלף בית ל-Scribe</button>` : NO_HTML}
          ${canUseFa ? html`<button type="button" class="btn btn-secondary btn-sm" data-use-source="forced_alignment" data-verse="${v.verse}">החזר להתאמה ישירה</button>` : NO_HTML}
          ${canClear ? html`<button type="button" class="btn btn-secondary btn-sm" data-clear-verse="${v.verse}">נקה תזמון</button>` : NO_HTML}
        </div>
      </div>
      <div class="fa-lines-stack">
        ${lines.map(
          (line, li) =>
            html`<div class="fa-line-row${unfittedLineSet.has(li) ? " fa-line-issue" : ""}">${line.map((w, wi) => wordHtml(v.verse, li, wi, w, quality.median_loss))}</div>`,
        )}
      </div>
    </div>`;
  });

  body.innerHTML = html`${blocks}`.value;
  body.scrollTop = scroll;
  placeBox(body);
}

function placeBox(body: HTMLElement): void {
  const box = body.querySelector<HTMLElement>("[data-box]");
  if (!box) return;
  const limits = body.getBoundingClientRect();
  if (box.getBoundingClientRect().left < limits.left + 4) {
    box.style.insetInlineStart = "auto";
    box.style.insetInlineEnd = "-0.5rem";
  }
  box.scrollIntoView({ block: "nearest" });
}

function onClick(e: MouseEvent): void {
  const target = e.target as HTMLElement;
  const el = target.closest<HTMLElement>("[data-word-v], [data-play-start], [data-word-source], [data-use-source], [data-clear-verse]");
  if (!el) {
    if (selected && !target.closest("[data-box]")) {
      selected = null;
      render();
    }
    return;
  }
  const d = el.dataset;
  if (d.playStart !== undefined) {
    const start = Number(d.playStart);
    const end = d.playEnd ? Number(d.playEnd) : null;
    if (Number.isFinite(start)) playClip(start, end !== null && Number.isFinite(end) ? end : null);
    return;
  }
  if (d.wordSource !== undefined) {
    const source = d.wordSource as TimingSource;
    applyTimingSourceToWord(Number(d.v), Number(d.l), Number(d.w), source);
    return;
  }
  if (d.useSource !== undefined) {
    const source = d.useSource as TimingSource;
    applyTimingSourceToVerse(Number(d.verse), source);
    return;
  }
  if (d.clearVerse !== undefined) {
    clearVerseInReview(Number(d.clearVerse));
    return;
  }
  if (d.wordV !== undefined) {
    const next: SelectedWordKey = { v: Number(d.wordV), l: Number(d.wordL), w: Number(d.wordW) };
    selected = sameKey(selected, next) ? null : next;
    render();
  }
}
