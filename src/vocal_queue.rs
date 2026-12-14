//! Strictly sequential (`MAX_CONCURRENT_VOCAL_JOBS = 1`) queue for `htdemucs` vocal removal.
//!
//! `htdemucs` already saturates CPU cores via ONNX Runtime `intra_threads` and holds ~6 GB RAM per loaded model.
//! Running two songs concurrently would thrash CPU caches and spike RAM to ~12 GB (which aborts the release binary
//! under `panic = "abort"`). Serializing through one queue keeps memory flat, gives faster first-song latency,
//! and keeps the loaded ONNX `Session` warm across back-to-back songs (saving the ~15 s model load per song),
//! dropping it automatically after `IDLE_DROP_DURATION` so RAM is reclaimed when the queue is idle.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use crate::audio::Pcm;
use crate::vocals::{self, Ready, VocalSession};

/// Maximum number of concurrent `htdemucs` inference jobs allowed process-wide.
pub const MAX_CONCURRENT_VOCAL_JOBS: usize = 1;

/// How long an idle loaded ONNX session stays warm before being dropped to reclaim ~6 GB RAM.
const IDLE_DROP_DURATION: Duration = Duration::from_secs(60);

/// Result of running vocal removal through the shared queue.
pub struct QueuedVocalResult<T> {
    pub output: T,
    /// Milliseconds spent waiting for an earlier vocal-removal job to finish.
    pub queue_wait_ms: u64,
    /// True if an already-loaded warm session was reused (avoiding the ~15 s ONNX load).
    pub reused_session: bool,
}

struct CachedSession<S> {
    session: Option<S>,
    generation: u64,
}

/// Generic strictly-sequential queue with warm session reuse and automatic idle eviction.
pub struct VocalQueue<S: Send + 'static> {
    permit: Arc<Semaphore>,
    cache: Arc<Mutex<CachedSession<S>>>,
    idle_drop: Duration,
}

impl<S: Send + 'static> VocalQueue<S> {
    pub fn new(idle_drop: Duration) -> Self {
        Self {
            permit: Arc::new(Semaphore::new(MAX_CONCURRENT_VOCAL_JOBS)),
            cache: Arc::new(Mutex::new(CachedSession {
                session: None,
                generation: 0,
            })),
            idle_drop,
        }
    }

    /// True if a warm session is currently held in memory.
    pub fn has_warm_session(&self) -> bool {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session
            .is_some()
    }

    /// True when a job is currently executing (so a new caller will queue behind it).
    pub fn is_busy(&self) -> bool {
        self.permit.available_permits() == 0
    }

    /// Run one job sequentially on a blocking thread, reusing a cached session when `is_compatible` returns true.
    pub async fn run<T, Load, Compat, Run, OnStatus>(
        &self,
        on_queued: OnStatus,
        is_compatible: Compat,
        load: Load,
        run_job: Run,
    ) -> Result<QueuedVocalResult<T>, String>
    where
        T: Send + 'static,
        Load: FnOnce() -> Result<S, String> + Send + 'static,
        Compat: FnOnce(&S) -> bool + Send + 'static,
        Run: FnOnce(&mut S) -> Result<T, String> + Send + 'static,
        OnStatus: FnOnce(bool),
    {
        let wait_start = Instant::now();
        let queued = self.is_busy();
        on_queued(queued);
        let _permit = self
            .permit
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "תור הסרת השירה נסגר".to_string())?;
        let queue_wait_ms = wait_start.elapsed().as_millis() as u64;

        let cache = self.cache.clone();
        let (output, reused_session, generation) = tokio::task::spawn_blocking(move || {
            let existing = {
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.generation = guard.generation.wrapping_add(1);
                guard.session.take()
            };
            let (mut session, reused) = match existing {
                Some(s) if is_compatible(&s) => (s, true),
                _ => (load()?, false),
            };
            let result = run_job(&mut session);
            // Put the session back even if inference returned an error (the model itself is still valid)
            let gen = {
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.generation = guard.generation.wrapping_add(1);
                guard.session = Some(session);
                guard.generation
            };
            result.map(|out| (out, reused, gen))
        })
        .await
        .map_err(|e| format!("הסרת השירה נכשלה: {}", e))??;

        // Schedule idle eviction once no newer job touches the cache for `self.idle_drop`.
        let cache_for_reaper = self.cache.clone();
        let idle = self.idle_drop;
        tokio::spawn(async move {
            tokio::time::sleep(idle).await;
            let mut guard = cache_for_reaper.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation == generation && guard.session.is_some() {
                guard.session = None;
                crate::log::info("vocal_queue: dropped idle htdemucs session to free memory");
            }
        });

        Ok(QueuedVocalResult {
            output,
            queue_wait_ms,
            reused_session,
        })
    }
}

static GLOBAL_QUEUE: OnceLock<VocalQueue<VocalSession>> = OnceLock::new();

fn global_queue() -> &'static VocalQueue<VocalSession> {
    GLOBAL_QUEUE.get_or_init(|| VocalQueue::new(IDLE_DROP_DURATION))
}

/// True when `htdemucs` vocal removal is currently running in the process-wide queue.
pub fn is_queue_busy() -> bool {
    global_queue().is_busy()
}

/// Remove vocals from `recording` through the process-wide strictly-sequential queue, reusing a warm `htdemucs`
/// session across consecutive songs.
pub async fn remove_vocals_queued<F, Q>(
    ready: Ready,
    recording: Pcm,
    on_queued: Q,
    mut on_progress: F,
) -> Result<QueuedVocalResult<Pcm>, String>
where
    F: FnMut(usize, usize) + Send + 'static,
    Q: FnOnce(bool),
{
    let model_path: PathBuf = ready.model.clone();
    global_queue()
        .run(
            on_queued,
            move |sess| sess.model_path() == model_path.as_path(),
            move || vocals::load_session(&ready),
            move |sess| vocals::remove_vocals_with_session(sess, &recording, &mut on_progress),
        )
        .await
}

/// Output of the shared end-to-end vocal removal job pipeline.
pub struct VocalRemovalOutcome {
    pub mp3: Vec<u8>,
    pub duration_sec: Option<f64>,
    pub queue_wait_ms: u64,
}

async fn run_vocal_removal_steps(
    input: PathBuf,
    job_id: &str,
) -> Result<VocalRemovalOutcome, (&'static str, String, Option<f64>)> {
    let report = |text: &str, progress: Option<f64>| {
        if !job_id.is_empty() {
            crate::jobs::update(job_id, text, progress);
        }
    };
    report("מכין את הרכיבים (בפעם הראשונה: הורדה של כ-330MB)", None);
    let ready = vocals::ensure_ready(&report)
        .await
        .map_err(|e| ("ensure_ready", e, None))?;
    report("טוען את ההקלטה", None);
    let recording = tokio::task::spawn_blocking(move || crate::audio::decode(&input))
        .await
        .map_err(|e| ("decode", e.to_string(), None))?
        .map_err(|e| ("decode", format!("לא ניתן לקרוא את ההקלטה: {}", e), None))?;
    let duration_sec = (recording.rate > 0 && recording.channels > 0).then(|| {
        recording.samples.len() as f64 / (recording.rate as f64 * recording.channels as f64)
    });
    report("טוען את המודל (כחצי דקה)", None);
    let id_q = job_id.to_string();
    let id_p = job_id.to_string();
    let queued_res = remove_vocals_queued(
        ready,
        recording,
        move |queued| {
            if queued && !id_q.is_empty() {
                crate::jobs::update(&id_q, "ממתין בתור להסרת שירה...", None);
            }
        },
        move |done, total| {
            if !id_p.is_empty() {
                crate::jobs::update(
                    &id_p,
                    &format!("מסיר את השירה ({} מתוך {})", done, total),
                    Some(done as f64 / total.max(1) as f64),
                );
            }
        },
    )
    .await
    .map_err(|e| ("inference", e, duration_sec))?;
    let instrumental = queued_res.output;
    let queue_wait_ms = queued_res.queue_wait_ms;
    report("שומר את גרסת הקריוקי", None);
    let mp3 = tokio::task::spawn_blocking(move || crate::audio::encode_mp3(&instrumental, 192))
        .await
        .map_err(|e| ("encode_mp3", e.to_string(), duration_sec))?
        .map_err(|e| ("encode_mp3", e, duration_sec))?;
    Ok(VocalRemovalOutcome {
        mp3,
        duration_sec,
        queue_wait_ms,
    })
}

/// Shared end-to-end vocal-removal pipeline used by both `/api/remove-vocals` and the AI song preparation agent:
/// ensures `htdemucs` is ready, decodes `input`, runs through the sequential queue with progress updates to `job_id`
/// (when non-empty), encodes 192 kbps MP3, and emits `telemetry::record_vocal_removal`.
pub async fn run_vocal_removal_job(
    input: PathBuf,
    job_id: &str,
) -> Result<VocalRemovalOutcome, String> {
    let cold_start = !vocals::is_ready_on_disk();
    let started = Instant::now();
    match run_vocal_removal_steps(input, job_id).await {
        Ok(outcome) => {
            crate::telemetry::record_vocal_removal(&crate::telemetry::VocalRemovalReport {
                cold_start,
                duration_sec: outcome.duration_sec,
                output_bytes: Some(outcome.mp3.len() as u64),
                latency_ms: started.elapsed().as_millis() as u64,
                ..Default::default()
            });
            Ok(outcome)
        }
        Err((stage, err, duration_sec)) => {
            crate::log::warn(&format!("removing vocals failed: {}", err));
            crate::telemetry::record_vocal_removal(&crate::telemetry::VocalRemovalReport {
                cold_start,
                duration_sec,
                latency_ms: started.elapsed().as_millis() as u64,
                error_stage: Some(stage.into()),
                error_message: Some(err.clone()),
                ..Default::default()
            });
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn serializes_concurrent_jobs_reuses_session_and_evicts_after_idle() {
        let queue: Arc<VocalQueue<usize>> = Arc::new(VocalQueue::new(Duration::from_millis(80)));
        let loads = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for i in 0..3usize {
            let q = queue.clone();
            let loads = loads.clone();
            let active = active.clone();
            let max_active = max_active.clone();
            handles.push(tokio::spawn(async move {
                q.run(
                    |_| {},
                    |_| true,
                    move || {
                        let id = loads.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(id)
                    },
                    move |sess| {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(25));
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok((*sess, i))
                    },
                )
                .await
                .unwrap()
            }));
        }

        let mut reused_count = 0usize;
        for h in handles {
            let res = h.await.unwrap();
            assert_eq!(res.output.0, 1); // same session instance id across all 3 jobs
            if res.reused_session {
                reused_count += 1;
            }
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert_eq!(reused_count, 2);
        assert!(queue.has_warm_session());

        // Wait past idle drop duration -> warm session should be reclaimed
        tokio::time::sleep(Duration::from_millis(130)).await;
        assert!(!queue.has_warm_session());
    }
}
