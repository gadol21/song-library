//! The desktop app: the server runs on a free local port and the page is shown in a native window (Edge WebView2).
//!
//! WebView2 does not download files, so exports go through a native Save As dialog instead. The page calls
//! window.pywebview.api.save_export(folder, filename) when it exists (kept from the Python app so the page needs no
//! changes); here it is a small script that asks a desktop-only server route, which shows the dialog and copies the file.

use std::path::Path;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

use crate::config::{self, paths, APP_NAME};
use crate::{log, server, update};

const SHIM: &str = r#"
window.pywebview = { api: {
  save_export: async (folder, filename) => {
    const res = await fetch("/__desktop/save_export", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ folder, filename })
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.detail || "save failed");
    return data.path;
  }
} };
// The window has no title bar of its own: the page draws the buttons and sends these commands (see run)
window.desktopWindow = { send: cmd => window.ipc.postMessage(cmd) };
"#;

/// Window commands sent by the page (`window.desktopWindow.send`), handled on the event loop's thread.
fn window_command(window: &tao::window::Window, command: &str) -> bool {
    use tao::window::ResizeDirection as Dir;
    match command {
        "drag" => {
            let _ = window.drag_window();
        }
        "minimize" => window.set_minimized(true),
        "maximize" => window.set_maximized(!window.is_maximized()),
        "close" => return true,
        _ => {
            let direction = match command.strip_prefix("resize:") {
                Some("n") => Dir::North,
                Some("s") => Dir::South,
                Some("e") => Dir::East,
                Some("w") => Dir::West,
                Some("ne") => Dir::NorthEast,
                Some("nw") => Dir::NorthWest,
                Some("se") => Dir::SouthEast,
                Some("sw") => Dir::SouthWest,
                _ => return false,
            };
            let _ = window.drag_resize_window(direction);
        }
    }
    false
}

/// Open an Explorer window with the saved file selected. Failure is not worth reporting: the file is already saved.
fn reveal_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
}

/// Open a web link in the user's default browser (target="_blank" links would otherwise do nothing in the window).
fn open_in_browser(url: &str) {
    use std::os::windows::process::CommandExt;
    // Only web links, and no shell: the URL is a single argument to the protocol handler
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    let _ = std::process::Command::new("rundll32.exe")
        .raw_arg(format!(
            "url.dll,FileProtocolHandler \"{}\"",
            url.replace('"', "%22")
        ))
        .spawn();
}

/// Copy a finished export to a place the user picks. Returns the saved path, or None if cancelled.
fn save_export(folder: &str, filename: &str) -> Result<Option<String>, String> {
    let dir = match folder {
        "presentations" => &paths().presentations,
        "videos" => &paths().videos,
        _ => return Err("Invalid export".into()),
    };
    if Path::new(filename)
        .file_name()
        .map(|n| n.to_string_lossy() != filename)
        .unwrap_or(true)
    {
        return Err("Invalid export".into());
    }
    let source = dir.join(filename);
    if !source.is_file() {
        return Err(format!("{}: not found", filename));
    }
    let mut dialog = rfd::FileDialog::new().set_file_name(filename);
    if let Some(ext) = Path::new(filename).extension() {
        dialog = dialog.add_filter(
            ext.to_string_lossy().to_uppercase(),
            &[ext.to_string_lossy().to_string()],
        );
    }
    let Some(target) = dialog.save_file() else {
        return Ok(None);
    };
    std::fs::copy(&source, &target).map_err(|e| e.to_string())?;
    reveal_in_explorer(&target);
    Ok(Some(target.to_string_lossy().into_owned()))
}

// The page's eyedropper: WebView2 has neither a working EyeDropper nor one in the color popup, so the page asks
// (about every 40 ms while picking) for the color under the mouse anywhere on the screen, and whether the left
// button or Escape is down.
mod screen {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetDC(window: isize) -> isize;
        fn ReleaseDC(window: isize, dc: isize) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn GetPixel(dc: isize, x: i32, y: i32) -> u32;
    }

    const VK_LBUTTON: i32 = 0x01;
    const VK_ESCAPE: i32 = 0x1B;
    const CLR_INVALID: u32 = 0xFFFF_FFFF;

    fn is_down(key: i32) -> bool {
        // SAFETY: plain query with no pointers
        unsafe { GetAsyncKeyState(key) < 0 }
    }

    /// (`#rrggbb` under the mouse, left button down, Escape down)
    pub fn sample() -> (Option<String>, bool, bool) {
        let mut point = Point { x: 0, y: 0 };
        // SAFETY: `point` is a valid out pointer; the screen DC is released before returning
        let color = unsafe {
            if GetCursorPos(&mut point) == 0 {
                None
            } else {
                let dc = GetDC(0);
                let c = GetPixel(dc, point.x, point.y);
                ReleaseDC(0, dc);
                // COLORREF is 0x00BBGGRR
                (c != CLR_INVALID).then(|| {
                    format!(
                        "#{:02x}{:02x}{:02x}",
                        c & 0xFF,
                        (c >> 8) & 0xFF,
                        (c >> 16) & 0xFF
                    )
                })
            }
        };
        (color, is_down(VK_LBUTTON), is_down(VK_ESCAPE))
    }
}

async fn pixel_route() -> Json<Value> {
    let (color, down, escape) = screen::sample();
    Json(json!({"color": color, "down": down, "escape": escape}))
}

async fn save_export_route(
    Json(body): Json<Value>,
) -> Result<Json<Value>, (axum::http::StatusCode, Json<Value>)> {
    let folder = body
        .get("folder")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let filename = body
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // The dialog blocks, so keep it off the async threads
    let result = tokio::task::spawn_blocking(move || save_export(&folder, &filename))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    match result {
        Ok(path) => Ok(Json(json!({"path": path}))),
        Err(e) => Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"detail": e})),
        )),
    }
}

/// The window and taskbar icon, decoded from the embedded PNG.
fn window_icon() -> Option<tao::window::Icon> {
    let decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!("../assets/icon.png")));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    tao::window::Icon::from_rgba(buf, info.width, info.height).ok()
}

/// First run: give the user a .env to edit (Gemini key, data/exports folders).
fn prepare_home(home: &Path) {
    let _ = std::fs::create_dir_all(home);
    let env_file = home.join(".env");
    if !env_file.exists() {
        let _ = std::fs::write(&env_file, include_str!("../.env.example"));
    }
    // A windowed exe has no console: log to a file
    log::to_file(&home.join("logs").join("app.log"));
}

pub fn run() {
    let home = config::default_home(true);
    // Sets up the log file first, so the update's lines below reach app.log
    prepare_home(&home);
    // After a self-update: let the old process end and clear its leftovers before anything else starts
    let after_update = update::finish_previous_update();
    config::init(home.clone());

    // Serve on a free local port, in a thread of its own
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free local port");
    let port = listener.local_addr().expect("local address").port();
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("async runtime");
        rt.block_on(async move {
            server::startup();
            // Localhost Streamable HTTP MCP server on a constant port (default 127.0.0.1:8765/mcp)
            crate::mcp::spawn_server().await;
            // In the background: is a newer exe published? (the page asks for the answer)
            tokio::spawn(update::check_at_startup());
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            let extra = Router::new()
                .route("/__desktop/save_export", post(save_export_route))
                .route("/__desktop/pixel", get(pixel_route))
                .merge(update::routes());
            let _ = server::serve(listener, Some(extra)).await;
        });
    });
    // Wait until it answers
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    // No Windows title bar: the page's own header is the title bar (drag area and minimize/maximize/close buttons)
    let window = WindowBuilder::new()
        .with_decorations(false)
        .with_title(format!("{} | אולפן שירה בציבור וקריוקי", APP_NAME))
        .with_window_icon(window_icon())
        .with_inner_size(LogicalSize::new(1400.0, 900.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        .build(&event_loop)
        .expect("window");
    // WebView2's own files stay with the app's data, so nothing is left elsewhere
    let mut context = WebContext::new(Some(home.join("webview")));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(format!("http://127.0.0.1:{}/", port))
        .with_initialization_script(SHIM)
        // The page's colors are drawn as they are (sRGB, as in the exports) instead of being converted to the
        // monitor's profile, so the eyedropper reads the same color the page set. The first argument is wry's default.
        .with_additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --force-color-profile=srgb",
        )
        .with_ipc_handler(move |request| {
            let _ = proxy.send_event(request.into_body());
        })
        .with_new_window_req_handler(|url, _| {
            open_in_browser(&url);
            wry::NewWindowResponse::Deny
        })
        .build(&window)
        .expect("WebView2 (the Edge WebView2 Runtime is needed; it ships with Windows 11)");
    log::info(&format!(
        "[update {}] The window is created",
        chrono::Local::now().format("%H:%M:%S%.3f")
    ));

    // After an update the old window is gone and the new one would otherwise open behind other windows
    if after_update {
        window.set_focus();
        webview.focus().ok();
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                crate::colab::shutdown_blocking();
                *control_flow = ControlFlow::Exit;
            }
            // The maximize button shows "restore" while maximized
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                let _ = webview.evaluate_script(&format!(
                    "window.setWindowMaximized && window.setWindowMaximized({})",
                    window.is_maximized()
                ));
            }
            Event::UserEvent(command) => {
                let close = window_command(&window, &command);
                if close {
                    crate::colab::shutdown_blocking();
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}
