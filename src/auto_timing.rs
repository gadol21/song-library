//! Automatic timing of a song's words: transcribe the version with the singer, line the transcript up with the lyrics,
//! and move the times onto the karaoke version (see `word_timing`, `scribe`, `sync`).

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::{audio, scribe, storage, sync, word_timing};

/// Below this share of stretches agreeing on one shift, the two recordings probably differ in tempo or arrangement
const MIN_SYNC_AGREEMENT: f64 = 0.5;

/// Time every verse, line and word. `karaoke` is None when the karaoke audio was made from the singer recording itself
/// (the same timeline, nothing to line up).
pub async fn time_song(singer: &Path, karaoke: Option<&Path>, verses: &[String]) -> Result<Map<String, Value>, String> {
    scribe::api_key().map_err(|e| e.0)?; // fail early, before any work
    let mut warnings = Vec::new();

    // Where the karaoke recording is relative to the singer recording
    let mut shift = 0.0;
    if let Some(karaoke) = karaoke {
        let (singer, karaoke) = (singer.to_path_buf(), karaoke.to_path_buf());
        let found = tokio::task::spawn_blocking(move || -> Result<Option<sync::Sync>, String> {
            let k = sync::mono_16k(&audio::decode(&karaoke).map_err(|e| format!("קובץ השמע של השיר (גרסת הקריוקי): {}", e))?);
            let s = sync::mono_16k(&audio::decode(&singer).map_err(|e| format!("גרסת הזמר: {}", e))?);
            Ok(sync::find_offset(&k, &s))
        })
        .await
        .map_err(|e| e.to_string())??;
        let found = found.ok_or("לא הצלחתי להתאים את גרסת הזמר לגרסת הקריוקי (אחת ההקלטות קצרה מדי).")?;
        if found.agreement < MIN_SYNC_AGREEMENT {
            warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
        }
        crate::log::info(&format!("auto timing: singer = karaoke {:+.3} s (agreement {:.0} %)", found.offset, found.agreement * 100.0));
        shift = -found.offset;
    }

    let hebrew = storage::detect_language(&verses.join("\n")) == "he";
    let transcript = scribe::transcribe(singer, hebrew.then_some("heb")).await.map_err(|e| e.0)?;
    let timed = word_timing::time_words(verses, &transcript.words, shift)?;

    let mut extra = Map::new();
    extra.insert("usage".into(), json!({"provider": "elevenlabs", "audio_seconds": transcript.audio_seconds, "price_per_hour": scribe::PRICE_PER_HOUR_USD, "cost_usd": scribe::cost_usd(transcript.audio_seconds)}));
    extra.insert("offset_seconds".into(), json!(shift));
    let mut out = word_timing::to_json(timed, extra);
    if let Some(Value::Array(list)) = out.get_mut("warnings") {
        list.splice(0..0, warnings.into_iter().map(Value::from));
    }
    Ok(out)
}
