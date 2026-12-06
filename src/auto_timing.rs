//! Automatic timing of a song's words: transcribe the version with the singer, line the transcript up with the lyrics,
//! and move the times onto the karaoke version (see `word_timing`, `scribe`, `sync`).

use std::io::Read;
use std::path::Path;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{audio, gemini, gemini_lyrics_audit, scribe, storage, sync, word_timing};

/// Optional song metadata passed to the Gemini lyrics audit for context.
#[derive(Debug, Default, Clone, Copy)]
pub struct SongMeta<'a> {
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
}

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

/// Returns the cached forced alignment if `cached` holds one produced for this exact singer and alignment text.
fn try_reuse_forced_alignment(
    cached: &CachedTranscript,
    singer_sha256: &str,
    lyrics_sha256: &str,
) -> Option<scribe::ForcedAlignment> {
    let stored_singer = cached.value.get("singer_sha256").and_then(Value::as_str)?;
    let stored_lyrics = cached
        .value
        .get("forced_alignment_lyrics_sha256")
        .and_then(Value::as_str)?;
    if stored_singer != singer_sha256 || stored_lyrics != lyrics_sha256 {
        return None;
    }
    let raw = cached.value.get("forced_alignment")?;
    scribe::parse_forced_alignment(raw).ok()
}

/// Returns a cached Gemini lyrics audit if `cached` holds one produced for this exact singer and alignment text.
fn try_reuse_lyrics_audit(
    cached: &CachedTranscript,
    singer_sha256: &str,
    lyrics_sha256: &str,
) -> Option<gemini_lyrics_audit::LyricsAudit> {
    let stored_singer = cached.value.get("singer_sha256").and_then(Value::as_str)?;
    let stored_lyrics = cached
        .value
        .get("lyrics_audit_lyrics_sha256")
        .and_then(Value::as_str)?;
    if stored_singer != singer_sha256 || stored_lyrics != lyrics_sha256 {
        return None;
    }
    let raw = cached.value.get("lyrics_audit")?;
    serde_json::from_value(raw.clone()).ok()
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
/// When transcribing fresh, ElevenLabs Forced Alignment runs in parallel alongside Scribe v2 and its timings are used
/// only when the vast majority of words are properly timed and agree with Scribe's matched anchors.
pub async fn time_song(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
) -> Result<Map<String, Value>, String> {
    time_song_with_meta(singer, karaoke, verses, window, cached, SongMeta::default()).await
}

/// Same as `time_song`, with optional song title/artist context for the Gemini lyrics audit when Forced Alignment
/// detects a mismatch between the lyrics and the singer recording.
pub async fn time_song_with_meta(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
) -> Result<Map<String, Value>, String> {
    time_song_at(singer, karaoke, verses, window, cached, meta, None, None).await
}

#[allow(clippy::too_many_arguments)]
async fn time_song_at(
    singer: &Path,
    karaoke: Option<&Path>,
    verses: &[String],
    window: Option<(f64, f64)>,
    cached: Option<&CachedTranscript>,
    meta: SongMeta<'_>,
    endpoint: Option<(&str, &str)>,
    gemini_endpoint: Option<(&str, &str)>,
) -> Result<Map<String, Value>, String> {
    let hebrew = storage::detect_language(&verses.join("\n")) == "he";
    let language = hebrew.then_some("heb");
    let align_text = scribe::alignment_text(verses);
    let lyrics_sha256 = sha256_bytes(align_text.as_bytes());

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
    let reused_forced = match (&singer_sha256, cached) {
        (Some(hash), Some(c)) if reused.is_some() => {
            try_reuse_forced_alignment(c, hash, &lyrics_sha256)
        }
        _ => None,
    };

    let api_creds: Option<(String, String)> = if reused.is_none() {
        let (url, key) = match endpoint {
            Some((u, k)) => (u.to_string(), k.to_string()),
            None => (scribe::base_url(), scribe::api_key().map_err(|e| e.0)?),
        };
        Some((url, key))
    } else {
        None
    };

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
    let had_cached_forced = cached.is_some_and(|c| c.value.get("forced_alignment").is_some());
    let keyterms = if reused_transcript {
        Vec::new()
    } else {
        scribe::extract_keyterms(verses)
    };
    let mut fresh_forced_alignment = false;
    let (transcript, forced_alignment) = match (reused, window) {
        (Some((t, _)), None) => {
            crate::log::info("auto timing: reusing cached transcript (singer unchanged)");
            // If lyrics changed since the cached Forced Alignment (e.g. user approved corrected lyrics),
            // re-run Forced Alignment on the updated lyrics without paying to re-transcribe via Scribe.
            let forced = if let Some(fa) = reused_forced {
                Some(fa)
            } else if had_cached_forced || endpoint.is_some() {
                let fa_creds = match endpoint {
                    Some((u, k)) => Some((u.to_string(), k.to_string())),
                    None => scribe::api_key()
                        .ok()
                        .map(|k| (scribe::base_url(), k)),
                };
                match fa_creds {
                    Some((base_url, key)) => {
                        match scribe::force_align_at(&base_url, &key, singer, &align_text).await {
                            Ok(fa) => {
                                fresh_forced_alignment = true;
                                Some(fa)
                            }
                            Err(e) => {
                                crate::log::info(&format!(
                                    "auto timing: forced alignment unavailable on updated lyrics, keeping Scribe ({})",
                                    e.0
                                ));
                                None
                            }
                        }
                    }
                    None => None,
                }
            } else {
                None
            };
            (t, forced)
        }
        (_, None) => {
            let (base_url, key) = api_creds.as_ref().expect("api credentials checked");
            let (scribe_res, forced_res) = tokio::join!(
                scribe::transcribe_at(base_url, key, singer, language, &keyterms),
                scribe::force_align_at(base_url, key, singer, &align_text),
            );
            let transcript = scribe_res.map_err(|e| e.0)?;
            let forced = match forced_res {
                Ok(fa) => {
                    fresh_forced_alignment = true;
                    Some(fa)
                }
                Err(e) => {
                    crate::log::info(&format!(
                        "auto timing: forced alignment unavailable, keeping Scribe ({})",
                        e.0
                    ));
                    None
                }
            };
            (transcript, forced)
        }
        (_, Some((from, to))) => {
            let (base_url, key) = api_creds.as_ref().expect("api credentials checked");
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
            let (scribe_res, forced_res) = tokio::join!(
                scribe::transcribe_at(base_url, key, &clip_path, language, &keyterms),
                scribe::force_align_at(base_url, key, &clip_path, &align_text),
            );
            let mut t = scribe_res.map_err(|e| e.0)?;
            for w in t.words.iter_mut() {
                w.start += clip_from;
                w.end += clip_from;
            }
            let forced = match forced_res {
                Ok(mut fa) => {
                    for w in fa.words.iter_mut() {
                        w.start += clip_from;
                        w.end += clip_from;
                    }
                    Some(fa)
                }
                Err(e) => {
                    crate::log::info(&format!(
                        "auto timing: forced alignment unavailable for verse clip, keeping Scribe ({})",
                        e.0
                    ));
                    None
                }
            };
            (t, forced)
        }
    };

    let scribe_timed = word_timing::time_words(verses, &transcript.words, shift, window.is_none())?;
    let fa_candidate = forced_alignment.as_ref().and_then(|fa| {
        let fa_words = fa.to_words();
        let fa_timed = word_timing::time_words(verses, &fa_words, shift, false).ok()?;
        let check = if scribe_timed.suggested_repeats.is_empty() {
            let c = word_timing::evaluate_forced_alignment(verses, &fa_words, &transcript.words);
            crate::log::info(&format!(
                "auto timing: forced alignment check accepted={} reason={} properly_timed={}/{} anchors={}/{} loss={:.3}",
                c.accepted,
                c.reason,
                c.properly_timed,
                c.total_words,
                c.agreeing_anchors,
                c.shared_anchors,
                fa.loss,
            ));
            c.accepted
        } else {
            crate::log::info(
                "auto timing: Scribe detected omitted repeats in lyrics, keeping Scribe result",
            );
            false
        };
        Some((fa_timed, check))
    });

    let timing_versions = match (&fa_candidate, window) {
        (Some((fa_timed, _)), None) => Some(json!({
            "forced_alignment": {
                "verses": fa_timed.verses,
                "timings": fa_timed.timings,
                "lines": fa_timed.lines,
            },
            "scribe": {
                "verses": scribe_timed.verses,
                "timings": scribe_timed.timings,
                "lines": scribe_timed.lines,
            },
        })),
        _ => None,
    };

    let (timing_source, timed) = match fa_candidate {
        Some((fa_timed, true)) => ("forced_alignment", fa_timed),
        _ => ("scribe", scribe_timed),
    };

    // Layer 1 (Scribe-free): inspect Forced Alignment's own acoustic health. When it flags a mismatch on a whole-song
    // run, automatically invoke Layer 2 (Gemini audio audit) — cached by (singer_sha256, lyrics_sha256) so repeated
    // runs never re-bill.
    let fa_health = match (forced_alignment.as_ref(), window) {
        (Some(fa), None) => {
            let h = word_timing::diagnose_forced_alignment(verses, fa);
            crate::log::info(&format!(
                "auto timing: forced alignment health mismatch={} overall_loss={:.3} properly_timed={}/{} flagged_verses={:?}",
                h.mismatch_detected,
                h.overall_loss,
                h.properly_timed,
                h.total_words,
                h.flagged_verses,
            ));
            Some(h)
        }
        _ => None,
    };

    let mut lyrics_audit: Option<gemini_lyrics_audit::LyricsAudit> = None;
    let mut audit_cost: Option<Map<String, Value>> = None;
    if let Some(health) = fa_health.as_ref().filter(|h| h.mismatch_detected) {
        let cached_audit = match (&singer_sha256, cached) {
            (Some(hash), Some(c)) => try_reuse_lyrics_audit(c, hash, &lyrics_sha256),
            _ => None,
        };
        if let Some(a) = cached_audit {
            crate::log::info("auto timing: reusing cached Gemini lyrics audit");
            lyrics_audit = Some(a);
        } else {
            let gemini_client = match gemini_endpoint {
                Some((u, k)) => Some(gemini::Client::new_at(u.to_string(), k.to_string())),
                // Never accidentally hit live Gemini from ElevenLabs-only mock unit tests
                None if endpoint.is_some() => None,
                None => gemini::api_key().ok().map(gemini::Client::new),
            };
            if let Some(client) = gemini_client {
                match gemini_lyrics_audit::audit_lyrics_with_client(
                    &client,
                    singer,
                    meta.title,
                    meta.artist,
                    verses,
                    &health.flagged_verses,
                )
                .await
                {
                    Ok(outcome) => {
                        crate::log::info(&format!(
                            "auto timing: Gemini lyrics audit match={} changes={}",
                            outcome.audit.overall_match,
                            outcome.audit.changes.len(),
                        ));
                        lyrics_audit = Some(outcome.audit);
                        audit_cost = Some(outcome.cost);
                    }
                    Err(e) => {
                        crate::log::info(&format!(
                            "auto timing: Gemini lyrics audit unavailable ({})",
                            e.0
                        ));
                    }
                }
            }
        }
    }

    let mut extra = Map::new();
    extra.insert("timing_source".into(), json!(timing_source));
    if let Some(versions) = timing_versions {
        extra.insert("timing_versions".into(), versions);
    }
    if let Some(health) = fa_health.as_ref() {
        extra.insert("fa_health".into(), health.to_json());
    }
    if let Some(audit) = lyrics_audit.as_ref() {
        extra.insert("lyrics_audit".into(), json!(audit));
    }
    if let Some(cost) = audit_cost {
        extra.insert("audit_cost".into(), Value::Object(cost));
    }
    if reused_transcript {
        extra.insert("reused_transcript".into(), json!(true));
        if fresh_forced_alignment {
            let fa_cost = scribe::forced_alignment_cost_usd(transcript.audio_seconds);
            extra.insert(
                "usage".into(),
                json!({
                    "provider": "elevenlabs",
                    "audio_seconds": transcript.audio_seconds,
                    "price_per_hour": 0.0,
                    "cost_usd": fa_cost,
                    "forced_alignment_price_per_hour": scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD,
                    "forced_alignment_cost_usd": fa_cost,
                }),
            );
        }
    } else {
        let scribe_cost = scribe::cost_usd_with_keyterms(transcript.audio_seconds, keyterms.len());
        let mut usage = json!({
            "provider": "elevenlabs",
            "audio_seconds": transcript.audio_seconds,
            "price_per_hour": scribe::price_per_hour(keyterms.len()),
            "cost_usd": scribe_cost
        });
        if forced_alignment.is_some() {
            let fa_cost = scribe::forced_alignment_cost_usd(transcript.audio_seconds);
            if let Some(obj) = usage.as_object_mut() {
                obj.insert(
                    "forced_alignment_price_per_hour".into(),
                    json!(scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD),
                );
                obj.insert("forced_alignment_cost_usd".into(), json!(fa_cost));
                obj.insert("cost_usd".into(), json!(scribe_cost + fa_cost));
            }
        }
        extra.insert("usage".into(), usage);
    }
    extra.insert("offset_seconds".into(), json!(shift));
    // The untouched response, for the studio to save with the song (a single verse's clip is only a piece of the song)
    if window.is_none() {
        let mut stored = json!({
            "provider": "elevenlabs",
            "model_id": "scribe_v2",
            "language_code": language,
            "singer_sha256": singer_sha256,
            "karaoke_sha256": karaoke_sha256,
            "sync_agreement": sync_agreement,
            "offset_seconds": shift,
            "response": transcript.raw
        });
        if let (Some(fa), Some(obj)) = (forced_alignment.as_ref(), stored.as_object_mut()) {
            obj.insert("forced_alignment".into(), fa.raw.clone());
            obj.insert(
                "forced_alignment_lyrics_sha256".into(),
                json!(lyrics_sha256),
            );
        }
        if let (Some(audit), Some(obj)) = (lyrics_audit.as_ref(), stored.as_object_mut()) {
            obj.insert("lyrics_audit".into(), json!(audit));
            obj.insert(
                "lyrics_audit_lyrics_sha256".into(),
                json!(lyrics_sha256),
            );
        }
        extra.insert("transcript".into(), stored);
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

    async fn start_mock_elevenlabs(
        scribe_body: String,
        forced_status: axum::http::StatusCode,
        forced_body: String,
    ) -> String {
        use axum::{routing::post, Router};
        let app = Router::new()
            .route(
                "/v1/speech-to-text",
                post(move || {
                    let body = scribe_body.clone();
                    async move { body }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(move || {
                    let body = forced_body.clone();
                    async move { (forced_status, body) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn parallel_forced_alignment_wins_when_vast_majority_properly_timed_and_caches() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec!["one two three four five six".to_string()];
        // Scribe mishears "three" completely as "zzz" (so Scribe would interpolate "three" at ~1.9 instead of 2.6)
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 10.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "zzz", "start": 2.6, "end": 3.0, "type": "word"},
                {"text": "four", "start": 3.1, "end": 3.5, "type": "word"},
                {"text": "five", "start": 3.6, "end": 4.0, "type": "word"},
                {"text": "six", "start": 4.1, "end": 4.5, "type": "word"}
            ]
        })
        .to_string();
        // Forced alignment gets every word right including "three" at 2.6
        let forced_body = json!({
            "loss": 0.11,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "loss": 0.1},
                {"text": "two", "start": 1.5, "end": 1.9, "loss": 0.1},
                {"text": "three", "start": 2.6, "end": 3.0, "loss": 0.12},
                {"text": "four", "start": 3.1, "end": 3.5, "loss": 0.1},
                {"text": "five", "start": 3.6, "end": 4.0, "loss": 0.1},
                {"text": "six", "start": 4.1, "end": 4.5, "loss": 0.1}
            ]
        })
        .to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
            .await
            .unwrap();

        assert_eq!(out.get("timing_source"), Some(&json!("forced_alignment")));
        // "three" got its exact forced-alignment time 2.6 - 0.2 lead = 2.4
        let words = out["lines"][0][0]["words"].as_array().unwrap();
        assert_eq!(words[2]["start_time"], json!(2.4));
        // Both versions are returned so the user can switch back to Scribe without re-transcribing
        let versions = out.get("timing_versions").unwrap();
        assert_eq!(
            versions["forced_alignment"]["lines"][0][0]["words"][2]["start_time"],
            json!(2.4)
        );
        assert!(
            versions["scribe"]["lines"][0][0]["words"][2]["start_time"]
                .as_f64()
                .unwrap()
                < 2.3
        );
        // Combined usage includes both Scribe + Forced Alignment
        let usage = out.get("usage").unwrap();
        assert_eq!(
            usage.get("forced_alignment_price_per_hour"),
            Some(&json!(scribe::FORCED_ALIGNMENT_PRICE_PER_HOUR_USD))
        );
        assert!(
            usage["cost_usd"].as_f64().unwrap()
                > usage["forced_alignment_cost_usd"].as_f64().unwrap()
        );

        // Re-running with the returned cached transcript reuses forced alignment with zero API calls
        let cached = CachedTranscript {
            value: out.get("transcript").unwrap().clone(),
            allow_legacy_match: false,
        };
        let reused = time_song(&singer, None, &verses, None, Some(&cached))
            .await
            .unwrap();
        assert_eq!(reused.get("reused_transcript"), Some(&json!(true)));
        assert_eq!(
            reused.get("timing_source"),
            Some(&json!("forced_alignment"))
        );
        assert_eq!(reused["lines"][0][0]["words"][2]["start_time"], json!(2.4));
        assert!(reused.get("timing_versions").is_some());
    }

    #[tokio::test]
    async fn parallel_forced_alignment_falls_back_to_scribe_on_bad_alignment_or_http_error() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec!["one two three four five six".to_string()];
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 10.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "three", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "four", "start": 2.5, "end": 2.9, "type": "word"},
                {"text": "five", "start": 3.0, "end": 3.4, "type": "word"},
                {"text": "six", "start": 3.5, "end": 3.9, "type": "word"}
            ]
        })
        .to_string();
        // Forced alignment drifted 5 seconds off Scribe's anchors -> must fall back to Scribe
        let bad_forced_body = json!({
            "loss": 0.9,
            "words": [
                {"text": "one", "start": 6.0, "end": 6.4, "loss": 0.9},
                {"text": "two", "start": 6.5, "end": 6.9, "loss": 0.9},
                {"text": "three", "start": 7.0, "end": 7.4, "loss": 0.9},
                {"text": "four", "start": 7.5, "end": 7.9, "loss": 0.9},
                {"text": "five", "start": 8.0, "end": 8.4, "loss": 0.9},
                {"text": "six", "start": 8.5, "end": 8.9, "loss": 0.9}
            ]
        })
        .to_string();

        let url = start_mock_elevenlabs(
            scribe_body.clone(),
            axum::http::StatusCode::OK,
            bad_forced_body,
        )
        .await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
            .await
            .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert_eq!(out["timings"][0]["start_time"], json!(0.8));
        // Even when Scribe was recommended, both versions remain available to switch between
        assert!(out
            .get("timing_versions")
            .and_then(|v| v.get("forced_alignment"))
            .is_some());

        // HTTP 500 on /v1/forced-alignment falls back cleanly to Scribe without charging FA cost
        let err_url = start_mock_elevenlabs(
            scribe_body,
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"detail":{"message":"boom"}}"#.to_string(),
        )
        .await;
        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta::default(),
            Some((&err_url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert!(out["usage"].get("forced_alignment_cost_usd").is_none());
        assert!(out.get("timing_versions").is_none());
    }

    #[tokio::test]
    async fn parallel_forced_alignment_keeps_scribe_when_omitted_repeats_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let v1 = "morning light shines across the open window";
        let chorus = "remember to let her into your heart forever";
        let v2 = "evening rain falls quietly along the empty street";
        let mut scribe_words = Vec::new();
        let mut push_phrase = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.4 * i as f64;
                scribe_words.push(json!({"text": w, "start": s, "end": s + 0.3, "type": "word"}));
            }
        };
        push_phrase(v1, 1.0);
        push_phrase(chorus, 10.0);
        push_phrase(v2, 20.0);
        push_phrase(chorus, 30.0); // omitted from lyrics!
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 40.0,
            "words": scribe_words
        })
        .to_string();

        // Forced alignment only aligns the 3 written verses (cannot invent the omitted repeat)
        let mut fa_words = Vec::new();
        let mut push_fa = |text: &str, at: f64| {
            for (i, w) in text.split_whitespace().enumerate() {
                let s = at + 0.4 * i as f64;
                fa_words.push(json!({"text": w, "start": s, "end": s + 0.3, "loss": 0.1}));
            }
        };
        push_fa(v1, 1.0);
        push_fa(chorus, 10.0);
        push_fa(v2, 20.0);
        let forced_body = json!({"loss": 0.1, "words": fa_words}).to_string();

        let url = start_mock_elevenlabs(scribe_body, axum::http::StatusCode::OK, forced_body).await;
        let out = time_song_at(
            &singer,
            None,
            &[v1.to_string(), chorus.to_string(), v2.to_string()],
            None,
            None,
            SongMeta::default(),
            Some((&url, "test-key")),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out.get("timing_source"), Some(&json!("scribe")));
        assert_eq!(out["verses"].as_array().unwrap().len(), 3);
        assert_eq!(out["suggested_repeats"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mismatch_triggers_gemini_audit_once_and_caches_in_transcript() {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::{delete, post},
            Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let dir = tempfile::tempdir().unwrap();
        let singer = dir.path().join("singer.mp3");
        std::fs::write(&singer, b"audio-bytes").unwrap();

        let verses = vec![
            "one two three four five".to_string(),
            "six seven eight nine ten".to_string(),
        ];
        let scribe_body = json!({
            "language_code": "eng",
            "audio_duration_secs": 20.0,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "type": "word"},
                {"text": "two", "start": 1.5, "end": 1.9, "type": "word"},
                {"text": "three", "start": 2.0, "end": 2.4, "type": "word"},
                {"text": "four", "start": 2.5, "end": 2.9, "type": "word"},
                {"text": "five", "start": 3.0, "end": 3.4, "type": "word"}
            ]
        })
        .to_string();
        // Verse 2 collapsed with high loss -> triggers Layer 1 mismatch_detected = true
        let broken_forced_body = json!({
            "loss": 5.1,
            "words": [
                {"text": "one", "start": 1.0, "end": 1.4, "loss": 0.4},
                {"text": "two", "start": 1.5, "end": 1.9, "loss": 0.4},
                {"text": "three", "start": 2.0, "end": 2.4, "loss": 0.4},
                {"text": "four", "start": 2.5, "end": 2.9, "loss": 0.4},
                {"text": "five", "start": 3.0, "end": 3.4, "loss": 0.4},
                {"text": "six", "start": 4.0, "end": 4.001, "loss": 9.1},
                {"text": "seven", "start": 4.0, "end": 4.001, "loss": 9.2},
                {"text": "eight", "start": 4.0, "end": 4.001, "loss": 9.3},
                {"text": "nine", "start": 4.0, "end": 4.001, "loss": 9.4},
                {"text": "ten", "start": 4.0, "end": 4.001, "loss": 9.5}
            ]
        })
        .to_string();

        let el_url = start_mock_elevenlabs(
            scribe_body,
            StatusCode::OK,
            broken_forced_body,
        )
        .await;

        let gemini_calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g_base = format!("http://{}", listener.local_addr().unwrap());
        let g_state = (g_base.clone(), gemini_calls.clone());
        let g_app = Router::new()
            .route(
                "/upload/v1beta/files",
                post(|State((base, _)): State<(String, Arc<AtomicUsize>)>| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-url", format!("{}/up", base).parse().unwrap());
                    (StatusCode::OK, h, "{}")
                }),
            )
            .route(
                "/up",
                post(|| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/a1","uri":"https://mock/files/a1","mimeType":"audio/mpeg","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route(
                "/v1beta/models/{m}",
                post(|State((_, calls)): State<(String, Arc<AtomicUsize>)>| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let answer = json!({
                        "overall_match": "major_mismatch",
                        "summary_he": "בית 2 לא מושר בהקלטה.",
                        "matching_verses": [1],
                        "changes": [{
                            "title_he": "מחיקת בית 2",
                            "kind": "delete",
                            "from_verse": 2,
                            "to_verse": 2,
                            "proposed_verses": [],
                            "notes_he": ""
                        }]
                    })
                    .to_string();
                    json!({
                        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": answer}]}}],
                        "usageMetadata": {"promptTokenCount": 2000, "candidatesTokenCount": 200, "thoughtsTokenCount": 100, "totalTokenCount": 2300}
                    })
                    .to_string()
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async { (StatusCode::OK, "{}") }))
            .with_state(g_state);
        tokio::spawn(async move { axum::serve(listener, g_app).await.unwrap() });

        let out = time_song_at(
            &singer,
            None,
            &verses,
            None,
            None,
            SongMeta {
                title: Some("Test Song"),
                artist: None,
            },
            Some((&el_url, "el-key")),
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();

        assert_eq!(out["fa_health"]["mismatch_detected"], json!(true));
        assert_eq!(out["fa_health"]["flagged_verses"], json!([1]));
        assert_eq!(out["lyrics_audit"]["overall_match"], json!("major_mismatch"));
        assert_eq!(out["lyrics_audit"]["changes"].as_array().unwrap().len(), 1);
        assert!(out.get("audit_cost").is_some());
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 1);

        // Re-running with the returned transcript reuses the cached audit with ZERO additional Gemini calls
        let cached = CachedTranscript {
            value: out["transcript"].clone(),
            allow_legacy_match: false,
        };
        let reused = time_song_at(
            &singer,
            None,
            &verses,
            None,
            Some(&cached),
            SongMeta::default(),
            Some((&el_url, "el-key")),
            Some((&g_base, "g-key")),
        )
        .await
        .unwrap();
        assert_eq!(reused["lyrics_audit"]["overall_match"], json!("major_mismatch"));
        assert!(reused.get("audit_cost").is_none());
        assert_eq!(gemini_calls.load(Ordering::SeqCst), 1);
    }
}
