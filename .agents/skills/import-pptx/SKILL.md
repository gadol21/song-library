---
name: import-pptx
description: >-
  Harvest songs, embedded karaoke audio, and hidot (audience riddles with optional images) from a
  legacy PowerPoint (.pptx) presentation and import them into the running Sing-Along Studio app via
  its local MCP server (`singalong-studio` at http://127.0.0.1:8765/mcp). Use whenever the user
  provides a .pptx presentation to harvest/port into Sing-Along Studio.
---

# Import Legacy PowerPoint (.pptx) into Sing-Along Studio

This skill guides harvesting songs, embedded karaoke tracks, and **hidot** (audience riddles) from
hand-crafted PowerPoint decks created before Sing-Along Studio existed, driving the running local
Sing-Along Studio app through the `singalong-studio` MCP server (default `http://127.0.0.1:8765/mcp`,
active in both desktop and `--server` modes).

## Prerequisites

- Sing-Along Studio must be running (desktop app or `--server`). Verify connectivity by calling
  `list_songs` on the `singalong-studio` MCP server.
- If the MCP server is unreachable, ask the user to open Sing-Along Studio (or check
  `SINGALONG_MCP_PORT` in `.env`).

## Step-by-Step Workflow

### 1. Extract the `.pptx` deterministically

Run the bundled standard-library extractor into a scratch folder (never inside the workspace's
`data/` folder):

```powershell
python .agents/skills/import-pptx/scripts/extract_pptx.py "<path-to-deck.pptx>" "<scratch-dir>/pptx_extract"
```

Read `<scratch-dir>/pptx_extract/manifest.json`. Check `warnings` immediately:
- **External audio links (`TargetMode="External"`)**: The audio file was linked, not embedded.
  Report the original path to the user so they can supply the file or let Sing-Along Studio search
  YouTube instead.
- **Unsupported legacy codecs (`.wma`, `.wmv`)**: Sing-Along Studio's `symphonia` decoder supports
  `.mp3`, `.m4a`, `.wav`, `.ogg`, `.flac`, `.aac`, `.mp4`, `.aiff`. If `ffmpeg` is available locally,
  convert `.wma`/`.wmv` to `.mp3` (`ffmpeg -i input.wma -vn -b:a 192k output.mp3`) before passing
  `karaoke_file_path`; otherwise flag it to the user.
- **Unsupported image formats (`.gif`, `.bmp`, `.webp`)**: Hida images require PNG or JPEG. Convert
  with Pillow (`Image.open(...).convert("RGB").save(..., "PNG")`) if needed before calling `add_hida`.

### 2. Inspect slides and classify content

Analyze `manifest.json` slide by slide.

**Media safety rules for `read_file` (avoid `INVALID_MEDIA` errors):**
- Only call `read_file` on standard raster images (`hida_image_supported: true`, i.e. `.png` / `.jpg` / `.jpeg`) — never on `.svg`, `.emf`, `.wmf`, or `.pptx` directly.
- **Avoid calling `read_file` on extracted `.mp4` videos unless truly needed**, and NEVER pass `VideoOptions` with `ContentLayers: ["frames"]` unless `has_video_track: true` in `manifest.json` (PowerPoint often wraps audio-only tracks inside `.mp4`; `extract_pptx.py` reclassifies those to `.m4a` in `audio[]`). To tell what a video slide shows, inspect the slide's text and its poster image in `images[]` first — PowerPoint embeds a poster PNG right alongside every video.

1. **Identify every song** (title + artist; infer artist from lyrics/Hebrew music knowledge if the
   slide omits it, and mark inferred artists clearly in the confirmation table):
   - Group consecutive lyric slides belonging to the same song.
   - Match embedded audio/video tracks to their song by slide placement and file size/duration.
   - Distinguish **karaoke tracks** from short SFX or intro/background music on non-song slides.
2. **Identify every hida (riddle)**:
   - Hidot may span **two consecutive slides** (question slide → answer slide) OR live on a **single
     slide** using click-reveal animations (`"animated": true` in `shapes` / `animated_shape_ids`).
   - Capture `question`, `answer`, `difficulty` (`"easy"` or `"hard"` — default `"easy"` unless the
     deck indicates difficulty), `question_image_path`, `answer_image_path`, and `answer_image_mode`
     (`"reuse"`, `"custom"`, or `"none"`).
   - Link each hida to its song (either a pre-existing song in the library OR a new song being
     imported from this deck).
3. **Note the deck's song order** in case the user also wants a saved Performance (setlist) created.

### 3. Check the existing Sing-Along Studio library

1. Call `list_songs` on `singalong-studio` to fetch the full library.
2. Match each extracted song against the library (accounting for Hebrew spelling variants, nikud,
   punctuation, and title/artist order).
3. For every matched pre-existing song that has hidot in the PowerPoint, call `list_hidot(song_id)`
   so you can see what hidot are already stored and avoid adding duplicates (remember: `add_hida`
   always appends!).

### 4. Confirm the import plan with the user (MANDATORY before mutating or spending ElevenLabs credits)

Present a concise, clear summary table and ask for confirmation before calling `add_hida`,
`save_song`, `time_song`, or `create_performance`:

- **New songs to prepare (via `prepare-song` workflow — zero Gemini API spend)**: title, artist,
  audio mode (`two_versions` starting from the extracted karaoke track — left unlocked so you can
  swap or cut vocals from it if needed — vs. `singer_only`), and any warnings.
- **Pre-existing songs matched**: matched `song_id` + title/artist.
  - If a pre-existing song ALSO has a specific karaoke file in the PPTX, explicitly highlight it and
    ask the user whether to skip creating a song, update the existing song with that karaoke (via
    `get_song_assets` + `time_song` + `save_song`), or create a separate entry with a distinct title.
- **Hidot to add**: target song (existing `song_id` or pending new song), question, answer,
  difficulty, attached image(s), and any skipped duplicates already found in `list_hidot`.
- **Optional setlist**: ask whether to create a saved Performance matching the deck's song order.

### 5. Execute the confirmed plan

1. **Attach hidot for pre-existing songs immediately** using `add_hida` (passing local
   `question_image_path` / `answer_image_path` where applicable).
2. **Prepare new songs using the `prepare-song` skill** (using `fetch_web_page`, `search_youtube`,
   `download_youtube_audio`, `trim_audio`, `time_song`, `choose_timing_source`, `remove_vocals`,
   `generate_image`, and `save_song` — zero Gemini API spend):
   - For 2+ new songs, fan out across up to 10 parallel subagents running `prepare-song` (both
     `yt-dlp` YouTube operations and `htdemucs` vocal removal serialize automatically on the server;
     each worker saves the song first and generates/attaches the slide background as its last step).
   - Whenever a song has an extracted audio/karaoke file from the PowerPoint, start in
     `two_versions` mode with that `karaoke_file_path` (unlocked by default so during audio QA you
     can still swap to a cleaner karaoke track, switch to vocal removal from the YouTube singer, or
     promote the supplied file and strip its vocals with `remove_vocals` if a singer version was
     embedded by mistake).
   - **Lyrics policy**: Fetch fresh, full lyrics from the web by default (`search_web` +
     `fetch_web_page`) because manual slides often skip repeated choruses or contain typos. Only
     fall back to the extracted PPTX slide lyrics for rare/custom songs or if web lyrics search
     fails.
   - **YouTube bot check**: If `download_youtube_audio` returns `[YOUTUBE_BOT_CHECK]`, pause and ask
     the user to sign in to YouTube in Sing-Along Studio, then continue.
   - *(Note: The in-app paid Gemini API tools `prepare_song` / `prepare_batch` / `retry_song` are
     hidden by default. Only use them if the user explicitly opted in with
     `SINGALONG_MCP_GEMINI_TOOLS=1` and asked for the in-app Gemini pipeline.)*
3. **Attach hidot for newly created songs**:
   - Once `save_song` returns each new song's `song_id`, call `add_hida` to attach its pending hidot.
4. **Create Performance (if requested)**:
   - Call `create_performance` with the deck's title, optional date, and ordered `song_ids` (or
     `items` with `hida_id` overrides).

### 6. Final verification & report

- Call `list_hidot` on touched songs (or verify from `add_hida` responses) and summarize:
  - Songs prepared (with `song_id`, `ai_review_status`, and any songs needing user attention in Studio)
  - Hidot imported (grouped by pre-existing vs. newly created songs)
  - Created performance ID (if any)
  - Any skipped items, warnings, or failed songs.
