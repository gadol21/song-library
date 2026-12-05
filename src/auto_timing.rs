//! Automatic timing of a song's words: transcribe the version with the singer, line the transcript up with the lyrics,
//! and move the times onto the karaoke version (see `word_timing`, `scribe`, `sync`).

use std::io::Read;
use std::path::Path;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{audio, scribe, storage, sync, word_timing};

/// Below this share of stretches agreeing on one shift, the two recordings probably differ in tempo or arrangement
const MIN_SYNC_AGREEMENT: f64 = 0.5;

/// A previous full-song transcription that may still match the current singer (and karaoke) recording.
pub struct CachedTranscript {
    /// Stored transcript JSON (same shape returned in `transcript` and saved as `transcript.json`).
    pub value: Value,
    /// Older saved songs have a `transcript.json` without `singer_sha256`. When true (the saved singer file
    /// was not modified after `transcript.json` and was not cut separately), it may be reused.
    pub allow_legacy_match: bool,
}

/// Lowercase hex SHA-256 digest of a byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

/// Lowercase hex SHA-256 digest of a file on disk.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

/// Returns `(transcript, hash_matched)` if `cached` was produced for this exact singer recording and language.
/// `hash_matched` is true when `singer_sha256` matched explicitly (false when matched via `allow_legacy_match`).
fn try_reuse_transcript(
    cached: &CachedTranscript,
    singer_sha256: &str,
    language: Option<&str>,
) -> Option<(scribe::Transcript, bool)> {
    let cached_lang = cached.value.get("language_code").and_then(Value::as_str);
    if cached_lang != language {
        return None;
    }
    let hash_matched = match cached.value.get("singer_sha256").and_then(Value::as_str) {
        Some(stored) if stored == singer_sha256 => true,
        Some(_) => return None,
        None if cached.allow_legacy_match => false,
        None => return None,
    };
    let raw = cached.value.get("response")?;
    let parsed = scribe::parse_response(raw).ok()?;
    Some((parsed, hash_matched))
}

/// Returns `(offset_seconds, sync_agreement)` if `cached` also recorded the alignment for this exact karaoke file.
fn try_reuse_sync(cached: &CachedTranscript, karaoke_sha256: &str) -> Option<(f64, f64)> {
    let stored = cached.value.get("karaoke_sha256").and_then(Value::as_str)?;
    if stored != karaoke_sha256 {
        return None;
    }
    let offset = cached
        .value
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())?;
    let agreement = cached
        .value
        .get("sync_agreement")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())?;
    Some((offset, agreement))
}

/// Time every verse, line and word. `karaoke` is None when the karaoke audio was made from the singer recording itself
/// (the same timeline, nothing to line up). With `window` (from, to; on the karaoke timeline) only that piece of the
/// singer recording is transcribed, which is how a single verse is timed again: `verses` then holds just that verse.
/// When `window` is None and `cached` matches the singer recording and language, transcription is skipped and only
/// lyrics matching (plus audio alignment if the karaoke recording changed) runs.
pub async fn time_song(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
) -> Result<Map<String, Value>, String> {
    let hebrew = storage::detect_language(&verses.join("\n")) == "he";
    let language = hebrew.then_some("heb");

    let singer_sha256 = if window.is_none() {
        let path = singer.to_path_buf();
        Some(
            tokio::task::spawn_blocking(move || sha256_file(&path))
                .await
                .map_err(|e| e.to_string())??,
        )
    } else {
        None
    };

    let reused = match (&singer_sha256, cached) {
        (Some(hash), Some(c)) => try_reuse_transcript(c, hash, language),
        _ => None,
    };

    if reused.is_none() {
        scribe::api_key().map_err(|e| e.0)?; // fail early, before any work
    }

    let karaoke_sha256 = match (window, karaoke) {
        (None, Some(k)) => {
            let path = k.to_path_buf();
            Some(
                tokio::task::spawn_blocking(move || sha256_file(&path))
                    .await
                    .map_err(|e| e.to_string())??,
            )
        }
        _ => None,
    };

    let mut warnings = Vec::new();

    // Where the karaoke recording is relative to the singer recording
    let mut shift = 0.0;
    let mut sync_agreement: Option<f64> = None;
    if let Some(karaoke) = karaoke {
        let cached_sync = match (&reused, cached, &karaoke_sha256) {
            (Some((_, true)), Some(c), Some(k_hash)) => try_reuse_sync(c, k_hash),
            _ => None,
        };
        if let Some((cached_shift, agreement)) = cached_sync {
            if agreement < MIN_SYNC_AGREEMENT {
                warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
            }
            crate::log::info(&format!(
                "auto timing: reusing cached sync offset {:+.3} s (agreement {:.0} %)",
                cached_shift,
                agreement * 100.0
            ));
            shift = cached_shift;
            sync_agreement = Some(agreement);
        } else {
            let (singer, karaoke) = (singer.to_path_buf(), karaoke.to_path_buf());
            let found =
                tokio::task::spawn_blocking(move || -> Result<Option<sync::Sync>, String> {
                    let k = sync::mono_16k(
                        &audio::decode(&karaoke)
                            .map_err(|e| format!("קובץ השמע של השיר (גרסת הקריוקי): {}", e))?,
                    );
                    let s = sync::mono_16k(
                        &audio::decode(&singer).map_err(|e| format!("גרסת הזמר: {}", e))?,
                    );
                    Ok(sync::find_offset(&k, &s))
                })
                .await
                .map_err(|e| e.to_string())??;
            let found = found
                .ok_or("לא הצלחתי להתאים את גרסת הזמר לגרסת הקריוקי (אחת ההקלטות קצרה מדי).")?;
            if found.agreement < MIN_SYNC_AGREEMENT {
                warnings.push("גרסת הזמר וגרסת הקריוקי לא מתאימות היטב זו לזו (קצב או מבנה שונים), ולכן התזמון עלול להיות לא מדויק".to_string());
            }
            crate::log::info(&format!(
                "auto timing: singer = karaoke {:+.3} s (agreement {:.0} %)",
                found.offset,
                found.agreement * 100.0
            ));
            shift = -found.offset;
            sync_agreement = Some(found.agreement);
        }
    }

    let reused_transcript = reused.is_some();
    let keyterms = if reused_transcript {
        Vec::new()
    } else {
        scribe::extract_keyterms(verses)
    };
    let transcript = match (reused, window) {
        (Some((t, _)), None) => {
            crate::log::info("auto timing: reusing cached transcript (singer unchanged)");
            t
        }
        (_, None) => scribe::transcribe(singer, language, &keyterms)
            .await
            .map_err(|e| e.0)?,
        (_, Some((from, to))) => {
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
            let mut t = scribe::transcribe(&clip_path, language, &keyterms)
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
    if reused_transcript {
        extra.insert("reused_transcript".into(), json!(true));
    } else {
        extra.insert(
            "usage".into(),
            json!({
                "provider": "elevenlabs",
                "audio_seconds": transcript.audio_seconds,
                "price_per_hour": scribe::price_per_hour(keyterms.len()),
                "cost_usd": scribe::cost_usd_with_keyterms(transcript.audio_seconds, keyterms.len())
            }),
        );
    }
    extra.insert("offset_seconds".into(), json!(shift));
    // The untouched response, for the studio to save with the song (a single verse's clip is only a piece of the song)
    if window.is_none() {
        extra.insert(
            "transcript".into(),
            json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": language,
                "singer_sha256": singer_sha256,
                "karaoke_sha256": karaoke_sha256,
                "sync_agreement": sync_agreement,
                "offset_seconds": shift,
                "response": transcript.raw
            }),
        );
    }
    let mut out = word_timing::to_json(timed, extra);
    if let Some(Value::Array(list)) = out.get_mut("warnings") {
        list.splice(0..0, warnings.into_iter().map(Value::from));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_raw() -> Value {
        json!({
            "language_code": "eng",
            "audio_duration_secs": 12.0,
            "words": [
                {"text": "Hello", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "world", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "again", "start": 2.1, "end": 2.6, "type": "word"}
            ]
        })
    }

    #[test]
    fn reuse_matches_same_hash_and_language() {
        let hash = sha256_bytes(b"singer-bytes");
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "singer_sha256": hash,
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: false,
        };
        let (t, matched) = try_reuse_transcript(&cached, &hash, None).unwrap();
        assert!(matched);
        assert_eq!(t.words.len(), 3);
        // Different singer bytes -> miss
        assert!(try_reuse_transcript(&cached, &sha256_bytes(b"other"), None).is_none());
        // Different language (e.g. switched to Hebrew) -> miss
        assert!(try_reuse_transcript(&cached, &hash, Some("heb")).is_none());
    }

    #[test]
    fn legacy_transcript_only_reused_when_allowed() {
        let cached_allowed = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": "heb",
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: true,
        };
        let (_, matched) = try_reuse_transcript(&cached_allowed, "any-hash", Some("heb")).unwrap();
        assert!(!matched); // legacy match, not explicit hash match

        let cached_disallowed = CachedTranscript {
            value: cached_allowed.value.clone(),
            allow_legacy_match: false,
        };
        assert!(try_reuse_transcript(&cached_disallowed, "any-hash", Some("heb")).is_none());
    }

    #[test]
    fn reuse_sync_requires_matching_karaoke_hash() {
        let k_hash = sha256_bytes(b"karaoke-bytes");
        let cached = CachedTranscript {
            value: json!({
                "karaoke_sha256": k_hash,
                "offset_seconds": -0.45,
                "sync_agreement": 0.91
            }),
            allow_legacy_match: false,
        };
        assert_eq!(try_reuse_sync(&cached, &k_hash), Some((-0.45, 0.91)));
        assert_eq!(
            try_reuse_sync(&cached, &sha256_bytes(b"different-karaoke")),
            None
        );
    }

    #[tokio::test]
    async fn time_song_reuses_transcript_without_api_call_or_audio_decode() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        let karaoke = dir.path().join("karaoke.mp3");
        // Not valid audio bytes: proves neither audio decode nor Scribe runs when both hashes match
        std::fs::write(&singer, b"fake-singer-audio").unwrap();
        std::fs::write(&karaoke, b"fake-karaoke-audio").unwrap();

        let s_hash = sha256_file(&singer).unwrap();
        let k_hash = sha256_file(&karaoke).unwrap();
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "singer_sha256": s_hash,
                "karaoke_sha256": k_hash,
                "sync_agreement": 0.95,
                "offset_seconds": 0.5,
                "response": sample_raw()
            }),
            allow_legacy_match: false,
        };

        let out = time_song(
            &singer,
            Some(&karaoke),
            &["Hello world again".to_string()],
            None,
            Some(&cached),
        )
        .await
        .unwrap();

        assert_eq!(out.get("reused_transcript"), Some(&json!(true)));
        assert!(out.get("usage").is_none());
        assert_eq!(out.get("offset_seconds"), Some(&json!(0.5)));
        let timings = out.get("timings").unwrap().as_array().unwrap();
        assert_eq!(timings.len(), 1);
        // First word "Hello" at 1.0 + 0.5 offset - 0.2 lead = 1.3
        assert_eq!(timings[0].get("start_time"), Some(&json!(1.3)));
        let returned_transcript = out.get("transcript").unwrap();
        assert_eq!(
            returned_transcript.get("singer_sha256"),
            Some(&json!(s_hash))
        );
        assert_eq!(
            returned_transcript.get("karaoke_sha256"),
            Some(&json!(k_hash))
        );
    }

    #[tokio::test]
    async fn time_song_rematches_edited_lyrics_and_upgrades_legacy_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"same-singer-audio").unwrap();
        let s_hash = sha256_file(&singer).unwrap();

        // Legacy transcript (no singer_sha256) saved from an earlier version
        let cached = CachedTranscript {
            value: json!({
                "provider": "elevenlabs",
                "model_id": "scribe_v2",
                "language_code": null,
                "offset_seconds": 0.0,
                "response": sample_raw()
            }),
            allow_legacy_match: true,
        };

        // User split the lyrics into two verses
        let out = time_song(
            &singer,
            None,
            &["Hello world".to_string(), "again".to_string()],
            None,
            Some(&cached),
        )
        .await
        .unwrap();

        assert_eq!(out.get("reused_transcript"), Some(&json!(true)));
        assert!(out.get("usage").is_none());
        let timings = out.get("timings").unwrap().as_array().unwrap();
        assert_eq!(timings.len(), 2);
        // Verse 1: "Hello" at 1.0 - 0.2 = 0.8; Verse 2: "again" at 2.1 - 0.2 = 1.9
        assert_eq!(timings[0].get("start_time"), Some(&json!(0.8)));
        assert_eq!(timings[1].get("start_time"), Some(&json!(1.9)));
        // Returned transcript is upgraded with singer_sha256 for future exact matching
        assert_eq!(
            out.get("transcript").and_then(|t| t.get("singer_sha256")),
            Some(&json!(s_hash))
        );
    }
}
