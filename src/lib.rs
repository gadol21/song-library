//! Sing-Along Studio: song library, verse timing, PowerPoint decks and karaoke videos.

pub mod agent_diagnostics;
pub mod agent_sessions;
pub mod artist_search;
pub mod audio;
pub mod auto_timing;
pub mod background;
pub mod batch_prep;
pub mod bpm;
pub mod chrome_login;
pub mod colab;
pub mod colab_auth;
pub mod config;
pub mod csv_import;
#[cfg(windows)]
pub mod desktop;
pub mod gemini;
pub mod gemini_background;
pub mod gemini_lyrics;
pub mod gemini_lyrics_audit;
pub mod h264;
pub mod html_text;
pub mod jobs;
pub mod karaoke_search;
pub mod live_events;
pub mod log;
pub mod mcp;
pub mod mcp_prep;
pub mod mp4;
pub mod notes;
pub mod pitch;
pub mod pptx;
pub mod py;
mod py_tables;
pub mod sample;
pub mod scribe;
pub mod scroll;
pub mod server;
pub mod slides;
pub mod song;
pub mod song_agent;
pub mod storage;
pub mod sync;
pub mod telemetry;
pub mod text_fit;
pub mod theme;
pub mod ui_settings;
pub mod update;
pub mod upscale;
pub mod video;
pub mod vocal_queue;
pub mod vocals;
pub mod word_timing;
pub mod youtube;

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
