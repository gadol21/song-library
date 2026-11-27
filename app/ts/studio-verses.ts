import { $, $one, icon } from "./dom.ts";
import { formatTime, textDirection } from "./format.ts";
import { html, setHtml } from "./html.ts";
import { studio } from "./state.ts";
import { retimeVerseWithAi } from "./studio-ai.ts";
import { updateLivePreview } from "./studio-preview.ts";
import { isVerseTimed } from "./verses.ts";
import {
  clearVerseTiming,
  editSelectedWord,
  nudgeSelectedWord,
  playFromSelectedWord,
  retimeFromSelectedWord,
  selectWord,
  stampSelectedWord,
  wordEditorHtml,
} from "./word-editor.ts";
import { moveVerseStart, verseHasWords } from "./words.ts";

// The studio's list of verses: each with its start time, nudge buttons, and the word editor when the verse has word timing.

export function renderVersesList(): void {
  const container = $("verses-list");
  const scrollTop = container.scrollTop; // rebuilding the list must not throw the reader back to the top
  container.innerHTML = "";

  if (studio.verses.length === 0) {
    setHtml(
      container,
      html`
      <div class="list-empty">
        הדבק מילים בתיבת המילים והן יתפצלו לבתים אוטומטית (שורה ריקה מפרידה בין בתים), ואז התחל בתזמון.
      </div>
    `,
    );
    return;
  }

  const audio = $("studio-audio");

  studio.verses.forEach((verse, idx) => {
    const row = document.createElement("div");
    row.id = `verse-row-${verse.id}`;
    row.className = `verse-item ${idx < studio.nextUntimedIndex ? "passed" : ""} ${idx === studio.nextUntimedIndex ? "active" : ""}`;

    const isTimed = isVerseTimed(verse);
    const timeStr = isTimed ? formatTime(verse.start_time!) : "--:--.-";
    const hasWords = verseHasWords(verse);
    const open = hasWords && studio.expandedVerseId === verse.id;

    setHtml(
      row,
      html`
      <span class="verse-index">${idx + 1}</span>
      <div class="verse-body">
        <div class="verse-meta">
          <span class="verse-time-badge ${isTimed ? "" : "untimed"}">${timeStr}</span>
          <div class="verse-controls">
            <button class="mini-btn btn-nudge-minus" title="הקדם ב-0.5 שניות">−0.5</button>
            <button class="mini-btn btn-nudge-plus" title="אחר ב-0.5 שניות">+0.5</button>
            <button class="icon-btn icon-btn-sm btn-set-now" title="קבע לזמן הנוכחי">${icon("timer")}</button>
            <button class="icon-btn icon-btn-sm btn-seek" title="נגן מבית זה" ${isTimed ? "" : "disabled"}>${icon("play")}</button>
            <button class="mini-btn btn-clear-verse" title="נקה את התזמון של בית זה כדי לתזמן אותו שוב ברווח" ${isTimed ? "" : "disabled"}>${icon("eraser")}<span>נקה</span></button>
            <button class="mini-btn btn-retime" title="תמלל ותזמן מחדש את המילים של בית זה עם AI">${icon("sparkles")}<span>תזמן מילים</span></button>
            ${hasWords ? html`<button class="mini-btn btn-words" title="כוון את התזמון של כל מילה" aria-expanded="${String(open)}">${icon(open ? "up" : "down")}<span>מילים</span></button>` : ""}
          </div>
        </div>
        ${open ? wordEditorHtml(verse) : html`<div class="verse-text-content" dir="${textDirection(verse.text)}">${verse.text}</div>`}
      </div>
    `,
    );

    // Nudge and Time Set Handlers (a verse with word timing moves with all its words)
    const moveVerse = (newStart: number) => {
      moveVerseStart(verse, newStart);
      renderVersesList();
      updateLivePreview(audio.currentTime);
    };
    $one(".btn-nudge-minus", row).onclick = () => {
      if (verse.start_time !== null) moveVerse(Number((verse.start_time - 0.5).toFixed(2)));
    };
    $one(".btn-nudge-plus", row).onclick = () => {
      if (verse.start_time !== null) moveVerse(Number((verse.start_time + 0.5).toFixed(2)));
    };
    $one(".btn-set-now", row).onclick = () => moveVerse(Number(audio.currentTime.toFixed(2)));
    $one(".btn-seek", row).onclick = () => {
      if (verse.start_time !== null) {
        audio.currentTime = verse.start_time;
        audio.play();
      }
    };
    $one(".btn-clear-verse", row).onclick = () => clearVerseTiming(verse);
    $one(".btn-retime", row).onclick = () => retimeVerseWithAi(verse);
    if (hasWords) {
      $one(".btn-words", row).onclick = () => {
        studio.expandedVerseId = open ? null : verse.id;
        if (studio.selectedWord && studio.selectedWord.verseId !== studio.expandedVerseId) studio.selectedWord = null;
        renderVersesList();
        updateLivePreview(audio.currentTime);
      };
    }
    if (open) {
      row.querySelectorAll<HTMLElement>(".word-chip").forEach((chip) => {
        chip.onclick = () => selectWord(verse, Number(chip.dataset.li), Number(chip.dataset.wi));
      });
      row.querySelectorAll<HTMLElement>("[data-word-act]").forEach((btn) => {
        btn.onclick = () => {
          const act = btn.dataset.wordAct;
          if (act === "nudge") nudgeSelectedWord(Number(btn.dataset.delta));
          else if (act === "stamp") stampSelectedWord();
          else if (act === "play") playFromSelectedWord();
          else if (act === "clear") retimeFromSelectedWord();
          else if (act === "delete") editSelectedWord("delete");
          else if (act === "add") {
            const added = window.prompt("המילה החדשה (תבוא אחרי המילה שנבחרה):");
            if (added) editSelectedWord("after", added);
          }
        };
      });
      const input = row.querySelector<HTMLInputElement>(".word-edit-input");
      if (input) {
        input.onkeydown = (e) => {
          e.stopPropagation();
          if (e.key === "Escape") input.value = input.defaultValue;
        };
        input.onchange = () => editSelectedWord("replace", input.value);
      }
    }

    container.appendChild(row);
  });
  container.scrollTop = scrollTop;
}
