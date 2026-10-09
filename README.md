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
   - **🪄 Find lyrics (AI)**: with a title and artist filled in, Gemini searches Google and fills the lyrics box (the price of each request is shown). Needs a Gemini key in `.env`.
   - **🎤 Find a karaoke version**: with a title and artist filled in, the app searches YouTube (YouTube Data API) and picks, by plain rules (no AI, free), the most viewed result that has the song's title and "karaoke" in its name (not a cover, live, piano... rendition, unless you ask for one in the optional request box). The singer's version is found the same way (the artist's own most viewed non-karaoke video). One click downloads it as the song's audio. Needs `YOUTUBE_API_KEY` in `.env`.
   - **🎹 + 🎤 The song's audio, two ways**: give the app a karaoke version and a version with the singer (each a file or a YouTube link), or just a version with the singer: the app then removes the voice itself (**✂️ Remove vocals**, an AI model that runs on your computer; the first use downloads ~330 MB, and it takes a minute or two per song). In that mode only the karaoke version is saved with the song (reopening it shows that it was already made from the singer version; choose the singer version again to re-time the words).
   - **🪄 Automatic word timing (AI)**: the version with the singer is transcribed (ElevenLabs Scribe v2) and the app times every verse, line and word, shifting the times onto the karaoke version (it lines the two recordings up by their music). The exported video then highlights each word as it is sung, starting 0.2 s before the singer. Needs `ELEVENLABS_API_KEY` in `.env`.
   - Micro-adjust timings anytime with `[-0.5s]` and `[+0.5s]` buttons.
   - **Word-level fine tuning**: a verse with word timing has a `⏷ Words` button that opens its words as chips (each with its start time). Click a word, then nudge it by 0.05 s, stamp it at the playback position, or play from it. Keys: arrows pick the neighbouring word, `,` / `.` nudge, `Enter` stamps the word at the playback position and moves on, `Space` plays/pauses. The live preview colors every word as it starts, like the exported video. Moving a verse with `-0.5s`/`+0.5s` moves its words with it.
   - Real-time stage preview lets you verify the visual flow before saving.

3. **🇮🇱 Seamless Hebrew (RTL) & English Support**:
   - Automatic text direction: every verse, slide and video line is laid out right-to-left if it has Hebrew, otherwise left-to-right (no language setting).
   - Full bidirectional text support for PowerPoint and Video subtitles (proper placement of punctuation and parentheses).

4. **📊 1-Click PowerPoint (.pptx) Generator**:
   - 16:9 widescreen layout designed for stage projectors and venue TVs.
   - High-contrast stage theme (midnight slate background, crisp large text, golden accents).
   - Generates intro title slides and slide-per-verse with song progress indicators.
   - **Background theme per song** (chosen in the studio, used by both the deck and the video): a plain background, *Aurora Glow* (soft colored glows in the corners), *Spotlight Stage* (a cone of light on a dark stage), or an *AI-generated picture* made by Gemini from the song's title, artist and lyrics (optionally with your own extra instructions). Each song also has its own background, text and title colors (set in the studio; the glows follow them, and an AI picture is generated for the chosen text color).
   - Embeds the song's audio and, for timed songs, advances the slides by themselves in sync with it (start the slide show and it plays).
   - For songs with word timing, each word fills in letter by letter (PowerPoint animations) from its start to its end as it is sung, like the karaoke video (an option in the export dialog, on by default).

5. **🎬 1-Click Full Movie (.mp4) Generator**:
   - **Performance Movies**: Export the entire setlist into a single, seamless 720p HD MP4 video with intro cards, audio tracks, and synchronized lyrics!
   - **Song Movies**: Export individual karaoke video clips directly from the Song Library, Setlist Builder, or Studio.
   - Highlights the current verse in bold with outline, with upcoming verse preview.

6. **📋 Performance Setlist Builder & 🎤 Live Audio-Synced Stage**:
   - Select songs for an upcoming gig, reorder with `↑` / `↓`.
   - Export the entire show as a PowerPoint presentation or unified MP4 movie.
   - **Live Audio-Synced Stage View**: Runs directly in fullscreen in your browser! Plays the backing tracks automatically, synchronizes verse slides in real time with the music, and auto-transitions between songs in your setlist. Includes full manual override (Spacebar to pause, Arrow keys to jump).

---

## 🚀 Quick Start

### 1. Launch the Application
The backend is a single Rust program (needs the Rust toolchain to build from source). Run the web server:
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
3. Exports (PowerPoint / MP4) open a Save As dialog instead of downloading.
4. The first time you use a YouTube link, the app downloads yt-dlp and a small JavaScript runtime into
   `%APPDATA%\Sing-Along Studioin` (checked against checksums, kept up to date automatically).
   The first time you remove a singer's voice, it also downloads ONNX Runtime and the vocal-removal model (~330 MB) there.
   ONNX Runtime needs the Microsoft Visual C++ runtime, which most Windows PCs already have.
5. If something goes wrong, `%APPDATA%\Sing-Along Studio\logspp.log` may help.

Build it with `build_desktop.bat` (needs the Rust toolchain); it writes `dist\SingAlongStudio.exe`.

---

## 📂 Project Structure

```
Nurit/
├── src/
│   ├── main.rs, desktop.rs   # Entry point; native window (WebView2) around the same server
│   ├── server.rs             # HTTP API and web UI (axum)
│   ├── storage.rs            # Filesystem database & LRC generator
│   ├── pptx.rs               # 16:9 PowerPoint generator (RTL Hebrew enabled)
│   ├── background.rs         # Per-song backgrounds: Aurora Glow, Spotlight Stage, AI picture
│   ├── video.rs, mp4.rs      # Karaoke video: drawing, H.264/AAC encoding, MP4 writing
│   ├── audio.rs              # Decoding, MP3/AAC encoding, durations
│   ├── gemini*.rs            # Gemini REST client, AI lyrics search, backgrounds
│   ├── scribe.rs             # ElevenLabs Scribe v2 transcription (word times)
│   ├── word_timing.rs, auto_timing.rs, sync.rs   # Transcript -> verse/line/word times; lining up two recordings
│   ├── vocals.rs, jobs.rs    # Removing the singer's voice (htdemucs via ONNX Runtime) as a background job
│   ├── youtube.rs            # yt-dlp (+ QuickJS) downloaded on first use
│   └── sample.rs             # Pre-seeded demo songs
├── app/static/               # Clean web UI (HTML, CSS, JS), embedded into the exe
├── assets/pptx/              # Fixed parts of the PowerPoint package
├── data/                     # Songs and performances (created at run time)
├── exports/                  # Generated .pptx decks and .mp4 videos
├── Cargo.toml
├── build_desktop.bat         # Builds dist\SingAlongStudio.exe
├── run.bat / run.sh          # Web server mode
└── README.md
```
