//! Strictly in-memory session store for AI song preparation runs and multi-round conversational retries.
//!
//! Nothing in this module is ever persisted into `DATA_DIR/songs/<id>/`. Sessions live in memory while the
//! app is running so the Studio Review Banner can display full action logs, lyrics diffs, and tried videos,
//! and so "Re-run AI Agent with guidance" preserves full multi-turn conversation history across multiple rounds.
//! Sessions are removed immediately when the user approves a song (or after TTL/capacity eviction).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::karaoke_search::Candidate;

/// Keep idle in-memory sessions for 12 hours, capped at 100 songs.
const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_SESSIONS: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PinningConfig {
    pub karaoke_pinned: bool,
    pub singer_pinned: bool,
    /// "singer_only" or "two_versions"
    pub preferred_audio_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TriedVideo {
    /// "singer" or "karaoke"
    pub target: String,
    pub video_id: String,
    pub title: String,
    pub url: String,
    pub reason_he: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentStepEntry {
    pub round: u32,
    pub turn: u32,
    pub tool: String,
    pub summary_he: String,
    /// "ok" | "rejected" | "error" | "info"
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CostBreakdown {
    pub lyrics_usd: f64,
    pub elevenlabs_usd: f64,
    pub gemini_agent_usd: f64,
    pub background_usd: f64,
}

impl CostBreakdown {
    pub fn total(&self) -> f64 {
        self.lyrics_usd + self.elevenlabs_usd + self.gemini_agent_usd + self.background_usd
    }

    pub fn agent_and_timing(&self) -> f64 {
        self.lyrics_usd + self.elevenlabs_usd + self.gemini_agent_usd
    }
}

/// Fingerprint of the song state at the end of the previous agent run, used to tell the agent what the user
/// manually changed in the Studio before clicking "Re-run AI Agent with guidance".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SongStateSnapshot {
    pub lyrics_text: String,
    pub verse_count: usize,
    pub singer_sha256: Option<String>,
    pub karaoke_sha256: Option<String>,
    pub audio_mode: String,
    pub singer_youtube_url: Option<String>,
    pub karaoke_youtube_url: Option<String>,
}

/// Complete in-memory state of an AI preparation session for one song.
#[derive(Debug, Clone)]
pub struct AgentSession {
    pub song_id: String,
    pub last_run_id: String,
    pub round_number: u32,
    pub title: String,
    pub artist: String,
    pub pinning: PinningConfig,
    /// Multi-turn Gemini `contents` array (ephemeral `fileData` parts stripped at run end).
    pub conversation: Vec<Value>,
    pub tried_singer_ids: HashSet<String>,
    pub tried_karaoke_ids: HashSet<String>,
    pub tried_videos: Vec<TriedVideo>,
    pub singer_candidates: Vec<Candidate>,
    pub karaoke_candidates: Vec<Candidate>,
    /// Initial lyrics fetched/supplied at round 1, for displaying the diff in Studio Review Banner.
    pub initial_lyrics: String,
    /// Latest lyrics written by the agent (or synced before retry).
    pub latest_lyrics: String,
    pub action_log: Vec<AgentStepEntry>,
    pub review_status: String,
    pub summary_he: String,
    pub issues_he: Vec<String>,
    pub suggested_user_actions_he: Vec<String>,
    pub notes_for_reviewer_he: Vec<String>,
    pub last_snapshot: SongStateSnapshot,
    pub cost: CostBreakdown,
    pub updated_at: Instant,
}

impl AgentSession {
    /// JSON representation returned by `GET /api/songs/{id}/agent-session`.
    pub fn to_client_json(&self) -> Value {
        json!({
            "song_id": self.song_id,
            "last_run_id": self.last_run_id,
            "round_number": self.round_number,
            "has_history": !self.conversation.is_empty(),
            "review_status": self.review_status,
            "summary_he": self.summary_he,
            "issues_he": self.issues_he,
            "suggested_user_actions_he": self.suggested_user_actions_he,
            "notes_for_reviewer_he": self.notes_for_reviewer_he,
            "initial_lyrics": self.initial_lyrics,
            "latest_lyrics": self.latest_lyrics,
            "action_log": self.action_log,
            "tried_videos": self.tried_videos,
            "pinning": self.pinning,
            "cost": {
                "lyrics_usd": self.cost.lyrics_usd,
                "elevenlabs_usd": self.cost.elevenlabs_usd,
                "gemini_agent_usd": self.cost.gemini_agent_usd,
                "background_usd": self.cost.background_usd,
                "total_usd": self.cost.total(),
            }
        })
    }
}

/// Describe what the user manually changed in Studio between the previous agent run and a retry.
pub fn compute_state_delta(prev: &SongStateSnapshot, current: &SongStateSnapshot) -> Vec<String> {
    let mut changes = Vec::new();
    if prev.lyrics_text != current.lyrics_text {
        changes.push(format!(
            "The user manually edited the lyrics in Studio (was {} verses, now {} verses).",
            prev.verse_count, current.verse_count
        ));
    }
    if prev.singer_sha256 != current.singer_sha256 {
        let url_note = current
            .singer_youtube_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|u| format!(" (URL: {})", u))
            .unwrap_or_default();
        changes.push(format!(
            "The user replaced the singer audio recording in Studio{}.",
            url_note
        ));
    }
    if prev.karaoke_sha256 != current.karaoke_sha256 {
        let url_note = current
            .karaoke_youtube_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|u| format!(" (URL: {})", u))
            .unwrap_or_default();
        changes.push(format!(
            "The user replaced the karaoke audio recording in Studio{}.",
            url_note
        ));
    }
    if !prev.audio_mode.is_empty() && prev.audio_mode != current.audio_mode {
        changes.push(format!(
            "The user changed audio mode from '{}' to '{}'.",
            prev.audio_mode, current.audio_mode
        ));
    }
    changes
}

static SESSIONS: Mutex<Option<HashMap<String, AgentSession>>> = Mutex::new(None);

fn with_sessions<R>(f: impl FnOnce(&mut HashMap<String, AgentSession>) -> R) -> R {
    let mut guard = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, s| s.updated_at.elapsed() < SESSION_TTL);
    f(map)
}

/// Insert or replace the in-memory session for `session.song_id`.
pub fn upsert(mut session: AgentSession) {
    session.updated_at = Instant::now();
    with_sessions(|map| {
        if map.len() >= MAX_SESSIONS && !map.contains_key(&session.song_id) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, s)| s.updated_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(session.song_id.clone(), session);
    });
}

/// Clone the in-memory session for `song_id`, if present.
pub fn get(song_id: &str) -> Option<AgentSession> {
    with_sessions(|map| map.get(song_id).cloned())
}

/// Remove the in-memory session for `song_id` (e.g. when the user approves or deletes the song).
pub fn remove(song_id: &str) -> bool {
    with_sessions(|map| map.remove(song_id).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session(id: &str) -> AgentSession {
        AgentSession {
            song_id: id.into(),
            last_run_id: "run-1".into(),
            round_number: 1,
            title: "Test".into(),
            artist: "Artist".into(),
            pinning: PinningConfig {
                karaoke_pinned: false,
                singer_pinned: false,
                preferred_audio_mode: "singer_only".into(),
            },
            conversation: vec![json!({"role": "user", "parts": [{"text": "hi"}]})],
            tried_singer_ids: HashSet::from(["vid1".into()]),
            tried_karaoke_ids: HashSet::new(),
            tried_videos: vec![],
            singer_candidates: vec![],
            karaoke_candidates: vec![],
            initial_lyrics: "v1".into(),
            latest_lyrics: "v1 fixed".into(),
            action_log: vec![],
            review_status: "needs_review".into(),
            summary_he: "מוכן".into(),
            issues_he: vec![],
            suggested_user_actions_he: vec![],
            notes_for_reviewer_he: vec![],
            last_snapshot: SongStateSnapshot::default(),
            cost: CostBreakdown {
                lyrics_usd: 0.005,
                elevenlabs_usd: 0.02,
                gemini_agent_usd: 0.01,
                background_usd: 0.06,
            },
            updated_at: Instant::now(),
        }
    }

    #[test]
    fn in_memory_session_roundtrip_and_remove() {
        let id = "test-session-song-1";
        upsert(sample_session(id));
        let loaded = get(id).unwrap();
        assert_eq!(loaded.round_number, 1);
        assert!(loaded.tried_singer_ids.contains("vid1"));
        assert!((loaded.cost.total() - 0.095).abs() < 1e-9);
        assert!(remove(id));
        assert!(get(id).is_none());
    }

    #[test]
    fn compute_state_delta_reports_manual_studio_edits() {
        let prev = SongStateSnapshot {
            lyrics_text: "a\n\nb".into(),
            verse_count: 2,
            singer_sha256: Some("aaa".into()),
            karaoke_sha256: None,
            audio_mode: "singer_only".into(),
            singer_youtube_url: None,
            karaoke_youtube_url: None,
        };
        let cur = SongStateSnapshot {
            lyrics_text: "a\n\nb\n\nc".into(),
            verse_count: 3,
            singer_sha256: Some("bbb".into()),
            karaoke_sha256: None,
            audio_mode: "two_versions".into(),
            singer_youtube_url: Some("https://youtu.be/xyz".into()),
            karaoke_youtube_url: None,
        };
        let delta = compute_state_delta(&prev, &cur);
        assert_eq!(delta.len(), 3);
        assert!(delta[0].contains("2 verses, now 3 verses"));
        assert!(delta[1].contains("https://youtu.be/xyz"));
        assert!(delta[2].contains("two_versions"));
    }
}
