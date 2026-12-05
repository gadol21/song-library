# 🎤 Sing-Along Studio | אולפן שירה בציבור וקריוקי

A streamlined, non-technical studio designed for sing-along singers, community singing hosts (*Shira BeTzibur*), and choir leaders. Easily manage your song collection, sync lyrics verse-by-verse, and generate stage-ready PowerPoint presentations or MP4 karaoke videos with one click.

---

## ✨ Key Features

1. **📁 Transparent Filesystem "Database"**:
   - Everything is stored in human-readable files under `data/songs/<song-name>/`.
   - Each song has `audio.mp3`, `song.json` (metadata & verse timestamps), and standard `lyrics.lrc`.
   - Easy to back up to Google Drive, Dropbox, or a USB stick with zero database setup.
   - To keep the data somewhere else (e.g. a backed-up folder), copy `.env.example` to `.env` and set `SINGALONG_DATA_DIR` (songs + performances) and `SINGALONG_EXPORTS_DIR` (generated decks/videos). Restart the app after changing it.

2. **🎙️ "Tap-to-Sync" Studio (Verse-by-Verse Timing)**:
   - Paste lyrics and split into verses/stanzas with one click.
   - Hit Play and simply press the **Spacebar** whenever the next verse begins.
   - **🔍 Find lyrics**: with a title and artist filled in, the primary button searches Shironet (first for Hebrew songs) and Genius (first for non-Hebrew songs) directly and extracts the lyrics verbatim (no AI, free, no API key needed). A secondary **with AI** fallback (Gemini + Google Search, needs a Gemini key in `.env`) is also available if the direct search doesn't find the song.
   - **🎤 Find a karaoke version**: with a title and artist filled in, the app searches YouTube (YouTube Data API) and picks, by plain rules (no AI, free), the most viewed result that has the song's title and "karaoke" in its name (not a cover, live, piano... rendition, unless you ask for one in the optional request box). The singer's version is found the same way (the artist's own most viewed non-karaoke video). One click downloads it as the song's audio. Needs `YOUTUBE_API_KEY` in `.env`.
   - **🎹 + 🎤 The song's audio, two ways**: give the app a karaoke version and a version with the singer (each a file or a YouTube link), or just a version with the singer: the app then removes the voice itself (**✂️ Remove vocals**, an AI model that runs on your computer; the first use downloads ~330 MB, and it takes a minute or two per song). In that mode only the karaoke version is saved with the song (reopening it shows that it was already made from the singer version; choose the singer version again to re-time the words).
   - **🪄 Automatic word timing (AI)**: the version with the singer is transcribed (ElevenLabs Scribe v2) and the app times every verse, line and word, shifting the times onto the karaoke version (it lines the two recordings up by their music). The exported video then highlights each word as it is sung, starting 0.2 s before the singer. Needs `ELEVENLABS_API_KEY` in `.env`.
   - Micro-adjust timings anytime with `[-0.5s]` and `[+0.5s]` buttons.
   - **Word-level fine tuning**: a verse with word timing has a `⏷ Words` button that opens its words as chips (each with its start time). Click a word, then nudge it by 0.05 s, stamp it at the playback position, or play from it. Keys: arrows pick the neighbouring word, `,` / `.` nudge, `Enter` stamps the word at the playback position and moves on, `Space` plays/pauses. The live preview colors every word as it starts, like the exported video. Moving a verse with `-0.5s`/`+0.5s` moves its words with it.
   - Real-time stage preview lets you verify the visual flow before saving.

3. **🎞️ Import a ready-made karaoke video, as it is** (library → **ייבוא סרטון קריוקי**):
   - For songs you don't want to build, time and design yourself: add a karaoke video from an **MP4 file**, a **YouTube link** (downloaded up to 1080p) or the **search** (the same karaoke finder as in the studio). The video is stored untouched and shown exactly as it is: no lyrics, timing or background of ours.
   - Such a song sits in the library with a 🎞️ badge and can be added to a performance like any other: the **live stage** plays the video full screen, the **PowerPoint** gets a title slide and a slide with the embedded video (it starts by itself and moves on when it ends), and the **MP4 export** joins it into the movie between the other songs (re-encoded at 1080p, kept in its original frame rate up to 30 fps, black bars if it isn't 16:9).
   - **🔄 Convert (המר)** (on the song's card) is optional and can be done any time: the studio opens with the video's sound as the karaoke version; add a version with the singer and the lyrics, time the words, and save. The original video is deleted only when that save happens.
   - Supported files: MP4 with H.264 video (AAC or MP3 sound), which is what YouTube serves and nearly every karaoke video file is. Other containers or codecs (WebM, MKV, HEVC) are refused with an explanation.
   - **📄 Import a whole list from a CSV file** (library → **ייבוא רשימה מ-CSV**): one row per song with the columns **שיר** and **אמן** (or `song` / `artist`; any order) and optionally a YouTube link column (`youtube`, `link`, **קישור**...). A row without a link is searched on YouTube and the best karaoke result is taken, with no questions asked. Songs already in the library are skipped (so the same file can be uploaded again to continue), and a song whose name another artist's song already has is saved as `Name (Artist)`. The import runs in the background with live progress (song n of N, the current song, counts, an estimate, the latest failures) and can be stopped; the dialog can be closed and reopened. Each YouTube Data API search uses 100 of its 10,000 free daily quota units (about 99 searches a day, about 49 Hebrew songs, which are searched twice): when the quota runs out the search goes on through yt-dlp's own search, which has no quota, so a long list keeps going.
   - **YouTube's "sign in to confirm you're not a bot"**: downloads and searches go through yt-dlp without cookies first; only when YouTube asks for a sign-in the app retries with your YouTube cookies, by itself, from a `cookies.txt` in the settings folder, then from Chrome, Firefox and Edge (`YTDLP_COOKIES_BROWSER` in `.env` picks the browsers), and remembers what worked. **Chrome and Edge on Windows can't be read by yt-dlp** since Chrome 127 (their cookies are encrypted so only the browser itself can open them): be signed in to YouTube in **Firefox** (works with no setup), or export a `cookies.txt` from Chrome with an extension (from a private window) and put it in the settings folder.

4. **🇮🇱 Seamless Hebrew (RTL) & English Support**:
   - Automatic text direction: every verse, slide and video line is laid out right-to-left if it has Hebrew, otherwise left-to-right (no language setting).
   - Full bidirectional text support for PowerPoint and Video subtitles (proper placement of punctuation and parentheses).

5. **📊 1-Click PowerPoint (.pptx) Generator**:
   - 16:9 widescreen layout designed for stage projectors and venue TVs.
   - High-contrast stage theme (midnight slate background, crisp large text, golden accents).
   - Generates intro title slides and slide-per-verse with song progress indicators.
   - **Background theme per song** (chosen in the studio, used by both the deck and the video): a plain background, *Aurora Glow* (soft colored glows in the corners), *Spotlight Stage* (a cone of light on a dark stage), or an *AI-generated picture* made by Gemini from the song's title, artist and lyrics (optionally with your own extra instructions). Each song also has its own background, text and title colors (set in the studio; the glows follow them, and an AI picture is generated for the chosen text color).
   - Embeds the song's audio and, for timed songs, advances the slides by themselves in sync with it (start the slide show and it plays).
   - For songs with word timing, each word fills in letter by letter (PowerPoint animations) from its start to its end as it is sung, like the karaoke video (an option in the export dialog, on by default).

6. **🎬 1-Click Full Movie (.mp4) Generator**:
   - **Performance Movies**: Export the entire setlist into a single, seamless 720p HD MP4 video with intro cards, audio tracks, and synchronized lyrics!
   - **Song Movies**: Export individual karaoke video clips directly from the Song Library, Setlist Builder, or Studio.
   - Highlights the current verse in bold with outline, with upcoming verse preview.

7. **📋 Performance Setlist Builder & 🎤 Live Audio-Synced Stage**:
   - Select songs for an upcoming gig, reorder with `↑` / `↓`.
   - Export the entire show as a PowerPoint presentation or unified MP4 movie.
   - **Live Audio-Synced Stage View**: Runs directly in fullscreen in your browser! Plays the backing tracks automatically, synchronizes verse slides in real time with the music, and auto-transitions between songs in your setlist. Includes full manual override (Spacebar to pause, Arrow keys to jump).

---

## 🚀 Quick Start

### 1. Launch the Application
The backend is a single Rust program. Building from source needs the Rust toolchain and [Node.js](https://nodejs.org) 22 or later (the web UI is TypeScript; `cargo build` compiles it, fetching the compiler from npm the first time). Run the web server:
```bash
./run.sh          # or run.bat on Windows; same as: cargo run --release -- --server --port 8000
```

### 2. Open in your Browser
Navigate to:
```
http://localhost:8000
```

The app comes pre-loaded with sample Hebrew and English songs ("עוד לא תמו כל פלאייך" and "Stand By Me") so you can immediately test PowerPoint exports, video rendering, and live stage mode!

---

## 🖥️ Desktop App (Windows, portable)

The same app also runs in its own window, as **one portable file** (no installer, no Python, no FFmpeg):

1. Double-click `SingAlongStudio.exe`. Windows SmartScreen warns about an unknown app on the first run (the exe is
   unsigned): choose **More info → Run anyway**. It needs the Edge WebView2 Runtime, which ships with Windows 11.
2. Settings live in `%APPDATA%\Sing-Along Studio\.env` (paste that into Explorer's address bar). Put your Gemini key there
   for the AI features, and optionally point `SINGALONG_DATA_DIR` / `SINGALONG_EXPORTS_DIR` at other folders
   (e.g. on a backed-up drive). Restart the app after editing. The defaults are `data` and `exports` inside that same folder.
3. Exports (PowerPoint / MP4) open a Save As dialog instead of downloading. The copy the app keeps in its exports folder
   is deleted the next time the app starts.
4. The first time you use a YouTube link, the app downloads yt-dlp and a small JavaScript runtime into
   `%APPDATA%\Sing-Along Studioin` (checked against checksums, kept up to date automatically).
   The first time you remove a singer's voice, it also downloads ONNX Runtime and the vocal-removal model (~330 MB) there.
   ONNX Runtime needs the Microsoft Visual C++ runtime, which most Windows PCs already have.
5. If something goes wrong, `%APPDATA%\Sing-Along Studio\logspp.log` may help.

Build it with `build_desktop.bat` (needs the Rust toolchain and Node.js); it writes `dist\SingAlongStudio.exe`.

---

## 📂 Project Structure

```
Nurit/
├── src/
│   ├── main.rs, desktop.rs   # Entry point; native window (WebView2) around the same server
│   ├── server.rs             # HTTP API and web UI (axum)
│   ├── storage.rs, song.rs   # Filesystem database & LRC generator; the Song type (Verse, Line, Word, Bpm)
│   ├── pptx.rs               # 16:9 PowerPoint generator (RTL Hebrew enabled)
│   ├── background.rs         # Per-song backgrounds: Aurora Glow, Spotlight Stage, AI picture
│   ├── video.rs, mp4.rs      # Karaoke video: drawing, H.264/AAC encoding, MP4 writing
│   ├── csv_import.rs         # Reading the CSV list of songs to import
│   ├── h264.rs               # Imported karaoke videos: H.264 decoding, fitting onto the 1080p canvas
│   ├── audio.rs              # Decoding, MP3/AAC encoding, durations
│   ├── gemini*.rs            # Gemini REST client, AI lyrics fallback, backgrounds
│   ├── lyrics_search.rs      # Primary non-AI lyrics search (Shironet & Genius exact extraction)
│   ├── scribe.rs             # ElevenLabs Scribe v2 transcription (word times)
│   ├── word_timing.rs, auto_timing.rs, sync.rs   # Transcript -> verse/line/word times; lining up two recordings
│   ├── vocals.rs, jobs.rs    # Removing the singer's voice (htdemucs via ONNX Runtime) as a background job
│   ├── youtube.rs            # yt-dlp (+ QuickJS) downloaded on first use
│   └── sample.rs             # Pre-seeded demo songs
├── app/static/               # The web UI's page and styles, embedded into the exe
├── app/ts/                   # The web UI's TypeScript; build.rs compiles it, and the exe embeds the result
├── assets/pptx/              # Fixed parts of the PowerPoint package
├── data/                     # Songs and performances (created at run time)
├── exports/                  # Generated .pptx decks and .mp4 videos (deleted at the next start)
├── Cargo.toml
├── build_desktop.bat         # Builds dist\SingAlongStudio.exe
├── run.bat / run.sh          # Web server mode
└── README.md
```
