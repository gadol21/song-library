//! Phase 2 batch AI song preparation coordinator.
//!
//! Runs a user-submitted list of songs through the exact same `song_agent::run_prepare_song` engine as Phase 1.
//! Lightweight AI stages (lyrics search, ElevenLabs timing, Gemini QA/repair, AI background generation) run in
//! parallel across all songs in the batch without an artificial worker cap, while YouTube `yt-dlp` downloads
//! and searches are bounded by separate semaphores (`youtube.rs`) and CPU-heavy 2-stem MDX-Net vocal removal
//! (`vocal_queue`) is strictly serialized 1-at-a-time.
//!
//! Features:
//! - Live per-row progress & vocal-queue visibility (synced directly from each row's `jobs` entry).
//! - Dynamic reconciliation with Library songs so Studio retries and approvals update dashboard badges immediately.
//! - Manual pause / resume / cancel and single-row retry.
//! - Automatic pause on YouTube bot-check / sign-in errors (`paused_bot_check`), short-circuiting other waiting
//!   YouTube downloads via a shared pause guard and re-queuing affected rows so a single sign-in resumes cleanly.
//! - Strictly in-memory (no batch files written to `DATA_DIR/songs/`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{Notify, Semaphore};

use crate::song_agent::{self, AgentHooks, PrepareSongRequest};
use crate::{jobs, storage, telemetry, vocal_queue, youtube};

/// Maximum completed/active batches kept in memory.
const MAX_BATCHES_IN_MEMORY: usize = 10;

/// Maximum songs allowed in a single batch submission (guardrail against accidental paste of huge files).
pub const MAX_BATCH_ITEMS: usize = 100;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BatchItemRequest {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub audio_mode: Option<String>,
    #[serde(default)]
    pub karaoke_url: Option<String>,
    #[serde(default)]
    pub singer_url: Option<String>,
    #[serde(skip)]
    pub karaoke_file: Option<(Vec<u8>, String)>,
    #[serde(skip)]
    pub singer_file: Option<(Vec<u8>, String)>,
    #[serde(default)]
    pub lyrics: Option<String>,
    #[serde(default)]
    pub guidance: Option<String>,
    #[serde(default)]
    pub skip: bool,
    #[serde(default)]
    pub pin_karaoke: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    Queued,
    InProgress,
    NeedsReview,
    NeedsAttention,
    Approved,
    Skipped,
    Failed,
    Cancelled,
}

impl RowStatus {
    fn as_str(self) -> &'static str {
        match self {
            RowStatus::Queued => "queued",
            RowStatus::InProgress => "in_progress",
            RowStatus::NeedsReview => "needs_review",
            RowStatus::NeedsAttention => "needs_attention",
            RowStatus::Approved => "approved",
            RowStatus::Skipped => "skipped",
            RowStatus::Failed => "failed",
            RowStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Running,
    Paused,
    PausedBotCheck,
    Done,
    Cancelled,
}

impl BatchStatus {
    fn as_str(self) -> &'static str {
        match self {
            BatchStatus::Running => "running",
            BatchStatus::Paused => "paused",
            BatchStatus::PausedBotCheck => "paused_bot_check",
            BatchStatus::Done => "done",
            BatchStatus::Cancelled => "cancelled",
        }
    }
}

struct BatchRow {
    row_index: usize,
    row_id: String,
    title: String,
    artist: String,
    audio_mode: String,
    karaoke_file: Option<Arc<(Vec<u8>, String)>>,
    karaoke_url: Option<String>,
    singer_file: Option<Arc<(Vec<u8>, String)>>,
    singer_url: Option<String>,
    lyrics: Option<String>,
    guidance: Option<String>,
    pin_karaoke: Option<bool>,
    status: RowStatus,
    job_id: Option<String>,
    song_id: Option<String>,
    stage: String,
    progress: Option<f64>,
    turn: u32,
    max_turns: u32,
    summary_he: Option<String>,
    issues_he: Vec<String>,
    error: Option<String>,
    cost_usd: f64,
    /// Cumulative cost from earlier attempts not already included in the active checkpoint's CostBreakdown.
    base_cost_usd: f64,
    started_at: Option<Instant>,
    elapsed_seconds: f64,
    bot_check_blocked: bool,
    /// Saved in-memory checkpoint when a row fails, is cancelled, or pauses on YouTube bot-check.
    checkpoint: Option<Box<song_agent::PrepareCheckpoint>>,
}

impl BatchRow {
    fn to_prepare_request(&self, batch_id: &str) -> PrepareSongRequest {
        PrepareSongRequest {
            title: self.title.clone(),
            artist: self.artist.clone(),
            audio_mode: self.audio_mode.clone(),
            karaoke_file: self.karaoke_file.as_deref().cloned(),
            karaoke_url: if self.karaoke_file.is_some() {
                None
            } else {
                self.karaoke_url.clone()
            },
            singer_file: self.singer_file.as_deref().cloned(),
            singer_url: if self.singer_file.is_some() {
                None
            } else {
                self.singer_url.clone()
            },
            lyrics: self.lyrics.clone(),
            guidance: self.guidance.clone(),
            batch_id: Some(batch_id.to_string()),
            pin_karaoke: self.pin_karaoke,
        }
    }

    fn live_json(&mut self) -> Value {
        // Sync live stage/progress/turn/cost from underlying jobs entry while in progress.
        if self.status == RowStatus::InProgress {
            if let Some(started) = self.started_at {
                self.elapsed_seconds = started.elapsed().as_secs_f64();
            }
            if let Some(jid) = self.job_id.as_deref() {
                if let Some(st) = jobs::status(jid) {
                    if let Some(stage) = st.get("stage").and_then(Value::as_str) {
                        self.stage = stage.to_string();
                    }
                    self.progress = st.get("progress").and_then(Value::as_f64);
                    if let Some(d) = st.get("detail") {
                        if let Some(t) = d.get("turn").and_then(Value::as_u64) {
                            self.turn = t as u32;
                        }
                        if let Some(mt) = d.get("max_turns").and_then(Value::as_u64) {
                            self.max_turns = mt as u32;
                        }
                        if let Some(c) = d.get("cost_usd").and_then(Value::as_f64) {
                            if c.is_finite() {
                                self.cost_usd = self.cost_usd.max(self.base_cost_usd + c);
                            }
                        }
                    }
                }
            }
        } else if matches!(
            self.status,
            RowStatus::NeedsReview | RowStatus::NeedsAttention | RowStatus::Approved
        ) {
            // Reconcile against the in-memory LIBRARY cache so Studio approvals or conversational retries reflect
            // immediately without scanning disk on every 1-second poll.
            if let Some(sid) = self.song_id.as_deref() {
                if let Some((ai_review_status, ai_review_summary)) = storage::cached_ai_review(sid)
                {
                    match ai_review_status.as_deref() {
                        None => {
                            self.status = RowStatus::Approved;
                            self.error = None;
                            self.stage = "אושר ומוכן לשימוש".into();
                        }
                        Some("needs_review") if self.error.is_none() => {
                            self.status = RowStatus::NeedsReview;
                            if let Some(sum) = ai_review_summary {
                                self.summary_he = Some(sum);
                            }
                            self.stage = "מוכן לבדיקה בסטודיו".into();
                        }
                        Some("needs_attention") if self.error.is_none() => {
                            self.status = RowStatus::NeedsAttention;
                            if let Some(sum) = ai_review_summary {
                                self.summary_he = Some(sum);
                            }
                            self.stage = "דורש טיפול בסטודיו".into();
                        }
                        _ => {}
                    }
                }
            }
        }

        json!({
            "row_index": self.row_index,
            "row_id": self.row_id,
            "title": self.title,
            "artist": self.artist,
            "audio_mode": self.audio_mode,
            "has_karaoke_file": self.karaoke_file.is_some(),
            "karaoke_url": self.karaoke_url,
            "has_singer_file": self.singer_file.is_some(),
            "singer_url": self.singer_url,
            "guidance": self.guidance,
            "status": self.status.as_str(),
            "job_id": self.job_id,
            "song_id": self.song_id,
            "stage": self.stage,
            "progress": self.progress,
            "turn": self.turn,
            "max_turns": self.max_turns,
            "summary_he": self.summary_he,
            "issues_he": self.issues_he,
            "error": self.error,
            "cost_usd": (self.cost_usd * 10_000.0).round() / 10_000.0,
            "elapsed_seconds": (self.elapsed_seconds * 10.0).round() / 10.0,
            "bot_check_blocked": self.bot_check_blocked,
            "has_checkpoint": self.checkpoint.is_some(),
        })
    }
}

struct BatchInner {
    batch_id: String,
    state: BatchStatus,
    paused: bool,
    paused_bot_check: bool,
    bot_check_ever_hit: bool,
    cancelled: bool,
    pause_reason: Option<String>,
    bot_check_detail: Option<String>,
    youtube_login_busy: bool,
    coordinator_running: bool,
    telemetry_emitted: bool,
    created_at: Instant,
    finished_at: Option<Instant>,
    concurrency: usize,
    rows: Vec<BatchRow>,
}

struct BatchHandle {
    inner: Mutex<BatchInner>,
    wake: Notify,
    hooks: Arc<AgentHooks>,
    bot_check_paused: Arc<AtomicBool>,
}

impl BatchHandle {
    fn snapshot_json(&self) -> Value {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rows_json: Vec<Value> = g.rows.iter_mut().map(BatchRow::live_json).collect();

        let (
            mut queued,
            mut in_progress,
            mut needs_review,
            mut needs_attention,
            mut approved,
            mut skipped,
            mut failed,
            mut cancelled,
        ) = (0usize, 0, 0, 0, 0, 0, 0, 0);
        let mut total_cost = 0.0f64;
        for r in &g.rows {
            total_cost += r.cost_usd;
            match r.status {
                RowStatus::Queued => queued += 1,
                RowStatus::InProgress => in_progress += 1,
                RowStatus::NeedsReview => needs_review += 1,
                RowStatus::NeedsAttention => needs_attention += 1,
                RowStatus::Approved => approved += 1,
                RowStatus::Skipped => skipped += 1,
                RowStatus::Failed => failed += 1,
                RowStatus::Cancelled => cancelled += 1,
            }
        }
        let elapsed_seconds = match g.finished_at {
            Some(done) => done.duration_since(g.created_at).as_secs_f64(),
            None => g.created_at.elapsed().as_secs_f64(),
        };

        json!({
            "batch_id": g.batch_id,
            "state": g.state.as_str(),
            "paused": g.paused,
            "paused_bot_check": g.paused_bot_check,
            "pause_reason": g.pause_reason,
            "bot_check_detail": g.bot_check_detail,
            "youtube_login_busy": g.youtube_login_busy,
            "vocal_queue_busy": vocal_queue::is_queue_busy(),
            "elapsed_seconds": (elapsed_seconds * 10.0).round() / 10.0,
            "total_cost_usd": (total_cost * 10_000.0).round() / 10_000.0,
            "counts": {
                "total": g.rows.len(),
                "queued": queued,
                "in_progress": in_progress,
                "needs_review": needs_review,
                "needs_attention": needs_attention,
                "approved": approved,
                "skipped": skipped,
                "failed": failed,
                "cancelled": cancelled,
            },
            "rows": rows_json,
        })
    }

    fn is_active_or_unapproved(&self) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Trigger reconciliation for rows with song_id via the in-memory LIBRARY cache
        for r in &mut g.rows {
            if matches!(r.status, RowStatus::NeedsReview | RowStatus::NeedsAttention) {
                if let Some(sid) = r.song_id.as_deref() {
                    if let Some((ai_review_status, _)) = storage::cached_ai_review(sid) {
                        if ai_review_status.is_none() {
                            r.status = RowStatus::Approved;
                            r.stage = "אושר ומוכן לשימוש".into();
                        }
                    }
                }
            }
        }
        matches!(
            g.state,
            BatchStatus::Running | BatchStatus::Paused | BatchStatus::PausedBotCheck
        ) || g
            .rows
            .iter()
            .any(|r| matches!(r.status, RowStatus::NeedsReview | RowStatus::NeedsAttention))
    }
}

struct Registry {
    batches: HashMap<String, Arc<BatchHandle>>,
    order: VecDeque<String>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            batches: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

fn get_handle(batch_id: &str) -> Option<Arc<BatchHandle>> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .batches
        .get(batch_id)
        .cloned()
}

fn clean_opt(v: Option<String>) -> Option<String> {
    v.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}

/// Start a new Phase 2 batch preparation run with production hooks and full AI parallelism
/// (YouTube downloads and htdemucs vocal removal remain strictly serialized 1-at-a-time).
pub fn start_batch(items: Vec<BatchItemRequest>) -> Result<Value, String> {
    start_batch_with_hooks(items, MAX_BATCH_ITEMS, Arc::new(AgentHooks::default()))
}

/// Start a batch run with injectable `AgentHooks` and worker concurrency (used by tests as well as production).
pub fn start_batch_with_hooks(
    items: Vec<BatchItemRequest>,
    concurrency: usize,
    hooks: Arc<AgentHooks>,
) -> Result<Value, String> {
    if items.is_empty() {
        return Err("יש להוסיף לפחות שיר אחד לרשימה.".into());
    }
    if items.len() > MAX_BATCH_ITEMS {
        return Err(format!(
            "ניתן להכין עד {} שירים ברשימה אחת.",
            MAX_BATCH_ITEMS
        ));
    }

    let mut rows = Vec::with_capacity(items.len());
    let mut runnable = 0usize;
    for (idx, item) in items.into_iter().enumerate() {
        let title = item.title.trim().to_string();
        let artist = item.artist.trim().to_string();
        if !item.skip && (title.is_empty() || artist.is_empty()) {
            return Err(format!("שורה {}: יש למלא גם שם שיר וגם שם אמן.", idx + 1));
        }
        let karaoke_file = item.karaoke_file.map(Arc::new);
        let singer_file = item.singer_file.map(Arc::new);
        let karaoke_url = if karaoke_file.is_some() {
            None
        } else {
            clean_opt(item.karaoke_url)
        };
        let singer_url = if singer_file.is_some() {
            None
        } else {
            clean_opt(item.singer_url)
        };
        let lyrics = clean_opt(item.lyrics);
        let guidance = clean_opt(item.guidance);
        let audio_mode = if karaoke_file.is_some()
            || karaoke_url.is_some()
            || item.audio_mode.as_deref() == Some("two_versions")
        {
            "two_versions".to_string()
        } else {
            "singer_only".to_string()
        };
        let status = if item.skip {
            RowStatus::Skipped
        } else {
            runnable += 1;
            RowStatus::Queued
        };
        let stage = if item.skip {
            "דולג (כבר בספרייה)".into()
        } else {
            "ממתין בתור...".into()
        };
        rows.push(BatchRow {
            row_index: idx,
            row_id: format!("row-{}", idx + 1),
            title,
            artist,
            audio_mode,
            karaoke_file,
            karaoke_url,
            singer_file,
            singer_url,
            lyrics,
            guidance,
            pin_karaoke: item.pin_karaoke,
            status,
            job_id: None,
            song_id: None,
            stage,
            progress: None,
            turn: 0,
            max_turns: song_agent::MAX_AGENT_TURNS,
            summary_he: None,
            issues_he: Vec::new(),
            error: None,
            cost_usd: 0.0,
            base_cost_usd: 0.0,
            started_at: None,
            elapsed_seconds: 0.0,
            bot_check_blocked: false,
            checkpoint: None,
        });
    }

    if runnable == 0 {
        return Err("כל השירים ברשימה סומנו לדילוג — אין שירים להכנה.".into());
    }

    let batch_id = telemetry::new_attempt_id();
    let handle = Arc::new(BatchHandle {
        inner: Mutex::new(BatchInner {
            batch_id: batch_id.clone(),
            state: BatchStatus::Running,
            paused: false,
            paused_bot_check: false,
            bot_check_ever_hit: false,
            cancelled: false,
            pause_reason: None,
            bot_check_detail: None,
            youtube_login_busy: false,
            coordinator_running: true,
            telemetry_emitted: false,
            created_at: Instant::now(),
            finished_at: None,
            concurrency: concurrency.max(1),
            rows,
        }),
        wake: Notify::new(),
        hooks,
        bot_check_paused: Arc::new(AtomicBool::new(false)),
    });

    {
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.batches.insert(batch_id.clone(), handle.clone());
        reg.order.push_back(batch_id.clone());
        // Evict oldest finished batches beyond cap
        while reg.order.len() > MAX_BATCHES_IN_MEMORY {
            if let Some(pos) = reg.order.iter().position(|id| {
                reg.batches.get(id).is_some_and(|h| {
                    let s = h.inner.lock().unwrap_or_else(|e| e.into_inner()).state;
                    matches!(s, BatchStatus::Done | BatchStatus::Cancelled)
                })
            }) {
                if let Some(old_id) = reg.order.remove(pos) {
                    reg.batches.remove(&old_id);
                }
            } else {
                break;
            }
        }
    }

    spawn_coordinator(handle.clone());
    Ok(handle.snapshot_json())
}

fn spawn_coordinator(handle: Arc<BatchHandle>) {
    tokio::spawn(async move {
        run_coordinator(handle).await;
    });
}

fn is_bot_check_escalation(val: &Value) -> Option<String> {
    if val.get("review_status").and_then(Value::as_str) != Some("needs_attention") {
        return None;
    }
    let has_audio = val
        .get("song")
        .and_then(|s| s.get("has_audio"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_singer = val
        .get("song")
        .and_then(|s| s.get("has_singer"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if has_audio || has_singer {
        return None;
    }
    if let Some(issues) = val.get("issues_he").and_then(Value::as_array) {
        for item in issues {
            if let Some(s) = item.as_str() {
                if youtube::is_bot_check_error(s) {
                    return Some(s.to_string());
                }
            }
        }
    }
    if let Some(summary) = val.get("summary_he").and_then(Value::as_str) {
        if youtube::is_bot_check_error(summary) {
            return Some(summary.to_string());
        }
    }
    None
}

struct BatchColabLeaseGuard(String);
impl Drop for BatchColabLeaseGuard {
    fn drop(&mut self) {
        crate::colab::release_lease(&self.0);
    }
}

async fn run_coordinator(handle: Arc<BatchHandle>) {
    let (concurrency, lease_id) = {
        let g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.concurrency, format!("batch:{}", g.batch_id))
    };
    crate::colab::acquire_lease(&lease_id, false);
    let _colab_guard = BatchColabLeaseGuard(lease_id.clone());
    let sem = Arc::new(Semaphore::new(concurrency));

    loop {
        // Check batch termination / pause state before acquiring a worker permit
        enum Action {
            Dispatch,
            WaitWake,
            WaitInFlight,
            Finish,
        }
        let action = {
            let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.cancelled {
                for r in &mut g.rows {
                    if r.status == RowStatus::Queued {
                        r.status = RowStatus::Cancelled;
                        r.stage = "בוטל".into();
                    }
                }
                let in_flight = g.rows.iter().any(|r| r.status == RowStatus::InProgress);
                if in_flight {
                    Action::WaitInFlight
                } else {
                    Action::Finish
                }
            } else if g.paused {
                Action::WaitWake
            } else {
                let has_queued = g.rows.iter().any(|r| r.status == RowStatus::Queued);
                let in_flight = g.rows.iter().any(|r| r.status == RowStatus::InProgress);
                if has_queued {
                    Action::Dispatch
                } else if in_flight {
                    Action::WaitInFlight
                } else {
                    Action::Finish
                }
            }
        };

        match action {
            Action::WaitWake => {
                // While paused (manual or bot-check), release the Colab GPU immediately so zero
                // Compute Units are spent waiting for user input; resume_batch re-acquires it.
                crate::colab::release_lease(&lease_id);
                handle.wake.notified().await;
                let still_running = {
                    let g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
                    !g.paused && !g.cancelled && g.state == BatchStatus::Running
                };
                if still_running {
                    crate::colab::acquire_lease(&lease_id, false);
                }
                continue;
            }
            Action::WaitInFlight => {
                handle.wake.notified().await;
                continue;
            }
            Action::Finish => {
                let report = {
                    let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.coordinator_running = false;
                    g.finished_at = Some(Instant::now());
                    g.state = if g.cancelled {
                        BatchStatus::Cancelled
                    } else {
                        BatchStatus::Done
                    };
                    if g.telemetry_emitted {
                        None
                    } else {
                        g.telemetry_emitted = true;
                        let mut r = telemetry::BatchPrepRunReport {
                            batch_id: g.batch_id.clone(),
                            status: g.state.as_str().to_string(),
                            total_rows: g.rows.len(),
                            bot_check_paused: g.bot_check_ever_hit,
                            latency_ms_total: g.created_at.elapsed().as_millis() as u64,
                            ..Default::default()
                        };
                        for row in &g.rows {
                            r.total_cost_usd += row.cost_usd;
                            match row.status {
                                RowStatus::NeedsReview | RowStatus::Approved => {
                                    r.needs_review_count += 1
                                }
                                RowStatus::NeedsAttention => r.needs_attention_count += 1,
                                RowStatus::Failed => r.failed_count += 1,
                                RowStatus::Skipped => r.skipped_count += 1,
                                RowStatus::Cancelled => r.cancelled_count += 1,
                                _ => {}
                            }
                        }
                        Some(r)
                    }
                };
                if let Some(r) = report {
                    telemetry::record_batch_prep_run(&r);
                }
                return;
            }
            Action::Dispatch => {}
        }

        // Wait for an available concurrency slot (or wake if paused/cancelled while waiting)
        let permit = tokio::select! {
            p = sem.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            },
            _ = handle.wake.notified() => continue,
        };

        // Claim the next queued row atomically under lock
        let claimed = {
            let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.cancelled || g.paused {
                None
            } else {
                let batch_id = g.batch_id.clone();
                g.rows
                    .iter_mut()
                    .find(|r| r.status == RowStatus::Queued)
                    .map(|row| {
                        let checkpoint = row.checkpoint.take();
                        let initial_stage = if checkpoint.is_some() {
                            "ממשיך הכנה מהנקודה שנעצרה..."
                        } else {
                            "מתחיל הכנה אוטומטית..."
                        };
                        row.base_cost_usd = match checkpoint.as_ref() {
                            Some(cp) => (row.cost_usd - cp.cost_usd()).max(0.0),
                            None => row.cost_usd,
                        };
                        let job_id = jobs::create(initial_stage);
                        row.status = RowStatus::InProgress;
                        row.job_id = Some(job_id.clone());
                        row.stage = initial_stage.into();
                        row.progress = None;
                        row.error = None;
                        row.bot_check_blocked = false;
                        row.started_at = Some(Instant::now());
                        let req = row.to_prepare_request(&batch_id);
                        (row.row_index, job_id, req, checkpoint)
                    })
            }
        };

        let Some((row_index, job_id, req, checkpoint)) = claimed else {
            drop(permit);
            continue;
        };

        let h = handle.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let res = youtube::with_batch_download_guard(
                h.bot_check_paused.clone(),
                song_agent::run_prepare_song_with_checkpoint(&job_id, req, checkpoint, &h.hooks),
            )
            .await;
            let mut hit_bot_check: Option<String> = None;

            {
                let mut g = h.inner.lock().unwrap_or_else(|e| e.into_inner());
                let batch_cancelled = g.cancelled;
                if let Some(row) = g.rows.get_mut(row_index) {
                    if let Some(started) = row.started_at {
                        row.elapsed_seconds = started.elapsed().as_secs_f64();
                    }
                    match res {
                        Ok(val) => {
                            if let Some(c) = val.get("cost_usd").and_then(Value::as_f64) {
                                if c.is_finite() {
                                    row.cost_usd = row.cost_usd.max(row.base_cost_usd + c);
                                }
                            }
                            row.base_cost_usd = row.cost_usd;
                            row.checkpoint = None;

                            if let Some(bot_err) = is_bot_check_escalation(&val) {
                                // Clean up the empty audio-less partial song and re-queue for resume after YouTube login
                                if let Some(sid) = val.get("song_id").and_then(Value::as_str) {
                                    let _ = storage::delete_song(sid);
                                    crate::agent_sessions::remove(sid);
                                }
                                row.status = RowStatus::Queued;
                                row.job_id = None;
                                row.song_id = None;
                                row.bot_check_blocked = true;
                                row.stage = "ממתין לאימות יוטיוב...".into();
                                row.progress = None;
                                hit_bot_check = Some(bot_err);
                            } else {
                                let review_status = val
                                    .get("review_status")
                                    .and_then(Value::as_str)
                                    .unwrap_or("needs_review");
                                row.song_id =
                                    val.get("song_id").and_then(Value::as_str).map(String::from);
                                row.summary_he = val
                                    .get("summary_he")
                                    .and_then(Value::as_str)
                                    .map(String::from);
                                row.issues_he = val
                                    .get("issues_he")
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .map(String::from)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                row.progress = Some(1.0);
                                if review_status == "needs_attention" {
                                    row.status = RowStatus::NeedsAttention;
                                    row.stage = "דורש טיפול בסטודיו".into();
                                } else {
                                    row.status = RowStatus::NeedsReview;
                                    row.stage = "מוכן לבדיקה בסטודיו".into();
                                }
                                jobs::finish_with_type(&job_id, Vec::new(), "application/json");
                            }
                        }
                        Err(prep_err) => {
                            if prep_err.cost_usd.is_finite() {
                                row.cost_usd =
                                    row.cost_usd.max(row.base_cost_usd + prep_err.cost_usd);
                            }
                            if let Some(ref cp) = prep_err.checkpoint {
                                row.turn = cp.turns_used();
                            }
                            row.checkpoint = prep_err.checkpoint;
                            let err = prep_err.message;

                            if batch_cancelled || jobs::cancel_requested(&job_id) {
                                row.status = RowStatus::Cancelled;
                                row.stage = "בוטל".into();
                                row.error = None;
                            } else if youtube::is_bot_check_error(&err) {
                                row.status = RowStatus::Queued;
                                row.job_id = None;
                                row.bot_check_blocked = true;
                                row.stage = "ממתין לאימות יוטיוב...".into();
                                row.progress = None;
                                hit_bot_check = Some(err);
                            } else {
                                row.status = RowStatus::Failed;
                                row.stage = "נכשל".into();
                                row.error = Some(err.clone());
                                jobs::fail(&job_id, &err);
                            }
                        }
                    }
                }
                if let Some(detail) = hit_bot_check {
                    if !g.cancelled {
                        h.bot_check_paused.store(true, Ordering::SeqCst);
                        g.paused = true;
                        g.paused_bot_check = true;
                        g.bot_check_ever_hit = true;
                        g.state = BatchStatus::PausedBotCheck;
                        g.pause_reason = Some(
                            "יוטיוב ביקש אימות התחברות (בדיקת רובוט). התחבר פעם אחת ליוטיוב ואז המשך את הרשימה."
                                .into(),
                        );
                        g.bot_check_detail = Some(detail);
                    }
                }
            }

            h.wake.notify_waiters();
        });
    }
}

/// Live status JSON of one batch.
pub fn get_batch(batch_id: &str) -> Option<Value> {
    get_handle(batch_id).map(|h| h.snapshot_json())
}

/// Active batches (running, paused, or having songs awaiting review), newest first.
pub fn list_active_batches() -> Vec<Value> {
    let handles: Vec<Arc<BatchHandle>> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.order
            .iter()
            .rev()
            .filter_map(|id| reg.batches.get(id).cloned())
            .collect()
    };
    handles
        .into_iter()
        .filter(|h| h.is_active_or_unapproved())
        .map(|h| h.snapshot_json())
        .collect()
}

/// Pause dispatching new queued songs in a batch (in-flight songs finish cleanly).
pub fn pause_batch(batch_id: &str) -> Result<Value, String> {
    let handle = get_handle(batch_id).ok_or_else(|| "רשימת ההכנה לא נמצאה.".to_string())?;
    {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.cancelled || g.state == BatchStatus::Done {
            return Err("הרשימה כבר הסתיימה.".into());
        }
        g.paused = true;
        if !g.paused_bot_check {
            g.state = BatchStatus::Paused;
            g.pause_reason = Some("הרשימה הושהתה ידנית.".into());
        }
    }
    handle.wake.notify_waiters();
    Ok(handle.snapshot_json())
}

/// Resume a paused (or bot-check-paused) batch.
pub fn resume_batch(batch_id: &str) -> Result<Value, String> {
    let handle = get_handle(batch_id).ok_or_else(|| "רשימת ההכנה לא נמצאה.".to_string())?;
    handle.bot_check_paused.store(false, Ordering::SeqCst);
    let need_spawn = {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.cancelled {
            return Err("הרשימה בוטלה.".into());
        }
        g.paused = false;
        g.paused_bot_check = false;
        g.pause_reason = None;
        g.bot_check_detail = None;
        for r in &mut g.rows {
            if r.status == RowStatus::Queued && r.bot_check_blocked {
                r.bot_check_blocked = false;
                r.stage = "ממתין בתור...".into();
            }
        }
        let has_work = g
            .rows
            .iter()
            .any(|r| matches!(r.status, RowStatus::Queued | RowStatus::InProgress));
        if has_work {
            g.state = BatchStatus::Running;
            g.finished_at = None;
            if !g.coordinator_running {
                g.coordinator_running = true;
                true
            } else {
                false
            }
        } else {
            g.state = BatchStatus::Done;
            false
        }
    };
    if need_spawn {
        spawn_coordinator(handle.clone());
    } else {
        handle.wake.notify_waiters();
    }
    Ok(handle.snapshot_json())
}

/// Cancel a running or paused batch (marks queued rows cancelled and signals running song jobs).
pub fn cancel_batch(batch_id: &str) -> Result<Value, String> {
    let handle = get_handle(batch_id).ok_or_else(|| "רשימת ההכנה לא נמצאה.".to_string())?;
    handle.bot_check_paused.store(false, Ordering::SeqCst);
    let running_job_ids: Vec<String> = {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.cancelled = true;
        g.paused = false;
        g.paused_bot_check = false;
        g.pause_reason = None;
        g.state = BatchStatus::Cancelled;
        let mut jids = Vec::new();
        for r in &mut g.rows {
            match r.status {
                RowStatus::Queued => {
                    r.status = RowStatus::Cancelled;
                    r.stage = "בוטל".into();
                }
                RowStatus::InProgress => {
                    if let Some(jid) = r.job_id.clone() {
                        jids.push(jid);
                    }
                }
                _ => {}
            }
        }
        jids
    };
    for jid in running_job_ids {
        jobs::request_cancel(&jid);
    }
    handle.wake.notify_waiters();
    Ok(handle.snapshot_json())
}

/// Retry a single failed, cancelled, or skipped row inside an existing batch.
pub fn retry_row(batch_id: &str, row_id: &str) -> Result<Value, String> {
    let handle = get_handle(batch_id).ok_or_else(|| "רשימת ההכנה לא נמצאה.".to_string())?;
    let need_spawn = {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        let row = g
            .rows
            .iter_mut()
            .find(|r| r.row_id == row_id)
            .ok_or_else(|| "השורה לא נמצאה ברשימה.".to_string())?;
        if row.title.is_empty() || row.artist.is_empty() {
            return Err("חסר שם שיר או שם אמן בשורה זו.".into());
        }
        if matches!(row.status, RowStatus::Queued | RowStatus::InProgress) {
            return Err("השיר כבר בתור או בעבודה.".into());
        }
        row.status = RowStatus::Queued;
        row.job_id = None;
        row.error = None;
        row.progress = None;
        row.turn = row.checkpoint.as_ref().map_or(0, |c| c.turns_used());
        row.bot_check_blocked = false;
        row.stage = if row.checkpoint.is_some() {
            "ממתין בתור להמשך...".into()
        } else {
            "ממתין בתור...".into()
        };

        g.cancelled = false;
        g.finished_at = None;
        g.telemetry_emitted = false;
        if !g.paused {
            g.state = BatchStatus::Running;
        }
        if !g.coordinator_running {
            g.coordinator_running = true;
            true
        } else {
            false
        }
    };
    if need_spawn {
        spawn_coordinator(handle.clone());
    } else {
        handle.wake.notify_waiters();
    }
    Ok(handle.snapshot_json())
}

/// Open the interactive YouTube Chrome sign-in window and, once cookies are captured, automatically resume the batch.
pub async fn sign_in_and_resume(batch_id: &str) -> Result<Value, String> {
    let handle = get_handle(batch_id).ok_or_else(|| "רשימת ההכנה לא נמצאה.".to_string())?;
    {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.youtube_login_busy {
            return Err("חלון ההתחברות ליוטיוב כבר פתוח.".into());
        }
        g.youtube_login_busy = true;
    }
    let res = youtube::sign_in_interactive().await;
    {
        let mut g = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.youtube_login_busy = false;
    }
    res?;
    resume_batch(batch_id)
}

/// Mark any batch rows matching `song_id` as `Approved` right away when `POST /api/songs/{id}/approve-review` runs.
pub fn mark_song_approved(song_id: &str) {
    let handles: Vec<Arc<BatchHandle>> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.batches.values().cloned().collect()
    };
    for h in handles {
        let mut g = h.inner.lock().unwrap_or_else(|e| e.into_inner());
        for r in &mut g.rows {
            if r.song_id.as_deref() == Some(song_id) {
                r.status = RowStatus::Approved;
                r.error = None;
                r.stage = "אושר ומוכן לשימוש".into();
            }
        }
    }
}

/// Transition any batch row matching `song_id` into `InProgress` when a Studio conversational retry starts,
/// so returning to the batch dashboard shows live progress immediately instead of waiting in the dialog.
pub fn mark_song_retrying(song_id: &str, job_id: &str) {
    let handles: Vec<Arc<BatchHandle>> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.batches.values().cloned().collect()
    };
    for h in handles {
        let mut g = h.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut matched = false;
        for r in &mut g.rows {
            if r.song_id.as_deref() == Some(song_id) {
                r.status = RowStatus::InProgress;
                r.job_id = Some(job_id.to_string());
                r.stage = "ממשיך עם הסוכן...".into();
                r.progress = None;
                r.turn = 0;
                r.error = None;
                r.bot_check_blocked = false;
                r.started_at = Some(Instant::now());
                matched = true;
            }
        }
        if matched && !g.paused && !g.paused_bot_check {
            g.state = BatchStatus::Running;
            g.finished_at = None;
        }
    }
}

/// Reconcile any batch row tracking `job_id` once a Studio conversational retry finishes or fails.
pub fn finish_song_retry(song_id: &str, job_id: &str, outcome: &Result<Value, String>) {
    let handles: Vec<Arc<BatchHandle>> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.batches.values().cloned().collect()
    };
    for h in handles {
        let notify = {
            let mut g = h.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut matched = false;
            for r in &mut g.rows {
                if r.song_id.as_deref() == Some(song_id) && r.job_id.as_deref() == Some(job_id) {
                    matched = true;
                    if let Some(started) = r.started_at {
                        r.elapsed_seconds = started.elapsed().as_secs_f64();
                    }
                    match outcome {
                        Ok(val) => {
                            let review_status = val
                                .get("review_status")
                                .and_then(Value::as_str)
                                .unwrap_or("needs_review");
                            r.summary_he = val
                                .get("summary_he")
                                .and_then(Value::as_str)
                                .map(String::from);
                            r.issues_he = val
                                .get("issues_he")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .map(String::from)
                                        .collect()
                                })
                                .unwrap_or_default();
                            if let Some(c) = val.get("cost_usd").and_then(Value::as_f64) {
                                if c.is_finite() {
                                    r.cost_usd = r.cost_usd.max(r.base_cost_usd + c);
                                }
                            }
                            r.error = None;
                            r.progress = Some(1.0);
                            if review_status == "needs_attention" {
                                r.status = RowStatus::NeedsAttention;
                                r.stage = "דורש טיפול בסטודיו".into();
                            } else {
                                r.status = RowStatus::NeedsReview;
                                r.stage = "מוכן לבדיקה בסטודיו".into();
                            }
                        }
                        Err(err) => {
                            r.progress = Some(1.0);
                            if jobs::cancel_requested(job_id) {
                                r.error = None;
                                r.status = match storage::get_song(song_id)
                                    .and_then(|s| s.ai_review_status)
                                    .as_deref()
                                {
                                    None => RowStatus::Approved,
                                    Some("needs_attention") => RowStatus::NeedsAttention,
                                    _ => RowStatus::NeedsReview,
                                };
                                r.stage = "ההרצה החוזרת בוטלה".into();
                            } else {
                                r.status = RowStatus::NeedsAttention;
                                r.error = Some(err.clone());
                                r.stage = "ההרצה החוזרת נכשלה".into();
                            }
                        }
                    }
                }
            }
            if matched {
                if g.coordinator_running {
                    true
                } else {
                    let has_work = g
                        .rows
                        .iter()
                        .any(|r| matches!(r.status, RowStatus::Queued | RowStatus::InProgress));
                    if !has_work && !g.paused_bot_check {
                        g.paused = false;
                        g.pause_reason = None;
                        g.state = if g.cancelled {
                            BatchStatus::Cancelled
                        } else {
                            BatchStatus::Done
                        };
                        g.finished_at = Some(Instant::now());
                    }
                    false
                }
            } else {
                false
            }
        };
        if notify {
            h.wake.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{delete, get, post};
    use axum::Router;
    use base64::Engine as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::TEST_ENV_LOCK;

    fn make_test_wav(seconds: f64) -> Vec<u8> {
        let rate = 16_000u32;
        let frames = (rate as f64 * seconds) as usize;
        let mut data = Vec::with_capacity(44 + frames * 2);
        let data_len = (frames * 2) as u32;
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + data_len).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&rate.to_le_bytes());
        data.extend_from_slice(&(rate * 2).to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let s = ((i as f64 / rate as f64) * 440.0 * std::f64::consts::TAU).sin();
            let v = (s * 12_000.0) as i16;
            data.extend_from_slice(&v.to_le_bytes());
        }
        data
    }

    fn make_test_png_b64() -> String {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 16, 9);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            let pixels = vec![240u8; 16 * 9 * 4];
            writer.write_image_data(&pixels).unwrap();
        }
        base64::engine::general_purpose::STANDARD.encode(buf)
    }

    async fn spawn_mock_apis() -> String {
        let dir = std::env::temp_dir().join(format!("singalong-batch-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        crate::config::init(dir);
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
                            json!({
                                "candidates": [{
                                    "finishReason": "STOP",
                                    "content": {
                                        "role": "model",
                                        "parts": [{
                                            "functionCall": {
                                                "name": "finish",
                                                "args": {"summary_he": "הוכן בהצלחה ברשימה"}
                                            },
                                            "thoughtSignature": "sig"
                                        }]
                                    }
                                }],
                                "usageMetadata": {"promptTokenCount": 1000, "candidatesTokenCount": 80}
                            })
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
            )
            .route(
                "/youtube/v3/search",
                get(|| async move {
                    json!({
                        "items": [{
                            "id": {"videoId": "vid12345678"},
                            "snippet": {
                                "title": "Mock Artist - Mock Song Official",
                                "channelTitle": "Mock Artist"
                            }
                        }]
                    })
                    .to_string()
                }),
            )
            .route(
                "/youtube/v3/videos",
                get(|| async move {
                    json!({
                        "items": [{
                            "id": "vid12345678",
                            "contentDetails": {"duration": "PT3M20S"},
                            "statistics": {"viewCount": "500000"}
                        }]
                    })
                    .to_string()
                }),
            );

        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);
        base
    }

    async fn wait_for_batch_state(batch_id: &str, wanted: &[&str]) -> Value {
        for _ in 0..200 {
            let snap = get_batch(batch_id).unwrap();
            let st = snap["state"].as_str().unwrap_or("");
            if wanted.contains(&st) {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!(
            "batch {} did not reach {:?}; last state: {}",
            batch_id,
            wanted,
            get_batch(batch_id).unwrap()
        );
    }

    #[tokio::test]
    async fn batch_runs_with_bounded_concurrency_skips_and_syncs_approvals() {
        let _guard = TEST_ENV_LOCK.lock().await;
        let _base = spawn_mock_apis().await;
        let wav = make_test_wav(6.0);
        let active_downloads = Arc::new(AtomicUsize::new(0));
        let max_downloads = Arc::new(AtomicUsize::new(0));
        let hooks = Arc::new(AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                let active = active_downloads.clone();
                let max = max_downloads.clone();
                move |_| {
                    let w = w.clone();
                    let active = active.clone();
                    let max = max.clone();
                    Box::pin(async move {
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max.fetch_max(cur, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok((w, "Mock Video".into()))
                    })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                move |_, _, _| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, 0)) })
                }
            }),
        });

        let tag = telemetry::new_attempt_id();
        let started = start_batch_with_hooks(
            vec![
                BatchItemRequest {
                    title: format!("Batch Song A {tag}"),
                    artist: "Mock Artist".into(),
                    audio_mode: Some("singer_only".into()),
                    singer_url: Some("https://www.youtube.com/watch?v=vidA1234567".into()),
                    lyrics: Some("Hello world".into()),
                    ..Default::default()
                },
                BatchItemRequest {
                    title: format!("Batch Song B {tag}"),
                    artist: "Mock Artist".into(),
                    audio_mode: Some("singer_only".into()),
                    singer_url: Some("https://www.youtube.com/watch?v=vidB1234567".into()),
                    lyrics: Some("Hello world".into()),
                    ..Default::default()
                },
                BatchItemRequest {
                    title: format!("Batch Song C {tag}"),
                    artist: "Mock Artist".into(),
                    audio_mode: Some("singer_only".into()),
                    singer_url: Some("https://www.youtube.com/watch?v=vidC1234567".into()),
                    lyrics: Some("Hello world".into()),
                    ..Default::default()
                },
                BatchItemRequest {
                    title: format!("Batch Song Skip {tag}"),
                    artist: "Mock Artist".into(),
                    skip: true,
                    ..Default::default()
                },
            ],
            2,
            hooks,
        )
        .unwrap();

        let batch_id = started["batch_id"].as_str().unwrap().to_string();
        let done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(done["counts"]["needs_review"], json!(3));
        assert_eq!(done["counts"]["skipped"], json!(1));
        assert!(max_downloads.load(Ordering::SeqCst) <= 2);

        // Approve the first song -> batch snapshot reflects Approved immediately
        let sid0 = done["rows"][0]["song_id"].as_str().unwrap().to_string();
        storage::approve_song_review(&sid0).unwrap();
        mark_song_approved(&sid0);
        let after_approve = get_batch(&batch_id).unwrap();
        assert_eq!(after_approve["rows"][0]["status"], json!("approved"));
        assert_eq!(after_approve["counts"]["approved"], json!(1));
        assert_eq!(after_approve["counts"]["needs_review"], json!(2));

        // Clean up test songs
        for row in done["rows"].as_array().unwrap() {
            if let Some(sid) = row["song_id"].as_str() {
                crate::agent_sessions::remove(sid);
                let _ = storage::delete_song(sid);
            }
        }
    }

    #[tokio::test]
    async fn batch_pauses_on_youtube_bot_check_requeues_row_and_resumes_cleanly() {
        let _guard = TEST_ENV_LOCK.lock().await;
        let _base = spawn_mock_apis().await;
        let wav = make_test_wav(6.0);
        let attempt = Arc::new(AtomicUsize::new(0));
        let hooks = Arc::new(AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                let attempt = attempt.clone();
                move |_| {
                    let w = w.clone();
                    let attempt = attempt.clone();
                    Box::pin(async move {
                        if attempt.fetch_add(1, Ordering::SeqCst) == 0 {
                            Err("יוטיוב דורש התחברות כדי לאשר שאינך רובוט.".into())
                        } else {
                            Ok((w, "Mock Video".into()))
                        }
                    })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                move |_, _, _| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, 0)) })
                }
            }),
        });

        let tag = telemetry::new_attempt_id();
        let started = start_batch_with_hooks(
            vec![
                BatchItemRequest {
                    title: format!("BotCheck Song 1 {tag}"),
                    artist: "Mock Artist".into(),
                    audio_mode: Some("singer_only".into()),
                    singer_url: Some("https://www.youtube.com/watch?v=bot11111111".into()),
                    lyrics: Some("Hello world".into()),
                    ..Default::default()
                },
                BatchItemRequest {
                    title: format!("BotCheck Song 2 {tag}"),
                    artist: "Mock Artist".into(),
                    audio_mode: Some("singer_only".into()),
                    singer_url: Some("https://www.youtube.com/watch?v=bot22222222".into()),
                    lyrics: Some("Hello world".into()),
                    ..Default::default()
                },
            ],
            1,
            hooks,
        )
        .unwrap();

        let batch_id = started["batch_id"].as_str().unwrap().to_string();
        let paused = wait_for_batch_state(&batch_id, &["paused_bot_check"]).await;
        assert_eq!(paused["paused_bot_check"], json!(true));
        assert_eq!(paused["rows"][0]["status"], json!("queued"));
        assert_eq!(paused["rows"][0]["bot_check_blocked"], json!(true));
        assert_eq!(paused["rows"][1]["status"], json!("queued"));

        // Resume -> both songs succeed cleanly
        resume_batch(&batch_id).unwrap();
        let done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(done["counts"]["needs_review"], json!(2));
        assert_eq!(done["paused_bot_check"], json!(false));

        for row in done["rows"].as_array().unwrap() {
            if let Some(sid) = row["song_id"].as_str() {
                crate::agent_sessions::remove(sid);
                let _ = storage::delete_song(sid);
            }
        }
    }

    #[tokio::test]
    async fn batch_accepts_uploaded_karaoke_and_singer_files_and_locks_two_versions() {
        let _guard = TEST_ENV_LOCK.lock().await;
        let _base = spawn_mock_apis().await;
        let wav = make_test_wav(6.0);
        let download_calls = Arc::new(AtomicUsize::new(0));
        let vocal_calls = Arc::new(AtomicUsize::new(0));
        let hooks = Arc::new(AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                let dc = download_calls.clone();
                move |_| {
                    let w = w.clone();
                    let dc = dc.clone();
                    Box::pin(async move {
                        dc.fetch_add(1, Ordering::SeqCst);
                        Ok((w, "Should Not Be Called".into()))
                    })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                let vc = vocal_calls.clone();
                move |_, _, _| {
                    let w = w.clone();
                    let vc = vc.clone();
                    Box::pin(async move {
                        vc.fetch_add(1, Ordering::SeqCst);
                        Ok((w, 0))
                    })
                }
            }),
        });

        let tag = telemetry::new_attempt_id();
        let started = start_batch_with_hooks(
            vec![BatchItemRequest {
                title: format!("Uploaded Files Song {tag}"),
                artist: "Mock Artist".into(),
                audio_mode: Some("singer_only".into()), // must be overridden to two_versions because karaoke_file is provided
                karaoke_file: Some((wav.clone(), ".wav".into())),
                singer_file: Some((wav.clone(), ".wav".into())),
                lyrics: Some("Hello world".into()),
                ..Default::default()
            }],
            1,
            hooks,
        )
        .unwrap();

        assert_eq!(started["rows"][0]["audio_mode"], json!("two_versions"));
        assert_eq!(started["rows"][0]["has_karaoke_file"], json!(true));
        assert_eq!(started["rows"][0]["has_singer_file"], json!(true));

        let batch_id = started["batch_id"].as_str().unwrap().to_string();
        let done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(done["counts"]["needs_review"], json!(1));
        assert_eq!(download_calls.load(Ordering::SeqCst), 0);
        assert_eq!(vocal_calls.load(Ordering::SeqCst), 0);

        let sid = done["rows"][0]["song_id"].as_str().unwrap().to_string();
        let song = storage::get_song(&sid).expect("saved song");
        assert_eq!(song.audio_mode(), Some("two_versions"));
        assert_eq!(song.has_audio, Some(true));
        assert_eq!(song.has_singer, Some(true));

        crate::agent_sessions::remove(&sid);
        let _ = storage::delete_song(&sid);
    }

    #[tokio::test]
    async fn retry_row_resumes_from_checkpoint_without_redoing_stage1_or_resetting_cost() {
        let _guard = TEST_ENV_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("singalong-batch-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        crate::config::init(dir);
        std::env::set_var("GOOGLE_AI_API_KEY", "test-gemini-key");
        std::env::set_var("ELEVENLABS_API_KEY", "test-el-key");
        std::env::set_var("YOUTUBE_API_KEY", "test-yt-key");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let png_b64 = make_test_png_b64();

        let gemini_calls = Arc::new(AtomicUsize::new(0));
        let scribe_calls = Arc::new(AtomicUsize::new(0));
        let resumed_contents_valid = Arc::new(AtomicBool::new(false));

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
                    let gemini_calls = gemini_calls.clone();
                    let resumed_contents_valid = resumed_contents_valid.clone();
                    move |axum::extract::Path(model_action): axum::extract::Path<String>,
                          body: String| {
                        let png_b64 = png_b64.clone();
                        let gemini_calls = gemini_calls.clone();
                        let resumed_contents_valid = resumed_contents_valid.clone();
                        async move {
                            if model_action.contains("nano-banana") {
                                return (
                                    StatusCode::OK,
                                    HeaderMap::new(),
                                    json!({
                                        "candidates": [{
                                            "finishReason": "STOP",
                                            "content": {
                                                "parts": [{"inlineData": {"mimeType": "image/png", "data": png_b64}}]
                                            }
                                        }],
                                        "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 1290}
                                    })
                                    .to_string(),
                                );
                            }
                            let n = gemini_calls.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                // Turn 1: edit lyrics with significant token spend so cost > $0.15
                                return (
                                    StatusCode::OK,
                                    HeaderMap::new(),
                                    json!({
                                        "candidates": [{
                                            "finishReason": "STOP",
                                            "content": {
                                                "role": "model",
                                                "parts": [{
                                                    "functionCall": {
                                                        "name": "edit_lyrics",
                                                        "args": {
                                                            "operations": [{
                                                                "kind": "replace",
                                                                "from_verse": 1,
                                                                "to_verse": 1,
                                                                "verses": ["Hello world"]
                                                            }],
                                                            "reason_he": "אימות מילים"
                                                        }
                                                    },
                                                    "thoughtSignature": "sig-turn-1"
                                                }]
                                            }
                                        }],
                                        "usageMetadata": {"promptTokenCount": 100000, "candidatesTokenCount": 2000}
                                    })
                                    .to_string(),
                                );
                            }
                            if n == 1 {
                                // Turn 2 (before retry): simulate quota error so the row fails mid-loop
                                let mut h = HeaderMap::new();
                                h.insert("retry-after", "300".parse().unwrap());
                                return (
                                    StatusCode::TOO_MANY_REQUESTS,
                                    h,
                                    json!({
                                        "error": {
                                            "code": 429,
                                            "status": "RESOURCE_EXHAUSTED",
                                            "message": "Resource exhausted"
                                        }
                                    })
                                    .to_string(),
                                );
                            }
                            if n == 2 {
                                // Turn 2 (after retry_row): must receive full Turn 1 history + re-attached audio
                                let parsed: Value =
                                    serde_json::from_str(&body).unwrap_or(Value::Null);
                                let contents = parsed["contents"].as_array();
                                let ok = contents.is_some_and(|turns| {
                                    turns.len() == 3
                                        && turns[0]["role"] == json!("user")
                                        && turns[1]["role"] == json!("model")
                                        && turns[2]["role"] == json!("user")
                                        && turns[2]["parts"].as_array().is_some_and(|parts| {
                                            let has_fr = parts
                                                .iter()
                                                .any(|p| p.get("functionResponse").is_some());
                                            let has_file = parts
                                                .iter()
                                                .any(|p| p.get("fileData").is_some());
                                            has_fr && has_file
                                        })
                                });
                                if ok {
                                    resumed_contents_valid.store(true, Ordering::SeqCst);
                                }
                                return (
                                    StatusCode::OK,
                                    HeaderMap::new(),
                                    json!({
                                        "candidates": [{
                                            "finishReason": "STOP",
                                            "content": {
                                                "role": "model",
                                                "parts": [{
                                                    "functionCall": {
                                                        "name": "retime",
                                                        "args": {"scope": "full"}
                                                    },
                                                    "thoughtSignature": "sig-turn-2"
                                                }]
                                            }
                                        }],
                                        "usageMetadata": {"promptTokenCount": 50000, "candidatesTokenCount": 1000}
                                    })
                                    .to_string(),
                                );
                            }
                            // Turn 3: finish cleanly
                            (
                                StatusCode::OK,
                                HeaderMap::new(),
                                json!({
                                    "candidates": [{
                                        "finishReason": "STOP",
                                        "content": {
                                            "role": "model",
                                            "parts": [{
                                                "functionCall": {
                                                    "name": "finish",
                                                    "args": {"summary_he": "הושלם לאחר המשך מנקודת העצירה"}
                                                },
                                                "thoughtSignature": "sig-turn-3"
                                            }]
                                        }
                                    }],
                                    "usageMetadata": {"promptTokenCount": 50000, "candidatesTokenCount": 1000}
                                })
                                .to_string(),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1/speech-to-text",
                post({
                    let scribe_calls = scribe_calls.clone();
                    move |_body: axum::body::Bytes| {
                        let scribe_calls = scribe_calls.clone();
                        async move {
                            scribe_calls.fetch_add(1, Ordering::SeqCst);
                            json!({
                                "language_code": "eng",
                                "audio_duration_secs": 6.0,
                                "words": [
                                    {"text": "Hello", "start": 1.0, "end": 1.5, "type": "word"},
                                    {"text": "world", "start": 1.6, "end": 2.2, "type": "word"}
                                ]
                            })
                            .to_string()
                        }
                    }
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

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        std::env::set_var("GOOGLE_GEMINI_BASE_URL", &base);
        std::env::set_var("ELEVENLABS_API_BASE_URL", &base);
        std::env::set_var("YOUTUBE_API_BASE_URL", &base);

        let wav = make_test_wav(6.3);
        let download_calls = Arc::new(AtomicUsize::new(0));
        let hooks = Arc::new(AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                let dc = download_calls.clone();
                move |_| {
                    let w = w.clone();
                    let dc = dc.clone();
                    Box::pin(async move {
                        dc.fetch_add(1, Ordering::SeqCst);
                        Ok((w, "Mock Singer Video".into()))
                    })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                move |_, _, _| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, 0)) })
                }
            }),
        });

        let tag = telemetry::new_attempt_id();
        let started = start_batch_with_hooks(
            vec![BatchItemRequest {
                title: format!("Checkpoint Song {tag}"),
                artist: "Mock Artist".into(),
                audio_mode: Some("singer_only".into()),
                singer_url: Some("https://www.youtube.com/watch?v=chk11111111".into()),
                lyrics: Some("Hello world".into()),
                ..Default::default()
            }],
            1,
            hooks,
        )
        .unwrap();

        let batch_id = started["batch_id"].as_str().unwrap().to_string();
        let first_done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(first_done["counts"]["failed"], json!(1));
        assert_eq!(first_done["rows"][0]["status"], json!("failed"));
        assert_eq!(first_done["rows"][0]["has_checkpoint"], json!(true));
        assert_eq!(first_done["rows"][0]["turn"], json!(1));
        let cost_after_fail = first_done["rows"][0]["cost_usd"].as_f64().unwrap();
        assert!(
            cost_after_fail > 0.15,
            "expected Turn 1 Gemini cost to be recorded on failure, got {}",
            cost_after_fail
        );
        assert_eq!(download_calls.load(Ordering::SeqCst), 1);
        assert_eq!(scribe_calls.load(Ordering::SeqCst), 1);

        // Click "Try again": cost must NOT reset and row must resume from checkpoint
        let retried = retry_row(&batch_id, "row-1").unwrap();
        assert_eq!(
            retried["rows"][0]["cost_usd"].as_f64().unwrap(),
            cost_after_fail
        );
        assert_eq!(retried["rows"][0]["turn"], json!(1));

        let final_done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(final_done["counts"]["needs_review"], json!(1));
        assert_eq!(final_done["rows"][0]["status"], json!("needs_review"));
        assert_eq!(final_done["rows"][0]["has_checkpoint"], json!(false));
        assert!(
            resumed_contents_valid.load(Ordering::SeqCst),
            "resumed Gemini call should carry Turn 1 history + functionResponse + re-attached audio"
        );
        assert_eq!(
            download_calls.load(Ordering::SeqCst),
            1,
            "should not re-download singer audio on resume"
        );
        assert_eq!(
            scribe_calls.load(Ordering::SeqCst),
            1,
            "should not re-run ElevenLabs Scribe on resume"
        );
        let final_cost = final_done["rows"][0]["cost_usd"].as_f64().unwrap();
        assert!(
            final_cost > cost_after_fail,
            "cumulative cost must keep increasing across retry ({} <= {})",
            final_cost,
            cost_after_fail
        );

        let sid = final_done["rows"][0]["song_id"]
            .as_str()
            .unwrap()
            .to_string();
        let session = crate::agent_sessions::get(&sid).expect("agent session stored");
        assert!(
            session.cost.total() >= cost_after_fail,
            "Studio session cost should preserve pre-retry spend"
        );

        crate::agent_sessions::remove(&sid);
        let _ = storage::delete_song(&sid);
    }

    #[tokio::test]
    async fn batch_tracks_studio_conversational_retry_lifecycle() {
        let _guard = TEST_ENV_LOCK.lock().await;
        let _base = spawn_mock_apis().await;
        let wav = make_test_wav(6.0);
        let retry_gate = Arc::new(Semaphore::new(0));
        let gate_for_hook = retry_gate.clone();
        let hooks = Arc::new(AgentHooks {
            download_audio: Arc::new({
                let w = wav.clone();
                let gate = gate_for_hook;
                move |url| {
                    let w = w.clone();
                    let gate = gate.clone();
                    Box::pin(async move {
                        if url.contains("slow-retry") {
                            let _ = gate.acquire().await;
                        }
                        if url.contains("fail-retry") {
                            return Err("הורדת השמע לניסיון החוזר נכשלה".into());
                        }
                        Ok((w, "Mock Video".into()))
                    })
                }
            }),
            remove_vocals: Arc::new({
                let w = wav.clone();
                move |_, _, _| {
                    let w = w.clone();
                    Box::pin(async move { Ok((w, 0)) })
                }
            }),
        });

        let tag = telemetry::new_attempt_id();
        let started = start_batch_with_hooks(
            vec![BatchItemRequest {
                title: format!("Retry Tracked Song {tag}"),
                artist: "Mock Artist".into(),
                audio_mode: Some("singer_only".into()),
                singer_url: Some("https://www.youtube.com/watch?v=init1234567".into()),
                lyrics: Some("Hello world".into()),
                ..Default::default()
            }],
            1,
            hooks.clone(),
        )
        .unwrap();

        let batch_id = started["batch_id"].as_str().unwrap().to_string();
        let done = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(done["counts"]["needs_review"], json!(1));
        let sid = done["rows"][0]["song_id"].as_str().unwrap().to_string();

        // Start a Studio conversational retry -> batch immediately switches back to running with row in_progress
        let job_id = song_agent::start_retry_song_with_hooks(
            song_agent::RetrySongRequest {
                song_id: sid.clone(),
                guidance: Some("נסה גרסת אולפן".into()),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: None,
                singer_url: Some("https://www.youtube.com/watch?v=slow-retry1".into()),
                pin_karaoke: None,
            },
            hooks.clone(),
        )
        .unwrap();

        let retrying = get_batch(&batch_id).unwrap();
        assert_eq!(retrying["state"], json!("running"));
        assert_eq!(retrying["counts"]["in_progress"], json!(1));
        assert_eq!(retrying["rows"][0]["status"], json!("in_progress"));
        assert_eq!(retrying["rows"][0]["job_id"], json!(job_id));

        // Duplicate retry on the same song while already running must be rejected
        let dup_err = song_agent::start_retry_song_with_hooks(
            song_agent::RetrySongRequest {
                song_id: sid.clone(),
                guidance: Some("ניסיון כפול".into()),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: None,
                singer_url: None,
                pin_karaoke: None,
            },
            hooks.clone(),
        )
        .unwrap_err();
        assert!(dup_err.contains("כבר עובד"));

        // Release the retry -> batch finishes and row returns to needs_review
        retry_gate.add_permits(1);
        let after_retry = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(after_retry["counts"]["needs_review"], json!(1));
        assert_eq!(after_retry["rows"][0]["status"], json!("needs_review"));
        assert!(after_retry["rows"][0]["error"].is_null());

        // Start a failing retry -> row surfaces error under needs_attention without losing the existing song
        let _fail_job = song_agent::start_retry_song_with_hooks(
            song_agent::RetrySongRequest {
                song_id: sid.clone(),
                guidance: Some("שבור".into()),
                karaoke_file: None,
                karaoke_url: None,
                singer_file: None,
                singer_url: Some("https://www.youtube.com/watch?v=fail-retry1".into()),
                pin_karaoke: None,
            },
            hooks,
        )
        .unwrap();
        let after_fail = wait_for_batch_state(&batch_id, &["done"]).await;
        assert_eq!(after_fail["rows"][0]["status"], json!("needs_attention"));
        assert_eq!(
            after_fail["rows"][0]["error"],
            json!("הורדת השמע לניסיון החוזר נכשלה")
        );
        // Polling again must preserve the error instead of overwriting from song.json
        let polled_again = get_batch(&batch_id).unwrap();
        assert_eq!(polled_again["rows"][0]["status"], json!("needs_attention"));
        assert_eq!(
            polled_again["rows"][0]["error"],
            json!("הורדת השמע לניסיון החוזר נכשלה")
        );

        // Approving the song clears the retry error and marks the row approved
        storage::approve_song_review(&sid).unwrap();
        mark_song_approved(&sid);
        let after_approve = get_batch(&batch_id).unwrap();
        assert_eq!(after_approve["rows"][0]["status"], json!("approved"));
        assert!(after_approve["rows"][0]["error"].is_null());

        crate::agent_sessions::remove(&sid);
        let _ = storage::delete_song(&sid);
    }
}
