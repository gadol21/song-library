---
name: prepare-song
description: >-
  Prepare, time, audit, or regenerate backgrounds for sing-along songs in the running Sing-Along
  Studio app via its local MCP server (`singalong-studio` at http://127.0.0.1:8765/mcp) using
  Antigravity's own subscription (web search, audio listening, and image generation) with zero
  Gemini API spend. Use whenever the user asks to add/prepare a song (or batch of songs), fix/audit
  an existing song's lyrics or timing, or generate/replace a slide background in Sing-Along Studio.
---

# Prepare, Audit & Style Songs in Sing-Along Studio (Zero Gemini API Spend)

This skill drives the running Sing-Along Studio app through its deterministic, Gemini-free MCP
primitives on `singalong-studio` (`http://127.0.0.1:8765/mcp`). Antigravity handles lyrics search,
audio QA listening, repair decisions, and slide background image generation using your Antigravity
subscription, while Sing-Along Studio handles YouTube lookup/download, audio trimming, ElevenLabs
word timing + Layer 1 diagnostics, 2-stem MDX-Net vocal removal, library saving, BPM detection, and
live UI refresh.

> **Paid Gemini tools are hidden by default.** Never attempt to call `prepare_song`, `prepare_batch`,
> `retry_song`, or `control_batch` unless the user explicitly asks to use the in-app Gemini API
> pipeline with `SINGALONG_MCP_GEMINI_TOOLS=1`.

---

## Prerequisites

- Sing-Along Studio must be running (desktop app or `--server`). Verify connectivity with
  `list_songs`.
- ElevenLabs word timing (`time_song`) still requires `ELEVENLABS_API_KEY` in Sing-Along Studio's
  `.env` (~\$0.02 per song; re-timing after lyrics edits reuses the cached Scribe transcript at \$0).

---

## Mode A: Prepare a New Song (4-Stage Pipeline)

### Stage 1: Gather Lyrics, Audio & Initial Timing

Run lyrics search and YouTube candidate search in parallel when both are needed:

1. **Check duplicates first**: Call `list_songs(search=title)` to make sure the song is not already
   in the library (if it is, ask whether to update it with `song_id` or create a new entry).

2. **Fetch lyrics (2-step anti-recitation workflow)** — skip if the user provided complete lyrics:
   - Use `search_web` to find pages showing the full lyrics for `"<title>"` by `<artist>` (e.g.,
     Shironet, Tab4u, Genius, LyricsTranslate). Skip YouTube links.
   - Call `fetch_web_page(url)` on the best 1–3 lyrics page URLs (uses Sing-Along Studio's browser
     headers and Hebrew charset decoder).
   - Extract the lyrics from the best page following these strict rules:
     - **No extra text**: no title, artist, credits, intro, notes, section labels (`[Chorus]`,
       `פזמון`, `Verse 1`), or chords.
     - **Plain unvocalized Hebrew**: no niqqud (vowel points / ניקוד) or cantillation marks.
     - **Expand abbreviations**: if the page shortens a repeated chorus with `...` or `פזמון...`,
       expand it into the full verse text.
     - **Verse grouping**: consecutive lines of one verse separated by a single `\n`; verses
       separated by one blank line `\n\n` (never a blank line between every line).
   - Save this initial verse text as `initial_lyrics` so `save_song` can display a lyrics diff in
     Studio if you later adjust the lyrics to match the recording.

3. **Resolve audio**:
   - **Default mode** is `singer_only` (download the original artist's studio recording, time it,
     then remove vocals with MDX-Net in Stage 4).
   - If the user supplied a `karaoke_file_path` or `karaoke_url` (or requested `two_versions`):
     start in `two_versions` mode with that karaoke track AND fetch a matching singer recording.
     Track whether the user pinned either track (`karaoke_pinned` / `singer_pinned`).
   - Call `search_youtube(kind="singer", title=..., artist=...)` (and `kind="karaoke"` if
     `two_versions` without a supplied karaoke track).
   - Call `download_youtube_audio(video_id=...)` on the top candidate. Keep track of the
     **untrimmed original path** separately from any trimmed copies so re-trims never compound, and
     keep a list of tried `video_id`s so you never re-download the same video.
   - **YouTube bot check**: If `download_youtube_audio` returns `[YOUTUBE_BOT_CHECK]`, stop and ask
     the user to sign in to YouTube inside Sing-Along Studio (or update `cookies.txt`), then resume.

4. **Run initial word timing + Layer 1 diagnostics**:
   - Call `time_song(singer_file_path=..., karaoke_file_path=... (if two_versions), lyrics=..., title=..., artist=...)`.
   - Record the returned `timing_id`, `diagnostics`, `scribe_preview`, and `verses` (already
     cleaned and ellipsis-expanded by Rust).

---

### Stage 2: Mandatory 5-Point Audio QA Checklist

Use `read_file` on the downloaded `singer` audio file (and the `karaoke` audio file if in
`two_versions` mode) to listen to the recording alongside `diagnostics`, `verses`, and
`scribe_preview`:

1. **Singer audio authenticity & quality**: Confirm it is the clean studio/expected recording by the
   requested artist — NOT a live concert with loud crowd cheering, amateur cover, reaction video,
   slowed+reverb, chipmunk remix, or wrong song (unless the user explicitly requested live/acoustic).
2. **Karaoke audio quality** (ONLY in `two_versions` mode): Confirm it is genuinely instrumental
   without prominent lead vocals and matches the singer's arrangement/tempo. If `karaoke_pinned` is
   false and the supplied karaoke file actually has lead vocals or fails to match:
   - Either promote that supplied file to the singer track and strip its vocals (`singer_only`),
   - Or switch to `singer_only` vocal removal from the YouTube singer recording,
   - Or search for a cleaner karaoke track via `search_youtube(kind="karaoke" | "custom")`.
3. **Intro/outro skits**: Check for non-musical spoken intros, music-video skits, or long dead/talking
   outros that should be cut with `trim_audio(input_path=<untrimmed original>, from_seconds=..., to_seconds=...)`.
4. **Lyrics fidelity**: Compare what is **actually sung** in this recording against `verses` — follow
   the official lyrics when possible (add missing sung sentences/verses, keep repeating vocalizations
   like `"לה לה לה"` concise, and omit backing-vocal echoes from displayed lyrics unless they belong
   in the official lyrics). Fix wrong words/lines, extra unsung verses, or wrong language.
5. **Coarse timing sanity**: Verify each verse's `[start -> end]` timestamps in `diagnostics` match
   where that verse is actually sung (catch jumped choruses, collapsed verses, or offset errors).

---

### Stage 3: Iterative Repair Loop (Only When Issues Exist)

If Layer 1 `diagnostics.clean == true` AND all 5 QA checks pass, skip straight to Stage 4!

Otherwise, repair using these deterministic MCP tools (respecting any user pinning rules):

- **Wrong/missing lyrics**: Edit `verses` and call `time_song(timing_id=..., verses=...)` (reuses
  the cached Scribe transcript at **\$0** as long as the singer audio didn't change!). If the
  lyrics are severely wrong, search web + `fetch_web_page` again with a refined query.
- **Bad singer or karaoke video**: Pick another untried candidate from `search_youtube` (or run
  `search_youtube(kind="custom", query="<artist> <title> official audio")`), download via
  `download_youtube_audio`, listen with `read_file`, and call `time_song(singer_file_path=..., ...)`.
  Cap swaps to ~3 per track before escalating or switching to vocal removal.
- **Spoken intro / skit / dead outro**: Call `trim_audio` on the **untrimmed original** path, listen
  to verify, and re-run `time_song` with the trimmed path.
- **Inspect flagged/problem verses (\$0)**: Whenever Layer 1 flags specific verses or you suspect a
  delayed echo, repeating vocalization (`לה לה לה`), or drifted line, call
  `inspect_verse_timing(timing_id=..., verses=[...], margin_seconds=4.0)` first to see per-word FA
  vs. Scribe timestamps, losses, and all raw Scribe heard words around those verses.
- **Delayed second-voice echoes (absorb without cluttering display)**: Keep `verses` clean (omit the
  echo unless official lyrics include it), and call
  `time_song(timing_id=..., alignment_hints=[{"verse_index": <1-based>, "alignment_text": "אני אוהב אותך [אוהב אותך]"}])`
  so Forced Alignment absorbs the bracketed echo words without pulling lead words late (reuses cached
  Scribe at \$0; non-bracketed words must match the displayed verse in order). You can also call
  `exclude_scribe_ranges(timing_id=..., ranges=[{"start": ..., "end": ...}])` at **\$0** to mask
  delayed echo spans from the cached Scribe transcript and recompute anchor checks locally.
- **Repeating vocalizations (`לה לה לה`, `אה אה`, `או או`)**: Keep the displayed verse concise. If
  the sung syllable count differs from the written lyrics or disrupts Forced Alignment, call
  `time_song(timing_id=..., alignment_hints=[{"verse_index": <1-based>, "timing_mode": "line_sweep"}])`
  to exclude that verse from global Forced Alignment and smoothly sweep it across its sung window.
- **Single bad verse window**: If 1–2 verses jumped while the rest are accurate, call
  `time_song(scope="verse", timing_id=..., verse_index=<1-based>, window_start=..., window_end=...)`.
- **FA vs. Scribe mismatch on specific verses (\$0)**: If `has_both_timing_sources` is true and
  Scribe aligned 1–2 problem verses better than Forced Alignment (or vice versa), call
  `choose_timing_source(timing_id=..., default_source="forced_alignment"|"scribe", verse_overrides=[...])`
  and check the returned `diagnostics`. **Preserve Forced Alignment when `fa_accepted == true`**:
  do NOT flip `default_source="scribe"` globally just to clear 1–2 untimed/unfitted verses or
  `partial` warnings (that downgrades every clean FA verse); keep `default_source="forced_alignment"`,
  verify with `inspect_verse_timing`, and fix only the specific broken verses via `verse_overrides`,
  `alignment_hints`, or windowed `time_song(scope="verse")`.
- **Unresolvable problem**: If pinning or source quality prevents a clean fix, do NOT invent
  timestamps—proceed to `save_song` with `ai_review_status="needs_attention"`, clear `summary_he`,
  `issues_he`, and `suggested_user_actions_he`.

**Hard rule**: Never invent word timestamps manually. Always call `time_song` after any lyrics,
audio-swap, or trim change, and verify `diagnostics.blocking_issues` is empty before Stage 4.

---

### Stage 4: Finalization — Vocal Removal, Import Song, Then Slide Background (Last Step)

Run Stage 4 **strictly in order** so an expensive `generate_image` call is NEVER wasted before the
song is cleanly imported into Sing-Along Studio:

1. **Vocal removal (only in `singer_only` mode without an instrumental)**:
   - Call `remove_vocals(audio_file_path=<final singer path>)` → returns `job_id`.
   - Poll `get_job_status(job_id)` (spacing polls ~10–15 s apart while queued/running so parallel
     workers don't churn) until `state == "done"` (or `"error"`), then read
     `result.karaoke_file_path`.
   - Do **not** generate the background image yet.

2. **Import / save the song first**:
   - Call `save_song` (without `background_image_path`) with:
     - `title`, `artist`, `audio_mode` (`"singer_only"` or `"two_versions"`)
     - `timing_id` (attaches exact word-level timings + cached `transcript.json`)
     - `singer_file_path` and `karaoke_file_path` (from `remove_vocals` or `two_versions` track)
     - `singer_youtube_url` / `youtube_url` (when downloaded from YouTube)
     - **Omit `text_color`** on new songs so Sing-Along Studio automatically assigns its randomized
       **dark** `#RRGGBB` lyrics color (matching `song_agent` and contrasting cleanly against the
       white `#ffffff` lyric pill box!).
     - `ai_review_status`: `"needs_review"` (or `"needs_attention"` if escalating)
     - `summary_he`: 1–2 concise Hebrew sentences summarizing what was prepared/fixed
     - `notes_for_reviewer_he` (optional Hebrew pointers for Studio review)
     - `initial_lyrics` (if lyrics were modified during QA, so Studio's Review Banner shows the diff)
   - Confirm `save_song` succeeded and record the returned `song_id`, `text_color`, and
     `recommended_background_tone` (`"light"` for dark text, `"dark"` for light text).
   - If the song failed before saving (or had to be aborted), **stop here without generating a
     background image**.

3. **Generate & attach the slide background image — MANDATORY LAST ACTION** (skip only if the user
   explicitly asked not to generate backgrounds):
   - **Check contrast polarity from `save_song`'s `text_color` & `recommended_background_tone`**:
     - **`recommended_background_tone == "light"` (dark `text_color` — the default for all new
       songs!)**: The image MUST be the **opposite** of the dark text — overall **light and soft**
       (pastels, cream, pale tints, soft daylight/watercolor/open sky tones), especially in the
       center. Explicitly forbid dark or black tones (and colors close to `text_color`) in the
       center so the dark lyrics and crimson karaoke highlight (`#D81B60`) pop clearly!
     - **`recommended_background_tone == "dark"` (light `text_color`, e.g. `#FFFFFF` on older
       existing songs)**: Overall **dark or deep and muted** (deep blues, purples, charcoal, deep
       greens, warm darks) and avoid light, bright, or white elements in the center.
   - Call `generate_image` (`AspectRatio: "16:9"`) following Sing-Along Studio's slide readability
     rules (matching `gemini_background::build_prompt`):
     - **Style**: Rich, expressive hand-painted / digital art illustration (painterly brushstrokes,
       storybook or album-cover aesthetic, stylized lighting — NOT a realistic photograph unless the
       user asked for one).
     - **Exact color & contrast**: State the song's exact uppercase `text_color` (and whether it is
       a dark or light color) in the prompt, and enforce the matching **opposite** background tone
       (`light and soft` for dark text; `dark or deep and muted` for light text) overall and
       especially in the center.
     - **Sharp, uncluttered center**: Lyrics are rendered as large text in the **CENTER** of the
       16:9 slide. Keep the entire image crisp and cleanly rendered (NEVER blur, fog, haze, smear,
       depth-of-field, or washed-out overlay in the center); fill the center with a clean, quiet
       continuation of the scene (open sky, calm water, smooth painted backdrop, gentle gradient,
       quiet horizon).
     - **Vignette composition**: Put richer detail, color, and imagery toward the edges and corners.
     - **Zero text/logos**: No letters, words, numbers, signs, banners, frames, boxes, or watermarks.
     - Capture the mood, theme, and imagery of `"<title>"` by `<artist>` and its lyrics.
   - **Visual self-check**: Call `read_file` on the generated PNG to verify there is no stray text
     and the center has strong opposite-tone contrast for `text_color` (light/soft center for dark
     text; dark/muted center for light text). Re-generate once if needed.
   - **Attach the background**: Call `save_song(song_id=<song_id>, background_image_path=<absolute
     path to the generated PNG>)` — this preserves all saved audio/timing/review metadata,
     automatically upscales 1K images (`< 1920px` wide) to crisp 2K (`2720×1530`) locally via ONNX
     Runtime (`realesr-general-x4v3`) at \$0 cost, sets `theme="ai"` and
     `background_text_color=text_color`, and refreshes Studio via SSE.
   - **Verify `"has_background": true`** in the `save_song` response before finishing!

---

## Mode B: Audit / Fix an Existing Song or Regenerate Its Background

1. Call `get_song_assets(song_id)` to inspect `audio_path`, `singer_path`, `background_path`,
   `text_color`, `recommended_background_tone`, `theme`, `audio_mode`, and `lyrics`.
2. **To audit/fix timing or lyrics**: Listen to `singer_path` (and `audio_path` if `two_versions`)
   via `read_file`, then run `time_song(song_id=..., verses=...)` (automatically reuses the song's
   saved `transcript.json` at \$0!), apply any repairs/overrides (`trim_audio`,
   `choose_timing_source`, `scope="verse"`), and call `save_song(song_id=..., timing_id=..., ...)`.
3. **To regenerate only the background**: Generate a new 16:9 image matching the song's
   `text_color` and `recommended_background_tone` (`"light"` for dark text, `"dark"` for light
   text), inspect it with `read_file`, call
   `save_song(song_id=..., background_image_path=..., ai_review_status="needs_review", summary_he=...)`,
   and verify `"has_background": true`.

---

## Mode C: Batch Preparation (Multiple Songs)

When preparing 2+ songs:
- Confirm the song list (titles, artists, supplied audio/lyrics) with the user first.
- **Google Colab GPU acceleration (zero extra cost when connected in Settings):**
  - Call `colab_batch_gpu(action="start")` **once before launching the workers** to arm the batch
    GPU lease lazily. No Colab VM is provisioned during lyrics search, YouTube downloads, timing,
    or audio QA — the GPU boots automatically on the first `remove_vocals` or 1K→2K `save_song`
    upscale job, stays warm across active jobs, and automatically shuts down after **5 minutes**
    idle between waves (while keeping the batch lease armed so later waves re-provision seamlessly).
    If Google Colab is not connected or unavailable, Sing-Along Studio automatically runs locally.
  - **ALWAYS call `colab_batch_gpu(action="stop")` as soon as all workers finish** (even if some
    songs failed or the batch was cancelled) so any active Colab GPU runtime is deleted immediately.
- Fan out across **up to 10 concurrent subagents** (one song per worker; for batches larger than 10,
  run in waves of up to 10). Sing-Along Studio automatically manages `yt-dlp` YouTube concurrency
  (`YTDLP_GATE`) and routes `remove_vocals` and 1K→2K `save_song` background upscaling through the
  warm Colab GPU (pipelining 3–4 jobs concurrently, or falling back to the local serialized ONNX
  queue if Colab is disconnected/unavailable).
- Each worker MUST still wait until its own `save_song` succeeds before calling `generate_image` and
  attaching the background, and should space `get_job_status` polls ~10–15 s apart while queued.
- Summarize every saved `song_id`, its `ai_review_status`, `has_background`, and any songs needing
  manual review in Studio.
