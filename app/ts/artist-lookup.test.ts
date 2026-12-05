import assert from "node:assert/strict";
import test from "node:test";
import { normalizeLookupKey, sameArtistName, shouldAutoLookup, shouldShowMatchedTitle } from "./artist-lookup.ts";

test("normalizeLookupKey trims, collapses spaces and lowercases", () => {
  assert.equal(normalizeLookupKey("  Bohemian   Rhapsody  "), "bohemian rhapsody");
  assert.equal(normalizeLookupKey("  עוד  לא תמו "), "עוד לא תמו");
});

test("shouldAutoLookup triggers on new songs or empty artist once title has 2+ chars", () => {
  assert.equal(shouldAutoLookup("", "", true), false);
  assert.equal(shouldAutoLookup("א", "", true), false);
  assert.equal(shouldAutoLookup("א ", "", true), false);
  assert.equal(shouldAutoLookup("הללויה", "", true), true);
  assert.equal(shouldAutoLookup("הללויה", "גלי עטרי", true), true);
  assert.equal(shouldAutoLookup("הללויה", "", false), true);
  assert.equal(shouldAutoLookup("הללויה", "גלי עטרי", false), false);
});

test("sameArtistName ignores case, quotes, and Hebrew niqqud", () => {
  assert.equal(sameArtistName("Queen", "queen"), true);
  assert.equal(sameArtistName('להקת הנח"ל', "להקת הנח'ל"), true);
  assert.equal(sameArtistName("רמי קלינשטיין", "רָמִי קְלַיְנְשְׁטֵיין"), true);
  assert.equal(sameArtistName("Queen", "The Beatles"), false);
  assert.equal(sameArtistName("", ""), false);
});

test("shouldShowMatchedTitle only shows when matched title differs from typed title", () => {
  assert.equal(shouldShowMatchedTitle("הללויה", "הללויה"), false);
  assert.equal(shouldShowMatchedTitle("Bohemian Rhapsody", "Bohemian Rhapsody (Remastered)"), false);
  assert.equal(shouldShowMatchedTitle("עוד לא תמו", "עוד לא תמו כל פלאייך"), true);
  assert.equal(shouldShowMatchedTitle("Bohemian", "Bohemian Rhapsody"), true);
  assert.equal(shouldShowMatchedTitle("הללויה", undefined), false);
});
