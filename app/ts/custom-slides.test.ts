import { test } from "node:test";
import assert from "node:assert/strict";
import { defaultMediaEndForKind, slideImageUrl, slidePreviewThumbUrl, slideThumbInnerHtml, slideThumbnailUrl, slideVideoUrl } from "./custom-slides.ts";
import type { CustomSlide } from "./types.ts";

function makeSlide(overrides: Partial<CustomSlide>): CustomSlide {
  return {
    id: "slide-1",
    title: "Test Slide",
    kind: "image",
    text: "",
    media_end: "loop",
    auto_include: false,
    auto_order: 0,
    updated_at: 1700000000.9,
    ...overrides,
  };
}

test("slideThumbnailUrl encodes id and floors updated_at", () => {
  const slide = makeSlide({ id: "intro clip/1", kind: "video", has_video: true, updated_at: 1234.8 });
  assert.equal(slideThumbnailUrl(slide), "/api/slides/intro%20clip%2F1/thumbnail?v=1234");
  assert.equal(slideVideoUrl(slide), "/api/slides/intro%20clip%2F1/video?v=1234");
});

test("slidePreviewThumbUrl returns image url for image slides, thumbnail url for video slides, and null otherwise", () => {
  const imgSlide = makeSlide({ kind: "image", has_image: true });
  assert.equal(slidePreviewThumbUrl(imgSlide), slideImageUrl(imgSlide));

  const imgNoFile = makeSlide({ kind: "image", has_image: false });
  assert.equal(slidePreviewThumbUrl(imgNoFile), null);

  const vidSlide = makeSlide({ kind: "video", has_video: true });
  assert.equal(slidePreviewThumbUrl(vidSlide), slideThumbnailUrl(vidSlide));

  const vidNoFile = makeSlide({ kind: "video", has_video: false });
  assert.equal(slidePreviewThumbUrl(vidNoFile), null);

  const textSlide = makeSlide({ kind: "text", has_image: true, has_video: true });
  assert.equal(slidePreviewThumbUrl(textSlide), null);
});

test("slideThumbInnerHtml renders thumbnail img + play overlay for video slides and fallback icons otherwise", () => {
  const vidSlide = makeSlide({ id: "vid-1", kind: "video", has_video: true, updated_at: 42 });
  const vidHtml = slideThumbInnerHtml(vidSlide).value;
  assert.match(vidHtml, /src="\/api\/slides\/vid-1\/thumbnail\?v=42"/);
  assert.match(vidHtml, /class="slide-thumb-play"/);
  assert.match(vidHtml, /#i-play/);

  const imgSlide = makeSlide({ id: "img-1", kind: "image", has_image: true, updated_at: 7 });
  const imgHtml = slideThumbInnerHtml(imgSlide).value;
  assert.match(imgHtml, /src="\/api\/slides\/img-1\/image\?v=7"/);
  assert.doesNotMatch(imgHtml, /slide-thumb-play/);

  const vidMissing = makeSlide({ kind: "video", has_video: false });
  assert.match(slideThumbInnerHtml(vidMissing).value, /#i-video/);

  const textSlide = makeSlide({ kind: "text" });
  assert.match(slideThumbInnerHtml(textSlide).value, /#i-text/);
});

test("defaultMediaEndForKind defaults to advance for video and loop otherwise", () => {
  assert.equal(defaultMediaEndForKind("video"), "advance");
  assert.equal(defaultMediaEndForKind("image"), "loop");
  assert.equal(defaultMediaEndForKind("text"), "loop");
});
