//! Sing-Along Studio: runs the server and, by default, shows it in a desktop window.
//!
//!   SingAlongStudio            desktop app (window), data under %APPDATA%\Sing-Along Studio
//!   SingAlongStudio --server   web server only, like run.bat / run.sh (--host 0.0.0.0 --port 8000)

// The desktop app is a window, not a console program; --server re-attaches to the terminal that started it
#![cfg_attr(windows, windows_subsystem = "windows")]

use singalong::{config, server};

/// A windowed exe starts with no console: attach to the parent terminal and point stdout/stderr at it
/// (unless they were redirected), so --server prints where run.bat or a shell expects it.
#[cfg(windows)]
fn attach_parent_console() {
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
        fn GetStdHandle(std_handle: u32) -> isize;
        fn SetStdHandle(std_handle: u32, handle: isize) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        for std_handle in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let current = GetStdHandle(std_handle);
            if current == 0 || current == -1 {
                if let Ok(console) = OpenOptions::new().write(true).open("CONOUT$") {
                    SetStdHandle(std_handle, console.as_raw_handle() as isize);
                    std::mem::forget(console);
                }
            }
        }
    }
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn run_server(host: String, port: u16) {
    let rt = tokio::runtime::Runtime::new().expect("async runtime");
    rt.block_on(async {
        let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Cannot listen on {}:{}: {}", host, port, e);
                std::process::exit(1);
            }
        };
        // After the bind: a second copy started by mistake (port taken) must not delete the running one's exports
        server::startup();
        singalong::mcp::spawn_server().await;
        println!("==================================================");
        println!("  Sing-Along Studio | אולפן שירה בציבור וקריוקי");
        println!("  Starting server at http://localhost:{}", port);
        if let Some(mcp_port) = config::mcp_port() {
            println!("  Local MCP endpoint at http://127.0.0.1:{}/mcp", mcp_port);
        }
        println!("==================================================");
        tokio::select! {
            _ = server::serve(listener, None) => {}
            _ = tokio::signal::ctrl_c() => {
                println!("\nShutting down...");
            }
        }
        singalong::colab::stop_now().await;
    });
}

fn main() {
    // Release builds abort on a panic (in any thread) and the desktop app has no console, so without this the app would
    // just vanish: leave the reason in the log (<home>/logs/app.log in the desktop app, stderr otherwise).
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let place = if location.is_empty() {
            String::new()
        } else {
            format!(" at {}", location)
        };
        singalong::log::error(&format!("The app crashed: {}{}", message, place));
        singalong::telemetry::record_app_crash(&location, &message);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--server") {
        #[cfg(windows)]
        attach_parent_console();
        config::init(config::default_home(false));
        singalong::telemetry::set_run_mode("server");
        let host = arg_value(&args, "--host").unwrap_or_else(|| "0.0.0.0".into());
        let port = arg_value(&args, "--port")
            .and_then(|p| p.parse().ok())
            .unwrap_or(8000);
        run_server(host, port);
        return;
    }
    #[cfg(windows)]
    {
        singalong::telemetry::set_run_mode("desktop");
        singalong::desktop::run();
    }
    #[cfg(not(windows))]
    {
        singalong::log::info("No desktop window on this platform; starting the web server.");
        config::init(config::default_home(false));
        singalong::telemetry::set_run_mode("server");
        run_server("0.0.0.0".into(), 8000);
    }
}
