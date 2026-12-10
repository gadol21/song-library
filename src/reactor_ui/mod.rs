//! Native Windows desktop UI for Sing-Along Studio powered by Microsoft's
//! `windows-reactor` (declarative WinUI 3 for Rust) and Windows Media Foundation
//! (`IMFMediaEngine`), styled to match Sing-Along Studio's CSS design system
//! (`original`, `dark`, and `light`).

pub mod audio_player;
pub mod exports;
pub mod icons;
pub mod importers;
pub mod media_bmp;
pub mod palette;
pub mod state;
pub mod verses;
pub mod video_player;
pub mod win_media;

#[cfg(windows)]
pub mod view;

#[cfg(test)]
mod tests;

/// Starts the native `windows-reactor` WinUI 3 desktop application on Windows.
#[cfg(windows)]
pub fn run() {
    use windows_reactor::{App, WindowPolicy, WindowTheme};

    let home = crate::config::default_home(true);
    let _after_update = crate::update::finish_previous_update();
    crate::config::init(home);
    crate::config::clear_exports();
    crate::bpm::enqueue_missing();

    // Non-blocking startup update check on a dedicated lightweight thread
    std::thread::spawn(|| {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(crate::update::check_at_startup());
        }
    });

    let initial_theme = if crate::ui_settings::theme() == "light" {
        WindowTheme::Light
    } else {
        WindowTheme::Dark
    };

    let policy = WindowPolicy::new()
        .title("Sing-Along Studio")
        .theme(initial_theme)
        .client_size(1340.0, 860.0)
        .minimum_client_size(980.0, 680.0);

    if let Err(err) = App::run_component_with_policy::<view::SingAlongApp>((), policy) {
        crate::log::error(&format!("windows-reactor UI exited with error: {err}"));
    }
}
