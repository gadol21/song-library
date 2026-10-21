//! Sing-Along Studio: song library, verse timing, PowerPoint decks and karaoke videos.

// Style lints that would mean rewriting code on purpose kept close to the old Python version (index loops in
// the DSP and alignment code, long tuple types, hand-written parsers)
#![allow(
    unknown_lints,
    clippy::chunks_exact_to_as_chunks,
    clippy::needless_range_loop,
    clippy::type_complexity,
    clippy::while_let_loop,
    clippy::manual_strip,
    clippy::redundant_guards,
    clippy::doc_lazy_continuation,
    clippy::unnecessary_sort_by
)]

pub mod audio;
pub mod auto_timing;
pub mod background;
pub mod bpm;
pub mod chrome_login;
pub mod config;
pub mod csv_import;
#[cfg(windows)]
pub mod desktop;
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
pub mod sample;
pub mod scribe;
pub mod server;
pub mod storage;
pub mod sync;
pub mod text_fit;
pub mod theme;
pub mod update;
pub mod video;
pub mod vocals;
pub mod word_timing;
pub mod youtube;
