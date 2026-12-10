//! Export helpers: native Save As file dialog (`rfd`), Explorer reveal on Windows, and file pickers.

use std::path::{Path, PathBuf};

/// Opens a native Save As dialog for a finished export (`.pptx` or `.mp4`), copies it to the chosen
/// location, and reveals it in Explorer on Windows. Returns `Ok(None)` if the user cancelled.
pub fn save_export_with_dialog(source: &Path) -> Result<Option<PathBuf>, String> {
    let filename = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".into());
    let mut dialog = rfd::FileDialog::new().set_file_name(&filename);
    if let Some(ext) = source.extension() {
        let ext_s = ext.to_string_lossy().to_string();
        dialog = dialog.add_filter(ext_s.to_uppercase(), &[ext_s]);
    }
    let Some(target) = dialog.save_file() else {
        return Ok(None);
    };
    std::fs::copy(source, &target).map_err(|e| format!("לא ניתן לשמור את הקובץ: {}", e))?;
    reveal_in_file_manager(&target);
    Ok(Some(target))
}

pub fn pick_audio_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter(
            "Audio",
            &["mp3", "wav", "m4a", "aac", "ogg", "flac", "mp4", "wma"],
        )
        .pick_file()
}

pub fn pick_video_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("MP4 Video", &["mp4", "m4v", "mov"])
        .pick_file()
}

pub fn pick_csv_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("CSV", &["csv", "txt"])
        .pick_file()
}

#[cfg(windows)]
pub fn reveal_in_file_manager(path: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}

#[cfg(not(windows))]
pub fn reveal_in_file_manager(_path: &Path) {}
