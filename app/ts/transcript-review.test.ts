import assert from "node:assert/strict";
import { test } from "node:test";
import { round2 } from "./format.ts";
import type { Verse } from "./types.ts";
import {
  acceptAll,
  acceptGroup,
  addHeardGroup,
  addHeardGroups,
  alignGroups,
  applyReview,
  dropGroupWords,
  editToken,
  extraRunAt,
  giveToken,
  heardWordsOf,
  isAddedGroup,
  isGoodForcedAlignmentChosen,
  linkWithNext,
  pendingCount,
  placed,
  removeAddedGroup,
  shouldShowTranscriptDiffBanner,
  startReview,
  takeToken,
  tokenStarts,
  tokensOf,
  unlinkAt,
  useHeard,
  verseOfGroups,
} from "./transcript-review.ts";
import { verseHasWords } from "./words.ts";

// The song this was made for: Scribe heard some words wrong (and ran two words together or split them) but the times are right
const HEARD: [string, number][] = [
  ["הבה", 0.7],
  ["נרימה", 2.9],
  ["נר", 5.54],
  ["סחה", 6.08],
  ["אדוכה,", 7.28],
  ["יחד", 10.32],
  ["כל", 11.46],
  ["נשירה", 12.12],
  ["שיר", 15.02],
  ["החנוכה.", 15.68],
  ["מכבים", 19.84],
  ["אנחנו", 21.66],
  ["דגלנו", 24.36],
  ["הר", 25.74],
  ["נכון,", 26.36],
  ["ביוונים", 29.26],
  ["נלחמנו", 30.94],
  ["ונעלו", 33.62],
  ["המצפון.", 34.74],
];
const transcript = {
  offset_seconds: 0,
  response: {
    words: HEARD.flatMap(([text, start], i) => [
      { text, start, end: start + 0.8, type: "word" },
      i < HEARD.length - 1 ? { text: " ", start: start + 0.8, end: start + 0.8, type: "spacing" } : { text: " ", start: 0, end: 0, type: "spacing" },
    ]),
  },
};
const verses = (): Verse[] => [
  { id: 1, text: "הבה נרימה\nנס ואבוקה -\nיחד פה נשירה\nשיר-החנוכה.", start_time: null, end_time: null },
  { id: 2, text: "מכבים אנחנו,\nדגלנו רם, נכון,\nביונים נלחמנו\nולנו הנצחון.", start_time: null, end_time: null },
];

test("the heard words are on the karaoke timeline, without spacing or punctuation", () => {
  const heard = heardWordsOf(transcript);
  assert.equal(heard.length, HEARD.length);
  assert.equal(heard[4]!.text, "אדוכה");
  assert.equal(heard[0]!.start, 0.5); // 0.7 - the lead
  assert.equal(heardWordsOf({ offset_seconds: 0.5, response: { words: [{ text: "a", start: 1, end: 2, type: "word" }] } })[0]!.start, 1.3);
  assert.deepEqual(heardWordsOf(null), []);
});

test("the lyrics are cut into words; a dash standing alone stays with the word before it", () => {
  const tokens = tokensOf(verses());
  assert.deepEqual(
    tokens.slice(0, 5).map((t) => t.text),
    ["הבה", "נרימה", "נס", "ואבוקה -", "יחד"],
  );
  assert.deepEqual(
    tokens.slice(0, 5).map((t) => [t.verse, t.line]),
    [
      [0, 0],
      [0, 0],
      [0, 1],
      [0, 1],
      [0, 2],
    ],
  );
});

test("equal words pair one to one and a wrong word is swapped, not dropped", () => {
  const groups = alignGroups(["a", "bad", "c"], ["a", "b", "c"]);
  assert.deepEqual(groups, [
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 1 },
  ]);
});

test("words that run together are taken as one group", () => {
  assert.deepEqual(alignGroups(["x", "ab", "cd", "y"], ["x", "abcd", "y"]), [
    { heard: 1, tokens: 1 },
    { heard: 2, tokens: 1 },
    { heard: 1, tokens: 1 },
  ]);
  assert.deepEqual(alignGroups(["x", "abcd", "y"], ["x", "ab", "cd", "y"]), [
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 2 },
    { heard: 1, tokens: 1 },
  ]);
});

test("extra and missing words get a group of their own", () => {
  assert.deepEqual(alignGroups(["a", "zzzz", "b"], ["a", "b"]), [
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 0 },
    { heard: 1, tokens: 1 },
  ]);
  assert.deepEqual(alignGroups(["a", "b"], ["a", "qqqq", "b"]), [
    { heard: 1, tokens: 1 },
    { heard: 0, tokens: 1 },
    { heard: 1, tokens: 1 },
  ]);
});

test("the song: most words match and the rest are marked to fix", () => {
  const review = startReview(verses(), transcript);
  const all = placed(review);
  const total = (key: "heard" | "tokens") => review.groups.reduce((a, g) => a + g[key], 0);
  assert.equal(total("heard"), review.heard.length);
  assert.equal(total("tokens"), review.tokens.length);
  const byWord = (word: string) => all.find((p) => review.heard.slice(p.firstHeard, p.firstHeard + p.group.heard).some((w) => w.text === word))!;
  assert.equal(byWord("הבה").status, "ok");
  assert.equal(byWord("נר").status, "fix");
  assert.equal(byWord("הר").status, "fix");
  assert.equal(byWord("נכון").status, "ok");
  assert.equal(pendingCount(review) > 0, true);
  acceptAll(review);
  assert.equal(pendingCount(review), 0);
});

test("linking, unlinking and moving words between groups keep both sequences whole", () => {
  const review = startReview(verses(), transcript);
  const sums = () => [review.groups.reduce((a, g) => a + g.heard, 0), review.groups.reduce((a, g) => a + g.tokens, 0)];
  const before = sums();
  const i = placed(review).findIndex((p) => review.heard[p.firstHeard]?.text === "נר");
  linkWithNext(review, i);
  assert.deepEqual(sums(), before);
  assert.equal(review.groups[i]!.heard >= 2, true);
  unlinkAt(review, i, 1);
  takeToken(review, i);
  giveToken(review, i);
  assert.deepEqual(sums(), before);
  assert.equal(
    review.groups.every((g) => g.heard > 0 || g.tokens > 0),
    true,
  );
});

test("a group of two heard words and two lyric words that are different pairs them one to one", () => {
  const review = {
    heard: heardWordsOf({
      response: {
        words: [
          { text: "ab", start: 1, end: 1.5, type: "word" },
          { text: "cd", start: 2, end: 2.5, type: "word" },
        ],
      },
    }),
    tokens: tokensOf([{ text: "xx yy" }]),
    groups: [{ heard: 2, tokens: 2 }],
    edited: new Set<number>(),
    accepted: new Set<string>(),
  };
  assert.deepEqual(tokenStarts(review), [0.8, 1.8]);
});

test("a lyric word nobody was heard to sing is spread between its neighbours; extras are ignored", () => {
  const review = startReview([{ text: "a bbbb c" }], {
    response: {
      words: [
        { text: "a", start: 1.2, end: 1.4, type: "word" },
        { text: "c", start: 3.2, end: 3.4, type: "word" },
      ],
    },
  });
  // The heard words come back 0.2 s earlier
  assert.deepEqual(tokenStarts(review), [1, 1.4, 3]);
});

test("applying gives every lyric word the time of the heard word and keeps the lyrics when nothing was typed", () => {
  const vs = verses();
  const review = startReview(vs, transcript);
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, []);
  assert.equal(vs[0]!.text, "הבה נרימה\nנס ואבוקה -\nיחד פה נשירה\nשיר-החנוכה.");
  const first = vs[0]!.lines!;
  assert.equal(first.length, 4);
  assert.equal(first[0]!.words[0]!.start_time, 0.5);
  assert.equal(first[0]!.words[1]!.start_time, 2.7);
  assert.equal(vs[0]!.start_time, 0.5);
  assert.equal(first[2]!.words[1]!.text, "פה");
  assert.equal(first[2]!.words[1]!.start_time, 11.26); // the time of the word that was heard as "כל"
  assert.equal(vs[1]!.lines![1]!.words[2]!.start_time, 26.16);
});

test("a word typed by hand changes the lyrics, keeping the comma around it", () => {
  const vs = verses();
  const review = startReview(vs, transcript);
  const k = review.tokens.findIndex((t) => t.text === "רם,");
  editToken(review, k, "הר");
  assert.equal(review.tokens[k]!.text, "הר,");
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [1]);
  assert.equal(vs[1]!.text.split("\n")[1], "דגלנו הר, נכון,");
});

test("a heard word that is not in the song gives its lyric word to the next group", () => {
  const review = {
    heard: heardWordsOf({
      response: {
        words: [
          { text: "x", start: 1, end: 1.5, type: "word" },
          { text: "y", start: 2, end: 2.5, type: "word" },
        ],
      },
    }),
    tokens: tokensOf([{ text: "aa bb" }]),
    groups: [
      { heard: 1, tokens: 1 },
      { heard: 1, tokens: 1 },
    ],
    edited: new Set<number>(),
    accepted: new Set<string>(),
  };
  dropGroupWords(review, 0);
  assert.deepEqual(review.groups, [
    { heard: 1, tokens: 0 },
    { heard: 1, tokens: 2 },
  ]);
});

test("dropping the words of the last group, or of one followed by lyric-only groups, ends", () => {
  const make = (groups: { heard: number; tokens: number }[]) => ({
    heard: heardWordsOf({
      response: {
        words: [
          { text: "x", start: 1, end: 1.5, type: "word" },
          { text: "y", start: 2, end: 2.5, type: "word" },
        ],
      },
    }),
    tokens: tokensOf([{ text: "aa bb cc" }]),
    groups,
    edited: new Set<number>(),
    accepted: new Set<string>(),
  });
  const last = make([
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 2 },
  ]);
  dropGroupWords(last, 1);
  assert.deepEqual(last.groups, [
    { heard: 1, tokens: 1 },
    { heard: 1, tokens: 0 },
    { heard: 0, tokens: 2 },
  ]);
  const before = make([
    { heard: 1, tokens: 1 },
    { heard: 0, tokens: 1 },
    { heard: 1, tokens: 1 },
  ]);
  dropGroupWords(before, 0);
  assert.deepEqual(before.groups, [
    { heard: 1, tokens: 0 },
    { heard: 0, tokens: 2 },
    { heard: 1, tokens: 1 },
  ]);
});

test("applying copes with a verse that has stored word lines with no words", () => {
  const vs: Verse[] = [
    { id: 1, text: "", start_time: 1, end_time: 5, lines: [{ text: "z", start_time: 1, end_time: 2, words: [] }] },
    { id: 2, text: "aa", start_time: 6, end_time: 9 },
  ];
  const review = startReview(vs, { response: { words: [{ text: "aa", start: 6, end: 6.5, type: "word" }] } });
  applyReview(vs, review);
  assert.equal(vs[1]!.lines![0]!.words[0]!.text, "aa");
});

test("the last word of a verse ends where it was heard to end, and before the next verse starts", () => {
  const vs: Verse[] = [
    { id: 1, text: "aa bb", start_time: null, end_time: 2.5 },
    { id: 2, text: "cc", start_time: null, end_time: 4.45 },
    { id: 3, text: "dd", start_time: null, end_time: null },
  ];
  const word = (text: string, start: number, end: number) => ({ text, start, end, type: "word" });
  // (the offset 0.2 and the lead 0.2 cancel out)
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: { words: [word("aa", 1, 1.5), word("bb", 2, 3), word("cc", 4, 4.9), word("dd", 4.5, 5.5)] },
  });
  applyReview(vs, review);
  // verse 1: "bb" was heard from 2 to 3
  const bb = vs[0]!.lines![0]!.words[1]!;
  assert.equal(bb.start_time, 2);
  assert.equal(bb.end_time, 3);
  assert.equal(vs[0]!.end_time, 3);
  // verse 2: heard until 4.9, but the next verse starts at 4.5, so the word ends 0.1 s before it
  assert.equal(vs[1]!.lines![0]!.words[0]!.end_time, 4.4);
  assert.equal(vs[1]!.end_time, 4.4);
  // verse 3, the last one: heard until 5.5
  assert.equal(vs[2]!.lines![0]!.words[0]!.end_time, 5.5);
});

test("a last word that was heard to end almost at once still lasts 0.3 s, and one nobody was heard to sing lasts 0.8 s", () => {
  const vs: Verse[] = [
    { id: 1, text: "aa", start_time: null, end_time: null },
    { id: 2, text: "bbbb", start_time: null, end_time: null },
  ];
  const word = (text: string, start: number, end: number) => ({ text, start, end, type: "word" });
  const review = startReview(vs, { offset_seconds: 0.2, response: { words: [word("aa", 1, 1.05)] } });
  review.groups = [
    { heard: 1, tokens: 1 },
    { heard: 0, tokens: 1 },
  ];
  applyReview(vs, review);
  assert.equal(vs[0]!.lines![0]!.words[0]!.end_time, 1.3);
  const missing = vs[1]!.lines![0]!.words[0]!;
  assert.equal(round2(missing.end_time - missing.start_time), 0.8);
});

test("useHeard replaces a mismatching lyric word with the heard word, keeping punctuation and timing", () => {
  const vs = verses();
  const review = startReview(vs, transcript);
  const g = placed(review).find((p) => review.heard[p.firstHeard]?.text === "הר")!;
  assert.equal(g.status, "fix");
  const beforePending = pendingCount(review);
  useHeard(review, g.index);
  assert.equal(review.tokens[g.firstToken]!.text, "הר,");
  assert.equal(placed(review)[g.index]!.status, "ok");
  assert.equal(pendingCount(review), beforePending - 1);
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [1]);
  assert.equal(vs[1]!.text.split("\n")[1], "דגלנו הר, נכון,");
  assert.equal(vs[1]!.lines![1]!.words[1]!.text, "הר,");
  assert.equal(vs[1]!.lines![1]!.words[1]!.start_time, 25.54);
});

test("useHeard on a 2:1 group replaces the lyric word with both heard words and keeps later edits and acceptances aligned", () => {
  const vs: Verse[] = [{ id: 1, text: "אחד שתיים, שלוש ארבע", start_time: null, end_time: null }];
  const word = (text: string, start: number, end: number) => ({ text, start, end, type: "word" });
  const review = {
    heard: heardWordsOf({
      offset_seconds: 0.2,
      response: { words: [word("אחד", 1, 1.4), word("שתי", 2, 2.4), word("מילים", 3, 3.4), word("שלוש", 4, 4.4), word("חמש", 5, 5.4)] },
    }),
    tokens: tokensOf(vs),
    groups: [
      { heard: 1, tokens: 1 },
      { heard: 2, tokens: 1 },
      { heard: 1, tokens: 1 },
      { heard: 1, tokens: 1 },
    ],
    edited: new Set<number>(),
    accepted: new Set<string>(),
  };
  editToken(review, 2, "שלושה");
  acceptGroup(review, 3);
  useHeard(review, 1);

  assert.deepEqual(
    review.tokens.map((t) => t.text),
    ["אחד", "שתי", "מילים,", "שלושה", "ארבע"],
  );
  assert.equal(placed(review)[1]!.status, "ok");
  assert.equal(placed(review)[3]!.accepted, true);
  assert.equal(review.edited.has(3), true);
  assert.deepEqual(tokenStarts(review), [1, 2, 3, 4, 5]);
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [0]);
  assert.equal(vs[0]!.text, "אחד שתי מילים, שלושה ארבע");
});

test("useHeard on a 1:2 group collapses both lyric words into the single heard word and shifts later state", () => {
  const vs: Verse[] = [{ id: 1, text: 'אחד "לא יודע", טוב', start_time: null, end_time: null }];
  const word = (text: string, start: number, end: number) => ({ text, start, end, type: "word" });
  const review = {
    heard: heardWordsOf({
      offset_seconds: 0.2,
      response: { words: [word("אחד", 1, 1.4), word("אולי", 2, 2.5), word("רע", 3, 3.4)] },
    }),
    tokens: tokensOf(vs),
    groups: [
      { heard: 1, tokens: 1 },
      { heard: 1, tokens: 2 },
      { heard: 1, tokens: 1 },
    ],
    edited: new Set<number>(),
    accepted: new Set<string>(),
  };
  acceptGroup(review, 2);
  useHeard(review, 1);

  assert.deepEqual(
    review.tokens.map((t) => t.text),
    ["אחד", '"אולי",', "טוב"],
  );
  assert.equal(placed(review)[1]!.status, "ok");
  assert.equal(placed(review)[2]!.accepted, true);
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [0]);
  assert.equal(vs[0]!.text, 'אחד "אולי", טוב');
  assert.deepEqual(
    vs[0]!.lines![0]!.words.map((w) => [w.text, w.start_time]),
    [
      ["אחד", 1],
      ['"אולי",', 2],
      ["טוב", 3],
    ],
  );
});

test("useHeard is a no-op for extra or missing groups", () => {
  const review = startReview([{ text: "אחד שתיים" }], {
    offset_seconds: 0.2,
    response: { words: [{ text: "אחד", start: 1, end: 1.5, type: "word" }] },
  });
  review.groups = [
    { heard: 1, tokens: 0 },
    { heard: 0, tokens: 2 },
  ];
  useHeard(review, 0);
  useHeard(review, 1);
  assert.deepEqual(
    review.tokens.map((t) => t.text),
    ["אחד", "שתיים"],
  );
  assert.equal(review.edited.size, 0);
});

const word = (text: string, start: number, end = start + 0.4) => ({ text, start, end, type: "word" });

test("addHeardGroup adds a single missing word inline with its timestamp and shifts later edits/acceptances", () => {
  const vs: Verse[] = [{ id: 1, text: "יחד נשירה\nשיר קטן", start_time: null, end_time: null }];
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: { words: [word("יחד", 1), word("פה", 2), word("נשירה", 3), word("שיר", 4), word("גדול", 5)] },
  });
  const all = placed(review);
  const extra = all.find((p) => p.status === "extra")!;
  assert.equal(review.heard[extra.firstHeard]!.text, "פה");

  // Edit and accept a later group before adding the extra word
  const lastGroup = all[all.length - 1]!;
  assert.equal(lastGroup.status, "fix");
  editToken(review, lastGroup.firstToken, "קטנטן");
  acceptGroup(review, lastGroup.index);

  assert.equal(addHeardGroup(review, extra.index), true);
  assert.equal(placed(review)[extra.index]!.status, "ok");
  assert.equal(isAddedGroup(review, extra.index), true);
  assert.equal(placed(review)[lastGroup.index]!.accepted, true);
  assert.equal(review.edited.has(lastGroup.firstToken + 1), true);

  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [0]);
  assert.equal(vs[0]!.text, "יחד פה נשירה\nשיר קטנטן");
  assert.equal(verseHasWords(vs[0]!), true);
  assert.deepEqual(
    vs[0]!.lines![0]!.words.map((w) => [w.text, w.start_time]),
    [
      ["יחד", 1],
      ["פה", 2],
      ["נשירה", 3],
    ],
  );
});

test("addHeardGroup supports custom text (including multiple words) and rejects blank or non-extra groups", () => {
  const vs: Verse[] = [{ id: 1, text: "שלום עולם", start_time: null, end_time: null }];
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: { words: [word("שלום", 1, 1.4), word("לכל", 2, 3.0), word("עולם", 4, 4.4)] },
  });
  const extra = placed(review).find((p) => p.status === "extra")!;
  assert.equal(addHeardGroup(review, 0), false); // non-extra
  assert.equal(addHeardGroup(review, extra.index, { text: "   " }), false); // blank

  assert.equal(addHeardGroup(review, extra.index, { text: "לכל ה" }), true);
  assert.equal(placed(review)[extra.index]!.accepted, true);
  assert.equal(isAddedGroup(review, extra.index), true);
  applyReview(vs, review);
  assert.equal(vs[0]!.text, "שלום לכל ה עולם");
  assert.equal(verseHasWords(vs[0]!), true);
  assert.equal(vs[0]!.lines![0]!.words[1]!.start_time, 2);
  assert.equal(vs[0]!.lines![0]!.words[2]!.start_time > 2 && vs[0]!.lines![0]!.words[2]!.start_time < 3, true);
});

test("addHeardGroup between two lines attaches to the closer line inline, or creates a new line", () => {
  const make = () => {
    const vs: Verse[] = [{ id: 1, text: "שורה אחת\nשורה שנייה", start_time: null, end_time: null }];
    const review = startReview(vs, {
      offset_seconds: 0.2,
      response: { words: [word("שורה", 1, 1.4), word("אחת", 1.5, 2.0), word("ועוד", 5.2, 5.6), word("שורה", 5.8, 6.2), word("שנייה", 6.3, 6.7)] },
    });
    return { vs, review };
  };

  // Inline: "ועוד" (5.2..5.6) is 3.2s after line 0 and 0.2s before line 1 -> joins line 1
  const inline = make();
  const extraInline = placed(inline.review).find((p) => p.status === "extra")!;
  addHeardGroup(inline.review, extraInline.index, { newLine: false });
  applyReview(inline.vs, inline.review);
  assert.equal(inline.vs[0]!.text, "שורה אחת\nועוד שורה שנייה");

  // New line: "ועוד" gets its own line between line 0 and line 1
  const asLine = make();
  const extraLine = placed(asLine.review).find((p) => p.status === "extra")!;
  addHeardGroup(asLine.review, extraLine.index, { newLine: true });
  applyReview(asLine.vs, asLine.review);
  assert.equal(asLine.vs[0]!.text, "שורה אחת\nועוד\nשורה שנייה");
  assert.equal(verseHasWords(asLine.vs[0]!), true);
});

test("addHeardGroups inserts a missing line of several heard words keeping every word's timestamp", () => {
  const vs: Verse[] = [{ id: 1, text: "הבה נרימה\nיחד פה נשירה", start_time: null, end_time: null }];
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: {
      words: [word("הבה", 1), word("נרימה", 2), word("נס", 4), word("ואבוקה", 5), word("גדולה", 6), word("יחד", 8), word("פה", 9), word("נשירה", 10)],
    },
  });
  const firstExtra = placed(review).find((p) => p.status === "extra")!;
  const run = extraRunAt(review, firstExtra.index);
  assert.equal(run.length, 3);
  assert.equal(addHeardGroups(review, run, { newLine: true }), 3);

  const changed = applyReview(vs, review);
  assert.deepEqual(changed, [0]);
  assert.equal(vs[0]!.text, "הבה נרימה\nנס ואבוקה גדולה\nיחד פה נשירה");
  assert.equal(verseHasWords(vs[0]!), true);
  assert.deepEqual(
    vs[0]!.lines![1]!.words.map((w) => [w.text, w.start_time]),
    [
      ["נס", 4],
      ["ואבוקה", 5],
      ["גדולה", 6],
    ],
  );
});

test("addHeardGroups keeps selected words on one new line when an extra word in the middle is skipped", () => {
  const vs: Verse[] = [{ id: 1, text: "אחד שתיים\nחמש שש", start_time: null, end_time: null }];
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: {
      words: [word("אחד", 1), word("שתיים", 2), word("שלוש", 4), word("אממ", 5), word("ארבע", 6), word("חמש", 8), word("שש", 9)],
    },
  });
  const extras = placed(review).filter((p) => p.status === "extra");
  assert.equal(extras.length, 3);
  // Select "שלוש" and "ארבע", skipping "אממ"
  assert.equal(addHeardGroups(review, [extras[0]!.index, extras[2]!.index], { newLine: true }), 2);

  applyReview(vs, review);
  assert.equal(vs[0]!.text, "אחד שתיים\nשלוש ארבע\nחמש שש");
  assert.equal(placed(review)[extras[1]!.index]!.status, "extra");
  assert.deepEqual(
    vs[0]!.lines![1]!.words.map((w) => [w.text, w.start_time]),
    [
      ["שלוש", 4],
      ["ארבע", 6],
    ],
  );
});

test("verseOfGroups assigns inter-verse extras by timing proximity and splits at a large internal pause", () => {
  const vs: Verse[] = [
    { id: 1, text: "בית ראשון", start_time: null, end_time: null },
    { id: 2, text: "בית שני", start_time: null, end_time: null },
  ];
  // Extra words right before verse 2 -> belong to verse 2
  const beforeV2 = startReview(vs, {
    offset_seconds: 0.2,
    response: {
      words: [word("בית", 1, 1.4), word("ראשון", 1.6, 2.0), word("שורה", 9.0, 9.4), word("חדשה", 9.5, 9.9), word("בית", 10.2, 10.6), word("שני", 10.8, 11.2)],
    },
  });
  const extrasV2 = placed(beforeV2).filter((p) => p.status === "extra");
  assert.deepEqual(
    extrasV2.map((p) => verseOfGroups(beforeV2)[p.index]),
    [1, 1],
  );
  addHeardGroups(
    beforeV2,
    extrasV2.map((p) => p.index),
    { newLine: true },
  );
  applyReview(vs, beforeV2);
  assert.equal(vs[0]!.text, "בית ראשון");
  assert.equal(vs[1]!.text, "שורה חדשה\nבית שני");
  assert.equal(vs[1]!.start_time, 9.0);

  // Extras right after verse 1 AND right before verse 2 -> split across both verses
  const vs2: Verse[] = [
    { id: 1, text: "בית ראשון", start_time: null, end_time: null },
    { id: 2, text: "בית שני", start_time: null, end_time: null },
  ];
  const bothSides = startReview(vs2, {
    offset_seconds: 0.2,
    response: {
      words: [word("בית", 1, 1.4), word("ראשון", 1.6, 2.0), word("סוף", 2.3, 2.7), word("התחלה", 9.4, 9.8), word("בית", 10.2, 10.6), word("שני", 10.8, 11.2)],
    },
  });
  const extrasBoth = placed(bothSides).filter((p) => p.status === "extra");
  assert.deepEqual(
    extrasBoth.map((p) => verseOfGroups(bothSides)[p.index]),
    [0, 1],
  );
  // extraRunAt stays inside each verse
  assert.deepEqual(extraRunAt(bothSides, extrasBoth[0]!.index), [extrasBoth[0]!.index]);
  assert.deepEqual(extraRunAt(bothSides, extrasBoth[1]!.index), [extrasBoth[1]!.index]);
  // Adding both clusters at once lands each in its own verse
  addHeardGroups(
    bothSides,
    extrasBoth.map((p) => p.index),
    { newLine: true },
  );
  applyReview(vs2, bothSides);
  assert.equal(vs2[0]!.text, "בית ראשון\nסוף");
  assert.equal(vs2[1]!.text, "התחלה\nבית שני");
});

test("removeAddedGroup cleanly undoes an added word (including merging a mid-line split back)", () => {
  const vs: Verse[] = [{ id: 1, text: "אחד שתיים", start_time: null, end_time: null }];
  const review = startReview(vs, {
    offset_seconds: 0.2,
    response: { words: [word("אחד", 1), word("באמצע", 2), word("שתיים", 3)] },
  });
  const extra = placed(review).find((p) => p.status === "extra")!;
  assert.equal(removeAddedGroup(review, 0), false); // not an added group

  addHeardGroup(review, extra.index, { newLine: true });
  assert.deepEqual(
    review.tokens.map((t) => [t.text, t.line]),
    [
      ["אחד", 0],
      ["באמצע", 1],
      ["שתיים", 2],
    ],
  );
  assert.equal(removeAddedGroup(review, extra.index), true);
  assert.equal(placed(review)[extra.index]!.status, "extra");
  assert.deepEqual(
    review.tokens.map((t) => [t.text, t.line]),
    [
      ["אחד", 0],
      ["שתיים", 0],
    ],
  );
  assert.equal(review.edited.size, 0);
  const changed = applyReview(vs, review);
  assert.deepEqual(changed, []);
  assert.equal(vs[0]!.text, "אחד שתיים");
});

test("isGoodForcedAlignmentChosen distinguishes accepted Forced Alignment from poor or Scribe selections", () => {
  assert.equal(isGoodForcedAlignmentChosen("forced_alignment", "forced_alignment", { accepted: true, level: "good" }), true);
  assert.equal(isGoodForcedAlignmentChosen("forced_alignment", "forced_alignment", { accepted: true, level: "partial" }), true);
  // Quality object missing (e.g. legacy payload): falls back to recommendedTimingSource
  assert.equal(isGoodForcedAlignmentChosen("forced_alignment", "forced_alignment", null), true);
  // Poor / rejected Forced Alignment manually chosen by the user is not considered good
  assert.equal(isGoodForcedAlignmentChosen("forced_alignment", "scribe", { accepted: false, level: "poor" }), false);
  // Scribe is active even though FA was good
  assert.equal(isGoodForcedAlignmentChosen("scribe", "forced_alignment", { accepted: true, level: "good" }), false);
  assert.equal(isGoodForcedAlignmentChosen(null, null, null), false);
});

test("shouldShowTranscriptDiffBanner hides Scribe word-diff warning when good Forced Alignment is chosen", () => {
  const base = {
    available: true,
    differingWords: 5,
    transcriptFresh: true,
    activeTimingSource: "scribe" as const,
    recommendedTimingSource: "scribe" as const,
    forcedAlignmentQuality: { accepted: false, level: "poor" as const },
  };
  // Shown when Scribe is chosen and transcript is fresh with differing words
  assert.equal(shouldShowTranscriptDiffBanner(base), true);
  // Hidden when good or accepted Forced Alignment is chosen
  assert.equal(
    shouldShowTranscriptDiffBanner({
      ...base,
      activeTimingSource: "forced_alignment",
      recommendedTimingSource: "forced_alignment",
      forcedAlignmentQuality: { accepted: true, level: "good" },
    }),
    false,
  );
  assert.equal(
    shouldShowTranscriptDiffBanner({
      ...base,
      activeTimingSource: "forced_alignment",
      recommendedTimingSource: "forced_alignment",
      forcedAlignmentQuality: { accepted: true, level: "partial" },
    }),
    false,
  );
  // Still shown if user manually picked a rejected/poor Forced Alignment
  assert.equal(
    shouldShowTranscriptDiffBanner({
      ...base,
      activeTimingSource: "forced_alignment",
      recommendedTimingSource: "scribe",
      forcedAlignmentQuality: { accepted: false, level: "poor" },
    }),
    true,
  );
  // Hidden when transcriptFresh is false (e.g. after good FA was chosen and lyrics are later edited)
  assert.equal(shouldShowTranscriptDiffBanner({ ...base, transcriptFresh: false }), false);
  assert.equal(shouldShowTranscriptDiffBanner({ ...base, differingWords: 0 }), false);
  assert.equal(shouldShowTranscriptDiffBanner({ ...base, available: false }), false);
});
