import assert from "node:assert/strict";
import { test } from "node:test";
import { round2 } from "./format.ts";
import type { Verse } from "./types.ts";
import {
  acceptAll,
  acceptGroup,
  alignGroups,
  applyReview,
  dropGroupWords,
  editToken,
  giveToken,
  heardWordsOf,
  linkWithNext,
  pendingCount,
  placed,
  startReview,
  takeToken,
  tokenStarts,
  tokensOf,
  unlinkAt,
  useHeard,
} from "./transcript-review.ts";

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
