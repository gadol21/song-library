//! Sing-Along Studio: song library, verse timing, PowerPoint decks and karaoke videos.

pub mod audio;
pub mod auto_timing;
pub mod background;
pub mod bpm;
pub mod chrome_login;
pub mod config;
pub mod csv_import;
pub mod gemini;
pub mod gemini_background;
pub mod gemini_lyrics;
pub mod h264;
pub mod html_text;
pub mod jobs;
pub mod karaoke_search;
pub mod log;
pub mod mp4;
pub mod notes;
pub mod pptx;
pub mod py;
mod py_tables;
#[cfg(feature = "reactor-ui")]
pub mod reactor_ui;
pub mod sample;
pub mod scribe;
pub mod server;
pub mod song;
pub mod storage;
pub mod sync;
pub mod text_fit;
pub mod theme;
pub mod ui_settings;
pub mod update;
pub mod video;
pub mod vocals;
pub mod word_timing;
pub mod youtube;
