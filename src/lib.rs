//! Sing-Along Studio: song library, verse timing, PowerPoint decks and karaoke videos.

pub mod audio;
pub mod background;
pub mod config;
#[cfg(windows)]
pub mod desktop;
pub mod gemini;
pub mod gemini_background;
pub mod gemini_lines;
pub mod gemini_lyrics;
pub mod gemini_timing;
pub mod html_text;
pub mod karaoke_search;
pub mod log;
pub mod mp4;
pub mod notes;
pub mod pptx;
pub mod sample;
pub mod server;
pub mod py;
mod py_tables;
pub mod storage;
pub mod sync;
pub mod text_fit;
pub mod theme;
pub mod video;
pub mod youtube;
