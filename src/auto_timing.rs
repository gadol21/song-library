//! Automatic timing of a song's words: transcribe the version with the singer, line the transcript up with the lyrics,
//! and move the times onto the karaoke version (see `word_timing`, `scribe`, `sync`).

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::{audio, scribe, storage, sync, word_timing};

/// Below this share of stretches agreeing on one shift, the two recordings probably differ in tempo or arrangement
const MIN_SYNC_AGREEMENT: f64 = 0.5;

/// Time every verse, line and word. `karaoke` is None when the karaoke audio was made from the singer recording itself
/// (the same timeline, nothing to line up). With `window` (from, to; on the karaoke timeline) only that piece of the
/// singer recording is transcribed, which is how a single verse is timed again: `verses` then holds just that verse.
pub async fn time_song(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
) -> Result<Map<String, Value>, String> {
    scribe::api_key().map_err(|e| e.0)?; // fail early, before any work
    let mut warnings = Vec::new();

    // Where the karaoke recording is relative to the singer recording
    let mut shift = 0.0;
    if let Some(karaoke) = karaoke {
        let (singer, karaoke) = (singer.to_path_buf(), karaoke.to_path_buf());
        let found = tokio::task::spawn_blocking(move || -> Result<Option<sync::Sync>, String> {
            let k = sync::mono_16k(
                &audio::decode(&karaoke)
                    .map_err(|e| format!("קובץ השמע של השיר (גרסת הקריוקי): {}", e))?,
            );
            let s =
                sync::mono_16k(&audio::decode(&singer).map_err(|e| format!("גרסת הזמר: {}", e))?);
            Ok(sync::find_offset(&k, &s))
        })
        .await
        .map_err(|e| e.to_string())??;
        let found =
            found.ok_or("לא הצלחתי להתאים את גרסת הזמר לגרסת הקריוקי (אחת ההקלטות קצרה מדי).")?;
        if found.agreement < MIN_SYNC_AGREEMENT {
            warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
        }
        crate::log::info(&format!(
            "auto timing: singer = karaoke {:+.3} s (agreement {:.0} %)",
            found.offset,
            found.agreement * 100.0
        ));
        shift = -found.offset;
    }

    let hebrew = storage::detect_language(&verses.join("\n")) == "he";
    let language = hebrew.then_some("heb");
    let transcript = match window {
        None => scribe::transcribe(singer, language)
            .await
            .map_err(|e| e.0)?,
        Some((from, to)) => {
            // The same moment is `shift` seconds later in the karaoke recording than in the singer recording
            let (from, to) = (from - shift, to - shift);
            let path = singer.to_path_buf();
            let (clip_from, clip) =
                tokio::task::spawn_blocking(move || -> Result<(f64, Vec<u8>), String> {
                    let x = sync::mono_16k(
                        &audio::decode(&path).map_err(|e| format!("גרסת הזמר: {}", e))?,
                    );
                    let from = from.max(0.0);
                    Ok((from, sync::wav_clip(&x, from, to)))
                })
                .await
                .map_err(|e| e.to_string())??;
            let dir = tempfile::Builder::new()
                .prefix("singalong-clip-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let clip_path = dir.path().join("verse.wav");
            std::fs::write(&clip_path, clip).map_err(|e| e.to_string())?;
            let mut t = scribe::transcribe(&clip_path, language)
                .await
                .map_err(|e| e.0)?;
            for w in t.words.iter_mut() {
                w.start += clip_from;
                w.end += clip_from;
            }
            t
        }
    };
    let timed = word_timing::time_words(verses, &transcript.words, shift, window.is_none())?;

    let mut extra = Map::new();
    extra.insert("usage".into(), json!({"provider": "elevenlabs", "audio_seconds": transcript.audio_seconds, "price_per_hour": scribe::PRICE_PER_HOUR_USD, "cost_usd": scribe::cost_usd(transcript.audio_seconds)}));
    extra.insert("offset_seconds".into(), json!(shift));
    // The untouched response, for the studio to save with the song (a single verse's clip is only a piece of the song)
    if window.is_none() {
        extra.insert("transcript".into(), json!({"provider": "elevenlabs", "model_id": "scribe_v2", "language_code": language, "offset_seconds": shift, "response": transcript.raw}));
    }
    let mut out = word_timing::to_json(timed, extra);
    if let Some(Value::Array(list)) = out.get_mut("warnings") {
        list.splice(0..0, warnings.into_iter().map(Value::from));
    }
    Ok(out)
}
