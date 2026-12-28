//! Autonomous hybrid AI Song Preparation & Timing Agent.
//!
//! Orchestrates a 4-stage pipeline for preparing a complete, word-timed sing-along song from a title + artist
//! (and optional pinned audio, lyrics, mode, or user guidance):
//!   1. Deterministic Fast Path: fetch lyrics, resolve/download YouTube audio (or use user-provided audio),
//!      expand minified ellipsis verses, and run ElevenLabs Scribe v2 + Forced Alignment (`auto_timing`).
//!   2. Two-Part Verification Gate: Layer 1 deterministic diagnostics (`agent_diagnostics`) + always-on
//!      lightweight Gemini Helium audio QA pass with all repair tools registered on Turn 1.
//!   3. Multi-Turn Gemini Tool-Calling Repair Loop: seamlessly continues from Turn 1 whenever Layer 1 or QA
//!      detects an issue, enforcing pinning rules, duplicate-action guards, and safety caps in Rust.
//!   4. Deterministic Post-Pass Finalization (only on clean pass): runs `htdemucs` vocal removal (through
//!      strictly-sequential `vocal_queue`) and AI background generation in parallel, saves to the Library
//!      with `ai_review_status = "needs_review"`, and triggers existing background BPM detection.
//!
//! Conversation history lives strictly in memory (`agent_sessions`) for conversational retries and is never
//! persisted to `DATA_DIR/songs/<id>/`.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::agent_diagnostics::{
    apply_lyrics_edits_with_hints, evaluate_timing, expand_minified_verses, LyricsEditOp,
    TimingDiagnostics, BROKEN_SYNC_AGREEMENT, MIN_SYNC_AGREEMENT,
};
use crate::agent_sessions::{
    self, compute_state_delta, AgentSession, AgentStepEntry, AiReviewDetails, CostBreakdown,
    PinningConfig, SongStateSnapshot, TriedVideo,
};
use crate::gemini::{self, Client, Part, UploadedFile};
use crate::karaoke_search::{self, Candidate, Kind};
use crate::scribe::{self, VerseAlignmentHint};
use crate::song::{self, Song, Verse};
use crate::telemetry::{
    self, AgentImprovementSuggestionReport, AgentPrepRunReport, AgentToolCallReport,
};
use crate::{
    audio, auto_timing, gemini_background, gemini_lyrics, jobs, storage, sync, vocal_queue, youtube,
};

// ---------------------------------------------------------------- safety caps

/// Maximum Gemini tool-calling turns per run (resets on a user-initiated "Re-run with guidance").
pub const MAX_AGENT_TURNS: u32 = 30;
/// Maximum video swaps per track ("singer" or "karaoke") per run.
pub const MAX_VIDEO_SWAPS: u32 = 3;
/// Maximum cumulative Gemini + ElevenLabs spend (USD) per run (excludes fixed Stage 4 AI background).
pub const MAX_RUN_SPEND_USD: f64 = 0.35;
/// Maximum `suggest_improvement` telemetry calls per run.
pub const MAX_SUGGESTIONS_PER_RUN: u32 = 3;

const CANDIDATE_POOL_LIMIT: usize = 10;
const MIN_TRIM_KEPT_SECONDS: f64 = 5.0;
/// Stage 1 duration-mismatch pre-check threshold for pinned karaoke songs (seconds).
const STAGE1_PINNED_DURATION_MISMATCH_SECONDS: f64 = 30.0;

// ---------------------------------------------------------------- public request / active job types

#[derive(Debug, Clone)]
pub struct PrepareSongRequest {
    pub title: String,
    pub artist: String,
    /// "singer_only" (default) or "two_versions"
    pub audio_mode: String,
    pub karaoke_file: Option<(Vec<u8>, String)>,
    pub karaoke_url: Option<String>,
    pub singer_file: Option<(Vec<u8>, String)>,
    pub singer_url: Option<String>,
    pub lyrics: Option<String>,
    pub guidance: Option<String>,
    pub batch_id: Option<String>,
    /// Whether a supplied karaoke file/URL is locked against agent swaps or vocal removal.
    /// `None` defaults to `true` (preserving UI pinning); `Some(false)` starts with the supplied
    /// karaoke track while letting the agent freely swap versions or strip vocals from it.
    pub pin_karaoke: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct RetrySongRequest {
    pub song_id: String,
    pub guidance: Option<String>,
    pub karaoke_file: Option<(Vec<u8>, String)>,
    pub karaoke_url: Option<String>,
    pub singer_file: Option<(Vec<u8>, String)>,
    pub singer_url: Option<String>,
    /// Optional override for whether a newly supplied karaoke file/URL is locked (`None` => `true`).
    pub pin_karaoke: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivePrepJob {
    pub job_id: String,
    pub song_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub mode: String,
}

static ACTIVE_JOBS: Mutex<Option<Vec<ActivePrepJob>>> = Mutex::new(None);

fn register_active_job(entry: ActivePrepJob) {
    let mut guard = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let list = guard.get_or_insert_with(Vec::new);
    // Prune entries whose underlying job expired or finished long ago (keep finished ones briefly for reconnect)
    list.retain(|item| jobs::status(&item.job_id).is_some());
    list.push(entry);
}

fn update_active_job_song_id(job_id: &str, song_id: &str) {
    let mut guard = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(list) = guard.as_mut() {
        if let Some(item) = list.iter_mut().find(|i| i.job_id == job_id) {
            item.song_id = Some(song_id.to_string());
        }
    }
}

/// Return currently active (running) preparation jobs so closed modals / reloaded pages can reconnect.
pub fn active_jobs() -> Vec<Value> {
    let mut guard = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let list = guard.get_or_insert_with(Vec::new);
    list.retain(|item| jobs::status(&item.job_id).is_some());
    list.iter()
        .filter_map(|item| {
            let st = jobs::status(&item.job_id)?;
            if st.get("state").and_then(Value::as_str) != Some("running") {
                return None;
            }
            Some(json!({
                "job_id": item.job_id,
                "song_id": item.song_id,
                "title": item.title,
                "artist": item.artist,
                "mode": item.mode,
                "status": st,
            }))
        })
        .collect()
}

// ---------------------------------------------------------------- injectable hooks for tests

type DownloadFut = Pin<Box<dyn Future<Output = Result<(Vec<u8>, String), String>> + Send>>;
type VocalRemoveFut = Pin<Box<dyn Future<Output = Result<(Vec<u8>, u64), String>> + Send>>;

/// External media I/O hooks; production defaults call `youtube::download_audio_mp3` and `vocal_queue::run_vocal_removal_job`.
pub struct AgentHooks {
    pub download_audio: Arc<dyn Fn(String) -> DownloadFut + Send + Sync>,
    /// `(singer_bytes, singer_ext, job_id) -> (karaoke_mp3, queue_wait_ms)`
    pub remove_vocals: Arc<dyn Fn(Vec<u8>, String, String) -> VocalRemoveFut + Send + Sync>,
}

impl Default for AgentHooks {
    fn default() -> Self {
        Self {
            download_audio: Arc::new(|url: String| {
                Box::pin(async move {
                    let (bytes, info) = youtube::download_audio_mp3(&url).await.map_err(|e| e.0)?;
                    Ok((bytes, info.title))
                })
            }),
            remove_vocals: Arc::new(
                |singer_bytes: Vec<u8>, singer_ext: String, job_id: String| {
                    Box::pin(async move {
                        let dir = tempfile::Builder::new()
                            .prefix("singalong-agent-vocals-")
                            .tempdir()
                            .map_err(|e| e.to_string())?;
                        let ext = if singer_ext.starts_with('.') {
                            singer_ext
                        } else if singer_ext.is_empty() {
                            ".mp3".into()
                        } else {
                            format!(".{}", singer_ext)
                        };
                        let path = dir.path().join(format!("singer{}", ext));
                        std::fs::write(&path, &singer_bytes).map_err(|e| e.to_string())?;
                        let outcome = vocal_queue::run_vocal_removal_job(path, &job_id).await?;
                        Ok((outcome.mp3, outcome.queue_wait_ms))
                    })
                },
            ),
        }
    }
}

// ---------------------------------------------------------------- public job launchers

/// Launch a background single-song preparation job and return its `job_id`.
pub fn start_prepare_song(req: PrepareSongRequest) -> String {
    let job_id = jobs::create("מתחיל הכנה אוטומטית...");
    let mode = if req.batch_id.is_some() {
        "batch".to_string()
    } else {
        "single".to_string()
    };
    register_active_job(ActivePrepJob {
        job_id: job_id.clone(),
        song_id: None,
        title: req.title.clone(),
        artist: req.artist.clone(),
        mode: mode.clone(),
    });
    let jid = job_id.clone();
    tokio::spawn(async move {
        let hooks = AgentHooks::default();
        match run_prepare_song(&jid, req, &hooks).await {
            Ok(result) => {
                if let Some(sid) = result.get("song_id").and_then(Value::as_str) {
                    update_active_job_song_id(&jid, sid);
                }
                let bytes = serde_json::to_vec(&result).unwrap_or_default();
                jobs::finish_with_type(&jid, bytes, "application/json");
            }
            Err(err) => {
                jobs::fail(&jid, &err);
            }
        }
    });
    job_id
}

fn has_running_job_for_song(song_id: &str) -> bool {
    let guard = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|list| {
        list.iter().any(|item| {
            item.song_id.as_deref() == Some(song_id)
                && jobs::status(&item.job_id)
                    .and_then(|st| st.get("state").and_then(Value::as_str).map(String::from))
                    .as_deref()
                    == Some("running")
        })
    })
}

/// Launch a conversational retry job on an existing song, preserving its in-memory agent history.
pub fn start_retry_song(req: RetrySongRequest) -> Result<String, String> {
    start_retry_song_with_hooks(req, Arc::new(AgentHooks::default()))
}

/// Launch a conversational retry job with injectable `AgentHooks` (used by tests as well as production).
pub fn start_retry_song_with_hooks(
    req: RetrySongRequest,
    hooks: Arc<AgentHooks>,
) -> Result<String, String> {
    let song =
        storage::get_song(&req.song_id).ok_or_else(|| "השיר לא נמצא בספרייה.".to_string())?;
    if has_running_job_for_song(&req.song_id) {
        return Err("הסוכן כבר עובד על שיר זה כרגע.".into());
    }
    let job_id = jobs::create("ממשיך עם הסוכן...");
    register_active_job(ActivePrepJob {
        job_id: job_id.clone(),
        song_id: Some(req.song_id.clone()),
        title: song.title().to_string(),
        artist: song.artist().to_string(),
        mode: "retry".into(),
    });
    crate::batch_prep::mark_song_retrying(&req.song_id, &job_id);
    let jid = job_id.clone();
    let song_id = req.song_id.clone();
    tokio::spawn(async move {
        let outcome = run_retry_song(&jid, req, &hooks).await;
        crate::batch_prep::finish_song_retry(&song_id, &jid, &outcome);
        match outcome {
            Ok(result) => {
                let bytes = serde_json::to_vec(&result).unwrap_or_default();
                jobs::finish_with_type(&jid, bytes, "application/json");
            }
            Err(err) => {
                jobs::fail(&jid, &err);
            }
        }
    });
    Ok(job_id)
}

// ---------------------------------------------------------------- tool declarations & system prompt

pub fn tool_declarations() -> Value {
    json!([{
        "functionDeclarations": [
            {
                "name": "edit_lyrics",
                "description": "Replace, delete, or insert verses in the song's written lyrics so they match what is actually sung in the singer recording. Verse numbers are 1-based. Non-overlapping ranges only. You MUST call retime afterwards before calling finish.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "operations": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "kind": {"type": "string", "enum": ["replace", "delete", "insert"]},
                                    "from_verse": {"type": "integer", "description": "1-based inclusive start verse for replace/delete"},
                                    "to_verse": {"type": "integer", "description": "1-based inclusive end verse for replace/delete"},
                                    "after_verse": {"type": "integer", "description": "1-based verse to insert after (0 = before verse 1) for insert"},
                                    "verses": {
                                        "type": "array",
                                        "items": {"type": "string"},
                                        "description": "Full verse text(s) with \\n between lines. Plain unvocalized Hebrew (no niqqud)."
                                    }
                                },
                                "required": ["kind"]
                            }
                        },
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation of what was fixed"}
                    },
                    "required": ["operations", "reason_he"]
                }
            },
            {
                "name": "search_lyrics_again",
                "description": "Re-search Google for the song's lyrics when the current lyrics are severely incomplete, wrong song, or missing large sections.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query_hint": {"type": "string", "description": "Optional refined title/artist query hint"},
                        "reason_he": {"type": "string", "description": "Short Hebrew reason"}
                    },
                    "required": ["reason_he"]
                }
            },
            {
                "name": "search_youtube",
                "description": "Search YouTube with a custom query to find additional singer or karaoke video candidates (e.g., studio audio, official audio, acoustic, lyrics video). Rejected if target is pinned.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "target": {"type": "string", "enum": ["singer", "karaoke"]},
                        "query": {"type": "string", "description": "YouTube search query"}
                    },
                    "required": ["target", "query"]
                }
            },
            {
                "name": "switch_video",
                "description": "Download and switch the singer or karaoke audio to a different YouTube candidate video_id from the candidate list. Rejected if target is pinned or video_id was already tried. Returns the new audio attachment so you can hear it.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "target": {"type": "string", "enum": ["singer", "karaoke"]},
                        "video_id": {"type": "string", "description": "11-char YouTube video_id from candidates"},
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation of why switching"}
                    },
                    "required": ["target", "video_id", "reason_he"]
                }
            },
            {
                "name": "trim_audio",
                "description": "Trim a non-musical spoken intro/skit or dead/talking outro off the start and/or end of the audio (always measured against the untrimmed original audio). You MUST call retime afterwards.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "target": {"type": "string", "enum": ["singer", "karaoke", "both"]},
                        "from_seconds": {"type": "number", "description": "New start time in seconds (optional, >= 0)"},
                        "to_seconds": {"type": "number", "description": "New end time in seconds (optional)"},
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation"}
                    },
                    "required": ["target", "reason_he"]
                }
            },
            {
                "name": "switch_to_vocal_removal",
                "description": "Switch from two_versions mode to singer_only mode (htdemucs vocal removal will run automatically in Stage 4 after timing passes) when no karaoke matches the singer's tempo/arrangement, OR when the supplied karaoke audio actually contains lead vocals. Use source='singer' (default) to cut vocals from the current singer track, or source='karaoke' to promote the supplied karaoke audio to the singer track and cut vocals from it directly. Rejected if karaoke is pinned.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "source": {
                            "type": "string",
                            "enum": ["singer", "karaoke"],
                            "description": "Which audio track to use as the singer recording for timing and vocal removal: 'singer' (default) or 'karaoke' (when the supplied karaoke file actually has lead vocals and you want to cut vocals out of that supplied audio)."
                        },
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation"}
                    },
                    "required": ["reason_he"]
                }
            },
            {
                "name": "retime",
                "description": "Run ElevenLabs Forced Alignment + Scribe word timing (automatically reusing cached Scribe transcript at $0 when singer audio didn't change) and return updated Layer 1 diagnostics and verse timestamps.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "scope": {"type": "string", "enum": ["full", "verse"]},
                        "verse_index": {"type": "integer", "description": "1-based verse number when scope is 'verse'"},
                        "window_start": {"type": "number", "description": "Window start seconds when scope is 'verse'"},
                        "window_end": {"type": "number", "description": "Window end seconds when scope is 'verse'"}
                    },
                    "required": ["scope"]
                }
            },
            {
                "name": "inspect_verse_timing",
                "description": "Inspect word-by-word Forced Alignment vs Scribe timestamps, losses, and all raw Scribe heard words around 1-based verse number(s) at $0 cost. Use whenever Layer 1 flags a verse or you suspect a delayed echo, repeating vocalization ('לה לה לה'), or mismatched line.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "verses": {
                            "type": "array",
                            "items": {"type": "integer"},
                            "description": "1-based verse numbers to inspect (max 6 per call)"
                        },
                        "margin_seconds": {
                            "type": "number",
                            "description": "Extra seconds before/after each verse window for raw Scribe words (default 4.0, max 15.0)"
                        }
                    },
                    "required": ["verses"]
                }
            },
            {
                "name": "set_alignment_hints",
                "description": "Decouple displayed lyrics from Forced Alignment text for specific verses WITHOUT changing what the audience sees on screen. Put unwritten delayed echoes / second-voice words inside [brackets] in `alignment_text` so Forced Alignment absorbs them and discards their timestamps before mapping to displayed words, OR set `timing_mode: \"line_sweep\"` for concise repeating vocalizations ('לה לה לה...') so they are excluded from global Forced Alignment and smoothly swept across their sung window. You MUST call `retime(scope='full')` afterwards to apply (cached Scribe transcript is reused at $0).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "hints": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "verse_index": {"type": "integer", "description": "1-based verse number"},
                                    "alignment_text": {
                                        "type": "string",
                                        "description": "Optional alignment-only verse text with [bracketed] sponge tokens to absorb unwritten echoes/second voices (e.g. 'אני אוהב אותך [אוהב אותך]'). Non-bracketed words MUST match the verse's displayed words in order. Pass empty string to clear."
                                    },
                                    "timing_mode": {
                                        "type": "string",
                                        "enum": ["word", "line_sweep"],
                                        "description": "Set 'line_sweep' for concise repeating vocalizations ('לה לה לה...') or 'word' (default) to reset."
                                    }
                                },
                                "required": ["verse_index"]
                            }
                        },
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation"}
                    },
                    "required": ["hints", "reason_he"]
                }
            },
            {
                "name": "exclude_scribe_ranges",
                "description": "Exclude specific karaoke-timeline time spans (e.g. delayed second-voice echoes or ad-libs seen in `inspect_verse_timing`) from the cached Scribe transcript and recompute Scribe word timing & FA anchor checks locally at $0 cost.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ranges": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "start": {"type": "number", "description": "Start time in karaoke seconds"},
                                    "end": {"type": "number", "description": "End time in karaoke seconds"}
                                },
                                "required": ["start", "end"]
                            }
                        },
                        "replace": {
                            "type": "boolean",
                            "description": "If true, replace any previously excluded ranges (pass empty array with replace=true to clear). Defaults to false (append)."
                        },
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation"}
                    },
                    "required": ["ranges", "reason_he"]
                }
            },
            {
                "name": "choose_timing_source",
                "description": "Select Forced Alignment or Scribe globally, and/or override individual problem verses to Scribe or FA with zero API cost. When fa_accepted=true, keep default_source='forced_alignment' and use verse_overrides only for specific unfitted/untimed verses instead of switching the entire song to 'scribe'.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "default_source": {"type": "string", "enum": ["forced_alignment", "scribe"]},
                        "verse_overrides": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "verse_index": {"type": "integer", "description": "1-based verse index"},
                                    "source": {"type": "string", "enum": ["forced_alignment", "scribe"]}
                                },
                                "required": ["verse_index", "source"]
                            }
                        },
                        "reason_he": {"type": "string"}
                    },
                    "required": ["default_source", "reason_he"]
                }
            },
            {
                "name": "recompute_sync",
                "description": "Re-run local onset sync (zero API cost) constrained to a window around your estimated offset `hint_offset_seconds = karaoke_time - singer_time`. Use in two_versions mode when automatic sync false-locked or had low agreement, even though listening confirms the karaoke matches the singer's arrangement and tempo. If agreement >= 50%, automatically re-projects existing timings at $0.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "hint_offset_seconds": {"type": "number", "description": "Estimated karaoke_time - singer_time in seconds (e.g., +2.5 if karaoke starts 2.5s later than singer, 0.0 if aligned)"},
                        "search_radius_seconds": {"type": "number", "description": "Optional search radius around hint in seconds (default 5.0, clamped 1.0–20.0)"},
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation"}
                    },
                    "required": ["hint_offset_seconds", "reason_he"]
                }
            },
            {
                "name": "set_audio_offset",
                "description": "Manually set the karaoke-minus-singer offset (`offset_seconds = karaoke_time - singer_time`, so `karaoke_time = singer_time + offset_seconds`) and re-project cached timings at $0. Use ONLY for synth/MIDI playbacks where `recompute_sync` cannot lock acoustically despite listening confirming identical tempo and arrangement from start to finish. Rejected if offset pushes lyrics outside [0, karaoke_duration].",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "offset_seconds": {"type": "number", "description": "Exact karaoke_time - singer_time in seconds"},
                        "reason_he": {"type": "string", "description": "Short Hebrew explanation confirming matching tempo and arrangement"}
                    },
                    "required": ["offset_seconds", "reason_he"]
                }
            },
            {
                "name": "suggest_improvement",
                "description": "Submit a non-terminal telemetry suggestion whenever you notice a missing tool, diagnostic signal, or prompt directive that would allow you to handle this class of song/issue better. After calling this, continue fixing or finish/escalate as normal.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "category": {
                            "type": "string",
                            "enum": ["missing_tool", "directive_or_prompt", "diagnostics_gap", "audio_or_timing_limitation", "search_or_lyrics_limitation", "other"]
                        },
                        "severity": {"type": "string", "enum": ["nice_to_have", "helpful", "blocker"]},
                        "title": {"type": "string", "description": "Short headline for the improvement"},
                        "suggestion": {"type": "string", "description": "Detailed free-text explanation of what was missing and how it would help"}
                    },
                    "required": ["category", "severity", "title", "suggestion"]
                }
            },
            {
                "name": "finish",
                "description": "Mark the song ready for user review once audio quality, lyrics fidelity, sync, and word timing all look clean. Rejected by the server if lyrics/audio changed since last retime or blocking errors remain.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "summary_he": {"type": "string", "description": "1-2 short Hebrew sentences summarizing the result and any changes made"},
                        "notes_for_reviewer_he": {
                            "type": "array",
                            "items": {"type": "string"},
                            "description": "Optional brief Hebrew pointers for the human reviewer to double-check"
                        }
                    },
                    "required": ["summary_he"]
                }
            },
            {
                "name": "escalate",
                "description": "Stop and hand the song back to the user as 'needs_attention' when you cannot resolve an issue cleanly (e.g., pinned karaoke matches no singer video, wrong audio cannot be replaced because pinned, or alignment keeps failing).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "summary_he": {"type": "string", "description": "1-2 short Hebrew sentences explaining what went wrong"},
                        "issues_he": {"type": "array", "items": {"type": "string"}},
                        "suggested_user_actions_he": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["summary_he", "issues_he", "suggested_user_actions_he"]
                }
            }
        ]
    }])
}

fn system_instruction() -> String {
    r#"You are the AI Song Preparation & Timing Auditor for Sing-Along Studio (a Hebrew/English karaoke sing-along app).
Your job is to listen to the attached audio recording(s), inspect the Layer 1 timing diagnostics and written verses, verify everything is performance-ready, fix any issues using your tools, and finish cleanly (or escalate clearly if unsolvable).

Mandatory 5-Point Audio QA Checklist (verify on Turn 1 and after any audio swap):
1. Singer audio authenticity & quality: Confirm it is the clean studio/expected recording by the requested artist — NOT a live concert with loud crowd cheering, amateur cover, reaction video, slowed+reverb, chipmunk remix, or wrong song (unless user guidance explicitly requested live/acoustic).
2. Karaoke audio quality (ONLY when karaoke audio is attached in two_versions mode): Confirm it is genuinely instrumental without prominent lead vocals and matches the arrangement (not a cheesy off-beat cover). If `karaoke_pinned=false` and the supplied karaoke track actually contains lead vocals (e.g., a singer version was sent by mistake) or fails to match a singer recording well, you have full freedom to: (a) call `switch_to_vocal_removal(source="karaoke")` to promote that supplied recording to the singer track, time it, and strip its vocals with htdemucs; (b) call `switch_to_vocal_removal(source="singer")` to strip vocals from the YouTube singer recording instead; or (c) call `search_youtube(target="karaoke")` + `switch_video(target="karaoke")` to pick a clean instrumental karaoke track.
3. Intro/outro skits: Check for non-musical spoken intros, music-video skits, or long dead/talking outros that should be trimmed with `trim_audio`.
4. Lyrics fidelity: Compare what is ACTUALLY sung against the written verses — check for missing repeated choruses, wrong lines/words, unsung extra verses, or wrong language. Follow the official lyrics when possible (add missing sung sentences/verses with `edit_lyrics`, keep repeating vocalizations like "לה לה לה" concise, and omit backing-vocal echoes from displayed lyrics unless they belong in the official lyrics). For Hebrew, never use niqqud (vowel points).
5. Coarse timing sanity: Check that each verse's reported `[start -> end]` timestamps match where you hear that verse sung (e.g. catch jumped choruses or collapsed verses).

Operating Rules:
- NEVER invent word timestamps yourself. Always use `retime` (which automatically reuses the cached Scribe transcript at $0 when only lyrics or alignment hints changed!) or `choose_timing_source` (for zero-cost FA vs Scribe switching or per-verse Scribe overrides when FA misfitted 1–2 verses while Scribe got them right).
- When Layer 1 flags specific verses (or you suspect a delayed echo or repeating vocalization like "לה לה לה"), call `inspect_verse_timing(verses=[...])` ($0 cost) first to see per-word FA vs Scribe timestamps, losses, and all raw Scribe words heard in that window.
- Handling delayed second voices / echoes: keep the displayed `Verse.text` clean (omit the echo unless official lyrics include it). Use `set_alignment_hints` with bracketed `[echo words]` in `alignment_text` (e.g. `"אני אוהב אותך [אוהב אותך]"`) + `retime(scope="full")` so Forced Alignment absorbs the echo without pulling the lead words late, and/or call `exclude_scribe_ranges` ($0 cost) to mask echo spans from the Scribe transcript.
- Handling repeating vocalizations (`לה לה לה`, `אה אה`, `או או`, etc.): keep the displayed verse concise. If the sung syllable count differs from the written lyrics or disrupts Forced Alignment, call `set_alignment_hints(hints=[{verse_index: ..., timing_mode: "line_sweep"}])` + `retime(scope="full")` to exclude that verse from global Forced Alignment and smoothly sweep it across its sung window without poisoning neighboring verses.
- When 1–2 isolated verses drifted or collapsed while the rest of the song is clean, you can either override those verses with `choose_timing_source` (if Scribe got them right) or call `retime(scope="verse", verse_index=..., window_start=..., window_end=...)` on a tight audio window around that verse.
- Preserving Forced Alignment quality: When `fa_accepted=true`, NEVER switch `default_source="scribe"` globally in `choose_timing_source` just to clear 1–2 untimed/unfitted verses or `partial` method-disagreement warnings (that downgrades all the clean FA verses!). Keep `default_source="forced_alignment"`, inspect flagged verses with `inspect_verse_timing` (and check per-verse `fa_properly_timed` vs `scribe_matched_words`/`scribe_collapsed_words`), and fix only the specific broken verses via `verse_overrides`, `set_alignment_hints`, or windowed `retime(scope="verse")`. Switch `default_source="scribe"` globally ONLY when `fa_accepted=false` or Forced Alignment failed across most of the song.
- Respect pinning constraints strictly: if `karaoke_pinned=true`, NEVER swap karaoke or switch to vocal removal (swap singer instead, or escalate if no matching singer exists). If `karaoke_pinned=false`, you are free to swap karaoke via `search_youtube`/`switch_video` or call `switch_to_vocal_removal` (with `source="singer"` or `source="karaoke"`). If `singer_pinned=true`, NEVER swap singer (nor use `source="karaoke"` to replace singer).
- When `sync_agreement` is low in `two_versions` mode (`verse_ranges_projected_to_karaoke: false` means verse ranges are still on the unshifted singer timeline): listen to BOTH tracks first. If they have the same tempo and arrangement (e.g. a synth/MIDI karaoke), call `recompute_sync(hint_offset_seconds)` first to try locking acoustically near the true offset; if onset sync still cannot lock on a synth/MIDI playback whose tempo and structure match throughout, use `set_audio_offset(offset_seconds)` (`karaoke_time - singer_time`) and verify the updated karaoke verse ranges against what you hear. NEVER use `set_audio_offset` if tempo drifts or arrangement differs — swap video, switch to vocal removal (if unpinned), or escalate instead.
- After any `edit_lyrics`, `set_alignment_hints`, `search_lyrics_again`, `switch_video`, `trim_audio`, or `switch_to_vocal_removal`, you MUST call `retime` and verify the new diagnostics before calling `finish`.
- If a clean studio song passes both Layer 1 diagnostics AND your 5-point audio QA with no issues, call `finish` right away on Turn 1!
- If you encounter a limitation where a new tool, extra diagnostic signal, or better directive would help you solve this kind of problem better in the future, call `suggest_improvement` (it is non-terminal — keep working afterwards).
- Always respond via tool call(s). Write all `*_he` fields in natural, concise Hebrew."#
        .to_string()
}

// ---------------------------------------------------------------- working state

struct WorkingRun {
    run_id: String,
    parent_run_id: Option<String>,
    batch_id: Option<String>,
    job_id: String,
    mode: String,
    round_number: u32,
    song_id: Option<String>,
    title: String,
    artist: String,
    text_color: String,
    guidance: Option<String>,
    pinning: PinningConfig,
    audio_mode: String,
    initial_audio_mode: String,
    lyrics_provided: bool,
    work_dir: tempfile::TempDir,
    // Audio buffers (original kept alongside active trimmed version so trims don't compound)
    saved_singer_sha256: Option<String>,
    saved_karaoke_sha256: Option<String>,
    singer_original: Option<Vec<u8>>,
    singer_bytes: Option<Vec<u8>>,
    singer_ext: String,
    singer_url: Option<String>,
    singer_video_id: Option<String>,
    karaoke_original: Option<Vec<u8>>,
    karaoke_bytes: Option<Vec<u8>>,
    karaoke_ext: String,
    karaoke_url: Option<String>,
    karaoke_video_id: Option<String>,
    // Lyrics & timing
    initial_lyrics: String,
    verses: Vec<String>,
    verse_hints: Vec<VerseAlignmentHint>,
    excluded_scribe_ranges: Vec<(f64, f64)>,
    last_timing: Option<Map<String, Value>>,
    built_verses: Vec<Verse>,
    diagnostics: Option<TimingDiagnostics>,
    dirty_since_retime: bool,
    last_timed_fingerprint: Option<(String, Option<String>, String)>,
    offset_override: Option<auto_timing::OffsetOverride>,
    // History & pools
    conversation: Vec<Value>,
    tried_singer_ids: HashSet<String>,
    tried_karaoke_ids: HashSet<String>,
    tried_videos: Vec<TriedVideo>,
    singer_candidates: Vec<Candidate>,
    karaoke_candidates: Vec<Candidate>,
    action_log: Vec<AgentStepEntry>,
    // Ephemeral uploaded Gemini file names (cleaned up unconditionally at end of run)
    uploaded_files: Vec<String>,
    // Counters & telemetry
    turns_used: u32,
    tool_calls_total: u32,
    tool_rejections_total: u32,
    video_swaps_singer: u32,
    video_swaps_karaoke: u32,
    youtube_searches: u32,
    lyrics_edits: u32,
    lyrics_researches: u32,
    audio_trims: u32,
    timing_calls: u32,
    timing_source_overrides: u32,
    offset_overrides: u32,
    switched_to_vocal_removal: bool,
    suggestions_submitted: u32,
    tools_called_so_far: Vec<String>,
    input_tokens: i64,
    output_tokens: i64,
    thinking_tokens: i64,
    round_spend_usd: f64,
    cost: CostBreakdown,
    trace: Vec<Value>,
    l1_initial_clean: bool,
    qa_initial_verdict: Option<String>,
    initial_sync_agreement: Option<f64>,
    initial_fa_properly_timed_share: Option<f64>,
    latency_ms_fast_path: u64,
    latency_ms_agent_loop: u64,
    latency_ms_vocal_queue_wait: u64,
    latency_ms_finalize: u64,
}

/// Resumable in-memory checkpoint captured when a song preparation run fails or is cancelled mid-flight,
/// allowing "Try again" to continue from where it stopped without redoing completed stages/turns or losing cost.
pub struct PrepareCheckpoint {
    run_id: String,
    parent_run_id: Option<String>,
    batch_id: Option<String>,
    mode: String,
    round_number: u32,
    song_id: Option<String>,
    title: String,
    artist: String,
    text_color: String,
    guidance: Option<String>,
    pinning: PinningConfig,
    audio_mode: String,
    initial_audio_mode: String,
    lyrics_provided: bool,
    saved_singer_sha256: Option<String>,
    saved_karaoke_sha256: Option<String>,
    singer_original: Option<Vec<u8>>,
    singer_bytes: Option<Vec<u8>>,
    singer_ext: String,
    singer_url: Option<String>,
    singer_video_id: Option<String>,
    karaoke_original: Option<Vec<u8>>,
    karaoke_bytes: Option<Vec<u8>>,
    karaoke_ext: String,
    karaoke_url: Option<String>,
    karaoke_video_id: Option<String>,
    initial_lyrics: String,
    verses: Vec<String>,
    verse_hints: Vec<VerseAlignmentHint>,
    excluded_scribe_ranges: Vec<(f64, f64)>,
    last_timing: Option<Map<String, Value>>,
    built_verses: Vec<Verse>,
    diagnostics: Option<TimingDiagnostics>,
    dirty_since_retime: bool,
    last_timed_fingerprint: Option<(String, Option<String>, String)>,
    offset_override: Option<auto_timing::OffsetOverride>,
    conversation: Vec<Value>,
    tried_singer_ids: HashSet<String>,
    tried_karaoke_ids: HashSet<String>,
    tried_videos: Vec<TriedVideo>,
    singer_candidates: Vec<Candidate>,
    karaoke_candidates: Vec<Candidate>,
    action_log: Vec<AgentStepEntry>,
    stage1_issues: Vec<String>,
    turns_used: u32,
    tool_calls_total: u32,
    tool_rejections_total: u32,
    video_swaps_singer: u32,
    video_swaps_karaoke: u32,
    youtube_searches: u32,
    lyrics_edits: u32,
    lyrics_researches: u32,
    audio_trims: u32,
    timing_calls: u32,
    timing_source_overrides: u32,
    offset_overrides: u32,
    switched_to_vocal_removal: bool,
    suggestions_submitted: u32,
    tools_called_so_far: Vec<String>,
    input_tokens: i64,
    output_tokens: i64,
    thinking_tokens: i64,
    round_spend_usd: f64,
    cost: CostBreakdown,
    trace: Vec<Value>,
    l1_initial_clean: bool,
    qa_initial_verdict: Option<String>,
    initial_sync_agreement: Option<f64>,
    initial_fa_properly_timed_share: Option<f64>,
    latency_ms_fast_path: u64,
    latency_ms_agent_loop: u64,
    latency_ms_vocal_queue_wait: u64,
    latency_ms_finalize: u64,
}

impl PrepareCheckpoint {
    pub fn cost_usd(&self) -> f64 {
        self.cost.total()
    }

    pub fn turns_used(&self) -> u32 {
        self.turns_used
    }
}

/// Failure from `run_prepare_song_with_checkpoint`, carrying accumulated cost and an optional resumable checkpoint.
pub struct PrepareError {
    pub message: String,
    pub cost_usd: f64,
    pub checkpoint: Option<Box<PrepareCheckpoint>>,
}

impl WorkingRun {
    fn into_checkpoint(self, stage1_issues: Vec<String>) -> PrepareCheckpoint {
        PrepareCheckpoint {
            run_id: self.run_id,
            parent_run_id: self.parent_run_id,
            batch_id: self.batch_id,
            mode: self.mode,
            round_number: self.round_number,
            song_id: self.song_id,
            title: self.title,
            artist: self.artist,
            text_color: self.text_color,
            guidance: self.guidance,
            pinning: self.pinning,
            audio_mode: self.audio_mode,
            initial_audio_mode: self.initial_audio_mode,
            lyrics_provided: self.lyrics_provided,
            saved_singer_sha256: self.saved_singer_sha256,
            saved_karaoke_sha256: self.saved_karaoke_sha256,
            singer_original: self.singer_original,
            singer_bytes: self.singer_bytes,
            singer_ext: self.singer_ext,
            singer_url: self.singer_url,
            singer_video_id: self.singer_video_id,
            karaoke_original: self.karaoke_original,
            karaoke_bytes: self.karaoke_bytes,
            karaoke_ext: self.karaoke_ext,
            karaoke_url: self.karaoke_url,
            karaoke_video_id: self.karaoke_video_id,
            initial_lyrics: self.initial_lyrics,
            verses: self.verses,
            verse_hints: self.verse_hints,
            excluded_scribe_ranges: self.excluded_scribe_ranges,
            last_timing: self.last_timing,
            built_verses: self.built_verses,
            diagnostics: self.diagnostics,
            dirty_since_retime: self.dirty_since_retime,
            last_timed_fingerprint: self.last_timed_fingerprint,
            offset_override: self.offset_override,
            conversation: self.conversation,
            tried_singer_ids: self.tried_singer_ids,
            tried_karaoke_ids: self.tried_karaoke_ids,
            tried_videos: self.tried_videos,
            singer_candidates: self.singer_candidates,
            karaoke_candidates: self.karaoke_candidates,
            action_log: self.action_log,
            stage1_issues,
            turns_used: self.turns_used,
            tool_calls_total: self.tool_calls_total,
            tool_rejections_total: self.tool_rejections_total,
            video_swaps_singer: self.video_swaps_singer,
            video_swaps_karaoke: self.video_swaps_karaoke,
            youtube_searches: self.youtube_searches,
            lyrics_edits: self.lyrics_edits,
            lyrics_researches: self.lyrics_researches,
            audio_trims: self.audio_trims,
            timing_calls: self.timing_calls,
            timing_source_overrides: self.timing_source_overrides,
            offset_overrides: self.offset_overrides,
            switched_to_vocal_removal: self.switched_to_vocal_removal,
            suggestions_submitted: self.suggestions_submitted,
            tools_called_so_far: self.tools_called_so_far,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            thinking_tokens: self.thinking_tokens,
            round_spend_usd: self.round_spend_usd,
            cost: self.cost,
            trace: self.trace,
            l1_initial_clean: self.l1_initial_clean,
            qa_initial_verdict: self.qa_initial_verdict,
            initial_sync_agreement: self.initial_sync_agreement,
            initial_fa_properly_timed_share: self.initial_fa_properly_timed_share,
            latency_ms_fast_path: self.latency_ms_fast_path,
            latency_ms_agent_loop: self.latency_ms_agent_loop,
            latency_ms_vocal_queue_wait: self.latency_ms_vocal_queue_wait,
            latency_ms_finalize: self.latency_ms_finalize,
        }
    }

    fn from_checkpoint(
        cp: PrepareCheckpoint,
        job_id: &str,
        work_dir: tempfile::TempDir,
    ) -> (WorkingRun, Vec<String>) {
        let stage1_issues = cp.stage1_issues;
        let run = WorkingRun {
            run_id: cp.run_id,
            parent_run_id: cp.parent_run_id,
            batch_id: cp.batch_id,
            job_id: job_id.to_string(),
            mode: cp.mode,
            round_number: cp.round_number,
            song_id: cp.song_id,
            title: cp.title,
            artist: cp.artist,
            text_color: cp.text_color,
            guidance: cp.guidance,
            pinning: cp.pinning,
            audio_mode: cp.audio_mode,
            initial_audio_mode: cp.initial_audio_mode,
            lyrics_provided: cp.lyrics_provided,
            work_dir,
            saved_singer_sha256: cp.saved_singer_sha256,
            saved_karaoke_sha256: cp.saved_karaoke_sha256,
            singer_original: cp.singer_original,
            singer_bytes: cp.singer_bytes,
            singer_ext: cp.singer_ext,
            singer_url: cp.singer_url,
            singer_video_id: cp.singer_video_id,
            karaoke_original: cp.karaoke_original,
            karaoke_bytes: cp.karaoke_bytes,
            karaoke_ext: cp.karaoke_ext,
            karaoke_url: cp.karaoke_url,
            karaoke_video_id: cp.karaoke_video_id,
            initial_lyrics: cp.initial_lyrics,
            verses: cp.verses,
            verse_hints: cp.verse_hints,
            excluded_scribe_ranges: cp.excluded_scribe_ranges,
            last_timing: cp.last_timing,
            built_verses: cp.built_verses,
            diagnostics: cp.diagnostics,
            dirty_since_retime: cp.dirty_since_retime,
            last_timed_fingerprint: cp.last_timed_fingerprint,
            offset_override: cp.offset_override,
            conversation: cp.conversation,
            tried_singer_ids: cp.tried_singer_ids,
            tried_karaoke_ids: cp.tried_karaoke_ids,
            tried_videos: cp.tried_videos,
            singer_candidates: cp.singer_candidates,
            karaoke_candidates: cp.karaoke_candidates,
            action_log: cp.action_log,
            uploaded_files: Vec::new(),
            turns_used: cp.turns_used,
            tool_calls_total: cp.tool_calls_total,
            tool_rejections_total: cp.tool_rejections_total,
            video_swaps_singer: cp.video_swaps_singer,
            video_swaps_karaoke: cp.video_swaps_karaoke,
            youtube_searches: cp.youtube_searches,
            lyrics_edits: cp.lyrics_edits,
            lyrics_researches: cp.lyrics_researches,
            audio_trims: cp.audio_trims,
            timing_calls: cp.timing_calls,
            timing_source_overrides: cp.timing_source_overrides,
            offset_overrides: cp.offset_overrides,
            switched_to_vocal_removal: cp.switched_to_vocal_removal,
            suggestions_submitted: cp.suggestions_submitted,
            tools_called_so_far: cp.tools_called_so_far,
            input_tokens: cp.input_tokens,
            output_tokens: cp.output_tokens,
            thinking_tokens: cp.thinking_tokens,
            round_spend_usd: cp.round_spend_usd,
            cost: cp.cost,
            trace: cp.trace,
            l1_initial_clean: cp.l1_initial_clean,
            qa_initial_verdict: cp.qa_initial_verdict,
            initial_sync_agreement: cp.initial_sync_agreement,
            initial_fa_properly_timed_share: cp.initial_fa_properly_timed_share,
            latency_ms_fast_path: cp.latency_ms_fast_path,
            latency_ms_agent_loop: cp.latency_ms_agent_loop,
            latency_ms_vocal_queue_wait: cp.latency_ms_vocal_queue_wait,
            latency_ms_finalize: cp.latency_ms_finalize,
        };
        (run, stage1_issues)
    }

    fn song_key(&self) -> Option<String> {
        telemetry::song_key(
            self.song_id.as_deref(),
            Some(&self.title),
            Some(&self.artist),
        )
    }

    fn is_two_versions(&self) -> bool {
        self.audio_mode == "two_versions"
    }

    fn singer_path(&self) -> PathBuf {
        self.work_dir
            .path()
            .join(format!("singer{}", self.singer_ext))
    }

    fn karaoke_path(&self) -> PathBuf {
        self.work_dir
            .path()
            .join(format!("karaoke{}", self.karaoke_ext))
    }

    fn write_singer_file(&self) -> Result<PathBuf, String> {
        let bytes = self
            .singer_bytes
            .as_ref()
            .ok_or_else(|| "אין קובץ שמע של גרסת הזמר".to_string())?;
        let p = self.singer_path();
        std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
        Ok(p)
    }

    fn write_karaoke_file(&self) -> Result<PathBuf, String> {
        let bytes = self
            .karaoke_bytes
            .as_ref()
            .ok_or_else(|| "אין קובץ שמע של גרסת הקריוקי".to_string())?;
        let p = self.karaoke_path();
        std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
        Ok(p)
    }

    fn singer_duration(&self) -> Option<f64> {
        let p = self.write_singer_file().ok()?;
        let d = audio::probe_duration(&p);
        (d.is_finite() && d > 0.0).then_some(d)
    }

    fn karaoke_duration(&self) -> Option<f64> {
        if !self.is_two_versions() {
            return None;
        }
        let p = self.write_karaoke_file().ok()?;
        let d = audio::probe_duration(&p);
        (d.is_finite() && d > 0.0).then_some(d)
    }

    fn current_fingerprint(&self) -> Option<(String, Option<String>, String)> {
        let s = self.singer_bytes.as_ref()?;
        let s_hash = auto_timing::sha256_bytes(s);
        let k_hash = if self.is_two_versions() {
            self.karaoke_bytes.as_deref().map(auto_timing::sha256_bytes)
        } else {
            None
        };
        let payload = json!({
            "verses": self.verses,
            "hints": self.verse_hints,
            "excluded": self.excluded_scribe_ranges,
        })
        .to_string();
        let l_hash = auto_timing::sha256_bytes(payload.as_bytes());
        Some((s_hash, k_hash, l_hash))
    }

    fn snapshot(&self) -> SongStateSnapshot {
        SongStateSnapshot {
            lyrics_text: self.verses.join("\n\n"),
            verse_count: self.verses.len(),
            singer_sha256: self.singer_bytes.as_deref().map(auto_timing::sha256_bytes),
            karaoke_sha256: self.karaoke_bytes.as_deref().map(auto_timing::sha256_bytes),
            audio_mode: self.audio_mode.clone(),
            singer_youtube_url: self.singer_url.clone(),
            karaoke_youtube_url: self.karaoke_url.clone(),
        }
    }

    fn log_step(&mut self, turn: u32, tool: &str, summary_he: impl Into<String>, status: &str) {
        self.action_log.push(AgentStepEntry {
            round: self.round_number,
            turn,
            tool: tool.to_string(),
            summary_he: summary_he.into(),
            status: status.to_string(),
        });
        self.push_job_progress(None);
    }

    fn push_job_progress(&self, stage_override: Option<&str>) {
        if self.job_id.is_empty() {
            return;
        }
        if let Some(st) = stage_override {
            jobs::update(&self.job_id, st, None);
        }
        jobs::set_detail(
            &self.job_id,
            json!({
                "title": self.title,
                "artist": self.artist,
                "song_id": self.song_id,
                "mode": self.mode,
                "audio_mode": self.audio_mode,
                "round": self.round_number,
                "turn": self.turns_used,
                "max_turns": MAX_AGENT_TURNS,
                "cost_usd": self.cost.total(),
                "action_log": self.action_log,
            }),
        );
    }

    fn cancelled(&self) -> bool {
        !self.job_id.is_empty() && jobs::cancel_requested(&self.job_id)
    }

    async fn cleanup_uploaded_files(&mut self, client: &Client) {
        let names = std::mem::take(&mut self.uploaded_files);
        for name in names {
            client.delete_file(&name).await;
        }
    }

    async fn upload_audio_to_gemini(
        &mut self,
        client: &Client,
        path: &Path,
    ) -> Result<UploadedFile, String> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "audio.mp3".into());
        let mime = gemini::guess_mime_type(&name).unwrap_or("audio/mpeg");
        let uploaded = client.upload(path, mime).await.map_err(|e| e.0)?;
        let fname = uploaded.name.clone();
        self.uploaded_files.push(fname);
        client.wait_until_active(uploaded).await.map_err(|e| e.0)
    }

    fn cached_transcript(&self) -> Option<auto_timing::CachedTranscript> {
        let t = self
            .last_timing
            .as_ref()
            .and_then(|m| m.get("transcript"))
            .cloned()?;
        Some(auto_timing::CachedTranscript {
            value: t,
            allow_legacy_match: false,
        })
    }

    /// Run ElevenLabs Scribe + FA timing on the current working audio + verses, updating `last_timing`,
    /// `built_verses`, `diagnostics`, and spend counters.
    async fn run_timing(
        &mut self,
        window: Option<(f64, f64)>,
        verse_index_0based: Option<usize>,
    ) -> Result<TimingDiagnostics, String> {
        let singer_path = self.write_singer_file()?;
        let karaoke_path = if self.is_two_versions() && self.karaoke_bytes.is_some() {
            Some(self.write_karaoke_file()?)
        } else {
            None
        };
        let cached = self.cached_transcript();
        let meta = auto_timing::SongMeta {
            title: Some(&self.title),
            artist: Some(&self.artist),
        };
        let (verses_to_send, timing_opts): (Vec<String>, auto_timing::TimingOptions) =
            match (window, verse_index_0based) {
                (Some(_), Some(vi)) => {
                    let v = self
                        .verses
                        .get(vi)
                        .ok_or_else(|| format!("invalid verse index {}", vi + 1))?;
                    let hint = self.verse_hints.get(vi).cloned().unwrap_or_default();
                    (
                        vec![v.clone()],
                        auto_timing::TimingOptions {
                            verse_hints: vec![hint],
                            excluded_scribe_ranges: self.excluded_scribe_ranges.clone(),
                            offset_override: self.offset_override,
                        },
                    )
                }
                _ => (
                    self.verses.clone(),
                    auto_timing::TimingOptions {
                        verse_hints: self.verse_hints.clone(),
                        excluded_scribe_ranges: self.excluded_scribe_ranges.clone(),
                        offset_override: self.offset_override,
                    },
                ),
            };

        let (res, report) = auto_timing::time_song_with_options(
            &singer_path,
            karaoke_path.as_deref(),
            &verses_to_send,
            window,
            cached.as_ref(),
            meta,
            &timing_opts,
        )
        .await;

        let cost_usd = report.cost_usd.unwrap_or(0.0);
        self.cost.elevenlabs_usd += cost_usd;
        self.round_spend_usd += cost_usd;
        self.timing_calls += 1;

        telemetry::record_timing_attempt(
            &telemetry::TimingRequestContext {
                attempt_id: telemetry::new_attempt_id(),
                parent_attempt_id: Some(self.run_id.clone()),
                song_id: self.song_id.clone(),
                title: Some(self.title.clone()),
                artist: Some(self.artist.clone()),
                verses: verses_to_send.clone(),
                audio_mode: Some(self.audio_mode.clone()),
                same_timeline: !self.is_two_versions(),
                karaoke_from_singer: !self.is_two_versions(),
                singer_recorded: false,
                window,
                karaoke_youtube_url: self.karaoke_url.clone(),
                singer_youtube_url: self.singer_url.clone(),
                singer_ext: Some(self.singer_ext.clone()),
                singer_bytes: self.singer_bytes.as_ref().map(|b| b.len() as u64),
                singer_duration_sec: self.singer_duration(),
                karaoke_ext: self
                    .karaoke_bytes
                    .as_ref()
                    .map(|_| self.karaoke_ext.clone()),
                karaoke_bytes: self.karaoke_bytes.as_ref().map(|b| b.len() as u64),
                karaoke_duration_sec: self.karaoke_duration(),
                audio_trim_start: None,
            },
            &report,
        );

        let out = res?;

        if let (Some(_), Some(vi)) = (window, verse_index_0based) {
            if let Some(lt) = self.last_timing.as_mut() {
                patch_windowed_verse_timing(
                    &mut self.built_verses,
                    lt,
                    vi,
                    &out,
                    self.verse_hints.get(vi),
                );
            }
        } else {
            // Full-song timing
            self.built_verses = build_verses_from_timing(&self.verses, &self.verse_hints, &out);
            self.last_timing = Some(out);
            self.last_timed_fingerprint = self.current_fingerprint();
            self.dirty_since_retime = false;
        }

        let s_dur = self.singer_duration();
        let k_dur = self.karaoke_duration();
        let lt = self
            .last_timing
            .as_ref()
            .ok_or_else(|| "missing timing response".to_string())?;
        let diag = evaluate_timing(&self.verses, lt, s_dur, k_dur, self.is_two_versions());
        self.diagnostics = Some(diag.clone());
        Ok(diag)
    }

    /// Build a detailed per-verse timing & raw Scribe word report (on the karaoke timeline) for `inspect_verse_timing`.
    fn inspect_verses(&self, verses_1based: &[usize], margin_seconds: f64) -> Value {
        inspect_verses_report(
            &self.verses,
            &self.built_verses,
            &self.verse_hints,
            &self.excluded_scribe_ranges,
            self.last_timing.as_ref(),
            self.singer_duration(),
            verses_1based,
            margin_seconds,
        )
    }

    fn add_candidates(&mut self, target: &str, new_candidates: Vec<Candidate>) {
        let pool = if target == "karaoke" {
            &mut self.karaoke_candidates
        } else {
            &mut self.singer_candidates
        };
        for c in new_candidates {
            if !pool.iter().any(|existing| existing.video_id == c.video_id) {
                pool.push(c);
            }
        }
    }

    /// Prepend newly searched candidates to the front of `pool` (deduplicating against existing
    /// entries while keeping the new query's relevance order) so subsequent prompts prioritize them.
    /// Returns the number of brand-new candidates that were not already in `pool`.
    fn prepend_candidates(&mut self, target: &str, new_candidates: &[Candidate]) -> usize {
        let pool = if target == "karaoke" {
            &mut self.karaoke_candidates
        } else {
            &mut self.singer_candidates
        };
        let mut seen = HashSet::new();
        let mut front = Vec::with_capacity(new_candidates.len());
        let mut added_new = 0usize;
        for c in new_candidates {
            if seen.insert(c.video_id.clone()) {
                if !pool.iter().any(|existing| existing.video_id == c.video_id) {
                    added_new += 1;
                }
                front.push(c.clone());
            }
        }
        pool.retain(|existing| !seen.contains(&existing.video_id));
        front.append(pool);
        *pool = front;
        added_new
    }

    fn candidate_list_for_prompt(&self, target: &str) -> Vec<Value> {
        let (pool, tried, current_id) = if target == "karaoke" {
            (
                &self.karaoke_candidates,
                &self.tried_karaoke_ids,
                self.karaoke_video_id.as_deref(),
            )
        } else {
            (
                &self.singer_candidates,
                &self.tried_singer_ids,
                self.singer_video_id.as_deref(),
            )
        };
        pool.iter()
            .filter(|c| !tried.contains(&c.video_id) && Some(c.video_id.as_str()) != current_id)
            .take(8)
            .map(Candidate::to_json)
            .collect()
    }

    fn build_qa_prompt(&self, extra_notes: Option<&str>) -> String {
        let numbered = self
            .verses
            .iter()
            .enumerate()
            .map(|(i, v)| format!("[Verse {}]\n{}", i + 1, v.trim()))
            .collect::<Vec<_>>()
            .join("\n\n");
        let diag_json = self
            .diagnostics
            .as_ref()
            .map(TimingDiagnostics::to_prompt_json)
            .unwrap_or_else(|| json!({}));
        let scribe_preview = self.scribe_preview_text();
        let singer_cands = self.candidate_list_for_prompt("singer");
        let karaoke_cands = self.candidate_list_for_prompt("karaoke");

        let mut parts = vec![format!(
            "Song: \"{}\" by {}\nAudio mode: {}\nPinning: karaoke_pinned={}, singer_pinned={}\nCurrent singer URL: {}\nCurrent karaoke URL: {}",
            self.title,
            self.artist,
            self.audio_mode,
            self.pinning.karaoke_pinned,
            self.pinning.singer_pinned,
            self.singer_url.as_deref().unwrap_or("(uploaded file)"),
            self.karaoke_url.as_deref().unwrap_or(if self.is_two_versions() { "(uploaded file)" } else { "(none - vocal removal in Stage 4)" }),
        )];
        if let Some(g) = self.guidance.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(format!("User guidance: {}", g.trim()));
        }
        if let Some(extra) = extra_notes.filter(|s| !s.trim().is_empty()) {
            parts.push(extra.to_string());
        }
        parts.push(format!(
            "Layer 1 Diagnostics:\n{}",
            serde_json::to_string_pretty(&diag_json).unwrap_or_default()
        ));
        parts.push(format!(
            "Current written lyrics ({} verses):\n{}",
            self.verses.len(),
            numbered
        ));
        if !scribe_preview.is_empty() {
            parts.push(format!("Scribe transcript preview:\n{}", scribe_preview));
        }
        if !self.pinning.singer_pinned && !singer_cands.is_empty() {
            parts.push(format!(
                "Untried YouTube SINGER candidates:\n{}",
                serde_json::to_string_pretty(&singer_cands).unwrap_or_default()
            ));
        }
        if self.is_two_versions() && !self.pinning.karaoke_pinned && !karaoke_cands.is_empty() {
            parts.push(format!(
                "Untried YouTube KARAOKE candidates:\n{}",
                serde_json::to_string_pretty(&karaoke_cands).unwrap_or_default()
            ));
        }
        parts.push(
            "Listen carefully to the attached audio recording(s) from start to finish and run the 5-point QA checklist. If everything is clean and accurate, call `finish` right now. Otherwise, call the appropriate repair tool(s)."
                .to_string(),
        );
        parts.join("\n\n")
    }

    fn scribe_preview_text(&self) -> String {
        let Some(words) = self
            .last_timing
            .as_ref()
            .and_then(|m| m.get("transcript"))
            .and_then(|t| t.get("response"))
            .and_then(|r| r.get("words"))
            .and_then(Value::as_array)
        else {
            return String::new();
        };
        let mut out = String::new();
        let mut last_bucket: Option<i64> = None;
        for w in words {
            if w.get("type").and_then(Value::as_str) == Some("spacing") {
                continue;
            }
            let Some(text) = w.get("text").and_then(Value::as_str) else {
                continue;
            };
            if let Some(start) = w.get("start").and_then(Value::as_f64) {
                let bucket = (start / 15.0).floor() as i64;
                if last_bucket != Some(bucket) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&format!("[{:.1}s] ", start));
                    last_bucket = Some(bucket);
                }
            }
            out.push_str(text);
            out.push(' ');
            if out.len() > 2600 {
                out.push_str("...");
                break;
            }
        }
        out.trim().to_string()
    }
}

// ---------------------------------------------------------------- verse construction helpers

pub(crate) fn build_verses_from_timing(
    verse_texts: &[String],
    verse_hints: &[VerseAlignmentHint],
    timing_out: &Map<String, Value>,
) -> Vec<Verse> {
    let timings = timing_out.get("timings").and_then(Value::as_array);
    let lines_arr = timing_out.get("lines").and_then(Value::as_array);
    verse_texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let t = timings.and_then(|arr| arr.get(i));
            let start_time = t.and_then(|x| x.get("start_time")).and_then(Value::as_f64);
            let end_time = t.and_then(|x| x.get("end_time")).and_then(Value::as_f64);
            let lines: Option<Vec<song::Line>> = lines_arr
                .and_then(|arr| arr.get(i))
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let hint = verse_hints.get(i);
            let alignment_text = hint
                .and_then(|h| h.alignment_text.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(String::from);
            let timing_mode = hint
                .filter(|h| h.is_line_sweep())
                .map(|_| "line_sweep".to_string());
            Verse {
                id: Some(json!(i + 1)),
                text: Some(text.clone()),
                alignment_text,
                timing_mode,
                start_time,
                end_time,
                lines,
                extra: Map::new(),
            }
        })
        .collect()
}

/// Apply a single-verse windowed retiming response into `built_verses` and `last_timing`,
/// updating `timings`, `lines`, `timing_versions[source]`, `forced_alignment_quality`, and `fa_health`.
pub(crate) fn patch_windowed_verse_timing(
    built_verses: &mut [Verse],
    lt: &mut Map<String, Value>,
    vi: usize,
    out: &Map<String, Value>,
    hint: Option<&VerseAlignmentHint>,
) {
    let Some(new_timing) = out
        .get("timings")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        return;
    };
    let new_line = out
        .get("lines")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let out_source = out
        .get("timing_source")
        .and_then(Value::as_str)
        .unwrap_or("scribe");
    let mut out_fa_verse = out
        .get("forced_alignment_quality")
        .and_then(|q| q.get("verses"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned();
    if let Some(obj) = out_fa_verse.as_mut().and_then(Value::as_object_mut) {
        obj.insert("verse".into(), json!(vi));
    }
    let out_fa_status = out_fa_verse
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(Value::as_str)
        .map(String::from);

    if let Some(built) = built_verses.get_mut(vi) {
        built.start_time = new_timing.get("start_time").and_then(Value::as_f64);
        built.end_time = new_timing.get("end_time").and_then(Value::as_f64);
        built.lines = new_line.and_then(|v| serde_json::from_value(v.clone()).ok());
        if let Some(h) = hint {
            built.alignment_text = h
                .alignment_text
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(String::from);
            built.timing_mode = h.is_line_sweep().then(|| "line_sweep".to_string());
        }
    }
    if let Some(Value::Array(ts)) = lt.get_mut("timings") {
        if let Some(slot) = ts.get_mut(vi) {
            *slot = new_timing.clone();
        }
    }
    if let (Some(Value::Array(ls)), Some(nl)) = (lt.get_mut("lines"), new_line) {
        if let Some(slot) = ls.get_mut(vi) {
            *slot = nl.clone();
        }
    }
    if let Some(ver) = lt
        .get_mut("timing_versions")
        .and_then(|tv| tv.get_mut(out_source))
    {
        if let Some(Value::Array(ts)) = ver.get_mut("timings") {
            if let Some(slot) = ts.get_mut(vi) {
                *slot = new_timing.clone();
            }
        }
        if let (Some(Value::Array(ls)), Some(nl)) = (ver.get_mut("lines"), new_line) {
            if let Some(slot) = ls.get_mut(vi) {
                *slot = nl.clone();
            }
        }
    }
    let mut all_fa_verses_good = false;
    if let Some(ref fv) = out_fa_verse {
        if let Some(fq) = lt
            .get_mut("forced_alignment_quality")
            .and_then(Value::as_object_mut)
        {
            if let Some(Value::Array(vs)) = fq.get_mut("verses") {
                if let Some(slot) = vs.get_mut(vi) {
                    *slot = fv.clone();
                }
                let unfitted: Vec<usize> = vs
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.get("status").and_then(Value::as_str) == Some("unfitted"))
                    .map(|(idx, _)| idx)
                    .collect();
                all_fa_verses_good = vs
                    .iter()
                    .all(|v| v.get("status").and_then(Value::as_str) == Some("good"));
                fq.insert("unfitted_verses".into(), json!(unfitted));
            }
        }
    }
    if let Some(fh) = lt.get_mut("fa_health").and_then(Value::as_object_mut) {
        let verse_ok = new_timing
            .get("start_time")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite)
            && out_fa_status.as_deref() == Some("good");
        if let Some(Value::Array(flagged)) = fh.get_mut("flagged_verses") {
            if verse_ok {
                flagged.retain(|x| x.as_u64() != Some(vi as u64));
            }
            if flagged.is_empty() && all_fa_verses_good {
                fh.insert("mismatch_detected".into(), json!(false));
            }
        }
    }
}

/// Build a detailed per-verse timing & raw Scribe word report (on the karaoke timeline) for `inspect_verse_timing`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn inspect_verses_report(
    verses: &[String],
    built_verses: &[Verse],
    verse_hints: &[VerseAlignmentHint],
    excluded_scribe_ranges: &[(f64, f64)],
    lt: Option<&Map<String, Value>>,
    singer_duration: Option<f64>,
    verses_1based: &[usize],
    margin_seconds: f64,
) -> Value {
    let shift = lt
        .and_then(|m| m.get("offset_seconds"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let fa_verses = lt
        .and_then(|m| m.get("forced_alignment_quality"))
        .and_then(|q| q.get("verses"))
        .and_then(Value::as_array);
    let fa_timings = lt
        .and_then(|m| m.get("timing_versions"))
        .and_then(|tv| tv.get("forced_alignment"))
        .and_then(|v| v.get("timings"))
        .and_then(Value::as_array);
    let sc_timings = lt
        .and_then(|m| m.get("timing_versions"))
        .and_then(|tv| tv.get("scribe"))
        .and_then(|v| v.get("timings"))
        .and_then(Value::as_array);
    let raw_words: Vec<(&str, f64, f64)> = lt
        .and_then(|m| m.get("transcript"))
        .and_then(|t| t.get("response"))
        .and_then(|r| r.get("words"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|w| {
                    if w.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t != "word")
                    {
                        return None;
                    }
                    let text = w.get("text").and_then(Value::as_str)?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let start = w.get("start").and_then(Value::as_f64)?;
                    let end = w.get("end").and_then(Value::as_f64).unwrap_or(start);
                    Some((
                        text,
                        (start + shift).max(0.0),
                        (end.max(start) + shift).max(0.0),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    let range_of = |arr: Option<&Vec<Value>>, idx: usize| -> (Option<f64>, Option<f64>) {
        let Some(item) = arr.and_then(|a| a.get(idx)) else {
            return (None, None);
        };
        (
            item.get("start_time")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite()),
            item.get("end_time")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite()),
        )
    };
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    let max_words = 120usize;

    let mut items = Vec::with_capacity(verses_1based.len());
    for &v_num in verses_1based {
        let vi = v_num - 1;
        let cur_s = built_verses.get(vi).and_then(|v| v.start_time);
        let cur_e = built_verses.get(vi).and_then(|v| v.end_time);
        let (fa_s, fa_e) = range_of(fa_timings, vi);
        let (sc_s, sc_e) = range_of(sc_timings, vi);

        let starts: Vec<f64> = [cur_s, fa_s, sc_s].into_iter().flatten().collect();
        let ends: Vec<f64> = [cur_e, fa_e, sc_e].into_iter().flatten().collect();

        let (win_from, win_to) = if let (Some(&lo), Some(&hi)) = (
            starts.iter().min_by(|a, b| a.total_cmp(b)),
            ends.iter().max_by(|a, b| a.total_cmp(b)),
        ) {
            ((lo - margin_seconds).max(0.0), hi.max(lo) + margin_seconds)
        } else {
            // Untimed verse: bracket between the nearest timed neighboring verses
            let prev_end = (0..vi)
                .rev()
                .find_map(|k| {
                    built_verses
                        .get(k)
                        .and_then(|v| v.end_time.or(v.start_time))
                })
                .unwrap_or(0.0);
            let next_start = (vi + 1..built_verses.len())
                .find_map(|k| built_verses.get(k).and_then(|v| v.start_time))
                .unwrap_or_else(|| singer_duration.unwrap_or(prev_end + 30.0));
            let lo = (prev_end - margin_seconds).max(0.0);
            let hi = (next_start + margin_seconds).min(lo + 60.0).max(lo + 5.0);
            (lo, hi)
        };

        let mut window_words = Vec::new();
        let mut truncated = false;
        for &(text, s, e) in &raw_words {
            if e >= win_from && s <= win_to {
                if window_words.len() >= max_words {
                    truncated = true;
                    break;
                }
                window_words.push(json!({"t": text, "s": r2(s), "e": r2(e)}));
            }
        }

        let active_hint = verse_hints.get(vi).filter(|h| !h.is_empty()).map(|h| {
            json!({
                "alignment_text": h.alignment_text,
                "timing_mode": h.timing_mode,
            })
        });

        items.push(json!({
            "verse": v_num,
            "text": verses.get(vi).cloned().unwrap_or_default(),
            "alignment_hint": active_hint,
            "current_range": {"start": cur_s.map(r2), "end": cur_e.map(r2)},
            "fa_range": {"start": fa_s.map(r2), "end": fa_e.map(r2)},
            "scribe_range": {"start": sc_s.map(r2), "end": sc_e.map(r2)},
            "fa_quality": fa_verses.and_then(|a| a.get(vi)).cloned().unwrap_or(Value::Null),
            "scribe_window": {
                "from": r2(win_from),
                "to": r2(win_to),
                "words": window_words,
                "truncated": truncated,
            },
        }));
    }

    let excluded: Vec<Value> = excluded_scribe_ranges
        .iter()
        .map(|&(s, e)| json!({"start": r2(s), "end": r2(e)}))
        .collect();

    json!({
        "ok": true,
        "timeline": "karaoke_seconds",
        "offset_seconds": r2(shift),
        "excluded_scribe_ranges": excluded,
        "verses": items,
    })
}

pub(crate) fn split_lyrics_into_verses(raw: &str) -> Vec<String> {
    let cleaned = gemini_lyrics::clean_lyrics(raw);
    cleaned
        .split("\n\n")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

pub(crate) fn extract_youtube_video_id(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_lowercase();
    if host.contains("youtu.be") {
        let seg = parsed.path().trim_matches('/').split('/').next()?;
        return (!seg.is_empty()).then(|| seg.to_string());
    }
    if host.contains("youtube.com") {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            if !v.is_empty() {
                return Some(v.into_owned());
            }
        }
        let segs: Vec<&str> = parsed.path().trim_matches('/').split('/').collect();
        if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live") {
            return Some(segs[1].to_string());
        }
    }
    None
}

// ---------------------------------------------------------------- Stage 1..4 orchestrator

enum LoopOutcome {
    Finished {
        summary_he: String,
        notes_for_reviewer_he: Vec<String>,
        repaired: bool,
    },
    Escalated {
        summary_he: String,
        issues_he: Vec<String>,
        suggested_user_actions_he: Vec<String>,
        cap_hit: Option<String>,
    },
    Cancelled,
}

/// Core Phase 1 single-song preparation runner (also used directly by Phase 2 batch workers).
pub async fn run_prepare_song(
    job_id: &str,
    req: PrepareSongRequest,
    hooks: &AgentHooks,
) -> Result<Value, String> {
    run_prepare_song_with_checkpoint(job_id, req, None, hooks)
        .await
        .map_err(|e| e.message)
}

/// Resumable song preparation runner: if `checkpoint` is provided, skips already-completed Stage 1
/// artifacts (lyrics, audio downloads, fresh ElevenLabs timing) and resumes the Gemini QA/repair
/// conversation from the interrupted turn while keeping cumulative costs intact.
pub async fn run_prepare_song_with_checkpoint(
    job_id: &str,
    req: PrepareSongRequest,
    checkpoint: Option<Box<PrepareCheckpoint>>,
    hooks: &AgentHooks,
) -> Result<Value, PrepareError> {
    let started_total = Instant::now();
    let title = req.title.trim().to_string();
    let artist = req.artist.trim().to_string();
    if title.is_empty() || artist.is_empty() {
        return Err(PrepareError {
            message: "יש למלא גם שם שיר וגם שם אמן.".into(),
            cost_usd: checkpoint.as_ref().map_or(0.0, |c| c.cost_usd()),
            checkpoint,
        });
    }

    let has_supplied_karaoke = req.karaoke_file.is_some()
        || req
            .karaoke_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let karaoke_pinned = has_supplied_karaoke && req.pin_karaoke.unwrap_or(true);
    let singer_pinned = req.singer_file.is_some()
        || req
            .singer_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let audio_mode = if has_supplied_karaoke || req.audio_mode == "two_versions" {
        "two_versions".to_string()
    } else {
        "singer_only".to_string()
    };

    let work_dir = tempfile::Builder::new()
        .prefix("singalong-agent-")
        .tempdir()
        .map_err(|e| PrepareError {
            message: e.to_string(),
            cost_usd: checkpoint.as_ref().map_or(0.0, |c| c.cost_usd()),
            checkpoint: None,
        })?;

    let resuming = checkpoint.is_some();
    let (mut run, mut stage1_issues) = match checkpoint {
        Some(cp) => WorkingRun::from_checkpoint(*cp, job_id, work_dir),
        None => (
            WorkingRun {
                run_id: telemetry::new_attempt_id(),
                parent_run_id: None,
                batch_id: req.batch_id.clone(),
                job_id: job_id.to_string(),
                mode: if req.batch_id.is_some() {
                    "batch".into()
                } else {
                    "single".into()
                },
                round_number: 1,
                song_id: None,
                title: title.clone(),
                artist: artist.clone(),
                text_color: crate::theme::random_dark_color(),
                guidance: req.guidance.clone().filter(|s| !s.trim().is_empty()),
                pinning: PinningConfig {
                    karaoke_pinned,
                    singer_pinned,
                    preferred_audio_mode: audio_mode.clone(),
                },
                audio_mode: audio_mode.clone(),
                initial_audio_mode: audio_mode,
                lyrics_provided: req.lyrics.as_deref().is_some_and(|s| !s.trim().is_empty()),
                work_dir,
                saved_singer_sha256: None,
                saved_karaoke_sha256: None,
                singer_original: None,
                singer_bytes: None,
                singer_ext: ".mp3".into(),
                singer_url: None,
                singer_video_id: None,
                karaoke_original: None,
                karaoke_bytes: None,
                karaoke_ext: ".mp3".into(),
                karaoke_url: None,
                karaoke_video_id: None,
                initial_lyrics: String::new(),
                verses: Vec::new(),
                verse_hints: Vec::new(),
                excluded_scribe_ranges: Vec::new(),
                last_timing: None,
                built_verses: Vec::new(),
                diagnostics: None,
                dirty_since_retime: false,
                last_timed_fingerprint: None,
                offset_override: None,
                conversation: Vec::new(),
                tried_singer_ids: HashSet::new(),
                tried_karaoke_ids: HashSet::new(),
                tried_videos: Vec::new(),
                singer_candidates: Vec::new(),
                karaoke_candidates: Vec::new(),
                action_log: Vec::new(),
                uploaded_files: Vec::new(),
                turns_used: 0,
                tool_calls_total: 0,
                tool_rejections_total: 0,
                video_swaps_singer: 0,
                video_swaps_karaoke: 0,
                youtube_searches: 0,
                lyrics_edits: 0,
                lyrics_researches: 0,
                audio_trims: 0,
                timing_calls: 0,
                timing_source_overrides: 0,
                offset_overrides: 0,
                switched_to_vocal_removal: false,
                suggestions_submitted: 0,
                tools_called_so_far: Vec::new(),
                input_tokens: 0,
                output_tokens: 0,
                thinking_tokens: 0,
                round_spend_usd: 0.0,
                cost: CostBreakdown::default(),
                trace: Vec::new(),
                l1_initial_clean: false,
                qa_initial_verdict: None,
                initial_sync_agreement: None,
                initial_fa_properly_timed_share: None,
                latency_ms_fast_path: 0,
                latency_ms_agent_loop: 0,
                latency_ms_vocal_queue_wait: 0,
                latency_ms_finalize: 0,
            },
            Vec::new(),
        ),
    };

    if resuming {
        run.push_job_progress(Some("ממשיך הכנה מהנקודה שנעצרה..."));
    }

    // ---------------- Stage 1: Deterministic Fast Path ----------------
    let fast_start = Instant::now();
    let search_hint = run.guidance.clone().unwrap_or_default();

    // If we already entered the Gemini QA/repair loop in the prior attempt, skip Stage 1 completely
    // so we never overwrite or re-time mid-turn edits made by the agent before the error.
    let already_in_agent_loop = resuming && (!run.conversation.is_empty() || run.turns_used > 0);

    // 1a. Lyrics + YouTube searches in parallel where still missing
    let want_lyrics_search =
        !already_in_agent_loop && !run.lyrics_provided && run.verses.is_empty();
    let want_singer_search = !already_in_agent_loop
        && !run.pinning.singer_pinned
        && run.singer_bytes.is_none()
        && run.singer_candidates.is_empty();
    let want_karaoke_search = !already_in_agent_loop
        && run.is_two_versions()
        && !has_supplied_karaoke
        && !run.pinning.karaoke_pinned
        && run.karaoke_bytes.is_none()
        && run.karaoke_candidates.is_empty();

    if want_lyrics_search || want_singer_search || want_karaoke_search {
        run.push_job_progress(Some("מחפש מילים ושמע..."));
    }
    if want_lyrics_search {
        stage1_issues.retain(|s| !s.starts_with("חיפוש המילים נכשל:"));
    }
    if run.singer_bytes.is_none() {
        stage1_issues.retain(|s| {
            !s.starts_with("הורדת קישור הזמר נכשלה:")
                && !s.starts_with("חיפוש גרסת הזמר נכשל:")
                && s != "לא ניתן היה להוריד אף גרסת זמר מיוטיוב."
                && s != "לא נמצאו תוצאות לגרסת זמר ביוטיוב."
        });
    }

    let (lyrics_res, singer_cands_res, karaoke_cands_res) = tokio::join!(
        async {
            if want_lyrics_search {
                let mut incurred = None;
                let res =
                    gemini_lyrics::find_lyrics_with_cost(&title, &artist, &mut incurred).await;
                Some((res, incurred))
            } else {
                None
            }
        },
        async {
            if want_singer_search {
                Some(
                    karaoke_search::find_candidates(
                        Kind::Singer,
                        &title,
                        &artist,
                        &search_hint,
                        CANDIDATE_POOL_LIMIT,
                    )
                    .await,
                )
            } else {
                None
            }
        },
        async {
            if want_karaoke_search {
                Some(
                    karaoke_search::find_candidates(
                        Kind::Karaoke,
                        &title,
                        &artist,
                        &search_hint,
                        CANDIDATE_POOL_LIMIT,
                    )
                    .await,
                )
            } else {
                None
            }
        }
    );

    if run.cancelled() {
        emit_run_telemetry(&run, "cancelled", None, None, None, started_total);
        let cost_usd = run.cost.total();
        return Err(PrepareError {
            message: "התהליך בוטל.".into(),
            cost_usd,
            checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
        });
    }

    // Apply lyrics if not already loaded from checkpoint
    if run.verses.is_empty() {
        if let Some(raw) = req.lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
            run.verses = split_lyrics_into_verses(raw);
            run.initial_lyrics = run.verses.join("\n\n");
            run.log_step(
                0,
                "init_lyrics",
                format!("נטענו מילים מהמשתמש ({} בתים)", run.verses.len()),
                "info",
            );
        } else if let Some((res, incurred)) = lyrics_res {
            if let Some(c) = incurred.as_ref() {
                let usd = c
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                run.cost.lyrics_usd += usd;
                run.round_spend_usd += usd;
            }
            match res {
                Ok(data) => {
                    let raw = data.get("lyrics").and_then(Value::as_str).unwrap_or("");
                    let verses = split_lyrics_into_verses(raw);
                    let (expanded, expanded_list) = expand_minified_verses(&verses);
                    run.verses = expanded;
                    run.initial_lyrics = run.verses.join("\n\n");
                    let note = if expanded_list.is_empty() {
                        format!("נמצאו מילים ({} בתים)", run.verses.len())
                    } else {
                        format!(
                            "נמצאו מילים ({} בתים, הורחבו {} בתים מקוצרים)",
                            run.verses.len(),
                            expanded_list.len()
                        )
                    };
                    run.log_step(0, "find_lyrics", note, "ok");
                }
                Err(e) => {
                    stage1_issues.push(format!("חיפוש המילים נכשל: {}", e.0));
                    run.log_step(
                        0,
                        "find_lyrics",
                        format!("חיפוש המילים נכשל: {}", e.0),
                        "error",
                    );
                }
            }
        }
    }

    // Apply singer audio (uploaded, URL, or top search candidate) if not already loaded
    if run.singer_bytes.is_none() {
        if let Some((bytes, ext)) = req.singer_file {
            run.singer_original = Some(bytes.clone());
            run.singer_bytes = Some(bytes);
            run.singer_ext = if ext.starts_with('.') {
                ext
            } else {
                format!(".{}", ext)
            };
            run.log_step(
                0,
                "init_singer",
                "נטען קובץ גרסת הזמר מהמשתמש (נעול)",
                "info",
            );
        } else if let Some(url) = req
            .singer_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            run.push_job_progress(Some("מוריד את גרסת הזמר מהקישור..."));
            match (hooks.download_audio)(url.to_string()).await {
                Ok((bytes, yt_title)) => {
                    run.singer_original = Some(bytes.clone());
                    run.singer_bytes = Some(bytes);
                    run.singer_ext = ".mp3".into();
                    run.singer_url = Some(url.to_string());
                    run.singer_video_id = extract_youtube_video_id(url);
                    run.log_step(
                        0,
                        "download_singer",
                        format!("הורדה גרסת הזמר שסיפקת: {}", yt_title),
                        "ok",
                    );
                }
                Err(e) => {
                    if run.batch_id.is_some() && youtube::is_bot_check_error(&e) {
                        let cost_usd = run.cost.total();
                        return Err(PrepareError {
                            message: e,
                            cost_usd,
                            checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
                        });
                    }
                    stage1_issues.push(format!("הורדת קישור הזמר נכשלה: {}", e));
                    run.log_step(
                        0,
                        "download_singer",
                        format!("הורדת קישור הזמר נכשלה: {}", e),
                        "error",
                    );
                }
            }
        } else {
            let cands_opt: Option<Result<Vec<Candidate>, String>> = match singer_cands_res {
                Some(Ok(cands)) => {
                    run.add_candidates("singer", cands.clone());
                    Some(Ok(cands))
                }
                Some(Err(e)) => Some(Err(e.0)),
                None if !run.singer_candidates.is_empty() => Some(Ok(run
                    .singer_candidates
                    .iter()
                    .filter(|c| !run.tried_singer_ids.contains(&c.video_id))
                    .cloned()
                    .collect())),
                None => None,
            };
            if let Some(res) = cands_opt {
                match res {
                    Ok(cands) if !cands.is_empty() => {
                        run.push_job_progress(Some("מוריד את גרסת הזמר מיוטיוב..."));
                        let mut downloaded = false;
                        let mut bot_check_err: Option<String> = None;
                        for cand in cands.iter().take(3) {
                            if run.cancelled() {
                                break;
                            }
                            match (hooks.download_audio)(cand.url()).await {
                                Ok((bytes, _)) => {
                                    run.singer_original = Some(bytes.clone());
                                    run.singer_bytes = Some(bytes);
                                    run.singer_ext = ".mp3".into();
                                    run.singer_url = Some(cand.url());
                                    run.singer_video_id = Some(cand.video_id.clone());
                                    run.log_step(
                                        0,
                                        "download_singer",
                                        format!("הורדה גרסת זמר: {}", cand.title),
                                        "ok",
                                    );
                                    downloaded = true;
                                    break;
                                }
                                Err(e) => {
                                    if youtube::is_bot_check_error(&e) {
                                        if run.batch_id.is_some() {
                                            let cost_usd = run.cost.total();
                                            return Err(PrepareError {
                                                message: e,
                                                cost_usd,
                                                checkpoint: Some(Box::new(
                                                    run.into_checkpoint(stage1_issues),
                                                )),
                                            });
                                        }
                                        bot_check_err = Some(e);
                                        break;
                                    }
                                    run.tried_singer_ids.insert(cand.video_id.clone());
                                    run.tried_videos.push(TriedVideo {
                                        target: "singer".into(),
                                        video_id: cand.video_id.clone(),
                                        title: cand.title.clone(),
                                        url: cand.url(),
                                        reason_he: format!("ההורדה נכשלה: {}", e),
                                    });
                                }
                            }
                        }
                        if !downloaded {
                            if let Some(err) = bot_check_err {
                                stage1_issues.push(err);
                            } else {
                                stage1_issues
                                    .push("לא ניתן היה להוריד אף גרסת זמר מיוטיוב.".into());
                            }
                        }
                    }
                    Ok(_) => {
                        stage1_issues.push("לא נמצאו תוצאות לגרסת זמר ביוטיוב.".into());
                    }
                    Err(e) => {
                        stage1_issues.push(format!("חיפוש גרסת הזמר נכשל: {}", e));
                    }
                }
            }
        }
    }

    // Apply karaoke audio (only in two_versions mode, if not already loaded)
    if run.is_two_versions() && run.karaoke_bytes.is_none() {
        if let Some((bytes, ext)) = req.karaoke_file {
            run.karaoke_original = Some(bytes.clone());
            run.karaoke_bytes = Some(bytes);
            run.karaoke_ext = if ext.starts_with('.') {
                ext
            } else {
                format!(".{}", ext)
            };
            run.log_step(0, "init_karaoke", "נטען קובץ קריוקי מהמשתמש (נעול)", "info");
        } else if let Some(url) = req
            .karaoke_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            run.push_job_progress(Some("מוריד את גרסת הקריוקי מהקישור..."));
            match (hooks.download_audio)(url.to_string()).await {
                Ok((bytes, yt_title)) => {
                    run.karaoke_original = Some(bytes.clone());
                    run.karaoke_bytes = Some(bytes);
                    run.karaoke_ext = ".mp3".into();
                    run.karaoke_url = Some(url.to_string());
                    run.karaoke_video_id = extract_youtube_video_id(url);
                    run.log_step(
                        0,
                        "download_karaoke",
                        format!("הורדה גרסת הקריוקי שסיפקת: {}", yt_title),
                        "ok",
                    );
                }
                Err(e) => {
                    if run.batch_id.is_some() && youtube::is_bot_check_error(&e) {
                        let cost_usd = run.cost.total();
                        return Err(PrepareError {
                            message: e,
                            cost_usd,
                            checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
                        });
                    }
                    stage1_issues.push(format!("הורדת קישור הקריוקי נכשלה: {}", e));
                    run.log_step(
                        0,
                        "download_karaoke",
                        format!("הורדת קישור הקריוקי נכשלה: {}", e),
                        "error",
                    );
                }
            }
        } else {
            let cands_opt: Option<Result<Vec<Candidate>, String>> = match karaoke_cands_res {
                Some(Ok(cands)) => {
                    run.add_candidates("karaoke", cands.clone());
                    Some(Ok(cands))
                }
                Some(Err(e)) => Some(Err(e.0)),
                None if !run.karaoke_candidates.is_empty() => Some(Ok(run
                    .karaoke_candidates
                    .iter()
                    .filter(|c| !run.tried_karaoke_ids.contains(&c.video_id))
                    .cloned()
                    .collect())),
                None => None,
            };
            if let Some(res) = cands_opt {
                match res {
                    Ok(cands) if !cands.is_empty() => {
                        run.push_job_progress(Some("מוריד גרסת קריוקי מיוטיוב..."));
                        let mut downloaded = false;
                        for cand in cands.iter().take(3) {
                            if run.cancelled() {
                                break;
                            }
                            match (hooks.download_audio)(cand.url()).await {
                                Ok((bytes, _)) => {
                                    run.karaoke_original = Some(bytes.clone());
                                    run.karaoke_bytes = Some(bytes);
                                    run.karaoke_ext = ".mp3".into();
                                    run.karaoke_url = Some(cand.url());
                                    run.karaoke_video_id = Some(cand.video_id.clone());
                                    run.log_step(
                                        0,
                                        "download_karaoke",
                                        format!("הורדה גרסת קריוקי: {}", cand.title),
                                        "ok",
                                    );
                                    downloaded = true;
                                    break;
                                }
                                Err(e) => {
                                    if youtube::is_bot_check_error(&e) {
                                        if run.batch_id.is_some() {
                                            let cost_usd = run.cost.total();
                                            return Err(PrepareError {
                                                message: e,
                                                cost_usd,
                                                checkpoint: Some(Box::new(
                                                    run.into_checkpoint(stage1_issues),
                                                )),
                                            });
                                        }
                                        stage1_issues.push(e);
                                        break;
                                    }
                                    run.tried_karaoke_ids.insert(cand.video_id.clone());
                                    run.tried_videos.push(TriedVideo {
                                        target: "karaoke".into(),
                                        video_id: cand.video_id.clone(),
                                        title: cand.title.clone(),
                                        url: cand.url(),
                                        reason_he: format!("ההורדה נכשלה: {}", e),
                                    });
                                }
                            }
                        }
                        if !downloaded
                            && !stage1_issues.iter().any(|s| youtube::is_bot_check_error(s))
                        {
                            // Graceful fallback to vocal removal since karaoke wasn't pinned
                            run.audio_mode = "singer_only".into();
                            run.switched_to_vocal_removal = true;
                            run.log_step(
                                0,
                                "fallback_vocal_removal",
                                "לא הצלחתי להוריד גרסת קריוקי — עובר להסרת שירה מגרסת הזמר",
                                "info",
                            );
                        }
                    }
                    Ok(_) | Err(_) => {
                        run.audio_mode = "singer_only".into();
                        run.switched_to_vocal_removal = true;
                        run.log_step(
                            0,
                            "fallback_vocal_removal",
                            "לא נמצאה גרסת קריוקי מתאימה ביוטיוב — עובר להסרת שירה מגרסת הזמר",
                            "info",
                        );
                    }
                }
            }
        }
    }

    if run.cancelled() {
        emit_run_telemetry(&run, "cancelled", None, None, None, started_total);
        let cost_usd = run.cost.total();
        return Err(PrepareError {
            message: "התהליך בוטל.".into(),
            cost_usd,
            checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
        });
    }

    // If we have neither audio nor lyrics at all, fail cleanly without creating an empty shell song
    if run.singer_bytes.is_none() && run.karaoke_bytes.is_none() && run.verses.is_empty() {
        let err = if stage1_issues.is_empty() {
            "לא ניתן היה להשיג מילים או שמע עבור השיר.".to_string()
        } else {
            stage1_issues.join(" · ")
        };
        emit_run_telemetry(&run, "failed", None, None, Some(&err), started_total);
        let cost_usd = run.cost.total();
        return Err(PrepareError {
            message: err,
            cost_usd,
            checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
        });
    }

    // Cheap Stage 1 duration/sync pre-check for pinned karaoke songs:
    // If |singer_dur - karaoke_dur| > 30s, no untried singer candidate matches the pinned karaoke's
    // length within 30s (or singer is also pinned), AND cheap local onset sync fails (< 35%),
    // escalate immediately at $0 ElevenLabs / $0 Gemini cost instead of burning $0.30+ in the loop.
    if !already_in_agent_loop
        && run.is_two_versions()
        && run.pinning.karaoke_pinned
        && run.singer_bytes.is_some()
        && run.karaoke_bytes.is_some()
    {
        if let (Some(s_dur), Some(k_dur)) = (run.singer_duration(), run.karaoke_duration()) {
            let dur_diff = (s_dur - k_dur).abs();
            if dur_diff > STAGE1_PINNED_DURATION_MISMATCH_SECONDS {
                let has_duration_matching_singer = !run.pinning.singer_pinned
                    && run.singer_candidates.iter().any(|c| {
                        !run.tried_singer_ids.contains(&c.video_id)
                            && Some(c.video_id.as_str()) != run.singer_video_id.as_deref()
                            && c.duration.is_some_and(|d| {
                                (d as f64 - k_dur).abs() <= STAGE1_PINNED_DURATION_MISMATCH_SECONDS
                            })
                    });
                if !has_duration_matching_singer {
                    if let (Ok(singer_path), Ok(karaoke_path)) =
                        (run.write_singer_file(), run.write_karaoke_file())
                    {
                        let sync_check = tokio::task::spawn_blocking(move || {
                            let k = sync::mono_16k(&audio::decode(&karaoke_path).ok()?);
                            let s = sync::mono_16k(&audio::decode(&singer_path).ok()?);
                            Some(sync::find_offset(&k, &s))
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(sync_opt) = sync_check {
                            let agree = sync_opt.map(|s| s.agreement).unwrap_or(0.0);
                            if agree < BROKEN_SYNC_AGREEMENT {
                                run.initial_sync_agreement = sync_opt.map(|s| s.agreement);
                                let summary_he = format!(
                                    "פער אורך חריג בין הקריוקי הנעול ({:.0} שנ') לגרסת הזמר ({:.0} שנ') והתאמת שמע נמוכה ({:.0}%) — לא ניתן לסנכרן אוטומטית.",
                                    k_dur,
                                    s_dur,
                                    agree * 100.0
                                );
                                run.log_step(0, "stage1_precheck", summary_he.clone(), "info");
                                run.latency_ms_fast_path += fast_start.elapsed().as_millis() as u64;
                                let mut issues_he = vec![summary_he.clone()];
                                issues_he.extend(stage1_issues.clone());
                                let suggested_actions = if run.pinning.singer_pinned {
                                    vec![
                                        "החלף את קובץ הקריוקי או את קובץ הזמר לגרסאות באותו עיבוד ואורך והרץ שוב."
                                            .into(),
                                    ]
                                } else {
                                    vec![
                                        "הדבק קישור YouTube או העלה הקלטת זמר התואמת לאורך ולעיבוד של הקריוקי הנעול."
                                            .into(),
                                        "או בטל את נעילת הקריוקי כדי לתת לסוכן לבחור קריוקי חלופי או להסיר שירה."
                                            .into(),
                                    ]
                                };
                                return finalize_escalated(
                                    &mut run,
                                    summary_he,
                                    issues_he,
                                    suggested_actions,
                                    Some("stage1_duration_mismatch".into()),
                                    started_total,
                                )
                                .map_err(|message| {
                                    let cost_usd = run.cost.total();
                                    PrepareError {
                                        message,
                                        cost_usd,
                                        checkpoint: Some(Box::new(
                                            run.into_checkpoint(stage1_issues),
                                        )),
                                    }
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Initial automatic timing if we have singer audio and lyrics (skip if already in agent loop or checkpoint timing is fresh)
    let timing_already_fresh = run.last_timing.is_some()
        && run.last_timed_fingerprint.is_some()
        && run.last_timed_fingerprint == run.current_fingerprint();
    if !already_in_agent_loop
        && run.singer_bytes.is_some()
        && !run.verses.is_empty()
        && !timing_already_fresh
    {
        stage1_issues.retain(|s| !s.starts_with("התזמון הראשוני נכשל:"));
        run.push_job_progress(Some(
            "מתזמן מילים (ElevenLabs Scribe + Forced Alignment)...",
        ));
        match run.run_timing(None, None).await {
            Ok(diag) => {
                run.l1_initial_clean = diag.clean;
                run.initial_sync_agreement = diag.sync_agreement;
                run.initial_fa_properly_timed_share = diag.fa_properly_timed_share;
                let summary = if diag.clean {
                    format!(
                        "תזמון ראשוני הושלם בצורה נקייה ({} בתים, {})",
                        run.verses.len(),
                        diag.timing_source
                    )
                } else {
                    format!(
                        "תזמון ראשוני הושלם עם {} הערות לבדיקה",
                        diag.blocking_issues.len() + diag.advisory_issues.len()
                    )
                };
                run.log_step(
                    0,
                    "initial_timing",
                    summary,
                    if diag.clean { "ok" } else { "info" },
                );
            }
            Err(e) => {
                stage1_issues.push(format!("התזמון הראשוני נכשל: {}", e));
                run.log_step(
                    0,
                    "initial_timing",
                    format!("התזמון הראשוני נכשל: {}", e),
                    "error",
                );
            }
        }
    }

    run.latency_ms_fast_path += fast_start.elapsed().as_millis() as u64;

    // If singer audio is completely missing (and pinned, or couldn't be fetched) AND we can't run Gemini QA on audio,
    // escalate cleanly with partial data saved.
    if run.singer_bytes.is_none() {
        let issues = if stage1_issues.is_empty() {
            vec!["לא נמצאה גרסת זמר שניתן להוריד.".into()]
        } else {
            stage1_issues.clone()
        };
        let summary_he = issues.join(" ");
        return finalize_escalated(
            &mut run,
            summary_he,
            issues,
            vec!["הדבק קישור YouTube או העלה קובץ זמר ידנית בסטודיו והרץ את הסוכן שוב.".into()],
            None,
            started_total,
        )
        .map_err(|message| {
            let cost_usd = run.cost.total();
            PrepareError {
                message,
                cost_usd,
                checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
            }
        });
    }

    // ---------------- Stage 2b + Stage 3: Always-On Gemini QA -> Repair Loop ----------------
    let extra_stage1 = if stage1_issues.is_empty() {
        None
    } else {
        Some(format!(
            "Issues encountered during initial setup:\n- {}",
            stage1_issues.join("\n- ")
        ))
    };
    let conv_mode = if resuming {
        ConversationMode::ResumeInterrupted
    } else {
        ConversationMode::Fresh
    };
    let loop_outcome =
        match run_gemini_agent_loop(&mut run, hooks, extra_stage1.as_deref(), conv_mode).await {
            Ok(outcome) => outcome,
            Err(message) => {
                emit_run_telemetry(&run, "failed", None, None, Some(&message), started_total);
                let cost_usd = run.cost.total();
                return Err(PrepareError {
                    message,
                    cost_usd,
                    checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
                });
            }
        };

    finish_after_loop(&mut run, loop_outcome, hooks, started_total)
        .await
        .map_err(|message| {
            let cost_usd = run.cost.total();
            PrepareError {
                message,
                cost_usd,
                checkpoint: Some(Box::new(run.into_checkpoint(stage1_issues))),
            }
        })
}

/// Conversational retry on an existing Library song, reusing its in-memory `AgentSession` conversation history.
pub async fn run_retry_song(
    job_id: &str,
    req: RetrySongRequest,
    hooks: &AgentHooks,
) -> Result<Value, String> {
    let started_total = Instant::now();
    let song =
        storage::get_song(&req.song_id).ok_or_else(|| "השיר לא נמצא בספרייה.".to_string())?;
    let prev_session = agent_sessions::get(&req.song_id);

    let work_dir = tempfile::Builder::new()
        .prefix("singalong-agent-retry-")
        .tempdir()
        .map_err(|e| e.to_string())?;

    let (verses, verse_hints): (Vec<String>, Vec<VerseAlignmentHint>) = song
        .verses
        .iter()
        .filter_map(|v| {
            let text = v.text.clone()?;
            let alignment_text = v
                .alignment_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && scribe::validate_alignment_text(&text, s).is_ok())
                .map(String::from);
            let timing_mode = v
                .timing_mode
                .as_deref()
                .filter(|m| *m == "line_sweep")
                .map(String::from);
            Some((
                text,
                VerseAlignmentHint {
                    alignment_text,
                    timing_mode,
                },
            ))
        })
        .unzip();

    let song_audio_mode = song.audio_mode().map(String::from).unwrap_or_else(|| {
        if song.karaoke_from_singer() {
            "singer_only".into()
        } else if song.has_audio() {
            "two_versions".into()
        } else {
            "singer_only".into()
        }
    });

    let mut pinning = prev_session
        .as_ref()
        .map(|s| s.pinning.clone())
        .unwrap_or_else(|| PinningConfig {
            karaoke_pinned: false,
            singer_pinned: false,
            preferred_audio_mode: song_audio_mode.clone(),
        });

    // Load current singer & karaoke files from disk
    let (mut singer_bytes, mut singer_ext) = match song.singer_path.as_deref().map(PathBuf::from) {
        Some(p) if p.exists() => {
            let ext = p
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_else(|| ".mp3".into());
            (std::fs::read(&p).ok(), ext)
        }
        _ => (None, ".mp3".into()),
    };
    let mut singer_url = song.singer_youtube_url.clone().filter(|s| !s.is_empty());

    let saved_singer_sha256 = singer_bytes.as_deref().map(auto_timing::sha256_bytes);

    let (mut karaoke_bytes, mut karaoke_ext) = match song.audio_file() {
        Some(p) => {
            let ext = p
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_else(|| ".mp3".into());
            (std::fs::read(&p).ok(), ext)
        }
        None => (None, ".mp3".into()),
    };
    let saved_karaoke_sha256 = karaoke_bytes.as_deref().map(auto_timing::sha256_bytes);
    let mut karaoke_url = song.youtube_url.clone().filter(|s| !s.is_empty());

    let mut audio_mode = song_audio_mode;
    let mut manual_overrides: Vec<String> = Vec::new();

    // If the user replaced the singer track in Studio without re-running vocal removal, invalidate the stale karaoke copy.
    if audio_mode == "singer_only" {
        if let Some(prev) = prev_session.as_ref() {
            let singer_edited_in_studio = prev.last_snapshot.singer_sha256 != saved_singer_sha256;
            let karaoke_unchanged = prev.last_snapshot.karaoke_sha256 == saved_karaoke_sha256;
            if singer_edited_in_studio && karaoke_unchanged && karaoke_bytes.is_some() {
                karaoke_bytes = None;
                karaoke_url = None;
            }
        }
    }

    if let Some((bytes, ext)) = req.karaoke_file {
        karaoke_bytes = Some(bytes);
        karaoke_ext = if ext.starts_with('.') {
            ext
        } else {
            format!(".{}", ext)
        };
        karaoke_url = None;
        audio_mode = "two_versions".into();
        let should_pin = req.pin_karaoke.unwrap_or(true);
        pinning.karaoke_pinned = should_pin;
        manual_overrides.push(if should_pin {
            "User uploaded a new pinned karaoke file for this retry.".into()
        } else {
            "User uploaded a new unpinned karaoke file for this retry (you may swap it or switch to vocal removal if needed).".into()
        });
    } else if let Some(url) = req
        .karaoke_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (bytes, _) = (hooks.download_audio)(url.to_string()).await?;
        karaoke_bytes = Some(bytes);
        karaoke_ext = ".mp3".into();
        karaoke_url = Some(url.to_string());
        audio_mode = "two_versions".into();
        let should_pin = req.pin_karaoke.unwrap_or(true);
        pinning.karaoke_pinned = should_pin;
        manual_overrides.push(if should_pin {
            format!("User provided a new pinned karaoke URL: {}", url)
        } else {
            format!(
                "User provided a new unpinned karaoke URL: {} (you may swap it or switch to vocal removal if needed).",
                url
            )
        });
    } else if let Some(pin) = req.pin_karaoke {
        pinning.karaoke_pinned = pin;
    }

    if let Some((bytes, ext)) = req.singer_file {
        singer_bytes = Some(bytes);
        singer_ext = if ext.starts_with('.') {
            ext
        } else {
            format!(".{}", ext)
        };
        singer_url = None;
        if audio_mode == "singer_only" {
            karaoke_bytes = None;
            karaoke_url = None;
        }
        pinning.singer_pinned = true;
        manual_overrides.push("User uploaded a new pinned singer file for this retry.".into());
    } else if let Some(url) = req
        .singer_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (bytes, _) = (hooks.download_audio)(url.to_string()).await?;
        singer_bytes = Some(bytes);
        singer_ext = ".mp3".into();
        singer_url = Some(url.to_string());
        if audio_mode == "singer_only" {
            karaoke_bytes = None;
            karaoke_url = None;
        }
        pinning.singer_pinned = true;
        manual_overrides.push(format!("User provided a new pinned singer URL: {}", url));
    }

    let round_number = prev_session.as_ref().map_or(2, |s| s.round_number + 1);
    let initial_lyrics = prev_session
        .as_ref()
        .map(|s| s.initial_lyrics.clone())
        .unwrap_or_else(|| verses.join("\n\n"));

    let text_color = song
        .text_color
        .as_deref()
        .filter(|c| crate::theme::is_hex_color(c))
        .map(str::to_lowercase)
        .unwrap_or_else(crate::theme::random_dark_color);

    let mut run = WorkingRun {
        run_id: telemetry::new_attempt_id(),
        parent_run_id: prev_session.as_ref().map(|s| s.last_run_id.clone()),
        batch_id: None,
        job_id: job_id.to_string(),
        mode: "retry".into(),
        round_number,
        song_id: Some(req.song_id.clone()),
        title: song.title().to_string(),
        artist: song.artist().to_string(),
        text_color,
        guidance: req.guidance.clone().filter(|s| !s.trim().is_empty()),
        pinning,
        audio_mode: audio_mode.clone(),
        initial_audio_mode: audio_mode,
        lyrics_provided: false,
        work_dir,
        saved_singer_sha256,
        saved_karaoke_sha256,
        singer_original: singer_bytes.clone(),
        singer_bytes,
        singer_ext,
        singer_video_id: singer_url.as_deref().and_then(extract_youtube_video_id),
        singer_url,
        karaoke_original: karaoke_bytes.clone(),
        karaoke_bytes,
        karaoke_ext,
        karaoke_video_id: karaoke_url.as_deref().and_then(extract_youtube_video_id),
        karaoke_url,
        initial_lyrics,
        verses,
        verse_hints,
        excluded_scribe_ranges: Vec::new(),
        last_timing: storage::read_transcript(&req.song_id).map(|t| {
            let mut m = Map::new();
            m.insert("transcript".into(), t);
            m
        }),
        built_verses: song.verses.clone(),
        diagnostics: None,
        dirty_since_retime: false,
        last_timed_fingerprint: None,
        offset_override: None,
        conversation: prev_session
            .as_ref()
            .map(|s| s.conversation.clone())
            .unwrap_or_default(),
        tried_singer_ids: prev_session
            .as_ref()
            .map(|s| s.tried_singer_ids.clone())
            .unwrap_or_default(),
        tried_karaoke_ids: prev_session
            .as_ref()
            .map(|s| s.tried_karaoke_ids.clone())
            .unwrap_or_default(),
        tried_videos: prev_session
            .as_ref()
            .map(|s| s.tried_videos.clone())
            .unwrap_or_default(),
        singer_candidates: prev_session
            .as_ref()
            .map(|s| s.singer_candidates.clone())
            .unwrap_or_default(),
        karaoke_candidates: prev_session
            .as_ref()
            .map(|s| s.karaoke_candidates.clone())
            .unwrap_or_default(),
        action_log: prev_session
            .as_ref()
            .map(|s| s.action_log.clone())
            .unwrap_or_default(),
        uploaded_files: Vec::new(),
        turns_used: 0,
        tool_calls_total: 0,
        tool_rejections_total: 0,
        video_swaps_singer: 0,
        video_swaps_karaoke: 0,
        youtube_searches: 0,
        lyrics_edits: 0,
        lyrics_researches: 0,
        audio_trims: 0,
        timing_calls: 0,
        timing_source_overrides: 0,
        offset_overrides: 0,
        switched_to_vocal_removal: false,
        suggestions_submitted: 0,
        tools_called_so_far: Vec::new(),
        input_tokens: 0,
        output_tokens: 0,
        thinking_tokens: 0,
        round_spend_usd: 0.0,
        cost: prev_session
            .as_ref()
            .map(|s| s.cost.clone())
            .unwrap_or_default(),
        trace: Vec::new(),
        l1_initial_clean: false,
        qa_initial_verdict: None,
        initial_sync_agreement: None,
        initial_fa_properly_timed_share: None,
        latency_ms_fast_path: 0,
        latency_ms_agent_loop: 0,
        latency_ms_vocal_queue_wait: 0,
        latency_ms_finalize: 0,
    };

    let guidance_note = run
        .guidance
        .as_deref()
        .map(|g| format!("הנחיית משתמש (סבב {}): {}", round_number, g))
        .unwrap_or_else(|| format!("הרצה חוזרת של הסוכן (סבב {})", round_number));
    run.log_step(0, "user_guidance", guidance_note, "info");

    let cur_snapshot = run.snapshot();
    let mut delta_lines = prev_session
        .as_ref()
        .map(|s| compute_state_delta(&s.last_snapshot, &cur_snapshot))
        .unwrap_or_default();
    delta_lines.extend(manual_overrides);

    // If user edited audio/lyrics since last run (or song had no timings yet) and we have singer + lyrics, refresh diagnostics first
    let needs_refresh =
        !delta_lines.is_empty() || run.built_verses.iter().any(|v| v.start_time.is_none());
    if needs_refresh && run.singer_bytes.is_some() && !run.verses.is_empty() {
        run.push_job_progress(Some("מרענן תזמון לפי המצב העדכני..."));
        if let Ok(diag) = run.run_timing(None, None).await {
            run.l1_initial_clean = diag.clean;
            run.initial_sync_agreement = diag.sync_agreement;
            run.initial_fa_properly_timed_share = diag.fa_properly_timed_share;
        }
    } else if !run.verses.is_empty() {
        let mut lt = run.last_timing.clone().unwrap_or_default();
        let timings_val: Vec<Value> = run
            .built_verses
            .iter()
            .map(|v| json!({"start_time": v.start_time, "end_time": v.end_time}))
            .collect();
        lt.insert("timings".into(), Value::Array(timings_val));
        if let Some(t) = lt.get("transcript").cloned() {
            if let Some(rev) = auto_timing::review_from_transcript(&run.verses, &t) {
                if let Some(obj) = rev.as_object() {
                    for (k, v) in obj {
                        lt.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }
        let s_dur = run.singer_duration();
        let k_dur = run.karaoke_duration();
        let diag = evaluate_timing(&run.verses, &lt, s_dur, k_dur, run.is_two_versions());
        run.l1_initial_clean = diag.clean;
        run.initial_sync_agreement = diag.sync_agreement;
        run.initial_fa_properly_timed_share = diag.fa_properly_timed_share;
        run.diagnostics = Some(diag);
        run.last_timing = Some(lt);
        run.last_timed_fingerprint = run.current_fingerprint();
    }

    let mut resume_context = Vec::new();
    resume_context.push(format!("--- RETRY ROUND {} ---", round_number));
    if !delta_lines.is_empty() {
        resume_context.push(format!(
            "Manual changes made by the user since the previous round:\n- {}",
            delta_lines.join("\n- ")
        ));
    }
    if let Some(g) = run.guidance.as_deref() {
        resume_context.push(format!("NEW USER GUIDANCE: {}", g));
    } else {
        resume_context.push("User requested another repair pass.".into());
    }
    if prev_session.is_none() {
        if let Some(prev_sum) = song.ai_review_summary.as_deref() {
            resume_context.push(format!(
                "Previous session note (from before app restart): {}",
                prev_sum
            ));
        }
    }
    let extra = resume_context.join("\n\n");
    let conv_mode = if run.conversation.is_empty() {
        ConversationMode::Fresh
    } else {
        ConversationMode::ConversationalRetry
    };
    let loop_outcome = run_gemini_agent_loop(&mut run, hooks, Some(&extra), conv_mode).await?;

    finish_after_loop(&mut run, loop_outcome, hooks, started_total).await
}

// ---------------------------------------------------------------- Stage 2b + 3: Gemini loop

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConversationMode {
    Fresh,
    ConversationalRetry,
    ResumeInterrupted,
}

async fn run_gemini_agent_loop(
    run: &mut WorkingRun,
    hooks: &AgentHooks,
    extra_prompt_notes: Option<&str>,
    mode: ConversationMode,
) -> Result<LoopOutcome, String> {
    let loop_start = Instant::now();
    let key = gemini::api_key().map_err(|e| e.0)?;
    let client = Client::new(key);

    run.push_job_progress(Some("הסוכן מאזין לשמע ובודק התאמה (Gemini QA)..."));

    // Upload current singer (and karaoke if YouTube-sourced / two_versions) to Gemini File API
    let uploaded_singer = if run.singer_bytes.is_some() {
        let sp = run.write_singer_file()?;
        match run.upload_audio_to_gemini(&client, &sp).await {
            Ok(f) => Some(f),
            Err(e) => {
                run.cleanup_uploaded_files(&client).await;
                return Err(e);
            }
        }
    } else {
        None
    };
    let uploaded_karaoke = if run.is_two_versions() && run.karaoke_bytes.is_some() {
        let kp = run.write_karaoke_file()?;
        match run.upload_audio_to_gemini(&client, &kp).await {
            Ok(f) => Some(f),
            Err(e) => {
                run.cleanup_uploaded_files(&client).await;
                return Err(e);
            }
        }
    } else {
        None
    };

    // If resuming an interrupted run that already completed >= 1 model turn, re-attach the freshly uploaded
    // audio directly onto the trailing `user` turn (functionResponse or nudge) so Gemini turn alternation
    // stays strictly valid and the agent continues from the exact turn that failed.
    let has_model_turn = run
        .conversation
        .iter()
        .any(|t| t.get("role").and_then(Value::as_str) == Some("model"));
    let ends_with_user_parts = run.conversation.last().is_some_and(|t| {
        t.get("role").and_then(Value::as_str) == Some("user")
            && t.get("parts").and_then(Value::as_array).is_some()
    });

    let mut pending_resume_trunc: Option<usize> = None;

    if mode == ConversationMode::ResumeInterrupted && has_model_turn && ends_with_user_parts {
        if let Some(parts) = run
            .conversation
            .last_mut()
            .and_then(|t| t.get_mut("parts"))
            .and_then(Value::as_array_mut)
        {
            pending_resume_trunc = Some(parts.len());
            if let Some(ref f) = uploaded_singer {
                parts.push(json!({"text": "Re-attached SINGER recording:"}));
                parts.push(json!({"fileData": {"file_uri": f.uri, "mime_type": f.mime_type}}));
            }
            if let Some(ref f) = uploaded_karaoke {
                parts.push(json!({"text": "Re-attached KARAOKE recording:"}));
                parts.push(json!({"fileData": {"file_uri": f.uri, "mime_type": f.mime_type}}));
            }
            parts.push(json!({
                "text": "Resuming after a temporary API interruption. Current audio recording(s) are re-attached above; continue from where you left off."
            }));
        }
    } else {
        let is_fresh_conversation = match mode {
            ConversationMode::Fresh => true,
            ConversationMode::ResumeInterrupted => {
                // Failed before any model turn completed (e.g. during upload or turn 1): start clean turn 1
                // while keeping all Stage 1 artifacts and costs from the checkpoint.
                run.conversation.clear();
                true
            }
            ConversationMode::ConversationalRetry => false,
        };

        let mut initial_parts: Vec<Part> = Vec::new();
        let prompt_text = if is_fresh_conversation {
            run.build_qa_prompt(extra_prompt_notes)
        } else {
            let diag_json = run
                .diagnostics
                .as_ref()
                .map(TimingDiagnostics::to_prompt_json)
                .unwrap_or_else(|| json!({}));
            let numbered = run
                .verses
                .iter()
                .enumerate()
                .map(|(i, v)| format!("[Verse {}]\n{}", i + 1, v.trim()))
                .collect::<Vec<_>>()
                .join("\n\n");
            format!(
                "{}\n\nUpdated state for this round:\nAudio mode: {}, karaoke_pinned={}, singer_pinned={}\nCurrent Diagnostics:\n{}\n\nCurrent Lyrics ({} verses):\n{}\n\nCurrent audio recording(s) are attached above. Continue assisting the user using your tools.",
                extra_prompt_notes.unwrap_or(""),
                run.audio_mode,
                run.pinning.karaoke_pinned,
                run.pinning.singer_pinned,
                serde_json::to_string_pretty(&diag_json).unwrap_or_default(),
                run.verses.len(),
                numbered
            )
        };

        if let Some(ref f) = uploaded_singer {
            initial_parts.push(Part::Text("Attached SINGER recording:".into()));
            initial_parts.push(Part::File(f));
        }
        if let Some(ref f) = uploaded_karaoke {
            initial_parts.push(Part::Text("Attached KARAOKE recording:".into()));
            initial_parts.push(Part::File(f));
        }
        initial_parts.push(Part::Text(prompt_text));
        run.conversation.push(gemini::user_turn(&initial_parts));
    }

    let tools = tool_declarations();
    let sys_inst = json!({"parts": [{"text": system_instruction()}]});

    let outcome = loop {
        if run.cancelled() {
            if let Some(orig_len) = pending_resume_trunc.take() {
                if let Some(parts) = run
                    .conversation
                    .last_mut()
                    .and_then(|t| t.get_mut("parts"))
                    .and_then(Value::as_array_mut)
                {
                    parts.truncate(orig_len);
                }
            }
            break LoopOutcome::Cancelled;
        }
        if run.turns_used >= MAX_AGENT_TURNS {
            break LoopOutcome::Escalated {
                summary_he: format!(
                    "הסוכן הגיע למגבלת הסבבים ({}) מבלי להגיע לתזמון מושלם.",
                    MAX_AGENT_TURNS
                ),
                issues_he: vec![
                    "הסוכן ניסה מספר תיקונים אך לא הגיע לתוצאה נקייה בתוך המגבלה.".into(),
                ],
                suggested_user_actions_he: vec![
                    "בדוק את השיר בסטודיו או הוסף הנחיה ממוקדת והרץ את הסוכן שוב.".into(),
                ],
                cap_hit: Some("turns".into()),
            };
        }
        if run.round_spend_usd >= MAX_RUN_SPEND_USD {
            break LoopOutcome::Escalated {
                summary_he: format!(
                    "הסוכן עצר במגבלת התקציב להרצה (${:.2}) כדי למנוע עלות מיותרת.",
                    MAX_RUN_SPEND_USD
                ),
                issues_he: vec!["הושגה מגבלת העלות להרצה אחת.".into()],
                suggested_user_actions_he: vec![
                    "עבור על המצב הקיים בסטודיו, תקן ידנית או תן הנחיה מדויקת להרצה חוזרת.".into(),
                ],
                cap_hit: Some("spend".into()),
            };
        }

        run.turns_used += 1;
        let turn = run.turns_used;
        run.push_job_progress(Some(&if turn == 1 {
            "הסוכן מאזין לשמע ובודק תזמון ומילים...".to_string()
        } else {
            format!("הסוכן מבצע תיקונים ובדיקה חוזרת (צעד {})...", turn)
        }));

        let body = json!({
            "systemInstruction": sys_inst,
            "contents": run.conversation,
            "tools": tools,
            "generationConfig": {
                "thinkingConfig": gemini::thinking_config_with_default("medium"),
            }
        });

        let response = match client.generate_content(&body).await {
            Ok(r) => {
                pending_resume_trunc = None;
                r
            }
            Err(e) => {
                run.turns_used = run.turns_used.saturating_sub(1);
                if let Some(orig_len) = pending_resume_trunc.take() {
                    if let Some(parts) = run
                        .conversation
                        .last_mut()
                        .and_then(|t| t.get_mut("parts"))
                        .and_then(Value::as_array_mut)
                    {
                        parts.truncate(orig_len);
                    }
                }
                run.latency_ms_agent_loop += loop_start.elapsed().as_millis() as u64;
                run.cleanup_uploaded_files(&client).await;
                gemini::strip_file_data_from_turns(&mut run.conversation);
                return Err(e.0);
            }
        };

        // Account Gemini token usage & cost
        if let Some(usage) = response.get("usageMetadata") {
            let cost = gemini::compute_cost(usage);
            let usd = cost
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            run.cost.gemini_agent_usd += usd;
            run.round_spend_usd += usd;
            run.input_tokens += cost
                .get("input_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            run.output_tokens += cost
                .get("output_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            run.thinking_tokens += cost
                .get("thinking_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
        }

        if let Some(model_turn) = gemini::response_model_content(&response) {
            run.conversation.push(model_turn);
        }

        let calls = gemini::response_function_calls(&response);
        if calls.is_empty() {
            // Model replied with plain text instead of a tool call: nudge it once or escalate
            let txt = gemini::response_text(&response).unwrap_or_default();
            if turn < MAX_AGENT_TURNS {
                run.conversation.push(gemini::user_turn(&[Part::Text(
                    "Please respond using one of your declared tools (`finish`, `escalate`, or a repair tool)."
                        .into(),
                )]));
                continue;
            }
            break LoopOutcome::Escalated {
                summary_he: if txt.trim().is_empty() {
                    "הסוכן לא סיים את הבדיקה כצפוי.".into()
                } else {
                    txt.chars().take(240).collect()
                },
                issues_he: vec!["הסוכן החזיר תשובה לא מובנית.".into()],
                suggested_user_actions_he: vec!["בדוק את השיר בסטודיו או הרץ שוב.".into()],
                cap_hit: None,
            };
        }

        if turn == 1 && run.qa_initial_verdict.is_none() {
            let clean_first = calls.len() == 1 && calls[0].name == "finish";
            run.qa_initial_verdict = Some(if clean_first {
                "clean".into()
            } else {
                "issues_found".into()
            });
        }

        // Execute all tool calls returned in this turn
        let mut tool_responses: Vec<(String, Value, Option<String>)> = Vec::new();
        let mut extra_uploaded: Vec<(String, UploadedFile)> = Vec::new();
        let mut terminal: Option<LoopOutcome> = None;

        for call in calls {
            let tool_start = Instant::now();
            let spend_before = run.round_spend_usd;
            run.tool_calls_total += 1;
            run.tools_called_so_far.push(call.name.clone());

            let exec = execute_tool_call(run, &client, hooks, turn, &call).await;
            let latency_ms = tool_start.elapsed().as_millis() as u64;
            let tool_cost = (run.round_spend_usd - spend_before).max(0.0);

            telemetry::record_agent_tool_call(&AgentToolCallReport {
                agent_run_id: run.run_id.clone(),
                song_key: run.song_key(),
                round_number: run.round_number,
                turn_number: turn,
                tool_name: call.name.clone(),
                success: exec.success,
                rejected_reason: exec.rejected_reason.clone(),
                latency_ms,
                cost_usd: (tool_cost > 0.0).then_some(tool_cost),
                summary: exec.telemetry_summary.clone(),
            });

            if !exec.success {
                run.tool_rejections_total += 1;
            }
            run.trace.push(json!({
                "turn": turn,
                "tool": call.name,
                "success": exec.success,
                "rejected_reason": exec.rejected_reason,
                "latency_ms": latency_ms,
                "summary": exec.telemetry_summary,
            }));

            tool_responses.push((call.name.clone(), exec.response_payload, call.id.clone()));
            if let Some(pair) = exec.attached_audio {
                extra_uploaded.push(pair);
            }
            if let Some(term) = exec.terminal {
                terminal = Some(term);
                break;
            }
        }

        // Append function responses (and any newly uploaded swapped/trimmed audio files)
        let response_refs: Vec<(&str, Value, Option<&str>)> = tool_responses
            .iter()
            .map(|(n, v, id)| (n.as_str(), v.clone(), id.as_deref()))
            .collect();
        let mut extra_parts: Vec<Part> = Vec::new();
        for (label, f) in &extra_uploaded {
            extra_parts.push(Part::Text(label.clone()));
            extra_parts.push(Part::File(f));
        }
        run.conversation
            .push(gemini::function_response_turn(&response_refs, &extra_parts));

        if let Some(term) = terminal {
            break term;
        }
    };

    run.latency_ms_agent_loop += loop_start.elapsed().as_millis() as u64;
    run.cleanup_uploaded_files(&client).await;
    gemini::strip_file_data_from_turns(&mut run.conversation);

    Ok(outcome)
}

struct ToolExecResult {
    success: bool,
    rejected_reason: Option<String>,
    telemetry_summary: Option<String>,
    response_payload: Value,
    attached_audio: Option<(String, UploadedFile)>,
    terminal: Option<LoopOutcome>,
}

impl ToolExecResult {
    fn ok(payload: Value, summary: impl Into<String>) -> Self {
        Self {
            success: true,
            rejected_reason: None,
            telemetry_summary: Some(summary.into()),
            response_payload: payload,
            attached_audio: None,
            terminal: None,
        }
    }

    fn rejected(reason_code: &str, message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            success: false,
            rejected_reason: Some(reason_code.to_string()),
            telemetry_summary: Some(msg.clone()),
            response_payload: json!({"ok": false, "error": msg, "code": reason_code}),
            attached_audio: None,
            terminal: None,
        }
    }
}

async fn execute_tool_call(
    run: &mut WorkingRun,
    client: &Client,
    hooks: &AgentHooks,
    turn: u32,
    call: &gemini::FunctionCall,
) -> ToolExecResult {
    let args = &call.args;
    match call.name.as_str() {
        "edit_lyrics" => {
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("עודכנו מילות השיר")
                .to_string();
            let ops: Vec<LyricsEditOp> = match args
                .get("operations")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
            {
                Some(o) => o,
                None => {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        "Missing or malformed operations array",
                    )
                }
            };
            match apply_lyrics_edits_with_hints(&run.verses, &run.verse_hints, &ops) {
                Ok((updated, updated_hints)) => {
                    let ops_count = ops.len();
                    run.verses = updated;
                    run.verse_hints = updated_hints;
                    run.dirty_since_retime = true;
                    run.lyrics_edits += 1;
                    run.log_step(
                        turn,
                        "edit_lyrics",
                        format!("עריכת מילים: {}", reason_he),
                        "ok",
                    );
                    ToolExecResult::ok(
                        json!({
                            "ok": true,
                            "verse_count": run.verses.len(),
                            "note": "Lyrics updated. Call retime(scope='full') next to align the updated lyrics (Scribe transcript will be reused from cache at $0)."
                        }),
                        format!("ops={} verses={}", ops_count, run.verses.len()),
                    )
                }
                Err(e) => {
                    run.log_step(
                        turn,
                        "edit_lyrics",
                        format!("עריכת מילים נדחתה: {}", e),
                        "rejected",
                    );
                    ToolExecResult::rejected("invalid_edit", e)
                }
            }
        }

        "search_lyrics_again" => {
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("חיפוש מילים מחדש")
                .to_string();
            let q_title = args
                .get("query_hint")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&run.title)
                .to_string();
            run.push_job_progress(Some("מחפש מילים מחדש..."));
            let mut incurred = None;
            let res =
                gemini_lyrics::find_lyrics_with_cost(&q_title, &run.artist, &mut incurred).await;
            if let Some(c) = incurred.as_ref() {
                let usd = c
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                run.cost.lyrics_usd += usd;
                run.round_spend_usd += usd;
            }
            match res {
                Ok(data) => {
                    let raw = data.get("lyrics").and_then(Value::as_str).unwrap_or("");
                    let verses = split_lyrics_into_verses(raw);
                    if verses.is_empty() {
                        return ToolExecResult::rejected(
                            "empty_lyrics",
                            "Search returned empty lyrics",
                        );
                    }
                    let (expanded, _) = expand_minified_verses(&verses);
                    run.verses = expanded;
                    run.verse_hints.clear();
                    run.dirty_since_retime = true;
                    run.lyrics_researches += 1;
                    run.log_step(
                        turn,
                        "search_lyrics_again",
                        format!(
                            "נמצאו מילים חלופיות ({} בתים): {}",
                            run.verses.len(),
                            reason_he
                        ),
                        "ok",
                    );
                    ToolExecResult::ok(
                        json!({"ok": true, "verse_count": run.verses.len(), "verses": run.verses}),
                        format!("verses={}", run.verses.len()),
                    )
                }
                Err(e) => ToolExecResult::rejected("lyrics_search_failed", e.0),
            }
        }

        "search_youtube" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("singer");
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return ToolExecResult::rejected("invalid_args", "query must not be empty");
            }
            if target == "karaoke" && run.pinning.karaoke_pinned {
                run.log_step(
                    turn,
                    "search_youtube",
                    "נדחה חיפוש קריוקי (נעול ע\"י המשתמש)",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "pinned_karaoke",
                    "Karaoke audio is pinned by the user and cannot be replaced.",
                );
            }
            if target == "singer" && run.pinning.singer_pinned {
                run.log_step(
                    turn,
                    "search_youtube",
                    "נדחה חיפוש זמר (נעול ע\"י המשתמש)",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "pinned_singer",
                    "Singer audio is pinned by the user and cannot be replaced.",
                );
            }
            run.push_job_progress(Some(&format!("מחפש ביוטיוב: {}", query)));
            match karaoke_search::search_custom(query, 8).await {
                Ok(cands) => {
                    run.youtube_searches += 1;
                    let new_count = run.prepend_candidates(target, &cands);
                    let (tried, current_id) = if target == "karaoke" {
                        (&run.tried_karaoke_ids, run.karaoke_video_id.as_deref())
                    } else {
                        (&run.tried_singer_ids, run.singer_video_id.as_deref())
                    };
                    let query_candidates: Vec<Value> = cands
                        .iter()
                        .filter(|c| {
                            !tried.contains(&c.video_id) && Some(c.video_id.as_str()) != current_id
                        })
                        .take(8)
                        .map(Candidate::to_json)
                        .collect();
                    run.log_step(
                        turn,
                        "search_youtube",
                        format!(
                            "חיפוש ביוטיוב ({}): נמצאו {} מועמדים ({} חדשים)",
                            query,
                            query_candidates.len(),
                            new_count
                        ),
                        "ok",
                    );
                    let mut payload = json!({
                        "ok": true,
                        "target": target,
                        "query": query,
                        "new_count": new_count,
                        "candidates": query_candidates,
                    });
                    if query_candidates.is_empty() {
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert(
                                "note".into(),
                                json!("No untried videos found for this query (all results were already tried or currently active). Try a different query or escalate."),
                            );
                        }
                    }
                    ToolExecResult::ok(
                        payload,
                        format!(
                            "target={} count={} new={}",
                            target,
                            query_candidates.len(),
                            new_count
                        ),
                    )
                }
                Err(e) => ToolExecResult::rejected("youtube_search_failed", e.0),
            }
        }

        "switch_video" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("singer");
            let video_id = args
                .get("video_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("החלפת סרטון")
                .to_string();
            if video_id.is_empty() {
                return ToolExecResult::rejected("invalid_args", "video_id is required");
            }
            if target == "karaoke" && run.pinning.karaoke_pinned {
                run.log_step(
                    turn,
                    "switch_video",
                    "נדחתה החלפת קריוקי (נעול ע\"י המשתמש)",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "pinned_karaoke",
                    "Karaoke audio is pinned by the user. Keep it and swap the singer video instead, or escalate.",
                );
            }
            if target == "singer" && run.pinning.singer_pinned {
                run.log_step(
                    turn,
                    "switch_video",
                    "נדחתה החלפת זמר (נעול ע\"י המשתמש)",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "pinned_singer",
                    "Singer audio is pinned by the user and cannot be swapped.",
                );
            }
            if target == "karaoke" && !run.is_two_versions() {
                return ToolExecResult::rejected(
                    "not_two_versions",
                    "Currently in singer_only mode; no separate YouTube karaoke track is used.",
                );
            }
            let swaps = if target == "karaoke" {
                run.video_swaps_karaoke
            } else {
                run.video_swaps_singer
            };
            if swaps >= MAX_VIDEO_SWAPS {
                return ToolExecResult::rejected(
                    "cap_reached",
                    format!(
                        "Reached MAX_VIDEO_SWAPS ({}) for {}. Consider switching to vocal removal (if allowed) or escalating.",
                        MAX_VIDEO_SWAPS, target
                    ),
                );
            }
            let already_tried = if target == "karaoke" {
                run.tried_karaoke_ids.contains(&video_id)
                    || run.karaoke_video_id.as_deref() == Some(video_id.as_str())
            } else {
                run.tried_singer_ids.contains(&video_id)
                    || run.singer_video_id.as_deref() == Some(video_id.as_str())
            };
            if already_tried {
                return ToolExecResult::rejected(
                    "duplicate_video",
                    format!("video_id '{}' was already tried or is currently active; pick another candidate.", video_id),
                );
            }

            let url = format!("https://www.youtube.com/watch?v={}", video_id);
            run.push_job_progress(Some(&format!(
                "מחליף {}: מוריד סרטון חלופי...",
                if target == "karaoke" {
                    "גרסת קריוקי"
                } else {
                    "גרסת זמר"
                }
            )));
            match (hooks.download_audio)(url.clone()).await {
                Ok((bytes, yt_title)) => {
                    // Record previous video as tried
                    if target == "karaoke" {
                        if let Some(old_id) = run.karaoke_video_id.take() {
                            run.tried_karaoke_ids.insert(old_id.clone());
                            run.tried_videos.push(TriedVideo {
                                target: "karaoke".into(),
                                video_id: old_id.clone(),
                                title: run
                                    .karaoke_candidates
                                    .iter()
                                    .find(|c| c.video_id == old_id)
                                    .map(|c| c.title.clone())
                                    .unwrap_or_else(|| old_id.clone()),
                                url: run.karaoke_url.clone().unwrap_or_default(),
                                reason_he: reason_he.clone(),
                            });
                        }
                        run.karaoke_original = Some(bytes.clone());
                        run.karaoke_bytes = Some(bytes);
                        run.karaoke_ext = ".mp3".into();
                        run.karaoke_url = Some(url.clone());
                        run.karaoke_video_id = Some(video_id.clone());
                        run.excluded_scribe_ranges.clear();
                        run.video_swaps_karaoke += 1;
                    } else {
                        if let Some(old_id) = run.singer_video_id.take() {
                            run.tried_singer_ids.insert(old_id.clone());
                            run.tried_videos.push(TriedVideo {
                                target: "singer".into(),
                                video_id: old_id.clone(),
                                title: run
                                    .singer_candidates
                                    .iter()
                                    .find(|c| c.video_id == old_id)
                                    .map(|c| c.title.clone())
                                    .unwrap_or_else(|| old_id.clone()),
                                url: run.singer_url.clone().unwrap_or_default(),
                                reason_he: reason_he.clone(),
                            });
                        }
                        run.singer_original = Some(bytes.clone());
                        run.singer_bytes = Some(bytes);
                        run.singer_ext = ".mp3".into();
                        run.singer_url = Some(url.clone());
                        run.singer_video_id = Some(video_id.clone());
                        run.last_timing = None; // cached transcript belonged to old singer
                        run.excluded_scribe_ranges.clear();
                        if !run.is_two_versions() {
                            // Vocal-removed karaoke belonged to the old singer and must be regenerated in Stage 4
                            run.karaoke_bytes = None;
                            run.karaoke_original = None;
                            run.karaoke_url = None;
                            run.karaoke_video_id = None;
                        }
                        run.video_swaps_singer += 1;
                    }
                    run.offset_override = None;
                    run.dirty_since_retime = true;

                    let display_title = if yt_title.trim().is_empty() {
                        video_id.clone()
                    } else {
                        yt_title
                    };
                    run.log_step(
                        turn,
                        "switch_video",
                        format!(
                            "הוחלפה {} ל-\"{}\" ({})",
                            if target == "karaoke" {
                                "גרסת הקריוקי"
                            } else {
                                "גרסת הזמר"
                            },
                            display_title,
                            reason_he
                        ),
                        "ok",
                    );

                    // Upload new audio so Gemini can hear it on the next turn
                    let path_res = if target == "karaoke" {
                        run.write_karaoke_file()
                    } else {
                        run.write_singer_file()
                    };
                    let attached = match path_res {
                        Ok(p) => run.upload_audio_to_gemini(client, &p).await.ok().map(|f| {
                            (
                                format!(
                                    "New {} recording ({}):",
                                    target.to_uppercase(),
                                    display_title
                                ),
                                f,
                            )
                        }),
                        Err(_) => None,
                    };

                    let mut res = ToolExecResult::ok(
                        json!({
                            "ok": true,
                            "target": target,
                            "video_id": video_id,
                            "title": display_title,
                            "duration_seconds": if target == "karaoke" { run.karaoke_duration() } else { run.singer_duration() },
                            "note": "Switched audio. Call retime(scope='full') next to align with the new recording."
                        }),
                        format!("target={} video_id={}", target, video_id),
                    );
                    res.attached_audio = attached;
                    res
                }
                Err(e) => {
                    if target == "karaoke" {
                        run.tried_karaoke_ids.insert(video_id.clone());
                    } else {
                        run.tried_singer_ids.insert(video_id.clone());
                    }
                    ToolExecResult::rejected("download_failed", format!("Download failed: {}", e))
                }
            }
        }

        "trim_audio" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("singer");
            let from_sec = args
                .get("from_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            let to_sec = args
                .get("to_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("חיתוך הקדמה/סיום")
                .to_string();

            if let Some(to) = to_sec {
                if to - from_sec < MIN_TRIM_KEPT_SECONDS {
                    return ToolExecResult::rejected(
                        "trim_too_short",
                        format!(
                            "Kept audio must be at least {} seconds.",
                            MIN_TRIM_KEPT_SECONDS
                        ),
                    );
                }
            }

            let targets: Vec<&str> = match target {
                "both" if run.is_two_versions() => vec!["singer", "karaoke"],
                "karaoke" => vec!["karaoke"],
                _ => vec!["singer"],
            };

            let mut trimmed_info = Vec::new();
            let mut last_trimmed_path: Option<(String, PathBuf)> = None;

            for t in targets {
                let (orig_opt, ext) = if t == "karaoke" {
                    (run.karaoke_original.clone(), run.karaoke_ext.clone())
                } else {
                    (run.singer_original.clone(), run.singer_ext.clone())
                };
                let Some(orig) = orig_opt else {
                    return ToolExecResult::rejected(
                        "missing_audio",
                        format!("No {} audio to trim", t),
                    );
                };
                let tmp_in = run.work_dir.path().join(format!("orig_{}{}", t, ext));
                if let Err(e) = std::fs::write(&tmp_in, &orig) {
                    return ToolExecResult::rejected("io_error", e.to_string());
                }
                let trim_res =
                    tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, f64), String> {
                        let (mp3, dur) = audio::trim_to_mp3(&tmp_in, from_sec, to_sec, 192)?
                            .ok_or_else(|| {
                                "טווח החיתוך קצר מדי או מחוץ לגבולות ההקלטה.".to_string()
                            })?;
                        if dur < MIN_TRIM_KEPT_SECONDS {
                            return Err(format!("החלק שנותר קצר מדי ({:.1} שניות).", dur));
                        }
                        Ok((mp3, dur))
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);

                match trim_res {
                    Ok((mp3, dur)) => {
                        if t == "karaoke" {
                            run.karaoke_bytes = Some(mp3);
                            run.karaoke_ext = ".mp3".into();
                            if let Ok(p) = run.write_karaoke_file() {
                                last_trimmed_path = Some(("Trimmed KARAOKE audio:".into(), p));
                            }
                        } else {
                            run.singer_bytes = Some(mp3);
                            run.singer_ext = ".mp3".into();
                            run.last_timing = None; // trimmed singer needs fresh alignment
                            if !run.is_two_versions() {
                                // Vocal-removed karaoke belonged to the untrimmed singer and must be regenerated
                                run.karaoke_bytes = None;
                                run.karaoke_original = None;
                            }
                            if let Ok(p) = run.write_singer_file() {
                                last_trimmed_path = Some(("Trimmed SINGER audio:".into(), p));
                            }
                        }
                        trimmed_info.push(json!({"target": t, "new_duration_seconds": (dur * 10.0).round() / 10.0}));
                    }
                    Err(e) => return ToolExecResult::rejected("trim_failed", e),
                }
            }

            run.offset_override = None;
            run.excluded_scribe_ranges.clear();
            run.dirty_since_retime = true;
            run.audio_trims += 1;
            let range_str = match to_sec {
                Some(to) => format!("{:.1}s–{:.1}s", from_sec, to),
                None => format!("מ-{:.1}s עד הסוף", from_sec),
            };
            run.log_step(
                turn,
                "trim_audio",
                format!("חיתוך שמע ({}, {}): {}", target, range_str, reason_he),
                "ok",
            );

            let attached = match last_trimmed_path {
                Some((label, p)) => run
                    .upload_audio_to_gemini(client, &p)
                    .await
                    .ok()
                    .map(|f| (label, f)),
                None => None,
            };
            let mut res = ToolExecResult::ok(
                json!({
                    "ok": true,
                    "trimmed": trimmed_info,
                    "note": "Audio trimmed. Call retime(scope='full') next."
                }),
                format!("target={} from={:.1} to={:?}", target, from_sec, to_sec),
            );
            res.attached_audio = attached;
            res
        }

        "switch_to_vocal_removal" => {
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("מעבר להסרת שירה מגרסת הזמר")
                .to_string();
            let source = args
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("singer");
            if run.pinning.karaoke_pinned {
                run.log_step(
                    turn,
                    "switch_to_vocal_removal",
                    "נדחה מעבר להסרת שירה (גרסת הקריוקי נעולה ע\"י המשתמש)",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "pinned_karaoke",
                    "Cannot switch to vocal removal because the user provided and pinned their own karaoke track.",
                );
            }
            if source == "karaoke" {
                if run.pinning.singer_pinned {
                    run.log_step(
                        turn,
                        "switch_to_vocal_removal",
                        "נדחה קידום גרסת הקריוקי לזמר (גרסת הזמר נעולה ע\"י המשתמש)",
                        "rejected",
                    );
                    return ToolExecResult::rejected(
                        "pinned_singer",
                        "Cannot promote the karaoke track to singer because the singer track is pinned.",
                    );
                }
                let Some(k_bytes) = run.karaoke_bytes.take() else {
                    return ToolExecResult::rejected(
                        "missing_karaoke",
                        "No karaoke audio is currently loaded to promote to the singer track.",
                    );
                };
                let k_orig = run
                    .karaoke_original
                    .take()
                    .unwrap_or_else(|| k_bytes.clone());
                let k_ext = std::mem::replace(&mut run.karaoke_ext, ".mp3".into());
                let k_url = run.karaoke_url.take();
                let k_vid = run.karaoke_video_id.take();
                run.singer_original = Some(k_orig);
                run.singer_bytes = Some(k_bytes);
                run.singer_ext = k_ext;
                run.singer_url = k_url;
                run.singer_video_id = k_vid;
                run.audio_mode = "singer_only".into();
                run.switched_to_vocal_removal = true;
                run.offset_override = None;
                run.excluded_scribe_ranges.clear();
                run.dirty_since_retime = true;
                run.log_step(
                    turn,
                    "switch_to_vocal_removal",
                    format!(
                        "שימוש בשמע שסופק כגרסת הזמר והסרת שירה ממנו (htdemucs): {}",
                        reason_he
                    ),
                    "ok",
                );
                return ToolExecResult::ok(
                    json!({
                        "ok": true,
                        "audio_mode": "singer_only",
                        "source": "karaoke",
                        "note": "Promoted the supplied karaoke audio to the singer track and switched to singer_only mode (htdemucs vocal removal will cut the vocals from this audio automatically in Stage 4 after timing passes). Call retime(scope='full') now to transcribe and align lyrics to this audio."
                    }),
                    "promoted_karaoke_to_singer_only",
                );
            }
            if !run.is_two_versions() {
                return ToolExecResult::ok(
                    json!({"ok": true, "note": "Already in singer_only vocal-removal mode."}),
                    "already_singer_only",
                );
            }
            run.audio_mode = "singer_only".into();
            run.karaoke_bytes = None;
            run.karaoke_original = None;
            run.karaoke_url = None;
            run.karaoke_video_id = None;
            run.switched_to_vocal_removal = true;
            run.offset_override = None;
            run.excluded_scribe_ranges.clear();
            run.dirty_since_retime = true;
            run.log_step(
                turn,
                "switch_to_vocal_removal",
                format!("מעבר להסרת שירה (htdemucs): {}", reason_he),
                "ok",
            );
            ToolExecResult::ok(
                json!({
                    "ok": true,
                    "audio_mode": "singer_only",
                    "source": "singer",
                    "note": "Switched to singer_only mode (htdemucs vocal removal will run automatically in Stage 4 after timing passes). Call retime(scope='full') now to re-evaluate on the singer timeline (cached transcript will be reused at $0)."
                }),
                "switched_to_singer_only",
            )
        }

        "retime" => {
            let scope = args.get("scope").and_then(Value::as_str).unwrap_or("full");
            if scope == "full" {
                let fp = run.current_fingerprint();
                if !run.dirty_since_retime && fp.is_some() && fp == run.last_timed_fingerprint {
                    return ToolExecResult::rejected(
                        "duplicate_retime",
                        "Nothing changed since the last full retime. Edit lyrics, trim/switch audio, choose_timing_source, finish, or escalate instead.",
                    );
                }
                run.push_job_progress(Some("מריץ תזמון מחדש (ElevenLabs)..."));
                match run.run_timing(None, None).await {
                    Ok(diag) => {
                        let summary = if diag.clean {
                            format!("תזמון מחדש הצליח בצורה נקייה ({})", diag.timing_source)
                        } else {
                            format!(
                                "תזמון מחדש הושלם ({} בעיות חוסמות, {} הערות)",
                                diag.blocking_issues.len(),
                                diag.advisory_issues.len()
                            )
                        };
                        run.log_step(
                            turn,
                            "retime",
                            summary,
                            if diag.clean { "ok" } else { "info" },
                        );
                        ToolExecResult::ok(
                            json!({"ok": true, "diagnostics": diag.to_prompt_json()}),
                            format!(
                                "scope=full clean={} blocking={}",
                                diag.clean,
                                diag.blocking_issues.len()
                            ),
                        )
                    }
                    Err(e) => ToolExecResult::rejected("retime_failed", e),
                }
            } else {
                let vi_1based = args
                    .get("verse_index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let ws = args.get("window_start").and_then(Value::as_f64);
                let we = args.get("window_end").and_then(Value::as_f64);
                let (Some(ws), Some(we)) = (ws, we) else {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        "scope='verse' requires verse_index (1-based), window_start, and window_end",
                    );
                };
                if vi_1based == 0 || vi_1based > run.verses.len() || we <= ws {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        "Invalid verse_index or window",
                    );
                }
                run.push_job_progress(Some(&format!("מתזמן מחדש בית {}...", vi_1based)));
                match run.run_timing(Some((ws, we)), Some(vi_1based - 1)).await {
                    Ok(diag) => {
                        run.log_step(
                            turn,
                            "retime",
                            format!("תוזמן מחדש בית {} ({:.1}s–{:.1}s)", vi_1based, ws, we),
                            "ok",
                        );
                        ToolExecResult::ok(
                            json!({"ok": true, "diagnostics": diag.to_prompt_json()}),
                            format!("scope=verse v={}", vi_1based),
                        )
                    }
                    Err(e) => ToolExecResult::rejected("retime_failed", e),
                }
            }
        }

        "inspect_verse_timing" => {
            if run.last_timing.is_none() {
                return ToolExecResult::rejected(
                    "no_timing",
                    "Song has not been timed yet; call retime(scope='full') first.",
                );
            }
            let Some(arr) = args.get("verses").and_then(Value::as_array) else {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "verses must be a non-empty array of 1-based verse numbers",
                );
            };
            let mut verses: Vec<usize> = Vec::new();
            for item in arr {
                let Some(n) = item.as_u64().map(|v| v as usize) else {
                    continue;
                };
                if n == 0 || n > run.verses.len() {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        format!(
                            "Invalid verse number {} (song has {} verses)",
                            n,
                            run.verses.len()
                        ),
                    );
                }
                if !verses.contains(&n) {
                    verses.push(n);
                }
                if verses.len() >= 6 {
                    break;
                }
            }
            if verses.is_empty() {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "verses must contain at least one valid 1-based verse number",
                );
            }
            let margin = args
                .get("margin_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(4.0)
                .clamp(0.0, 15.0);
            let payload = run.inspect_verses(&verses, margin);
            let nums: Vec<String> = verses.iter().map(ToString::to_string).collect();
            run.log_step(
                turn,
                "inspect_verse_timing",
                format!("בדיקת תזמון מפורט לבתים {}", nums.join(", ")),
                "info",
            );
            ToolExecResult::ok(payload, format!("verses={}", nums.join(",")))
        }

        "set_alignment_hints" => {
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("עדכון רמזי תזמון לבתים")
                .to_string();
            let Some(arr) = args.get("hints").and_then(Value::as_array) else {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "hints must be a non-empty array of per-verse hint objects",
                );
            };
            if arr.is_empty() {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "hints must contain at least one verse hint",
                );
            }
            let mut next_hints = run.verse_hints.clone();
            next_hints.resize(run.verses.len(), VerseAlignmentHint::default());
            let mut updated_verses: Vec<usize> = Vec::new();
            for item in arr {
                let Some(v_num) = item
                    .get("verse_index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                else {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        "Each hint requires a 1-based integer verse_index",
                    );
                };
                if v_num == 0 || v_num > run.verses.len() {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        format!(
                            "Invalid verse_index {} (song has {} verses)",
                            v_num,
                            run.verses.len()
                        ),
                    );
                }
                let vi = v_num - 1;
                let has_align = item.get("alignment_text").is_some();
                let has_mode = item.get("timing_mode").is_some();
                if !has_align && !has_mode {
                    return ToolExecResult::rejected(
                        "invalid_args",
                        format!(
                            "Hint for verse {} must specify alignment_text and/or timing_mode",
                            v_num
                        ),
                    );
                }
                if let Some(raw_align) = item.get("alignment_text") {
                    let Some(s) = raw_align.as_str() else {
                        return ToolExecResult::rejected(
                            "invalid_args",
                            format!("alignment_text for verse {} must be a string", v_num),
                        );
                    };
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        next_hints[vi].alignment_text = None;
                    } else {
                        if let Err(err) = scribe::validate_alignment_text(&run.verses[vi], trimmed)
                        {
                            run.log_step(
                                turn,
                                "set_alignment_hints",
                                format!("נדחה רמז תזמון לבית {}: {}", v_num, err),
                                "rejected",
                            );
                            return ToolExecResult::rejected(
                                "invalid_alignment_text",
                                format!("Verse {}: {}", v_num, err),
                            );
                        }
                        next_hints[vi].alignment_text = Some(trimmed.to_string());
                    }
                }
                if let Some(raw_mode) = item.get("timing_mode") {
                    let Some(mode) = raw_mode.as_str() else {
                        return ToolExecResult::rejected(
                            "invalid_args",
                            format!("timing_mode for verse {} must be a string", v_num),
                        );
                    };
                    match mode {
                        "line_sweep" => next_hints[vi].timing_mode = Some("line_sweep".into()),
                        "word" | "" => next_hints[vi].timing_mode = None,
                        other => {
                            return ToolExecResult::rejected(
                                "invalid_args",
                                format!(
                                    "Invalid timing_mode '{}' for verse {} (expected 'word' or 'line_sweep')",
                                    other, v_num
                                ),
                            );
                        }
                    }
                }
                if !updated_verses.contains(&v_num) {
                    updated_verses.push(v_num);
                }
            }

            run.verse_hints = next_hints;
            run.dirty_since_retime = true;
            let nums: Vec<String> = updated_verses.iter().map(ToString::to_string).collect();
            run.log_step(
                turn,
                "set_alignment_hints",
                format!("עודכנו רמזי תזמון לבתים {}: {}", nums.join(", "), reason_he),
                "ok",
            );
            ToolExecResult::ok(
                json!({
                    "ok": true,
                    "updated_verses": updated_verses,
                    "note": "Alignment hints saved without changing displayed lyrics. Call retime(scope='full') next to apply (cached Scribe transcript will be reused at $0)."
                }),
                format!("verses={}", nums.join(",")),
            )
        }

        "exclude_scribe_ranges" => {
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("סינון טווחי Scribe")
                .to_string();
            let replace = args
                .get("replace")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let Some(arr) = args.get("ranges").and_then(Value::as_array) else {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "ranges must be an array of {start, end} objects",
                );
            };
            if !replace && arr.is_empty() {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "ranges must be non-empty unless replace=true",
                );
            }
            let mut parsed: Vec<(f64, f64)> = Vec::with_capacity(arr.len());
            for item in arr {
                let start = item.get("start").and_then(Value::as_f64);
                let end = item.get("end").and_then(Value::as_f64);
                match (start, end) {
                    (Some(s), Some(e)) if s.is_finite() && e.is_finite() && s >= 0.0 && e > s => {
                        parsed.push((s, e));
                    }
                    _ => {
                        return ToolExecResult::rejected(
                            "invalid_args",
                            "Each range must have finite numbers start >= 0 and end > start",
                        );
                    }
                }
            }
            if replace {
                run.excluded_scribe_ranges = parsed;
            } else {
                run.excluded_scribe_ranges.extend(parsed);
            }
            run.excluded_scribe_ranges
                .sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            let ranges_json: Vec<Value> = run
                .excluded_scribe_ranges
                .iter()
                .map(|&(s, e)| json!({"start": (s * 100.0).round() / 100.0, "end": (e * 100.0).round() / 100.0}))
                .collect();

            if run.last_timing.is_some() && !run.dirty_since_retime {
                match run.run_timing(None, None).await {
                    Ok(diag) => {
                        run.log_step(
                            turn,
                            "exclude_scribe_ranges",
                            format!(
                                "סוננו {} טווחי Scribe ({}): {}",
                                run.excluded_scribe_ranges.len(),
                                diag.timing_source,
                                reason_he
                            ),
                            if diag.clean { "ok" } else { "info" },
                        );
                        ToolExecResult::ok(
                            json!({
                                "ok": true,
                                "excluded_ranges": ranges_json,
                                "diagnostics": diag.to_prompt_json(),
                            }),
                            format!(
                                "ranges={} clean={}",
                                run.excluded_scribe_ranges.len(),
                                diag.clean
                            ),
                        )
                    }
                    Err(e) => ToolExecResult::rejected("retime_failed", e),
                }
            } else {
                run.dirty_since_retime = true;
                run.log_step(
                    turn,
                    "exclude_scribe_ranges",
                    format!(
                        "עודכנו {} טווחי Scribe לסינון: {}",
                        run.excluded_scribe_ranges.len(),
                        reason_he
                    ),
                    "ok",
                );
                ToolExecResult::ok(
                    json!({
                        "ok": true,
                        "excluded_ranges": ranges_json,
                        "note": "Excluded Scribe ranges saved. Call retime(scope='full') next to apply."
                    }),
                    format!("ranges={}", run.excluded_scribe_ranges.len()),
                )
            }
        }

        "choose_timing_source" => {
            let default_source = args
                .get("default_source")
                .and_then(Value::as_str)
                .unwrap_or("forced_alignment");
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("בחירת מקור תזמון")
                .to_string();
            let Some(timing_versions) = run
                .last_timing
                .as_ref()
                .and_then(|m| m.get("timing_versions"))
                .cloned()
            else {
                return ToolExecResult::rejected(
                    "no_timing_versions",
                    "Both forced_alignment and scribe versions are not available yet; run retime first.",
                );
            };
            let Some(base_ver) = timing_versions.get(default_source) else {
                return ToolExecResult::rejected("invalid_source", "Unknown timing source");
            };
            let Some(base_map) = base_ver.as_object() else {
                return ToolExecResult::rejected("invalid_source", "Malformed timing version");
            };
            let mut next_built = build_verses_from_timing(&run.verses, &run.verse_hints, base_map);
            let mut override_count = 0usize;
            if let Some(arr) = args.get("verse_overrides").and_then(Value::as_array) {
                for item in arr {
                    let Some(vi) = item
                        .get("verse_index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                    else {
                        continue;
                    };
                    let Some(src) = item.get("source").and_then(Value::as_str) else {
                        continue;
                    };
                    if vi == 0 || vi > next_built.len() {
                        continue;
                    }
                    let Some(src_map) = timing_versions.get(src).and_then(Value::as_object) else {
                        continue;
                    };
                    let src_verses =
                        build_verses_from_timing(&run.verses, &run.verse_hints, src_map);
                    if let Some(v) = src_verses.get(vi - 1) {
                        if v.start_time.is_some() {
                            next_built[vi - 1] = v.clone();
                            override_count += 1;
                        }
                    }
                }
            }
            run.built_verses = next_built;
            // Sync timings back into last_timing so evaluate_timing sees updated timings
            if let Some(lt) = run.last_timing.as_mut() {
                lt.insert("timing_source".into(), json!(default_source));
                let timings_val: Vec<Value> = run
                    .built_verses
                    .iter()
                    .map(|v| json!({"start_time": v.start_time, "end_time": v.end_time}))
                    .collect();
                lt.insert("timings".into(), Value::Array(timings_val));
            }
            run.timing_source_overrides += 1;
            let s_dur = run.singer_duration();
            let k_dur = run.karaoke_duration();
            let diag = evaluate_timing(
                &run.verses,
                run.last_timing.as_ref().unwrap(),
                s_dur,
                k_dur,
                run.is_two_versions(),
            );
            run.diagnostics = Some(diag.clone());
            run.log_step(
                turn,
                "choose_timing_source",
                format!(
                    "בחירת מקור תזמון ({}, {} עקיפות בתים): {}",
                    default_source, override_count, reason_he
                ),
                "ok",
            );
            ToolExecResult::ok(
                json!({"ok": true, "diagnostics": diag.to_prompt_json()}),
                format!("default={} overrides={}", default_source, override_count),
            )
        }

        "recompute_sync" => {
            if !run.is_two_versions() || run.singer_bytes.is_none() || run.karaoke_bytes.is_none() {
                return ToolExecResult::rejected(
                    "not_two_versions",
                    "recompute_sync requires two_versions mode with both singer and karaoke audio loaded.",
                );
            }
            let Some(hint) = args
                .get("hint_offset_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            else {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "hint_offset_seconds must be a finite number (karaoke_time - singer_time).",
                );
            };
            let radius = args
                .get("search_radius_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(5.0)
                .clamp(1.0, 20.0);
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("סנכרון ממוקד לפי רמז")
                .to_string();

            let (singer_path, karaoke_path) =
                match (run.write_singer_file(), run.write_karaoke_file()) {
                    (Ok(s), Ok(k)) => (s, k),
                    (Err(e), _) | (_, Err(e)) => {
                        return ToolExecResult::rejected("io_error", e);
                    }
                };
            run.push_job_progress(Some(&format!(
                "מחשב מחדש סנכרון סביב {:+.1} שניות...",
                hint
            )));
            let sync_res =
                tokio::task::spawn_blocking(move || -> Result<Option<sync::Sync>, String> {
                    let k = sync::mono_16k(
                        &audio::decode(&karaoke_path)
                            .map_err(|e| format!("קובץ הקריוקי: {}", e))?,
                    );
                    let s = sync::mono_16k(
                        &audio::decode(&singer_path).map_err(|e| format!("קובץ הזמר: {}", e))?,
                    );
                    // sync::find_offset_near uses `singer = karaoke + offset`, opposite sign of `karaoke - singer`.
                    Ok(sync::find_offset_near(&k, &s, -hint, radius))
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);

            let found = match sync_res {
                Ok(Some(f)) => f,
                Ok(None) => {
                    return ToolExecResult::rejected(
                        "sync_no_overlap",
                        format!(
                            "No valid audio overlap found within {:+.1}s ± {:.1}s.",
                            hint, radius
                        ),
                    );
                }
                Err(e) => return ToolExecResult::rejected("sync_failed", e),
            };
            let found_offset = -found.offset;
            if found.agreement >= MIN_SYNC_AGREEMENT {
                run.offset_override = Some(auto_timing::OffsetOverride {
                    offset_seconds: found_offset,
                    agreement: Some(found.agreement),
                    manual: false,
                });
                run.offset_overrides += 1;
                match run.run_timing(None, None).await {
                    Ok(diag) => {
                        run.log_step(
                            turn,
                            "recompute_sync",
                            format!(
                                "סנכרון ממוקד ננעל על {:+.2}s (התאמה {:.0}%): {}",
                                found_offset,
                                found.agreement * 100.0,
                                reason_he
                            ),
                            "ok",
                        );
                        ToolExecResult::ok(
                            json!({
                                "ok": true,
                                "locked": true,
                                "offset_seconds": found_offset,
                                "sync_agreement": found.agreement,
                                "diagnostics": diag.to_prompt_json(),
                            }),
                            format!(
                                "locked offset={:+.2}s agree={:.0}%",
                                found_offset,
                                found.agreement * 100.0
                            ),
                        )
                    }
                    Err(e) => ToolExecResult::rejected("retime_failed", e),
                }
            } else {
                run.log_step(
                    turn,
                    "recompute_sync",
                    format!(
                        "סנכרון ממוקד סביב {:+.1}s לא ננעל (התאמה {:.0}%, הצעה {:+.2}s)",
                        hint,
                        found.agreement * 100.0,
                        found_offset
                    ),
                    "info",
                );
                ToolExecResult::ok(
                    json!({
                        "ok": true,
                        "locked": false,
                        "best_offset_seconds": found_offset,
                        "sync_agreement": found.agreement,
                        "note": "Onset sync agreement near your hint is still below 50% (common on synth/MIDI playbacks). If listening confirms identical tempo and arrangement throughout the entire song, call `set_audio_offset(offset_seconds)` with the exact karaoke_time - singer_time. Otherwise swap video, switch to vocal removal (if unpinned), or escalate."
                    }),
                    format!(
                        "unlocked best={:+.2}s agree={:.0}%",
                        found_offset,
                        found.agreement * 100.0
                    ),
                )
            }
        }

        "set_audio_offset" => {
            if !run.is_two_versions() || run.singer_bytes.is_none() || run.karaoke_bytes.is_none() {
                return ToolExecResult::rejected(
                    "not_two_versions",
                    "set_audio_offset requires two_versions mode with both singer and karaoke audio loaded.",
                );
            }
            let Some(offset_seconds) = args
                .get("offset_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            else {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "offset_seconds must be a finite number (karaoke_time - singer_time).",
                );
            };
            let reason_he = args
                .get("reason_he")
                .and_then(Value::as_str)
                .unwrap_or("קביעת היסט שמע ידנית")
                .to_string();

            // Guardrail: reject offsets that throw away most of the shorter track outside [0, karaoke_duration]
            if let (Some(k_dur), Some(s_dur)) = (run.karaoke_duration(), run.singer_duration()) {
                let shorter = k_dur.min(s_dur);
                let overlap =
                    (k_dur.min(s_dur + offset_seconds) - 0.0_f64.max(offset_seconds)).max(0.0);
                let min_required = if shorter >= 30.0 {
                    (shorter * 0.5).max(20.0)
                } else {
                    shorter * 0.5
                };
                if overlap < min_required {
                    return ToolExecResult::rejected(
                        "offset_out_of_bounds",
                        format!(
                            "offset_seconds={:+.2}s leaves only {:.1}s overlap between karaoke ({:.1}s) and singer ({:.1}s). Provide an offset that keeps the lyrics inside [0, {:.1}s].",
                            offset_seconds, overlap, k_dur, s_dur, k_dur
                        ),
                    );
                }
            }

            let prev_override = run.offset_override;
            let current_agree = run.diagnostics.as_ref().and_then(|d| d.sync_agreement);
            run.offset_override = Some(auto_timing::OffsetOverride {
                offset_seconds,
                agreement: current_agree,
                manual: true,
            });
            run.push_job_progress(Some(&format!(
                "מחיל היסט שמע {:+.2} שניות ומתזמן מחדש...",
                offset_seconds
            )));
            match run.run_timing(None, None).await {
                Ok(diag) => {
                    run.offset_overrides += 1;
                    run.log_step(
                        turn,
                        "set_audio_offset",
                        format!(
                            "הוגדר היסט שמע ידני ({:+.2}s): {}",
                            offset_seconds, reason_he
                        ),
                        if diag.has_blocking_issues() {
                            "info"
                        } else {
                            "ok"
                        },
                    );
                    ToolExecResult::ok(
                        json!({
                            "ok": true,
                            "offset_seconds": offset_seconds,
                            "diagnostics": diag.to_prompt_json(),
                            "note": "Applied manual audio offset and re-projected timings at $0. Verify the updated verse_ranges against the karaoke audio before calling finish."
                        }),
                        format!(
                            "offset={:+.2}s blocking={}",
                            offset_seconds,
                            diag.blocking_issues.len()
                        ),
                    )
                }
                Err(e) => {
                    run.offset_override = prev_override;
                    ToolExecResult::rejected("retime_failed", e)
                }
            }
        }

        "suggest_improvement" => {
            if run.suggestions_submitted >= MAX_SUGGESTIONS_PER_RUN {
                return ToolExecResult::rejected(
                    "suggestion_cap_reached",
                    format!(
                        "Reached MAX_SUGGESTIONS_PER_RUN ({}). Continue repairing or finish/escalate.",
                        MAX_SUGGESTIONS_PER_RUN
                    ),
                );
            }
            let category = args
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("other")
                .to_string();
            let severity = args
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("helpful")
                .to_string();
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let suggestion = args
                .get("suggestion")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() || suggestion.is_empty() {
                return ToolExecResult::rejected(
                    "invalid_args",
                    "Both title and suggestion must be non-empty.",
                );
            }
            run.suggestions_submitted += 1;
            let lang = Some(storage::detect_language(&run.verses.join("\n")).to_string());
            let diag = run.diagnostics.as_ref();
            telemetry::record_agent_improvement_suggestion(&AgentImprovementSuggestionReport {
                agent_run_id: run.run_id.clone(),
                song_key: run.song_key(),
                title_song: Some(run.title.clone()),
                artist: Some(run.artist.clone()),
                round_number: run.round_number,
                turn_number: turn,
                category: category.clone(),
                severity: severity.clone(),
                title: title.clone(),
                suggestion,
                audio_mode: run.audio_mode.clone(),
                karaoke_pinned: run.pinning.karaoke_pinned,
                singer_pinned: run.pinning.singer_pinned,
                language: lang,
                sync_agreement: diag.and_then(|d| d.sync_agreement),
                fa_overall_loss: diag.and_then(|d| d.fa_overall_loss),
                fa_properly_timed_share: diag.and_then(|d| d.fa_properly_timed_share),
                tools_called_so_far: run.tools_called_so_far.clone(),
            });
            run.log_step(
                turn,
                "suggest_improvement",
                format!("הצעת שיפור לסוכן נשלחה לטלמטריה: {}", title),
                "info",
            );
            ToolExecResult::ok(
                json!({"recorded": true}),
                format!("category={} severity={}", category, severity),
            )
        }

        "finish" => {
            if run.dirty_since_retime {
                run.log_step(
                    turn,
                    "finish",
                    "נדחה סיום: יש לבצע retime לאחר שינוי במילים או בשמע",
                    "rejected",
                );
                return ToolExecResult::rejected(
                    "finish_blocked_dirty",
                    "Lyrics or audio changed since the last retime. You MUST call retime(scope='full') before finish.",
                );
            }
            if let Some(diag) = run.diagnostics.as_ref() {
                if diag.has_blocking_issues() {
                    let msg = format!(
                        "Cannot finish while blocking issues remain: {}. Fix them or call escalate.",
                        diag.blocking_issues.join("; ")
                    );
                    run.log_step(
                        turn,
                        "finish",
                        "נדחה סיום: נותרו בעיות חוסמות בתזמון",
                        "rejected",
                    );
                    return ToolExecResult::rejected("finish_blocked_errors", msg);
                }
            } else {
                return ToolExecResult::rejected(
                    "finish_blocked_no_timing",
                    "Song has not been timed yet; call retime(scope='full') first.",
                );
            }
            let summary_he = args
                .get("summary_he")
                .and_then(Value::as_str)
                .unwrap_or("השיר הוכן ותוזמן בהצלחה ומוכן לבדיקה.")
                .trim()
                .to_string();
            let notes_for_reviewer_he: Vec<String> = args
                .get("notes_for_reviewer_he")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let repaired = turn > 1
                || run.lyrics_edits > 0
                || run.video_swaps_singer > 0
                || run.video_swaps_karaoke > 0
                || run.audio_trims > 0
                || run.timing_source_overrides > 0
                || run.offset_overrides > 0
                || run.switched_to_vocal_removal
                || run.verse_hints.iter().any(|h| !h.is_empty())
                || !run.excluded_scribe_ranges.is_empty();
            run.log_step(turn, "finish", summary_he.clone(), "ok");
            let mut res = ToolExecResult::ok(json!({"ok": true}), "finished");
            res.terminal = Some(LoopOutcome::Finished {
                summary_he,
                notes_for_reviewer_he,
                repaired,
            });
            res
        }

        "escalate" => {
            let summary_he = args
                .get("summary_he")
                .and_then(Value::as_str)
                .unwrap_or("הסוכן זיהה בעיה שדורשת התערבות ידנית.")
                .trim()
                .to_string();
            let issues_he: Vec<String> = args
                .get("issues_he")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let suggested_user_actions_he: Vec<String> = args
                .get("suggested_user_actions_he")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            run.log_step(turn, "escalate", summary_he.clone(), "info");
            let mut res = ToolExecResult::ok(json!({"ok": true}), "escalated");
            res.terminal = Some(LoopOutcome::Escalated {
                summary_he,
                issues_he,
                suggested_user_actions_he,
                cap_hit: None,
            });
            res
        }

        other => ToolExecResult::rejected("unknown_tool", format!("Unknown tool: {}", other)),
    }
}

// ---------------------------------------------------------------- Stage 4: Finalization & saving

async fn finish_after_loop(
    run: &mut WorkingRun,
    outcome: LoopOutcome,
    hooks: &AgentHooks,
    started_total: Instant,
) -> Result<Value, String> {
    match outcome {
        LoopOutcome::Cancelled => {
            emit_run_telemetry(run, "cancelled", None, None, None, started_total);
            Err("התהליך בוטל.".into())
        }
        LoopOutcome::Escalated {
            summary_he,
            issues_he,
            suggested_user_actions_he,
            cap_hit,
        } => finalize_escalated(
            run,
            summary_he,
            issues_he,
            suggested_user_actions_he,
            cap_hit,
            started_total,
        ),
        LoopOutcome::Finished {
            summary_he,
            mut notes_for_reviewer_he,
            repaired,
        } => {
            let fin_start = Instant::now();
            // Determine whether we still need vocal removal and/or AI background
            let existing_song = run.song_id.as_deref().and_then(storage::get_song);
            let need_vocal_removal = run.audio_mode == "singer_only" && run.karaoke_bytes.is_none();
            let already_has_bg = existing_song
                .as_ref()
                .is_some_and(|s| s.has_background == Some(true));
            let need_bg = !already_has_bg && !run.verses.is_empty();

            if need_vocal_removal && need_bg {
                run.push_job_progress(Some("מסיר שירה ויוצר רקע AI במקביל..."));
            } else if need_vocal_removal {
                run.push_job_progress(Some("מסיר שירה מגרסת הזמר..."));
            } else if need_bg {
                run.push_job_progress(Some("יוצר תמונת רקע מותאמת למילים..."));
            }

            let lyrics_joined = run.verses.join("\n\n");
            let singer_for_vocals = run.singer_bytes.clone();
            let singer_ext_for_vocals = run.singer_ext.clone();
            let jid = run.job_id.clone();
            let title_for_bg = run.title.clone();
            let artist_for_bg = run.artist.clone();
            let text_color_for_bg = run.text_color.clone();

            let (vocals_res, bg_res) = tokio::join!(
                async {
                    if need_vocal_removal {
                        match singer_for_vocals {
                            Some(bytes) => {
                                Some((hooks.remove_vocals)(bytes, singer_ext_for_vocals, jid).await)
                            }
                            None => Some(Err("חסרה גרסת זמר להסרת שירה".to_string())),
                        }
                    } else {
                        None
                    }
                },
                async {
                    if need_bg {
                        let mut incurred = None;
                        let res = gemini_background::generate_background_with_cost(
                            &title_for_bg,
                            &artist_for_bg,
                            &lyrics_joined,
                            "",
                            &text_color_for_bg,
                            &mut incurred,
                        )
                        .await;
                        Some((res, incurred))
                    } else {
                        None
                    }
                }
            );

            // Handle vocal removal outcome
            if let Some(vres) = vocals_res {
                match vres {
                    Ok((mp3, wait_ms)) => {
                        run.latency_ms_vocal_queue_wait = wait_ms;
                        run.karaoke_bytes = Some(mp3);
                        run.karaoke_ext = ".mp3".into();
                        run.log_step(0, "remove_vocals", "הסרת השירה הושלמה בהצלחה", "ok");
                    }
                    Err(e) => {
                        run.log_step(
                            0,
                            "remove_vocals",
                            format!("הסרת השירה נכשלה: {}", e),
                            "error",
                        );
                        return finalize_escalated(
                            run,
                            format!("התזמון עבר בהצלחה, אך הסרת השירה נכשלה: {}", e),
                            vec![format!("הסרת השירה נכשלה: {}", e)],
                            vec!["פתח בסטודיו ולחץ 'הסר שירה' או בחר גרסת קריוקי מיוטיוב.".into()],
                            None,
                            started_total,
                        );
                    }
                }
            }

            // Handle AI background outcome (non-fatal if transient error)
            let mut bg_image_bytes: Option<Vec<u8>> = None;
            if let Some((bres, incurred)) = bg_res {
                if let Some(c) = incurred.as_ref() {
                    let usd = c
                        .get("total_cost_usd")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    run.cost.background_usd += usd;
                }
                match bres {
                    Ok(data) => {
                        if let Some(b64) = data.get("png_base64").and_then(Value::as_str) {
                            if let Ok(decoded) =
                                base64::engine::general_purpose::STANDARD.decode(b64.as_bytes())
                            {
                                bg_image_bytes = Some(decoded);
                                run.log_step(
                                    0,
                                    "generate_background",
                                    "נוצרה תמונת רקע AI לשיר",
                                    "ok",
                                );
                            }
                        }
                    }
                    Err(e) => {
                        notes_for_reviewer_he.push(format!(
                            "יצירת תמונת הרקע האוטומטית נכשלה ({}) — ניתן ליצור רקע ידנית בסטודיו.",
                            e.0
                        ));
                        run.log_step(
                            0,
                            "generate_background",
                            format!("יצירת הרקע נכשלה (לא חוסם): {}", e.0),
                            "info",
                        );
                    }
                }
            }

            let review_details =
                build_review_details(run, Vec::new(), Vec::new(), notes_for_reviewer_he.clone());
            let saved = save_working_song(
                run,
                "needs_review",
                &summary_he,
                Some(review_details),
                bg_image_bytes.as_deref(),
            )?;
            run.song_id = Some(saved.id.clone());
            run.latency_ms_finalize = fin_start.elapsed().as_millis() as u64;

            store_in_memory_session(
                run,
                &saved.id,
                "needs_review",
                &summary_he,
                Vec::new(),
                Vec::new(),
                notes_for_reviewer_he.clone(),
            );

            let outcome_label = if repaired {
                "repaired_clean"
            } else {
                "clean_fast_path"
            };
            emit_run_telemetry(run, outcome_label, None, None, None, started_total);

            Ok(json!({
                "song_id": saved.id,
                "song": saved.to_value(),
                "review_status": "needs_review",
                "summary_he": summary_he,
                "notes_for_reviewer_he": notes_for_reviewer_he,
                "cost_usd": run.cost.total(),
            }))
        }
    }
}

fn finalize_escalated(
    run: &mut WorkingRun,
    summary_he: String,
    issues_he: Vec<String>,
    suggested_user_actions_he: Vec<String>,
    cap_hit: Option<String>,
    started_total: Instant,
) -> Result<Value, String> {
    let review_details = build_review_details(
        run,
        issues_he.clone(),
        suggested_user_actions_he.clone(),
        Vec::new(),
    );
    let saved = save_working_song(
        run,
        "needs_attention",
        &summary_he,
        Some(review_details),
        None,
    )?;
    run.song_id = Some(saved.id.clone());

    store_in_memory_session(
        run,
        &saved.id,
        "needs_attention",
        &summary_he,
        issues_he.clone(),
        suggested_user_actions_he.clone(),
        Vec::new(),
    );

    emit_run_telemetry(
        run,
        "escalated",
        cap_hit.as_deref(),
        Some(&summary_he),
        None,
        started_total,
    );

    Ok(json!({
        "song_id": saved.id,
        "song": saved.to_value(),
        "review_status": "needs_attention",
        "summary_he": summary_he,
        "issues_he": issues_he,
        "suggested_user_actions_he": suggested_user_actions_he,
        "cost_usd": run.cost.total(),
    }))
}

fn build_review_details(
    run: &WorkingRun,
    issues_he: Vec<String>,
    suggested_user_actions_he: Vec<String>,
    notes_for_reviewer_he: Vec<String>,
) -> AiReviewDetails {
    let latest_lyrics = run.verses.join("\n\n");
    AiReviewDetails {
        last_run_id: (!run.run_id.is_empty()).then(|| run.run_id.clone()),
        round_number: run.round_number.max(1),
        issues_he,
        suggested_user_actions_he,
        notes_for_reviewer_he,
        initial_lyrics: (!run.initial_lyrics.is_empty()).then(|| run.initial_lyrics.clone()),
        latest_lyrics: (!latest_lyrics.is_empty()).then_some(latest_lyrics),
        action_log: run.action_log.clone(),
        tried_videos: run.tried_videos.clone(),
        pinning: Some(run.pinning.clone()),
        cost: (run.cost.total() > 0.0).then(|| run.cost.clone()),
    }
}

fn save_working_song(
    run: &WorkingRun,
    review_status: &str,
    summary_he: &str,
    review_details: Option<AiReviewDetails>,
    bg_bytes: Option<&[u8]>,
) -> Result<Song, String> {
    let existing_before = run.song_id.as_deref().and_then(storage::get_song);
    let existed_before = existing_before.is_some();
    let old_pitch = existing_before
        .as_ref()
        .map(Song::pitch_profile)
        .unwrap_or_else(|| crate::pitch::uniform_profile(0));
    let mut song = existing_before.unwrap_or_default();

    song.title = Some(run.title.clone());
    song.artist = Some(run.artist.clone());
    song.verses = if !run.built_verses.is_empty() && run.built_verses.len() == run.verses.len() {
        run.built_verses.clone()
    } else {
        run.verses
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let hint = run.verse_hints.get(i);
                let alignment_text = hint
                    .and_then(|h| h.alignment_text.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from);
                let timing_mode = hint
                    .filter(|h| h.is_line_sweep())
                    .map(|_| "line_sweep".to_string());
                Verse {
                    id: Some(json!(i + 1)),
                    text: Some(text.clone()),
                    alignment_text,
                    timing_mode,
                    start_time: None,
                    end_time: None,
                    lines: None,
                    extra: Map::new(),
                }
            })
            .collect()
    };

    song.ai_review_status = Some(review_status.to_string());
    song.ai_review_summary = Some(summary_he.to_string());
    song.ai_review_details = review_details;
    song.audio_mode = Some(run.audio_mode.clone());
    song.karaoke_from_singer = (run.audio_mode == "singer_only").then_some(true);
    song.youtube_url = run
        .karaoke_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(String::from);
    song.singer_youtube_url = run
        .singer_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(String::from);
    if bg_bytes.is_some()
        || !song
            .text_color
            .as_deref()
            .is_some_and(crate::theme::is_hex_color)
    {
        song.text_color = Some(run.text_color.clone());
    }
    if !existed_before
        && !song
            .text_bg_color
            .as_deref()
            .is_some_and(crate::theme::is_hex_color)
    {
        song.text_bg_color = Some(crate::theme::DEFAULT_TEXT_BG_COLOR.into());
    }
    if bg_bytes.is_some() {
        song.theme = Some("ai".into());
        song.background_text_color = Some(run.text_color.clone());
    }

    if let Some(dur) = run.karaoke_duration().or_else(|| run.singer_duration()) {
        song.duration = Some(crate::py::round_to(dur, 1));
    }

    let cur_karaoke_sha = run.karaoke_bytes.as_deref().map(auto_timing::sha256_bytes);
    let cur_singer_sha = run.singer_bytes.as_deref().map(auto_timing::sha256_bytes);
    let karaoke_changed = cur_karaoke_sha != run.saved_karaoke_sha256;
    let singer_changed = cur_singer_sha != run.saved_singer_sha256;
    let drop_stale_audio =
        existed_before && run.karaoke_bytes.is_none() && run.saved_karaoke_sha256.is_some();

    if karaoke_changed {
        // Karaoke recording changed or was dropped: clear stale tempo so `finalize_saved_song` re-detects it.
        song.bpm = song::Bpm::NotDetected;
    }

    let audio_arg = if karaoke_changed || !existed_before {
        run.karaoke_bytes
            .as_deref()
            .map(|b| (b, run.karaoke_ext.as_str()))
    } else {
        None
    };
    let audio_written = audio_arg.is_some_and(|(b, _)| !b.is_empty());
    let singer_arg = if singer_changed || !existed_before {
        run.singer_bytes
            .as_deref()
            .map(|b| (b, run.singer_ext.as_str()))
    } else {
        None
    };

    let mut saved = storage::save_song(song, audio_arg, singer_arg)
        .map_err(|e| format!("שמירת השיר נכשלה: {}", e))?;

    if drop_stale_audio {
        storage::delete_audio(&saved.id).map_err(|e| format!("מחיקת שמע ישן נכשלה: {}", e))?;
        saved.has_audio = Some(false);
        saved.audio_path = None;
        saved.audio_filename = None;
    }

    let background = match bg_bytes {
        Some(bytes) => storage::SidecarUpdate::Save(bytes),
        None => storage::SidecarUpdate::Keep,
    };
    let transcript = match run.last_timing.as_ref().and_then(|m| m.get("transcript")) {
        Some(t) => storage::SidecarUpdate::Save(t),
        None if singer_changed => storage::SidecarUpdate::Delete,
        None => storage::SidecarUpdate::Keep,
    };
    storage::finalize_saved_song(
        &mut saved,
        storage::FinalizeSavedSong {
            old_pitch,
            audio_written: audio_written || drop_stale_audio,
            background,
            transcript,
            transcript_shift_cut_from: 0.0,
        },
    )
    .map_err(|e| format!("שמירת קבצי השיר נכשלה: {}", e))?;

    let final_song = storage::get_song(&saved.id).unwrap_or(saved);
    if !existed_before {
        telemetry::record_song_milestone_for(
            "song_created",
            &final_song,
            Some(json!({ "source": "ai_agent", "review_status": review_status })),
        );
    }
    Ok(final_song)
}

fn store_in_memory_session(
    run: &WorkingRun,
    song_id: &str,
    review_status: &str,
    summary_he: &str,
    issues_he: Vec<String>,
    suggested_user_actions_he: Vec<String>,
    notes_for_reviewer_he: Vec<String>,
) {
    agent_sessions::upsert(AgentSession {
        song_id: song_id.to_string(),
        last_run_id: run.run_id.clone(),
        round_number: run.round_number,
        title: run.title.clone(),
        artist: run.artist.clone(),
        pinning: run.pinning.clone(),
        conversation: run.conversation.clone(),
        tried_singer_ids: run.tried_singer_ids.clone(),
        tried_karaoke_ids: run.tried_karaoke_ids.clone(),
        tried_videos: run.tried_videos.clone(),
        singer_candidates: run.singer_candidates.clone(),
        karaoke_candidates: run.karaoke_candidates.clone(),
        initial_lyrics: run.initial_lyrics.clone(),
        latest_lyrics: run.verses.join("\n\n"),
        action_log: run.action_log.clone(),
        review_status: review_status.to_string(),
        summary_he: summary_he.to_string(),
        issues_he,
        suggested_user_actions_he,
        notes_for_reviewer_he,
        last_snapshot: run.snapshot(),
        cost: run.cost.clone(),
        updated_at: Instant::now(),
    });
}

fn emit_run_telemetry(
    run: &WorkingRun,
    outcome: &str,
    cap_hit: Option<&str>,
    escalation_reason: Option<&str>,
    error_message: Option<&str>,
    started_total: Instant,
) {
    let diag = run.diagnostics.as_ref();
    let lang = (!run.verses.is_empty())
        .then(|| storage::detect_language(&run.verses.join("\n")).to_string());
    telemetry::record_agent_prep_run(&AgentPrepRunReport {
        agent_run_id: run.run_id.clone(),
        parent_run_id: run.parent_run_id.clone(),
        batch_id: run.batch_id.clone(),
        song_id: run.song_id.clone(),
        title: Some(run.title.clone()),
        artist: Some(run.artist.clone()),
        mode: run.mode.clone(),
        round_number: run.round_number,
        audio_mode: run.audio_mode.clone(),
        initial_audio_mode: run.initial_audio_mode.clone(),
        karaoke_pinned: run.pinning.karaoke_pinned,
        singer_pinned: run.pinning.singer_pinned,
        lyrics_provided: run.lyrics_provided,
        has_user_guidance: run.guidance.is_some(),
        language: lang,
        outcome: outcome.to_string(),
        cap_hit: cap_hit.map(String::from),
        escalation_reason: escalation_reason.map(String::from),
        error_message: error_message.map(String::from),
        l1_initial_clean: run.l1_initial_clean,
        qa_initial_verdict: run.qa_initial_verdict.clone(),
        initial_sync_agreement: run.initial_sync_agreement,
        final_sync_agreement: diag.and_then(|d| d.sync_agreement),
        initial_fa_properly_timed_share: run.initial_fa_properly_timed_share,
        final_fa_properly_timed_share: diag.and_then(|d| d.fa_properly_timed_share),
        turns_used: run.turns_used,
        tool_calls_total: run.tool_calls_total,
        tool_rejections_total: run.tool_rejections_total,
        video_swaps_singer: run.video_swaps_singer,
        video_swaps_karaoke: run.video_swaps_karaoke,
        youtube_searches: run.youtube_searches,
        lyrics_edits: run.lyrics_edits,
        lyrics_researches: run.lyrics_researches,
        audio_trims: run.audio_trims,
        timing_calls: run.timing_calls,
        timing_source_overrides: run.timing_source_overrides,
        switched_to_vocal_removal: run.switched_to_vocal_removal,
        suggestions_submitted: run.suggestions_submitted,
        input_tokens: run.input_tokens,
        output_tokens: run.output_tokens,
        thinking_tokens: run.thinking_tokens,
        agent_llm_cost_usd: run.cost.gemini_agent_usd,
        lyrics_cost_usd: run.cost.lyrics_usd,
        elevenlabs_cost_usd: run.cost.elevenlabs_usd,
        background_cost_usd: run.cost.background_usd,
        total_run_cost_usd: run.cost.total(),
        latency_ms_total: started_total.elapsed().as_millis() as u64,
        latency_ms_fast_path: run.latency_ms_fast_path,
        latency_ms_agent_loop: run.latency_ms_agent_loop,
        latency_ms_vocal_queue_wait: run.latency_ms_vocal_queue_wait,
        latency_ms_finalize: run.latency_ms_finalize,
        agent_trace: Some(Value::Array(run.trace.clone())),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{delete, get, post},
        Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Generate a tiny valid stereo WAV (2 s silence/tone) so audio::decode / probe_duration / trim_pcm work in tests.
    fn make_test_wav(seconds: f64) -> Vec<u8> {
        let rate = 16_000u32;
        let frames = (rate as f64 * seconds) as usize;
        let samples: Vec<f32> = (0..frames)
            .map(|i| (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / rate as f32).sin() * 0.2)
            .collect();
        crate::sync::wav_clip(&samples, 0.0, seconds)
    }

    /// Tiny valid 16:9 PNG image for mock Gemini background generation.
    fn make_test_png_b64() -> String {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 16, 9);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            let mut pixels = Vec::with_capacity(16 * 9 * 4);
            for _ in 0..(16 * 9) {
                pixels.extend_from_slice(&[15, 23, 42, 255]);
            }
            writer.write_image_data(&pixels).unwrap();
        }
        base64::engine::general_purpose::STANDARD.encode(buf)
    }

    fn gemini_fn_call_response(name: &str, args: Value) -> Value {
        json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": name,
                            "args": args
                        },
                        "thoughtSignature": "sig_test"
                    }]
                }
            }],
            "usageMetadata": {
                "promptTokenCount": 2000,
                "candidatesTokenCount": 120,
                "thoughtsTokenCount": 80,
                "totalTokenCount": 2200
            }
        })
    }

    use crate::TEST_ENV_LOCK as ENV_LOCK;

    fn ensure_test_config() {
        let dir = std::env::temp_dir().join(format!("singalong-agent-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        crate::config::init(dir);
    }

    #[tokio::test]
    async fn full_agent_lifecycle_repair_pinning_suggest_retry_and_approve() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        #[derive(Clone)]
        struct MockState {
            base: String,
            gemini_turn: Arc<AtomicUsize>,
            gemini_requests: Arc<Mutex<Vec<Value>>>,
            background_requests: Arc<Mutex<Vec<Value>>>,
            deleted_files: Arc<AtomicUsize>,
            png_b64: String,
        }

        let state = MockState {
            base: String::new(),
            gemini_turn: Arc::new(AtomicUsize::new(0)),
            gemini_requests: Arc::new(Mutex::new(Vec::new())),
            background_requests: Arc::new(Mutex::new(Vec::new())),
            deleted_files: Arc::new(AtomicUsize::new(0)),
            png_b64: make_test_png_b64(),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = MockState {
            base: base.clone(),
            ..state
        };

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post(|State(st): State<MockState>| async move {
                    let mut h = HeaderMap::new();
                    h.insert(
                        "x-goog-upload-url",
                        format!("{}/upload/session", st.base).parse().unwrap(),
                    );
                    (StatusCode::OK, h, "{}")
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route(
                "/v1beta/files/{id}",
                delete(|State(st): State<MockState>| async move {
                    st.deleted_files.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "{}")
                }),
            )
            .route(
                "/v1beta/models/{model_action}",
                post(
                    |axum::extract::Path(model_action): axum::extract::Path<String>,
                     State(st): State<MockState>,
                     body: String| async move {
                        if model_action.contains("nano-banana") {
                            let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                            st.background_requests.lock().unwrap().push(req);
                            return json!({
                                "candidates": [{
                                    "finishReason": "STOP",
                                    "content": {
                                        "parts": [{"inlineData": {"mimeType": "image/png", "data": st.png_b64}}]
                                    }
                                }],
                                "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                            })
                            .to_string();
                        }
                        let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                        st.gemini_requests.lock().unwrap().push(req);
                        let step = st.gemini_turn.fetch_add(1, Ordering::SeqCst);
                        // Round 1:
                        //   0: Try illegal switch_video("karaoke") -> server rejects (pinned!)
                        //   1: Call suggest_improvement + edit_lyrics
                        //   2: Try finish while dirty -> server rejects (must retime!)
                        //   3: Call retime(full)
                        //   4: Call finish -> Stage 4 runs!
                        // Round 2 (retry with guidance):
                        //   5: Call finish immediately after seeing preserved conversation history!
                        let resp = match step {
                            0 => gemini_fn_call_response(
                                "switch_video",
                                json!({"target": "karaoke", "video_id": "bad123", "reason_he": "בדיקת נעילה"}),
                            ),
                            1 => json!({
                                "candidates": [{
                                    "content": {
                                        "role": "model",
                                        "parts": [
                                            {
                                                "functionCall": {
                                                    "name": "suggest_improvement",
                                                    "args": {
                                                        "category": "diagnostics_gap",
                                                        "severity": "helpful",
                                                        "title": "Expose spectral vocal energy",
                                                        "suggestion": "Adding vocal energy score on karaoke track helps detect vocal bleed faster."
                                                    }
                                                }
                                            },
                                            {
                                                "functionCall": {
                                                    "name": "edit_lyrics",
                                                    "args": {
                                                        "operations": [{
                                                            "kind": "replace",
                                                            "from_verse": 1,
                                                            "to_verse": 1,
                                                            "verses": ["Hello world again"]
                                                        }],
                                                        "reason_he": "תיקון מילה"
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }],
                                "usageMetadata": {"promptTokenCount": 1500, "candidatesTokenCount": 100}
                            }),
                            2 => gemini_fn_call_response(
                                "finish",
                                json!({"summary_he": "ניסיון מוקדם"}),
                            ),
                            3 => gemini_fn_call_response("retime", json!({"scope": "full"})),
                            4 => gemini_fn_call_response(
                                "finish",
                                json!({"summary_he": "תוקן ותוזמן בהצלחה", "notes_for_reviewer_he": ["בדוק בית 1"]}),
                            ),
                            _ => gemini_fn_call_response(
                                "finish",
                                json!({"summary_he": "עודכן לפי הנחיית המשתמש"}),
                            ),
                        };
                        resp.to_string()
                    },
                ),
            )
            .route(
                "/v1/speech-to-text",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "language_code": "eng",
                        "audio_duration_secs": 10.0,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "type": "word"},
                            {"text": "world", "start": 1.6, "end": 2.2, "type": "word"},
                            {"text": "again", "start": 2.4, "end": 3.0, "type": "word"}
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "loss": 0.2,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "loss": 0.1},
                            {"text": "world", "start": 1.6, "end": 2.2, "loss": 0.15},
                            {"text": "again", "start": 2.4, "end": 3.0, "loss": 0.2}
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/youtube/v3/search",
                get(|| async move { json!({"items": []}).to_string() }),
            )
            .with_state(state.clone());

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);

        let wav = make_test_wav(6.0);
        let hooks = AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                move |_| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, "Mock Video".into())) })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                move |_, _, _| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, 0)) })
                }
            }),
        };

        let result = run_prepare_song(
            "",
            PrepareSongRequest {
                title: format!("Agent Mock Song {}", telemetry::new_attempt_id()),
                artist: "Mock Artist".into(),
                audio_mode: "two_versions".into(),
                karaoke_file: None,
                karaoke_url: Some("https://www.youtube.com/watch?v=kar12345678".into()),
                singer_file: Some((wav.clone(), ".wav".into())),
                singer_url: None,
                lyrics: Some("Hello wrong again".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();

        let song_id = result["song_id"].as_str().unwrap().to_string();
        assert_eq!(result["review_status"], json!("needs_review"));
        assert!(state.deleted_files.load(Ordering::SeqCst) >= 2);

        // Verify saved song has review badge + integer verse IDs + typed youtube_url + randomized dark text color + matching AI background + ZERO agent session files in DATA_DIR
        let saved = storage::get_song(&song_id).unwrap();
        assert_eq!(saved.ai_review_status.as_deref(), Some("needs_review"));
        assert_eq!(saved.verses[0].id, Some(json!(1)));
        assert_eq!(saved.verses[0].text.as_deref(), Some("Hello world again"));
        assert_eq!(
            saved.youtube_url.as_deref(),
            Some("https://www.youtube.com/watch?v=kar12345678")
        );
        assert!(saved.extra.get("youtube_url").is_none());
        assert_eq!(saved.has_background, Some(true));
        let chosen_text_color = saved
            .text_color
            .clone()
            .expect("AI-prepared song should have a randomized dark text_color");
        assert!(crate::theme::is_hex_color(&chosen_text_color));
        assert_ne!(chosen_text_color.to_lowercase(), "#ffffff");
        let (r, g, b) = crate::theme::hex_to_rgb(&chosen_text_color);
        let lum = (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
        assert!(
            (0.03..=0.23).contains(&lum),
            "expected dark text_color luminance for {chosen_text_color}, got {lum}"
        );
        assert_eq!(
            saved.background_text_color.as_deref(),
            Some(chosen_text_color.as_str())
        );
        assert_eq!(
            saved.text_bg_color.as_deref(),
            Some(crate::theme::DEFAULT_TEXT_BG_COLOR)
        );
        assert!(saved.extra.is_empty());
        // Verify the dark color was chosen BEFORE generating the background and included in the Gemini image prompt
        {
            let bg_reqs = state.background_requests.lock().unwrap();
            assert_eq!(bg_reqs.len(), 1);
            let bg_prompt = bg_reqs[0]["contents"][0]["parts"][0]["text"]
                .as_str()
                .expect("background prompt text");
            assert!(
                bg_prompt.contains(&chosen_text_color.to_uppercase()),
                "background prompt should reference chosen text color {}, got:\n{}",
                chosen_text_color.to_uppercase(),
                bg_prompt
            );
            assert!(bg_prompt.contains("a dark color"));
            assert!(bg_prompt.contains("light and soft"));
        }
        let song_folder = crate::config::paths().songs.join(&song_id);
        let entries: Vec<String> = std::fs::read_dir(&song_folder)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!entries
            .iter()
            .any(|n| n.contains("agent") || n.contains("session")));

        // Verify in-memory session has full history & initial lyrics diff
        let session = agent_sessions::get(&song_id).unwrap();
        assert_eq!(session.round_number, 1);
        assert_eq!(session.initial_lyrics, "Hello wrong again");
        assert_eq!(session.latest_lyrics, "Hello world again");
        assert!(!session.conversation.is_empty());

        // Conversational retry round 2: verify history, text_color, text_bg_color, and typed youtube_url are preserved
        let retry_res = run_retry_song(
            "",
            RetrySongRequest {
                song_id: song_id.clone(),
                guidance: Some("בדוק שוב את בית 1".into()),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: None,
                singer_url: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();
        assert_eq!(retry_res["review_status"], json!("needs_review"));
        let saved_after_retry = storage::get_song(&song_id).unwrap();
        assert_eq!(
            saved_after_retry.text_color.as_deref(),
            Some(chosen_text_color.as_str())
        );
        assert_eq!(
            saved_after_retry.background_text_color.as_deref(),
            Some(chosen_text_color.as_str())
        );
        assert_eq!(
            saved_after_retry.text_bg_color.as_deref(),
            Some(crate::theme::DEFAULT_TEXT_BG_COLOR)
        );
        assert!(saved_after_retry.extra.is_empty());
        assert_eq!(
            saved_after_retry.youtube_url.as_deref(),
            Some("https://www.youtube.com/watch?v=kar12345678")
        );
        assert_eq!(state.background_requests.lock().unwrap().len(), 1);
        let session2 = agent_sessions::get(&song_id).unwrap();
        assert_eq!(session2.round_number, 2);
        // The last Gemini request must contain earlier turns + the new user guidance
        let reqs = state.gemini_requests.lock().unwrap();
        let last_contents = reqs.last().unwrap()["contents"].as_array().unwrap();
        assert!(last_contents.len() > 4);
        assert!(serde_json::to_string(last_contents)
            .unwrap()
            .contains("בדוק שוב את בית 1"));

        let details2 = saved_after_retry
            .ai_review_details
            .as_ref()
            .expect("review details should be persisted in song.json until approval");
        assert_eq!(details2.round_number, 2);
        assert_eq!(
            details2.initial_lyrics.as_deref(),
            Some("Hello wrong again")
        );

        // Approve clears ai_review_status, ai_review_summary, and ai_review_details from song.json and drops in-memory session
        let approved = storage::approve_song_review(&song_id).unwrap().unwrap();
        agent_sessions::remove(&song_id);
        assert!(approved.ai_review_status.is_none());
        assert!(approved.ai_review_summary.is_none());
        assert!(approved.ai_review_details.is_none());
        assert!(agent_sessions::get(&song_id).is_none());

        // Clean up test song folder
        let _ = storage::delete_song(&song_id);
    }

    #[tokio::test]
    async fn singer_only_retry_regenerates_vocal_removed_karaoke_and_passes_real_extension() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png_b64 = make_test_png_b64();

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post({
                    let base = base.clone();
                    move || {
                        let base = base.clone();
                        async move {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "x-goog-upload-url",
                                format!("{}/upload/session", base).parse().unwrap(),
                            );
                            (StatusCode::OK, h, "{}")
                        }
                    }
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async move { "{}" }))
            .route(
                "/v1beta/models/{model_action}",
                post({
                    let png_b64 = png_b64.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>| {
                        let png_b64 = png_b64.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                })
                                .to_string();
                            }
                            gemini_fn_call_response(
                                "finish",
                                json!({"summary_he": "תוזמן והוסרה שירה"}),
                            )
                            .to_string()
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "language_code": "eng",
                        "audio_duration_secs": 6.0,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "type": "word"},
                            {"text": "world", "start": 1.6, "end": 2.2, "type": "word"}
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "loss": 0.15,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "loss": 0.1},
                            {"text": "world", "start": 1.6, "end": 2.2, "loss": 0.15}
                        ]
                    })
                    .to_string()
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);

        let wav1 = make_test_wav(6.0);
        let wav2 = make_test_wav(7.0);
        let vocal_exts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let vocal_calls = Arc::new(AtomicUsize::new(0));
        let hooks = AgentHooks {
            download_audio: Arc::new({
                let w = wav2.clone();
                move |_| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, "New Singer".into())) })
                }
            }),
            remove_vocals: Arc::new({
                let exts = vocal_exts.clone();
                let calls = vocal_calls.clone();
                let out1 = wav1.clone();
                let out2 = wav2.clone();
                move |_bytes, ext, _jid| {
                    let exts = exts.clone();
                    let calls = calls.clone();
                    let out1 = out1.clone();
                    let out2 = out2.clone();
                    Box::pin(async move {
                        exts.lock().unwrap().push(ext);
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        Ok((if n == 0 { out1 } else { out2 }, 0))
                    })
                }
            }),
        };

        let res1 = run_prepare_song(
            "",
            PrepareSongRequest {
                title: format!("Vocal Retry Song {}", telemetry::new_attempt_id()),
                artist: "Singer Only Artist".into(),
                audio_mode: "singer_only".into(),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: Some((wav1.clone(), ".wav".into())),
                singer_url: None,
                lyrics: Some("Hello world".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();
        let song_id = res1["song_id"].as_str().unwrap().to_string();
        assert_eq!(vocal_calls.load(Ordering::SeqCst), 1);
        assert_eq!(vocal_exts.lock().unwrap().as_slice(), &[".wav".to_string()]);
        let saved1 = storage::get_song(&song_id).unwrap();
        let audio1_bytes = std::fs::read(saved1.audio_file().unwrap()).unwrap();
        assert_eq!(audio1_bytes, wav1);

        // Retry with a different uploaded singer file: stale vocal-removed karaoke MUST be regenerated
        run_retry_song(
            "",
            RetrySongRequest {
                song_id: song_id.clone(),
                guidance: Some("החלפתי את הקובץ".into()),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: Some((wav2.clone(), ".wav".into())),
                singer_url: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();
        assert_eq!(vocal_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            vocal_exts.lock().unwrap().as_slice(),
            &[".wav".to_string(), ".wav".to_string()]
        );
        let saved2 = storage::get_song(&song_id).unwrap();
        let audio2_bytes = std::fs::read(saved2.audio_file().unwrap()).unwrap();
        assert_eq!(audio2_bytes, wav2);

        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }

    #[test]
    fn prepend_candidates_surfaces_custom_search_above_stage1_pool() {
        let dir = tempfile::tempdir().unwrap();
        let mut run = WorkingRun {
            run_id: "r1".into(),
            parent_run_id: None,
            batch_id: None,
            job_id: String::new(),
            mode: "single".into(),
            round_number: 1,
            song_id: None,
            title: "Test".into(),
            artist: "Artist".into(),
            text_color: "#111111".into(),
            guidance: None,
            pinning: PinningConfig {
                karaoke_pinned: false,
                singer_pinned: false,
                preferred_audio_mode: "two_versions".into(),
            },
            audio_mode: "two_versions".into(),
            initial_audio_mode: "two_versions".into(),
            lyrics_provided: true,
            work_dir: dir,
            saved_singer_sha256: None,
            saved_karaoke_sha256: None,
            singer_original: None,
            singer_bytes: None,
            singer_ext: ".mp3".into(),
            singer_url: None,
            singer_video_id: Some("s0".into()),
            karaoke_original: None,
            karaoke_bytes: None,
            karaoke_ext: ".mp3".into(),
            karaoke_url: None,
            karaoke_video_id: None,
            initial_lyrics: String::new(),
            verses: Vec::new(),
            verse_hints: Vec::new(),
            excluded_scribe_ranges: Vec::new(),
            last_timing: None,
            built_verses: Vec::new(),
            diagnostics: None,
            dirty_since_retime: false,
            last_timed_fingerprint: None,
            offset_override: None,
            conversation: Vec::new(),
            tried_singer_ids: HashSet::new(),
            tried_karaoke_ids: HashSet::new(),
            tried_videos: Vec::new(),
            singer_candidates: Vec::new(),
            karaoke_candidates: Vec::new(),
            action_log: Vec::new(),
            uploaded_files: Vec::new(),
            turns_used: 0,
            tool_calls_total: 0,
            tool_rejections_total: 0,
            video_swaps_singer: 0,
            video_swaps_karaoke: 0,
            youtube_searches: 0,
            lyrics_edits: 0,
            lyrics_researches: 0,
            audio_trims: 0,
            timing_calls: 0,
            timing_source_overrides: 0,
            offset_overrides: 0,
            switched_to_vocal_removal: false,
            suggestions_submitted: 0,
            tools_called_so_far: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            thinking_tokens: 0,
            round_spend_usd: 0.0,
            cost: CostBreakdown::default(),
            trace: Vec::new(),
            l1_initial_clean: false,
            qa_initial_verdict: None,
            initial_sync_agreement: None,
            initial_fa_properly_timed_share: None,
            latency_ms_fast_path: 0,
            latency_ms_agent_loop: 0,
            latency_ms_vocal_queue_wait: 0,
            latency_ms_finalize: 0,
        };
        let stage1: Vec<Candidate> = (0..10)
            .map(|i| Candidate {
                video_id: format!("s{}", i),
                title: format!("Stage1 {}", i),
                channel: "Ch".into(),
                duration: Some(180),
                views: Some(1000),
            })
            .collect();
        run.add_candidates("singer", stage1);

        let custom = vec![
            Candidate {
                video_id: "newA".into(),
                title: "Custom A".into(),
                channel: "Ch".into(),
                duration: Some(180),
                views: Some(500),
            },
            Candidate {
                video_id: "newB".into(),
                title: "Custom B".into(),
                channel: "Ch".into(),
                duration: Some(182),
                views: Some(400),
            },
        ];
        let added = run.prepend_candidates("singer", &custom);
        assert_eq!(added, 2);
        let prompt_list = run.candidate_list_for_prompt("singer");
        let ids: Vec<&str> = prompt_list
            .iter()
            .filter_map(|v| v["video_id"].as_str())
            .collect();
        assert_eq!(ids[0], "newA");
        assert_eq!(ids[1], "newB");
        assert_eq!(ids.len(), 8);
    }

    #[tokio::test]
    async fn stage1_precheck_escalates_hopeless_pinned_duration_mismatch_at_zero_api_cost() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");

        let api_calls = Arc::new(AtomicUsize::new(0));
        let hits = api_calls.clone();
        let app = Router::new().fallback(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::INTERNAL_SERVER_ERROR, "must not be called")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);

        // Two unrelated pinned recordings whose durations differ by 40s (> 30s) with 0% sync agreement:
        // karaoke = 10s sine-clicks, singer = 50s different click pattern
        let karaoke_wav = make_test_wav(10.0);
        let mut singer_samples = vec![0.0f32; (50.0 * sync::RATE as f64) as usize];
        for i in 0..45 {
            let at = ((0.5 + i as f64 * 1.07) * sync::RATE as f64) as usize;
            for k in 0..300 {
                if at + k < singer_samples.len() {
                    singer_samples[at + k] = (k as f32 * 0.41).sin() * (1.0 - k as f32 / 300.0);
                }
            }
        }
        let singer_wav = sync::wav_clip(&singer_samples, 0.0, 50.0);

        let hooks = AgentHooks {
            download_audio: Arc::new(|_| Box::pin(async { Err("unused".into()) })),
            remove_vocals: Arc::new(|_, _, _| Box::pin(async { Err("unused".into()) })),
        };
        let res = run_prepare_song(
            "",
            PrepareSongRequest {
                title: format!("Hopeless Pinned {}", telemetry::new_attempt_id()),
                artist: "Test Artist".into(),
                audio_mode: "two_versions".into(),
                karaoke_file: Some((karaoke_wav, ".wav".into())),
                karaoke_url: None,
                singer_file: Some((singer_wav, ".wav".into())),
                singer_url: None,
                lyrics: Some("Hello world".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();

        assert_eq!(res["review_status"], json!("needs_attention"));
        assert_eq!(res["cost_usd"], json!(0.0));
        assert_eq!(
            api_calls.load(Ordering::SeqCst),
            0,
            "Stage 1 pre-check must escalate before calling ElevenLabs or Gemini"
        );
        let song_id = res["song_id"].as_str().unwrap().to_string();
        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }

    #[tokio::test]
    async fn agent_loop_uses_medium_thinking_and_supports_set_audio_offset() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::remove_var("GEMINI_THINKING_LEVEL");
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let gemini_turn = Arc::new(AtomicUsize::new(0));
        let gemini_reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let png_b64 = make_test_png_b64();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post({
                    let base = base.clone();
                    move || {
                        let base = base.clone();
                        async move {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "x-goog-upload-url",
                                format!("{}/upload/session", base).parse().unwrap(),
                            );
                            (StatusCode::OK, h, "{}")
                        }
                    }
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async move { "{}" }))
            .route(
                "/v1beta/models/{model_action}",
                post({
                    let gemini_turn = gemini_turn.clone();
                    let gemini_reqs = gemini_reqs.clone();
                    let png_b64 = png_b64.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>,
                          body: String| {
                        let gemini_turn = gemini_turn.clone();
                        let gemini_reqs = gemini_reqs.clone();
                        let png_b64 = png_b64.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                })
                                .to_string();
                            }
                            let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                            gemini_reqs.lock().unwrap().push(req);
                            let step = gemini_turn.fetch_add(1, Ordering::SeqCst);
                            let resp = match step {
                                // Turn 1: try wildly out-of-bounds offset (+50s on 12s audio) -> rejected!
                                0 => gemini_fn_call_response(
                                    "set_audio_offset",
                                    json!({"offset_seconds": 50.0, "reason_he": "בדיקת גבול"}),
                                ),
                                // Turn 2: set valid manual offset (+0.5s) -> clears low-sync blocker
                                1 => gemini_fn_call_response(
                                    "set_audio_offset",
                                    json!({"offset_seconds": 0.5, "reason_he": "פלייבק סינת' תואם"}),
                                ),
                                // Turn 3: finish cleanly
                                _ => gemini_fn_call_response(
                                    "finish",
                                    json!({"summary_he": "סונכרן עם היסט ידני"}),
                                ),
                            };
                            resp.to_string()
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "language_code": "eng",
                        "audio_duration_secs": 12.0,
                        "words": [
                            {"text": "Hello", "start": 2.0, "end": 2.5, "type": "word"},
                            {"text": "world", "start": 2.6, "end": 3.2, "type": "word"}
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "loss": 0.15,
                        "words": [
                            {"text": "Hello", "start": 2.0, "end": 2.5, "loss": 0.1},
                            {"text": "world", "start": 2.6, "end": 3.2, "loss": 0.15}
                        ]
                    })
                    .to_string()
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);

        // Same-duration (~12s) tracks with different onset patterns (simulating synth/MIDI karaoke)
        let karaoke_wav = make_test_wav(12.0);
        let mut singer_samples = vec![0.0f32; (12.0 * sync::RATE as f64) as usize];
        for i in 0..10 {
            let at = ((0.4 + i as f64 * 1.13) * sync::RATE as f64) as usize;
            for k in 0..300 {
                if at + k < singer_samples.len() {
                    singer_samples[at + k] = (k as f32 * 0.37).sin() * (1.0 - k as f32 / 300.0);
                }
            }
        }
        let singer_wav = sync::wav_clip(&singer_samples, 0.0, 12.0);

        let hooks = AgentHooks {
            download_audio: Arc::new(|_| Box::pin(async { Err("unused".into()) })),
            remove_vocals: Arc::new(|_, _, _| Box::pin(async { Err("unused".into()) })),
        };

        let res = run_prepare_song(
            "",
            PrepareSongRequest {
                title: format!("Synth MIDI Song {}", telemetry::new_attempt_id()),
                artist: "Synth Artist".into(),
                audio_mode: "two_versions".into(),
                karaoke_file: Some((karaoke_wav, ".wav".into())),
                karaoke_url: None,
                singer_file: Some((singer_wav, ".wav".into())),
                singer_url: None,
                lyrics: Some("Hello world".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();

        assert_eq!(res["review_status"], json!("needs_review"));
        let reqs = gemini_reqs.lock().unwrap();
        assert_eq!(
            reqs[0]["generationConfig"]["thinkingConfig"]["thinking_level"],
            json!("MEDIUM")
        );
        // Verify turn 1 rejection (offset_out_of_bounds) was fed back to Gemini before turn 2 succeeded
        let req2_str = serde_json::to_string(&reqs[1]["contents"]).unwrap();
        assert!(req2_str.contains("offset_out_of_bounds"), "{}", req2_str);

        let song_id = res["song_id"].as_str().unwrap().to_string();
        let saved = storage::get_song(&song_id).unwrap();
        // Verse start shifted by +0.5s from singer's 2.0s (minus LEAD_SECONDS = 0.2s -> ~2.3s)
        let v_start = saved.verses[0].start_time.unwrap();
        assert!((v_start - 2.3).abs() < 0.25, "got v_start={}", v_start);

        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }

    #[tokio::test]
    async fn unpinned_karaoke_can_promote_supplied_audio_to_vocal_removal() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png_b64 = make_test_png_b64();
        let turn_counter = Arc::new(AtomicUsize::new(0));

        let app = Router::new()
            .route(
                "/youtube/v3/search",
                axum::routing::get(|| async move {
                    json!({
                        "items": [{
                            "id": {"videoId": "sng99999999"},
                            "snippet": {
                                "title": "Supplied Vocal Artist - Supplied Vocal Song",
                                "channelTitle": "Supplied Vocal Artist"
                            }
                        }]
                    })
                    .to_string()
                }),
            )
            .route(
                "/youtube/v3/videos",
                axum::routing::get(|| async move {
                    json!({
                        "items": [{
                            "id": "sng99999999",
                            "contentDetails": {"duration": "PT1M0S"},
                            "statistics": {"viewCount": "50000"}
                        }]
                    })
                    .to_string()
                }),
            )
            .route(
                "/upload/v1beta/files",
                post({
                    let base = base.clone();
                    move || {
                        let base = base.clone();
                        async move {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "x-goog-upload-url",
                                format!("{}/upload/session", base).parse().unwrap(),
                            );
                            (StatusCode::OK, h, "{}")
                        }
                    }
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async move { "{}" }))
            .route(
                "/v1beta/models/{model_action}",
                post({
                    let png_b64 = png_b64.clone();
                    let turn_counter = turn_counter.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>| {
                        let png_b64 = png_b64.clone();
                        let turn_counter = turn_counter.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                })
                                .to_string();
                            }
                            let n = turn_counter.fetch_add(1, Ordering::SeqCst);
                            match n {
                                0 => gemini_fn_call_response(
                                    "switch_to_vocal_removal",
                                    json!({
                                        "source": "karaoke",
                                        "reason_he": "קובץ הקריוקי שסופק כולל שירה — מסירים ממנו את הקול"
                                    }),
                                )
                                .to_string(),
                                1 => gemini_fn_call_response("retime", json!({"scope": "full"}))
                                    .to_string(),
                                _ => gemini_fn_call_response(
                                    "finish",
                                    json!({"summary_he": "השירה הוסרה מהקובץ שסופק"}),
                                )
                                .to_string(),
                            }
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "language_code": "eng",
                        "audio_duration_secs": 6.0,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "type": "word"},
                            {"text": "world", "start": 1.6, "end": 2.2, "type": "word"}
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/v1/forced-alignment",
                post(|_body: axum::body::Bytes| async move {
                    json!({
                        "loss": 0.15,
                        "words": [
                            {"text": "Hello", "start": 1.0, "end": 1.5, "loss": 0.1},
                            {"text": "world", "start": 1.6, "end": 2.2, "loss": 0.15}
                        ]
                    })
                    .to_string()
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);

        let yt_singer_wav = make_test_wav(6.0);
        let supplied_vocal_wav = make_test_wav(7.5);
        let removed_inputs: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let hooks = AgentHooks {
            download_audio: Arc::new({
                let w = yt_singer_wav.clone();
                move |_| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, "YT Singer".into())) })
                }
            }),
            remove_vocals: Arc::new({
                let removed_inputs = removed_inputs.clone();
                let out_wav = make_test_wav(7.5);
                move |bytes, _ext, _jid| {
                    let removed_inputs = removed_inputs.clone();
                    let out_wav = out_wav.clone();
                    Box::pin(async move {
                        removed_inputs.lock().unwrap().push(bytes);
                        Ok((out_wav, 0))
                    })
                }
            }),
        };

        let res = run_prepare_song(
            "",
            PrepareSongRequest {
                title: "Supplied Vocal Song".into(),
                artist: "Supplied Vocal Artist".into(),
                audio_mode: "two_versions".into(),
                karaoke_file: Some((supplied_vocal_wav.clone(), ".wav".into())),
                karaoke_url: None,
                singer_file: None,
                singer_url: None,
                lyrics: Some("Hello world".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: Some(false),
            },
            &hooks,
        )
        .await
        .unwrap();

        let song_id = res["song_id"].as_str().unwrap().to_string();
        assert_eq!(res["review_status"], json!("needs_review"));
        let inputs = removed_inputs.lock().unwrap();
        assert_eq!(inputs.len(), 1);
        // Vocal removal MUST have run on the supplied "karaoke" audio, not the YouTube singer track
        assert_eq!(inputs[0], supplied_vocal_wav);

        let saved = storage::get_song(&song_id).unwrap();
        assert_eq!(saved.audio_mode.as_deref(), Some("singer_only"));
        assert_eq!(saved.karaoke_from_singer, Some(true));

        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }

    #[tokio::test]
    async fn inspect_verse_timing_and_windowed_retime_clear_flagged_verse() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png_b64 = make_test_png_b64();
        let turn_counter = Arc::new(AtomicUsize::new(0));
        let fa_calls = Arc::new(AtomicUsize::new(0));
        let sc_calls = Arc::new(AtomicUsize::new(0));
        let captured_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post({
                    let base = base.clone();
                    move |_body: axum::body::Bytes| {
                        let base = base.clone();
                        async move {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "x-goog-upload-url",
                                format!("{}/upload/session", base).parse().unwrap(),
                            );
                            (StatusCode::OK, h, "{}")
                        }
                    }
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async move { "{}" }))
            .route(
                "/v1beta/models/{model_action}",
                post({
                    let png_b64 = png_b64.clone();
                    let turn_counter = turn_counter.clone();
                    let captured_bodies = captured_bodies.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>,
                          body: String| {
                        let png_b64 = png_b64.clone();
                        let turn_counter = turn_counter.clone();
                        let captured_bodies = captured_bodies.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                })
                                .to_string();
                            }
                            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                                captured_bodies.lock().unwrap().push(parsed);
                            }
                            let n = turn_counter.fetch_add(1, Ordering::SeqCst);
                            match n {
                                0 => gemini_fn_call_response(
                                    "inspect_verse_timing",
                                    json!({"verses": [2], "margin_seconds": 3.0}),
                                )
                                .to_string(),
                                1 => gemini_fn_call_response(
                                    "retime",
                                    json!({
                                        "scope": "verse",
                                        "verse_index": 2,
                                        "window_start": 6.0,
                                        "window_end": 11.0
                                    }),
                                )
                                .to_string(),
                                _ => gemini_fn_call_response(
                                    "finish",
                                    json!({"summary_he": "בית 2 נבדק ותוזמן מחדש בהצלחה"}),
                                )
                                .to_string(),
                            }
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post({
                    let sc_calls = sc_calls.clone();
                    move |_body: axum::body::Bytes| {
                        let sc_calls = sc_calls.clone();
                        async move {
                            let call_idx = sc_calls.fetch_add(1, Ordering::SeqCst);
                            if call_idx == 0 {
                                // Full song: verse 1 at 1..3s, verse 2 + echo at 7..10s
                                json!({
                                    "language_code": "eng",
                                    "audio_duration_secs": 12.0,
                                    "words": [
                                        {"text": "alpha", "start": 1.0, "end": 1.4, "type": "word"},
                                        {"text": "beta", "start": 1.5, "end": 1.9, "type": "word"},
                                        {"text": "gamma", "start": 2.0, "end": 2.4, "type": "word"},
                                        {"text": "delta", "start": 2.5, "end": 2.9, "type": "word"},
                                        {"text": "echo", "start": 7.0, "end": 7.4, "type": "word"},
                                        {"text": "foxtrot", "start": 7.5, "end": 7.9, "type": "word"},
                                        {"text": "golf", "start": 8.0, "end": 8.4, "type": "word"},
                                        {"text": "hotel", "start": 8.5, "end": 8.9, "type": "word"},
                                        {"text": "hotel", "start": 9.3, "end": 9.7, "type": "word"}
                                    ]
                                })
                                .to_string()
                            } else {
                                // Windowed clip [6.0..11.0]: timestamps relative to 6.0 s
                                json!({
                                    "language_code": "eng",
                                    "audio_duration_secs": 5.0,
                                    "words": [
                                        {"text": "echo", "start": 1.0, "end": 1.4, "type": "word"},
                                        {"text": "foxtrot", "start": 1.5, "end": 1.9, "type": "word"},
                                        {"text": "golf", "start": 2.0, "end": 2.4, "type": "word"},
                                        {"text": "hotel", "start": 2.5, "end": 2.9, "type": "word"}
                                    ]
                                })
                                .to_string()
                            }
                        }
                    }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post({
                    let fa_calls = fa_calls.clone();
                    move |_body: axum::body::Bytes| {
                        let fa_calls = fa_calls.clone();
                        async move {
                            let call_idx = fa_calls.fetch_add(1, Ordering::SeqCst);
                            if call_idx == 0 {
                                // Initial full FA collapsed verse 2 onto 3.0s with high loss
                                json!({
                                    "loss": 3.5,
                                    "words": [
                                        {"text": "alpha", "start": 1.0, "end": 1.4, "loss": 0.4},
                                        {"text": "beta", "start": 1.5, "end": 1.9, "loss": 0.4},
                                        {"text": "gamma", "start": 2.0, "end": 2.4, "loss": 0.4},
                                        {"text": "delta", "start": 2.5, "end": 2.9, "loss": 0.4},
                                        {"text": "echo", "start": 3.00, "end": 3.01, "loss": 8.0},
                                        {"text": "foxtrot", "start": 3.01, "end": 3.02, "loss": 8.0},
                                        {"text": "golf", "start": 3.02, "end": 3.03, "loss": 8.0},
                                        {"text": "hotel", "start": 3.03, "end": 3.04, "loss": 8.0}
                                    ]
                                })
                                .to_string()
                            } else {
                                // Windowed FA on [6.0..11.0] aligns cleanly (relative to 6.0 s)
                                json!({
                                    "loss": 0.3,
                                    "words": [
                                        {"text": "echo", "start": 1.0, "end": 1.4, "loss": 0.3},
                                        {"text": "foxtrot", "start": 1.5, "end": 1.9, "loss": 0.3},
                                        {"text": "golf", "start": 2.0, "end": 2.4, "loss": 0.3},
                                        {"text": "hotel", "start": 2.5, "end": 2.9, "loss": 0.3}
                                    ]
                                })
                                .to_string()
                            }
                        }
                    }
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);

        let wav = make_test_wav(12.0);
        let hooks = AgentHooks {
            download_audio: Arc::new(|_| Box::pin(async { Err("unused".into()) })),
            remove_vocals: Arc::new({
                let out_wav = wav.clone();
                move |_, _, _| {
                    let out_wav = out_wav.clone();
                    Box::pin(async move { Ok((out_wav, 0)) })
                }
            }),
        };

        let res = run_prepare_song(
            "",
            PrepareSongRequest {
                title: "Inspect Retime Song".into(),
                artist: "Test Artist".into(),
                audio_mode: "singer_only".into(),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: Some((wav, ".wav".into())),
                singer_url: None,
                lyrics: Some("alpha beta gamma delta\n\necho foxtrot golf hotel".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();

        let song_id = res["song_id"].as_str().unwrap().to_string();
        assert_eq!(res["review_status"], json!("needs_review"));

        // Verify Turn 2 saw the inspect_verse_timing payload with raw Scribe echo words and FA quality
        let bodies = captured_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 3);
        let turn2_fn_resp = &bodies[1]["contents"][2]["parts"][0]["functionResponse"]["response"];
        assert_eq!(turn2_fn_resp["ok"], json!(true));
        let inspected = &turn2_fn_resp["verses"][0];
        assert_eq!(inspected["verse"], json!(2));
        let raw_words = inspected["scribe_window"]["words"].as_array().unwrap();
        assert!(
            raw_words
                .iter()
                .filter(|w| w["t"] == json!("hotel"))
                .count()
                == 2,
            "expected both lead and echo 'hotel' in scribe_window: {:?}",
            raw_words
        );

        // Verify Turn 3 saw updated diagnostics after windowed retime: verse 2 no longer flagged
        let turn3_diag =
            &bodies[2]["contents"][4]["parts"][0]["functionResponse"]["response"]["diagnostics"];
        assert_eq!(turn3_diag["flagged_verses_1based"], json!([]));
        assert_eq!(turn3_diag["fa_health_mismatch"], json!(false));

        let saved = storage::get_song(&song_id).unwrap();
        assert_eq!(saved.verses[1].start_time, Some(6.8));

        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }

    #[tokio::test]
    async fn alignment_hints_and_exclude_scribe_ranges_end_to_end() {
        let _env_guard = ENV_LOCK.lock().await;
        ensure_test_config();
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png_b64 = make_test_png_b64();
        let turn_counter = Arc::new(AtomicUsize::new(0));
        let sc_calls = Arc::new(AtomicUsize::new(0));
        let fa_calls = Arc::new(AtomicUsize::new(0));
        let fa_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

        let app = Router::new()
            .route(
                "/upload/v1beta/files",
                post({
                    let base = base.clone();
                    move |_body: axum::body::Bytes| {
                        let base = base.clone();
                        async move {
                            let mut h = HeaderMap::new();
                            h.insert(
                                "x-goog-upload-url",
                                format!("{}/upload/session", base).parse().unwrap(),
                            );
                            (StatusCode::OK, h, "{}")
                        }
                    }
                }),
            )
            .route(
                "/upload/session",
                post(|_body: axum::body::Bytes| async move {
                    let mut h = HeaderMap::new();
                    h.insert("x-goog-upload-status", "final".parse().unwrap());
                    (
                        StatusCode::OK,
                        h,
                        r#"{"file":{"name":"files/mock-audio","uri":"https://mock/files/mock-audio","mimeType":"audio/wav","state":"ACTIVE"}}"#,
                    )
                }),
            )
            .route("/v1beta/files/{id}", delete(|| async move { "{}" }))
            .route(
                "/v1beta/models/{model_action}",
                post({
                    let png_b64 = png_b64.clone();
                    let turn_counter = turn_counter.clone();
                    let captured_bodies = captured_bodies.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>,
                          body: String| {
                        let png_b64 = png_b64.clone();
                        let turn_counter = turn_counter.clone();
                        let captured_bodies = captured_bodies.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                })
                                .to_string();
                            }
                            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                                captured_bodies.lock().unwrap().push(parsed);
                            }
                            let n = turn_counter.fetch_add(1, Ordering::SeqCst);
                            match n {
                                0 => gemini_fn_call_response(
                                    "set_alignment_hints",
                                    json!({
                                        "hints": [
                                            {
                                                "verse_index": 1,
                                                "alignment_text": "אני שר [אני שר] את השיר"
                                            },
                                            {
                                                "verse_index": 2,
                                                "timing_mode": "line_sweep"
                                            }
                                        ],
                                        "reason_he": "ספיגת הד בבית 1 ומעבר לתזמון שורה בבית 2"
                                    }),
                                )
                                .to_string(),
                                1 => gemini_fn_call_response(
                                    "retime",
                                    json!({"scope": "full"}),
                                )
                                .to_string(),
                                2 => gemini_fn_call_response(
                                    "exclude_scribe_ranges",
                                    json!({
                                        "ranges": [{"start": 1.85, "end": 2.75}],
                                        "reason_he": "סינון קול שני בהשהיה ב-Scribe"
                                    }),
                                )
                                .to_string(),
                                _ => gemini_fn_call_response(
                                    "finish",
                                    json!({"summary_he": "התזמון תוקן עם ספיגת הד ותזמון שורה"}),
                                )
                                .to_string(),
                            }
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post({
                    let sc_calls = sc_calls.clone();
                    move |_body: axum::body::Bytes| {
                        let sc_calls = sc_calls.clone();
                        async move {
                            sc_calls.fetch_add(1, Ordering::SeqCst);
                            json!({
                                "language_code": "heb",
                                "audio_duration_secs": 12.0,
                                "words": [
                                    {"text": "אני", "start": 1.0, "end": 1.3, "type": "word"},
                                    {"text": "שר", "start": 1.4, "end": 1.7, "type": "word"},
                                    {"text": "אני", "start": 1.9, "end": 2.2, "type": "word"},
                                    {"text": "שר", "start": 2.3, "end": 2.6, "type": "word"},
                                    {"text": "את", "start": 3.0, "end": 3.3, "type": "word"},
                                    {"text": "השיר", "start": 3.4, "end": 3.9, "type": "word"},
                                    {"text": "לה", "start": 5.2, "end": 5.8, "type": "word"},
                                    {"text": "לה", "start": 6.0, "end": 6.8, "type": "word"},
                                    {"text": "לה", "start": 7.0, "end": 8.0, "type": "word"}
                                ]
                            })
                            .to_string()
                        }
                    }
                }),
            )
            .route(
                "/v1/forced-alignment",
                post({
                    let fa_calls = fa_calls.clone();
                    let fa_bodies = fa_bodies.clone();
                    move |body: axum::body::Bytes| {
                        let fa_calls = fa_calls.clone();
                        let fa_bodies = fa_bodies.clone();
                        async move {
                            let call_idx = fa_calls.fetch_add(1, Ordering::SeqCst);
                            fa_bodies
                                .lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&body).into_owned());
                            if call_idx == 0 {
                                // Initial FA collapsed verse 2 onto 4.0s with high loss
                                json!({
                                    "loss": 3.2,
                                    "words": [
                                        {"text": "אני", "start": 1.0, "end": 1.3, "loss": 0.4},
                                        {"text": "שר", "start": 1.4, "end": 1.7, "loss": 0.4},
                                        {"text": "את", "start": 3.0, "end": 3.3, "loss": 0.4},
                                        {"text": "השיר", "start": 3.4, "end": 3.9, "loss": 0.4},
                                        {"text": "לה", "start": 4.00, "end": 4.01, "loss": 8.0},
                                        {"text": "לה", "start": 4.01, "end": 4.02, "loss": 8.0},
                                        {"text": "לה", "start": 4.02, "end": 4.03, "loss": 8.0}
                                    ]
                                })
                                .to_string()
                            } else {
                                // Second FA receives absorbed echo words for verse 1 and omits line_sweep verse 2
                                json!({
                                    "loss": 0.25,
                                    "words": [
                                        {"text": "אני", "start": 1.0, "end": 1.3, "loss": 0.2},
                                        {"text": "שר", "start": 1.4, "end": 1.7, "loss": 0.2},
                                        {"text": "אני", "start": 1.9, "end": 2.2, "loss": 0.2},
                                        {"text": "שר", "start": 2.3, "end": 2.6, "loss": 0.2},
                                        {"text": "את", "start": 3.0, "end": 3.3, "loss": 0.2},
                                        {"text": "השיר", "start": 3.4, "end": 3.9, "loss": 0.2}
                                    ]
                                })
                                .to_string()
                            }
                        }
                    }
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);

        let wav = make_test_wav(12.0);
        let hooks = AgentHooks {
            download_audio: Arc::new(|_| Box::pin(async { Err("unused".into()) })),
            remove_vocals: Arc::new({
                let out_wav = wav.clone();
                move |_, _, _| {
                    let out_wav = out_wav.clone();
                    Box::pin(async move { Ok((out_wav, 0)) })
                }
            }),
        };

        let res = run_prepare_song(
            "",
            PrepareSongRequest {
                title: "Absorb Sweep Song".into(),
                artist: "Test Artist".into(),
                audio_mode: "singer_only".into(),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: Some((wav, ".wav".into())),
                singer_url: None,
                lyrics: Some("אני שר את השיר\n\nלה לה לה".into()),
                guidance: None,
                batch_id: None,
                pin_karaoke: None,
            },
            &hooks,
        )
        .await
        .unwrap();

        let song_id = res["song_id"].as_str().unwrap().to_string();
        assert_eq!(res["review_status"], json!("needs_review"));

        // Scribe was called ONLY once (cached transcript reused on retime AND exclude_scribe_ranges)
        assert_eq!(sc_calls.load(Ordering::SeqCst), 1);
        // FA was called twice (initial + after set_alignment_hints), NOT on exclude_scribe_ranges ($0!)
        assert_eq!(fa_calls.load(Ordering::SeqCst), 2);

        let sent_fa = fa_bodies.lock().unwrap();
        assert!(
            sent_fa[1].contains("אני שר אני שר את השיר"),
            "second FA should contain expanded absorbed tokens: {}",
            sent_fa[1]
        );
        assert!(
            !sent_fa[1].contains("לה"),
            "second FA should exclude line_sweep verse 2: {}",
            sent_fa[1]
        );

        let saved = storage::get_song(&song_id).unwrap();
        // Display text stays clean (no brackets)
        assert_eq!(saved.verses[0].text.as_deref(), Some("אני שר את השיר"));
        assert_eq!(saved.verses[1].text.as_deref(), Some("לה לה לה"));
        // Hints persisted for future re-timing / retries
        assert_eq!(
            saved.verses[0].alignment_text.as_deref(),
            Some("אני שר [אני שר] את השיר")
        );
        assert_eq!(saved.verses[1].timing_mode.as_deref(), Some("line_sweep"));
        // Verse 1 kept lead vocal timing (1.0 - 0.2 = 0.8) and skipped echo (1.9..2.6)
        assert_eq!(saved.verses[0].start_time, Some(0.8));
        let v1_words = saved.verses[0].lines.as_ref().unwrap()[0]
            .words
            .as_ref()
            .unwrap();
        assert_eq!(v1_words.len(), 4);
        assert_eq!(v1_words[1].start_time, Some(1.2));
        assert_eq!(v1_words[2].start_time, Some(2.8));
        // Verse 2 smoothly swept across Scribe vocalization window (5.2..8.0 -> 5.0..8.0)
        assert_eq!(saved.verses[1].start_time, Some(5.0));
        assert_eq!(saved.verses[1].end_time, Some(8.0));
        let v2_words = saved.verses[1].lines.as_ref().unwrap()[0]
            .words
            .as_ref()
            .unwrap();
        assert_eq!(v2_words.len(), 3);
        assert_eq!(v2_words[0].end_time, v2_words[1].start_time);
        assert_eq!(v2_words[1].end_time, v2_words[2].start_time);

        agent_sessions::remove(&song_id);
        let _ = storage::delete_song(&song_id);
    }
}
