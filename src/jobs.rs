//! Long tasks (removing a singer's voice takes minutes, the first time it also downloads ~330 MB) run in the background
//! while the page asks how far along they are. A job can also report details (counts, for a batch) and be cancelled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Finished jobs are kept this long for the page to fetch the result
const KEEP: Duration = Duration::from_secs(2 * 60 * 60);

enum State {
    Running,
    /// The result and its content type
    Done(Vec<u8>, &'static str),
    Failed(String),
}

struct Job {
    state: State,
    stage: String,
    progress: Option<f64>,
    /// Anything else the page shows while the job runs (a batch's counts)
    detail: Value,
    cancel: bool,
    started: Instant,
    finished: Option<Instant>,
}

static JOBS: Mutex<Option<HashMap<String, Job>>> = Mutex::new(None);
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn with_jobs<R>(f: impl FnOnce(&mut HashMap<String, Job>) -> R) -> R {
    let mut guard = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

fn prune_expired(jobs: &mut HashMap<String, Job>) {
    // A running job stays however long it takes; a finished one is kept for a while
    jobs.retain(|_, j| j.finished.is_none_or(|f| f.elapsed() < KEEP));
}

/// Start a job; returns its id.
pub fn create(stage: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let id = format!("{:x}{:x}", nanos, COUNTER.fetch_add(1, Ordering::Relaxed));
    with_jobs(|jobs| {
        prune_expired(jobs);
        jobs.insert(
            id.clone(),
            Job {
                state: State::Running,
                stage: stage.to_string(),
                progress: None,
                detail: Value::Null,
                cancel: false,
                started: Instant::now(),
                finished: None,
            },
        );
    });
    id
}

pub fn update(id: &str, stage: &str, progress: Option<f64>) {
    with_jobs(|jobs| {
        if let Some(job) = jobs.get_mut(id) {
            job.stage = stage.to_string();
            job.progress = progress;
        }
    });
}

/// Set the job's details (shown with its status)
pub fn set_detail(id: &str, detail: Value) {
    with_jobs(|jobs| {
        if let Some(job) = jobs.get_mut(id) {
            job.detail = detail;
        }
    });
}

/// Ask a running job to stop; false when there is no such running job. The job looks at `cancel_requested` between its steps.
pub fn request_cancel(id: &str) -> bool {
    with_jobs(|jobs| match jobs.get_mut(id) {
        Some(job) if matches!(job.state, State::Running) => {
            job.cancel = true;
            true
        }
        _ => false,
    })
}

pub fn cancel_requested(id: &str) -> bool {
    with_jobs(|jobs| jobs.get(id).is_some_and(|j| j.cancel))
}

/// Finish with an MP3 as the result
pub fn finish(id: &str, result: Vec<u8>) {
    finish_with_type(id, result, "audio/mpeg");
}

pub fn finish_with_type(id: &str, result: Vec<u8>, content_type: &'static str) {
    with_jobs(|jobs| {
        if let Some(job) = jobs.get_mut(id) {
            job.state = State::Done(result, content_type);
            job.progress = Some(1.0);
            job.finished = Some(Instant::now());
        }
    });
}

pub fn fail(id: &str, message: &str) {
    with_jobs(|jobs| {
        if let Some(job) = jobs.get_mut(id) {
            job.state = State::Failed(message.to_string());
            job.finished = Some(Instant::now());
        }
    });
}

/// {state: running|done|failed, stage, progress (0-1 or null), detail, cancelling, elapsed_seconds, error}
pub fn status(id: &str) -> Option<Value> {
    with_jobs(|jobs| {
        prune_expired(jobs);
        jobs.get(id).map(|job| {
            let (state, error) = match &job.state {
                State::Running => ("running", Value::Null),
                State::Done(..) => ("done", Value::Null),
                State::Failed(e) => ("failed", json!(e)),
            };
            json!({"state": state, "stage": job.stage, "progress": job.progress, "detail": job.detail, "cancelling": job.cancel, "elapsed_seconds": job.started.elapsed().as_secs(), "error": error})
        })
    })
}

/// The finished job's result (it stays available until the job expires).
pub fn result(id: &str) -> Option<Vec<u8>> {
    result_with_type(id).map(|(bytes, _)| bytes)
}

/// The finished job's result and its content type
pub fn result_with_type(id: &str) -> Option<(Vec<u8>, &'static str)> {
    with_jobs(|jobs| {
        prune_expired(jobs);
        match jobs.get(id).map(|j| &j.state) {
            Some(State::Done(bytes, content_type)) => Some((bytes.clone(), *content_type)),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_runs_and_finishes() {
        let id = create("starting");
        assert_eq!(status(&id).unwrap()["state"], "running");
        update(&id, "working", Some(0.5));
        assert_eq!(status(&id).unwrap()["progress"], 0.5);
        assert!(result(&id).is_none());
        finish(&id, vec![1, 2, 3]);
        assert_eq!(status(&id).unwrap()["state"], "done");
        assert_eq!(result(&id), Some(vec![1, 2, 3]));
        let bad = create("x");
        fail(&bad, "boom");
        assert_eq!(status(&bad).unwrap()["error"], "boom");
        assert!(status("nope").is_none());
        let long = create("x");
        set_detail(&long, json!({"done": 2}));
        assert_eq!(status(&long).unwrap()["detail"]["done"], 2);
        assert!(!cancel_requested(&long));
        assert!(request_cancel(&long));
        assert!(cancel_requested(&long));
        finish(&long, vec![]);
        assert!(!request_cancel(&long));
    }
}
