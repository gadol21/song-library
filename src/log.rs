//! Minimal logging: lines go to stderr, or to <home>/logs/app.log when the desktop app has no console.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

static FILE: Mutex<Option<File>> = Mutex::new(None);

/// Send log lines to a file instead of stderr.
pub fn to_file(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
        *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }
}

fn write(level: &str, msg: &str) {
    let line = format!("{}:     {}\n", level, msg);
    // Called from the global panic hook too: recover from poison, and fall back to stderr if re-entered
    match FILE.try_lock() {
        Ok(mut guard) => match guard.as_mut() {
            Some(f) => {
                let _ = f.write_all(line.as_bytes());
            }
            None => {
                let _ = std::io::stderr().write_all(line.as_bytes());
            }
        },
        Err(std::sync::TryLockError::Poisoned(e)) => match e.into_inner().as_mut() {
            Some(f) => {
                let _ = f.write_all(line.as_bytes());
            }
            None => {
                let _ = std::io::stderr().write_all(line.as_bytes());
            }
        },
        Err(std::sync::TryLockError::WouldBlock) => {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
}

pub fn info(msg: &str) {
    write("INFO", msg);
}

pub fn warn(msg: &str) {
    write("WARNING", msg);
}

pub fn error(msg: &str) {
    write("ERROR", msg);
}
