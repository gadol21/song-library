//! Audio-vs-lyrics audit via Gemini: listens to the singer recording alongside the written verses and reports whether
//! they match, with a short Hebrew summary and structured per-section edit proposals for the user to approve.
//!
//! Triggered automatically inside `auto_timing` only when Forced Alignment's own diagnostics (`diagnose_forced_alignment`)
//! detect a mismatch, and cached in `transcript.json` by `(singer_sha256, lyrics_sha256)`.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::gemini::{self, Client, GeminiError, Part};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricsAuditChange {
    pub title_he: String,
    /// "replace", "delete", or "insert"
    pub kind: String,
    /// 1-based inclusive start verse for "replace" / "delete"
    pub from_verse: Option<usize>,
    /// 1-based inclusive end verse for "replace" / "delete"
    pub to_verse: Option<usize>,
    /// 1-based verse to insert after (0 = before verse 1) for "insert"
    pub after_verse: Option<usize>,
    /// Approximate start/end seconds in the singer recording (for audio snippet playback)
    pub approx_start: Option<f64>,
    pub approx_end: Option<f64>,
    /// Replacement or inserted verse texts (empty for "delete")
    pub proposed_verses: Vec<String>,
    pub notes_he: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricsAudit {
    /// "exact", "minor_differences", "major_mismatch", or "wrong_song"
    pub overall_match: String,
    pub summary_he: String,
    /// 1-based indices of written verses that match the recording accurately
    pub matching_verses: Vec<usize>,
    pub changes: Vec<LyricsAuditChange>,
}

#[derive(Debug, Clone)]
pub struct AuditOutcome {
    pub audit: LyricsAudit,
    pub cost: Map<String, Value>,
}

/// JSON Schema enforced by Gemini's structured-output decoder (`responseJsonSchema`) so keys, enums, and types
/// always match `LyricsAudit`.
pub fn audit_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "overall_match": {
                "type": "string",
                "enum": ["exact", "minor_differences", "major_mismatch", "wrong_song"],
            },
            "summary_he": {
                "type": "string",
                "description": "1-2 short Hebrew sentences summarizing what matches and where the recording diverges",
            },
            "matching_verses": {
                "type": "array",
                "items": {"type": "integer"},
                "description": "1-based verse numbers that match the recording accurately",
            },
            "changes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "title_he": {"type": "string"},
                        "kind": {
                            "type": "string",
                            "enum": ["replace", "delete", "insert"],
                        },
                        "from_verse": {"type": ["integer", "null"]},
                        "to_verse": {"type": ["integer", "null"]},
                        "after_verse": {"type": ["integer", "null"]},
                        "approx_start": {"type": ["number", "null"]},
                        "approx_end": {"type": ["number", "null"]},
                        "proposed_verses": {
                            "type": "array",
                            "items": {"type": "string"},
                        },
                        "notes_he": {"type": "string"},
                    },
                    "required": [
                        "title_he",
                        "kind",
                        "from_verse",
                        "to_verse",
                        "after_verse",
                        "approx_start",
                        "approx_end",
                        "proposed_verses",
                        "notes_he",
                    ],
                },
            },
        },
        "required": ["overall_match", "summary_he", "matching_verses", "changes"],
    })
}

pub fn build_audit_prompt(
    title: Option<&str>,
    artist: Option<&str>,
    verses: &[String],
    flagged_verses: &[usize],
) -> String {
    let numbered = verses
        .iter()
        .enumerate()
        .map(|(i, v)| format!("[Verse {}]\n{}", i + 1, v.trim()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let meta = match (
        title.map(str::trim).filter(|s| !s.is_empty()),
        artist.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(t), Some(a)) => format!("Song title: {}\nArtist metadata: {}\n", t, a),
        (Some(t), None) => format!("Song title: {}\n", t),
        _ => String::new(),
    };
    let hint = if flagged_verses.is_empty() {
        String::new()
    } else {
        let nums = flagged_verses
            .iter()
            .map(|&v| (v + 1).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Note: automated acoustic alignment flagged potential mismatches around written verse(s): {}.\n",
            nums
        )
    };

    format!(
        r#"You are auditing a karaoke song's written lyrics against the actual singer audio recording.
Listen carefully to the ENTIRE audio recording from start to finish and compare EVERY sung verse and line against the written verses below.

{meta}{hint}
Written lyrics ({count} verses):
{numbered}

Instructions:
1. Report ONLY what is actually sung in THIS specific recording — never guess from memory of the original song.
2. Group adjacent mismatched written verses into a single concise change item (e.g. if verses 3, 4, 5 are all skipped and replaced by one sung verse, emit ONE "replace" change with from_verse: 3, to_verse: 5).
3. Keep changes non-overlapping and ordered by position in the song.
4. For `approx_start` and `approx_end`, give approximate timestamps in SECONDS (numbers, e.g. 84.0 and 102.0) of that section in the singer audio so the user can listen and verify.
5. Keep `summary_he` to 1-2 short, clear Hebrew sentences explaining what matches and where/how the recording diverges.
6. If the recording matches the written lyrics well (ignoring minor singing flourishes or melismas), return `overall_match: "exact"` and `changes: []`.
7. Return ONLY a JSON object with this exact schema:
{{
  "overall_match": "exact" | "minor_differences" | "major_mismatch" | "wrong_song",
  "summary_he": "Short Hebrew summary for the user",
  "matching_verses": [1, 2],
  "changes": [
    {{
      "title_he": "Short Hebrew heading for this change (e.g. החלפת בתים 3–5 בבית ספירה)",
      "kind": "replace" | "delete" | "insert",
      "from_verse": 3,
      "to_verse": 5,
      "after_verse": null,
      "approx_start": 84.0,
      "approx_end": 102.0,
      "proposed_verses": ["Full verse text with \\n between lines"],
      "notes_he": "Optional short Hebrew note"
    }}
  ]
}}"#,
        meta = meta,
        hint = hint,
        count = verses.len(),
        numbered = numbered
    )
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest)
            .trim_start_matches(['\r', '\n']);
        if let Some(body) = rest.strip_suffix("```") {
            return body.trim();
        }
    }
    trimmed
}

fn opt_seconds(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    if let Some(n) = val.as_f64() {
        return (n.is_finite() && n >= 0.0).then_some(n);
    }
    // Tolerate "MM:SS" strings just in case
    if let Some(s) = val.as_str() {
        let mut parts = s.trim().split(':');
        let m: f64 = parts.next()?.parse().ok()?;
        let sec: f64 = parts.next()?.parse().ok()?;
        if parts.next().is_none() && m >= 0.0 && sec >= 0.0 {
            return Some(m * 60.0 + sec);
        }
    }
    None
}

/// Parse and sanitize Gemini's JSON response so verse indices are always valid, non-overlapping, and ordered.
pub fn parse_audit_json(raw_text: &str, verse_count: usize) -> Result<LyricsAudit, GeminiError> {
    let cleaned = strip_code_fences(raw_text);
    let v: Value = serde_json::from_str(cleaned)
        .map_err(|_| GeminiError("תשובת בדיקת המילים מ-Gemini לא הייתה בפורמט צפוי.".into()))?;

    let overall_match = match v
        .get("overall_match")
        .and_then(Value::as_str)
        .unwrap_or("minor_differences")
    {
        "exact" => "exact",
        "minor_differences" => "minor_differences",
        "major_mismatch" => "major_mismatch",
        "wrong_song" => "wrong_song",
        _ => "minor_differences",
    }
    .to_string();

    let summary_he = v
        .get("summary_he")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let mut raw_changes = Vec::new();
    if let Some(arr) = v.get("changes").and_then(Value::as_array) {
        for item in arr {
            let kind = match item.get("kind").and_then(Value::as_str).unwrap_or("") {
                "replace" => "replace",
                "delete" => "delete",
                "insert" => "insert",
                _ => continue,
            };
            let title_he = item
                .get("title_he")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let notes_he = item
                .get("notes_he")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let proposed_verses: Vec<String> = item
                .get("proposed_verses")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let approx_start = opt_seconds(item.get("approx_start"));
            let approx_end =
                opt_seconds(item.get("approx_end")).map(|e| approx_start.map_or(e, |s| e.max(s)));

            match kind {
                "replace" | "delete" => {
                    let Some(from) = item
                        .get("from_verse")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                    else {
                        continue;
                    };
                    let to = item
                        .get("to_verse")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(from);
                    if from == 0 || from > verse_count || to < from || to > verse_count {
                        continue;
                    }
                    let effective_kind = if proposed_verses.is_empty() {
                        "delete"
                    } else {
                        "replace"
                    };
                    let title_he = if title_he.is_empty() {
                        if effective_kind == "delete" {
                            if from == to {
                                format!("מחיקת בית {}", from)
                            } else {
                                format!("מחיקת בתים {}–{}", from, to)
                            }
                        } else if from == to {
                            format!("עדכון בית {}", from)
                        } else {
                            format!("החלפת בתים {}–{}", from, to)
                        }
                    } else {
                        title_he
                    };
                    raw_changes.push(LyricsAuditChange {
                        title_he,
                        kind: effective_kind.to_string(),
                        from_verse: Some(from),
                        to_verse: Some(to),
                        after_verse: None,
                        approx_start,
                        approx_end,
                        proposed_verses: if effective_kind == "delete" {
                            Vec::new()
                        } else {
                            proposed_verses
                        },
                        notes_he,
                    });
                }
                "insert" => {
                    if proposed_verses.is_empty() {
                        continue;
                    }
                    let after = item
                        .get("after_verse")
                        .and_then(Value::as_u64)
                        .map(|n| (n as usize).min(verse_count))
                        .unwrap_or(verse_count);
                    let title_he = if title_he.is_empty() {
                        if after == 0 {
                            "הוספת בית בתחילת השיר".to_string()
                        } else {
                            format!("הוספת קטע אחרי בית {}", after)
                        }
                    } else {
                        title_he
                    };
                    raw_changes.push(LyricsAuditChange {
                        title_he,
                        kind: "insert".to_string(),
                        from_verse: None,
                        to_verse: None,
                        after_verse: Some(after),
                        approx_start,
                        approx_end,
                        proposed_verses,
                        notes_he,
                    });
                }
                _ => {}
            }
        }
    }

    // Sort by song position (replacements/deletes by from_verse; inserts immediately after after_verse)
    raw_changes.sort_by_key(|c| match c.kind.as_str() {
        "insert" => (c.after_verse.unwrap_or(verse_count), 1usize),
        _ => (c.from_verse.unwrap_or(1), 0usize),
    });

    // Drop any overlapping replace/delete ranges so applying any subset of changes is always unambiguous
    let mut changes = Vec::with_capacity(raw_changes.len());
    let mut covered = BTreeSet::new();
    for c in raw_changes {
        if let (Some(from), Some(to)) = (c.from_verse, c.to_verse) {
            if (from..=to).any(|idx| covered.contains(&idx)) {
                continue;
            }
            for idx in from..=to {
                covered.insert(idx);
            }
        }
        changes.push(c);
    }

    // Use Gemini's matching_verses when provided (clamped & excluding covered verses), or derive from uncovered verses
    let mut matching_set: BTreeSet<usize> = v
        .get("matching_verses")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_u64)
                .map(|n| n as usize)
                .filter(|&n| n >= 1 && n <= verse_count && !covered.contains(&n))
                .collect()
        })
        .unwrap_or_default();
    if matching_set.is_empty() && verse_count > 0 {
        for n in 1..=verse_count {
            if !covered.contains(&n) {
                matching_set.insert(n);
            }
        }
    }

    Ok(LyricsAudit {
        overall_match,
        summary_he,
        matching_verses: matching_set.into_iter().collect(),
        changes,
    })
}

/// Audit `verses` against `audio` using Gemini's multimodal audio understanding.
pub async fn audit_lyrics_against_audio(
    audio: &Path,
    title: Option<&str>,
    artist: Option<&str>,
    verses: &[String],
    flagged_verses: &[usize],
) -> Result<AuditOutcome, GeminiError> {
    let key = gemini::api_key()?;
    let client = Client::new(key);
    audit_lyrics_with_client(&client, audio, title, artist, verses, flagged_verses).await
}

pub(crate) async fn audit_lyrics_with_client(
    client: &Client,
    audio: &Path,
    title: Option<&str>,
    artist: Option<&str>,
    verses: &[String],
    flagged_verses: &[usize],
) -> Result<AuditOutcome, GeminiError> {
    let name = audio
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "singer.mp3".into());
    let mime = gemini::guess_mime_type(&name).unwrap_or("audio/mpeg");

    let uploaded = client.upload(audio, mime).await?;
    let file_name = uploaded.name.clone();
    let result = async {
        let ready = client.wait_until_active(uploaded).await?;
        let prompt = build_audit_prompt(title, artist, verses, flagged_verses);
        let body = json!({
            "contents": gemini::user_contents(&[Part::File(&ready), Part::Text(prompt)]),
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseJsonSchema": audit_schema(),
                "thinkingConfig": gemini::thinking_config(),
            },
        });
        let response = client.generate_content(&body).await?;
        let text = gemini::response_text(&response).ok_or_else(|| {
            GeminiError("Gemini לא החזיר תוצאת בדיקת מילים (ייתכן שהתוכן נחסם).".into())
        })?;
        let audit = parse_audit_json(&text, verses.len())?;
        let cost = gemini::compute_cost(response.get("usageMetadata").unwrap_or(&Value::Null));
        Ok(AuditOutcome { audit, cost })
    }
    .await;
    client.delete_file(&file_name).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_audit_sanitizes_ranges_overlaps_and_fences() {
        let raw = r#"```json
        {
          "overall_match": "major_mismatch",
          "summary_he": "בתים 1–2 תואמים, אך בתים 3–5 שונים.",
          "matching_verses": [1, 2, 3, 99],
          "changes": [
            {
              "title_he": "החלפת בתים 7–9",
              "kind": "replace",
              "from_verse": 7,
              "to_verse": 9,
              "approx_start": "02:01",
              "approx_end": "02:10",
              "proposed_verses": ["סיום חדש"],
              "notes_he": ""
            },
            {
              "title_he": "החלפת בתים 3–5",
              "kind": "replace",
              "from_verse": 3,
              "to_verse": 5,
              "approx_start": 84.0,
              "approx_end": 102.0,
              "proposed_verses": ["בית ספירה חדש"],
              "notes_he": "שונה"
            },
            {
              "title_he": "חפיפה שתושמט",
              "kind": "delete",
              "from_verse": 4,
              "to_verse": 5,
              "proposed_verses": []
            }
          ]
        }
        ```"#;
        let parsed = parse_audit_json(raw, 9).unwrap();
        assert_eq!(parsed.overall_match, "major_mismatch");
        // Verse 3 is covered by change 3..=5 and verse 99 is out of range, so matching_verses is [1, 2]
        assert_eq!(parsed.matching_verses, vec![1, 2]);
        // Ordered and overlap dropped
        assert_eq!(parsed.changes.len(), 2);
        assert_eq!(parsed.changes[0].from_verse, Some(3));
        assert_eq!(parsed.changes[0].to_verse, Some(5));
        assert_eq!(parsed.changes[0].approx_start, Some(84.0));
        assert_eq!(parsed.changes[1].from_verse, Some(7));
        assert_eq!(parsed.changes[1].approx_start, Some(121.0));
        assert_eq!(parsed.changes[1].approx_end, Some(130.0));
    }

    #[tokio::test]
    async fn audit_lyrics_with_mock_gemini_uploads_generates_and_deletes() {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::{delete, post},
            Router,
        };
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        #[derive(Clone)]
        struct MockState {
            base: String,
            deleted: Arc<AtomicBool>,
        }

        let deleted = Arc::new(AtomicBool::new(false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = MockState {
            base: base.clone(),
            deleted: deleted.clone(),
        };

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post(|State(st): State<MockState>| async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        "x-goog-upload-url",
                        format!("{}/upload/session", st.base).parse().unwrap(),
                    );
                    (StatusCode::OK, headers, "{}")
                }),
            )
            .route(
                "/upload/session",
                post(|| async move {
                    let mut headers = HeaderMap::new();
                    headers.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        headers,
                        r#"{"file":{"name":"files/mock123","uri":"https://mock/files/mock123","mimeType":"audio/mpeg","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route(
                "/v1beta/models/{model_action}",
                post(|body: String| async move {
                    let req: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(
                        req["generationConfig"]["responseMimeType"],
                        json!("application/json")
                    );
                    assert_eq!(
                        req["generationConfig"]["responseJsonSchema"]["required"],
                        json!(["overall_match", "summary_he", "matching_verses", "changes"])
                    );
                    let answer = json!({
                        "overall_match": "major_mismatch",
                        "summary_he": "בית 2 שונה מההקלטה.",
                        "matching_verses": [1],
                        "changes": [{
                            "title_he": "עדכון בית 2",
                            "kind": "replace",
                            "from_verse": 2,
                            "to_verse": 2,
                            "approx_start": 30.0,
                            "approx_end": 45.0,
                            "proposed_verses": ["מילים נכונות"],
                            "notes_he": ""
                        }]
                    })
                    .to_string();
                    json!({
                        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": answer}]}}],
                        "usageMetadata": {
                            "promptTokenCount": 4000,
                            "candidatesTokenCount": 300,
                            "thoughtsTokenCount": 200,
                            "totalTokenCount": 4500
                        }
                    })
                    .to_string()
                }),
            )
            .route(
                "/v1beta/files/{id}",
                delete(|State(st): State<MockState>| async move {
                    st.deleted.store(true, Ordering::SeqCst);
                    (StatusCode::OK, "{}")
                }),
            )
            .with_state(state);

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("singer.mp3");
        std::fs::write(&audio, b"fake-mp3").unwrap();

        let client = Client::new_at(base, "test-key".into());
        let outcome = audit_lyrics_with_client(
            &client,
            &audio,
            Some("שיר"),
            Some("אמן"),
            &["בית 1".into(), "בית 2".into()],
            &[1],
        )
        .await
        .unwrap();

        assert_eq!(outcome.audit.overall_match, "major_mismatch");
        assert_eq!(outcome.audit.changes.len(), 1);
        assert_eq!(
            outcome.audit.changes[0].proposed_verses,
            vec!["מילים נכונות"]
        );
        assert!(deleted.load(Ordering::SeqCst));
        assert!(outcome.cost["total_cost_usd"].as_f64().unwrap() > 0.0);
    }
}
