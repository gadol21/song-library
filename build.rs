//! Compiles the web UI (TypeScript in app/ts) into OUT_DIR/js, where the server embeds it from, and gives
//! SingAlongStudio.exe its icon (shown in Explorer and the taskbar) and version info.
//!
//! Node.js is needed to build: the TypeScript compiler comes from npm (`npm ci` runs here when node_modules is missing or
//! older than package-lock.json).

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    emit_build_info();
    build_web_ui();

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Sing-Along Studio");
        res.set("FileDescription", "Sing-Along Studio");
        if let Err(e) = res.compile() {
            // A missing resource compiler only costs the icon, not the build
            println!("cargo:warning=could not embed the icon: {}", e);
        }
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
}

fn emit_build_info() {
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=SINGALONG_AXIOM_TOKEN");
    println!("cargo:rerun-if-env-changed=SINGALONG_AXIOM_DATASET");
    println!("cargo:rerun-if-env-changed=SINGALONG_AXIOM_URL");
    if Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
    }
    let sha = std::env::var("GITHUB_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().chars().take(12).collect::<String>())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short=12", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=SINGALONG_GIT_SHA={}", sha);
}

fn build_web_ui() {
    for input in [
        "app/ts",
        "app/static/index.html",
        "scripts",
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "tsconfig.build.json",
    ] {
        println!("cargo:rerun-if-changed={}", input);
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("js");

    run(
        Command::new("node").arg("--version"),
        "Node.js is needed to build the web UI, and `node` was not found. Install it from https://nodejs.org and build again.",
    );
    if node_modules_are_stale() {
        let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
        run(
            Command::new(npm).args(["ci", "--no-audit", "--no-fund"]),
            "`npm ci` failed",
        );
    }
    // The ids in index.html as types (so a misspelled id is a compile error)
    run(
        Command::new("node").arg("scripts/gen-dom-ids.mjs"),
        "could not read the element ids from app/static/index.html",
    );
    // An old output must not outlive the sources it came from
    let _ = std::fs::remove_dir_all(&out);
    run(
        Command::new("node")
            .args([
                "node_modules/typescript/bin/tsc",
                "-p",
                "tsconfig.build.json",
            ])
            .args(["--noEmit", "false", "--outDir"])
            .arg(&out),
        "the web UI (app/ts) does not compile",
    );
}

fn node_modules_are_stale() -> bool {
    let modified = |p: &str| {
        std::fs::metadata(Path::new(p))
            .and_then(|m| m.modified())
            .ok()
    };
    match (
        modified("node_modules/.package-lock.json"),
        modified("package-lock.json"),
    ) {
        (Some(installed), Some(wanted)) => installed < wanted,
        _ => true,
    }
}

/// Runs a command; if it cannot start or fails, stops the build with `what` and the command's own output.
fn run(command: &mut Command, what: &str) {
    match command.output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "{}:\n{}{}",
            what,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(e) => panic!("{} ({:?}: {})", what, command.get_program(), e),
    }
}
