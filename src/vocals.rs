//! Removing the singer's voice from a recording, so a version with a singer is all a song needs.
//!
//! The model is UVR's 2-stem `UVR-MDX-NET-Inst_HQ_4.onnx` (KUIELab MDX-Net TFC-TDF-U-Net architecture,
//! trained and released under MIT by the Ultimate Vocal Remover developers Anjok07 & aufr33): it takes
//! a 256-frame stereo STFT spectrogram (`n_fft = 5120`, `hop = 1024`, `dim_f = 2560`, 44.1 kHz,
//! `[1, 4, 2560, 256]` = `[L_re, L_im, R_re, R_im]`) and directly predicts the full-bandwidth
//! instrumental spectrogram. STFT and inverse-STFT run in Rust via `rustfft`, and longer audio is
//! cut into overlapping chunks whose interior regions (`GEN_SIZE`) are blended with a 10 % cross-fade
//! so STFT boundary padding never leaks into the output.
//!
//! Like yt-dlp, the heavy parts are not in the program: ONNX Runtime (loaded at run time, so the exe
//! stays one small file) and the 56 MB model are downloaded on first use into `<home>/bin`, checked
//! against pinned SHA-256 values. On Windows x86_64 with a discrete GPU (>= 2.5 GiB dedicated VRAM)
//! the official Microsoft DirectML build is used automatically (and CoreML on Apple Silicon); machines
//! with no GPU or a weak/integrated motherboard GPU stay on the existing CPU flow, and any GPU
//! download, session, or inference error falls back automatically to CPU for the rest of the process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use rustfft::{num_complex::Complex, Fft, FftPlanner};
use sha2::{Digest, Sha256};

use crate::audio::{self, Pcm};
use crate::config::paths;
use crate::log;

pub const SAMPLE_RATE: u32 = 44_100;

/// UVR-MDX-NET-Inst_HQ_4 STFT / chunk geometry (from UVR `model_data_new.json`, MD5 tail `0f2a6bc5...`).
const N_FFT: usize = 5120;
const HOP_LENGTH: usize = 1024;
const DIM_F: usize = 2560;
const DIM_T: usize = 256;
/// Samples trimmed from each edge of a chunk so STFT reflection padding never reaches the output.
const TRIM: usize = N_FFT / 2;
/// Waveform length of one 256-frame centered STFT chunk (~5.92 s at 44.1 kHz).
const CHUNK_SIZE: usize = HOP_LENGTH * (DIM_T - 1);
/// Artifact-free interior samples produced by each chunk (~5.80 s).
const GEN_SIZE: usize = CHUNK_SIZE - 2 * TRIM;
/// 10 % cross-fade overlap inside `GEN_SIZE` (~0.58 s), cutting chunk count vs. 25 % overlap.
const FADE: usize = GEN_SIZE / 10;
/// Sub-audible DC/rumble bins zeroed before inference, matching UVR's `mdx_separator.py`.
const ZERO_LOW_BINS: usize = 3;

const MODEL_FILE: &str = "UVR-MDX-NET-Inst_HQ_4.onnx";
const LEGACY_MODEL_FILE: &str = "htdemucs.onnx";
/// Official UVR public model release asset, pinned by SHA-256 checksum.
const MODEL_URL: &str = "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/UVR-MDX-NET-Inst_HQ_4.onnx";
const MODEL_SHA256: &str = "3c4b5b9b05090fdf238f38ba5046813982d50e2a652e9cb3324ea79720c3c9c8";
const MODEL_BYTES: u64 = 59_074_342;

/// Official Microsoft ONNX Runtime package on Maven Central (a ZIP carrying the native libraries
/// for all supported desktop platforms; GitHub releases return 404 while microsoft/onnxruntime is private).
const RUNTIME_URL: &str = "https://repo1.maven.org/maven2/com/microsoft/onnxruntime/onnxruntime/1.28.0/onnxruntime-1.28.0.jar";
const RUNTIME_SHA256: &str = "3a9dc00bed7ee467ded8a257f99fc216570d385f8b06053570d33e9b5d7c7a37";
const RUNTIME_BYTES: u64 = 43_019_975;

/// Official Microsoft ONNX Runtime DirectML wheel (25.1 MB ZIP carrying `onnxruntime.dll`,
/// `DirectML.dll` 1.15.4, and `onnxruntime_providers_shared.dll` for Windows x86_64 discrete GPUs).
#[cfg(all(windows, target_arch = "x86_64"))]
const DIRECTML_URL: &str = "https://files.pythonhosted.org/packages/88/ea/33814eb0ec96775eda4c1d30b0d86e91d7d2cd0d84c66d3915aef0e06fa3/onnxruntime_directml-1.24.4-cp312-cp312-win_amd64.whl";
#[cfg(all(windows, target_arch = "x86_64"))]
const DIRECTML_SHA256: &str = "f2ecb68b7b7b259d2ef3112ae760149f9b5a1e7c0fbb73d539da6250a648a614";
#[cfg(all(windows, target_arch = "x86_64"))]
const DIRECTML_BYTES: u64 = 25_111_930;
#[cfg(all(windows, target_arch = "x86_64"))]
const DIRECTML_DIR: &str = "ort-dml";
#[cfg(all(windows, target_arch = "x86_64"))]
const DIRECTML_MEMBERS: &[(&str, &str)] = &[
    ("onnxruntime/capi/DirectML.dll", "DirectML.dll"),
    (
        "onnxruntime/capi/onnxruntime_providers_shared.dll",
        "onnxruntime_providers_shared.dll",
    ),
    ("onnxruntime/capi/onnxruntime.dll", "onnxruntime.dll"),
];

/// Error string returned when a vocal-removal job is cancelled mid-run.
pub const CANCELLED_ERROR: &str = "הסרת השירה בוטלה";

/// One ONNX Runtime build inside the archive
struct Runtime {
    /// Path of the library inside the archive
    member: &'static str,
    /// Its name in bin/
    file: &'static str,
}

#[cfg(all(windows, target_arch = "x86_64"))]
const RUNTIME: Option<Runtime> = Some(Runtime {
    member: "ai/onnxruntime/native/win-x64/onnxruntime.dll",
    file: "onnxruntime.dll",
});
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const RUNTIME: Option<Runtime> = Some(Runtime {
    member: "ai/onnxruntime/native/linux-x64/libonnxruntime.so",
    file: "libonnxruntime.so.1.28.0",
});
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const RUNTIME: Option<Runtime> = Some(Runtime {
    member: "ai/onnxruntime/native/linux-aarch64/libonnxruntime.so",
    file: "libonnxruntime.so.1.28.0",
});
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const RUNTIME: Option<Runtime> = Some(Runtime {
    member: "ai/onnxruntime/native/osx-aarch64/libonnxruntime.dylib",
    file: "libonnxruntime.1.28.0.dylib",
});
#[cfg(not(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
const RUNTIME: Option<Runtime> = None;

/// Reports what is going on: a short text and, when known, how far along (0 to 1)
pub type Report<'a> = &'a (dyn Fn(&str, Option<f64>) + Sync);

/// One download of the components at a time
static SETUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------- GPU execution provider selection

/// Override policy parsed from `SINGALONG_GPU` (`auto` default, `on` force GPU, `off` CPU-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuMode {
    Auto,
    Force,
    Off,
}

fn parse_gpu_mode(raw: Option<&str>) -> GpuMode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no" | "cpu" | "disable" | "disabled") => GpuMode::Off,
        Some("1" | "on" | "true" | "yes" | "gpu" | "force" | "directml" | "coreml") => {
            GpuMode::Force
        }
        _ => GpuMode::Auto,
    }
}

/// Minimum dedicated VRAM required in `auto` mode (~2.5 GiB). Integrated motherboard GPUs typically
/// report 128–512 MiB (or at most 2 GiB BIOS UMA) of dedicated VRAM and are often slower than
/// multi-core AVX CPU execution, while discrete GPUs (3–24 GB+) clear this threshold easily.
#[cfg(any(all(windows, target_arch = "x86_64"), test))]
const MIN_DEDICATED_VRAM_BYTES: u64 = 2_500 * 1024 * 1024;

/// Microsoft Basic Render Driver / WARP vendor ID (always excluded).
#[cfg(any(all(windows, target_arch = "x86_64"), test))]
const MICROSOFT_VENDOR_ID: u32 = 0x1414;

#[cfg(any(all(windows, target_arch = "x86_64"), test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct GpuAdapter {
    device_id: i32,
    name: String,
    vendor_id: u32,
    dedicated_vram_bytes: u64,
    is_software: bool,
}

/// Pick the strongest hardware GPU adapter eligible under `mode`.
/// Excludes software/WARP adapters, requires >= `MIN_DEDICATED_VRAM_BYTES` in `Auto` mode so weak
/// integrated motherboard GPUs stay on CPU, and picks the adapter with the most dedicated VRAM.
#[cfg(any(all(windows, target_arch = "x86_64"), test))]
fn select_gpu_adapter(adapters: &[GpuAdapter], mode: GpuMode) -> Option<GpuAdapter> {
    if mode == GpuMode::Off {
        return None;
    }
    adapters
        .iter()
        .filter(|a| !a.is_software && a.vendor_id != MICROSOFT_VENDOR_ID)
        .filter(|a| mode == GpuMode::Force || a.dedicated_vram_bytes >= MIN_DEDICATED_VRAM_BYTES)
        .max_by(|a, b| {
            a.dedicated_vram_bytes
                .cmp(&b.dedicated_vram_bytes)
                .then_with(|| b.device_id.cmp(&a.device_id))
        })
        .cloned()
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn enumerate_dxgi_adapters() -> Vec<GpuAdapter> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };

    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let mut adapters = Vec::new();
    let mut idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end])
                .trim()
                .to_string();
            let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
            adapters.push(GpuAdapter {
                device_id: idx as i32,
                name,
                vendor_id: desc.VendorId,
                dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                is_software,
            });
        }
        idx += 1;
    }
    adapters
}

/// ONNX Runtime execution provider chosen for vocal removal and image upscaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ExecutionBackend {
    Cpu,
    DirectMl { device_id: i32 },
    CoreMl,
}

impl ExecutionBackend {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::DirectMl { .. } => "DirectML GPU",
            Self::CoreMl => "CoreML GPU",
        }
    }
}

/// Latched to `true` after any GPU runtime, session, or inference failure so the rest of the
/// process uses the CPU execution provider without retrying broken GPU drivers.
static GPU_FALLBACK_ACTIVE: AtomicBool = AtomicBool::new(false);
static DETECTED_BACKEND: OnceLock<ExecutionBackend> = OnceLock::new();

pub(crate) fn is_gpu_disabled() -> bool {
    GPU_FALLBACK_ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn disable_gpu_for_process(reason: &str) {
    if !GPU_FALLBACK_ACTIVE.swap(true, Ordering::AcqRel) {
        log::warn(&format!(
            "onnx: disabling GPU execution provider for this session, falling back to CPU ({})",
            reason
        ));
    }
}

fn detect_backend() -> ExecutionBackend {
    let mode = parse_gpu_mode(std::env::var("SINGALONG_GPU").ok().as_deref());
    if mode == GpuMode::Off {
        log::info("onnx: SINGALONG_GPU=off, using CPU execution provider");
        return ExecutionBackend::Cpu;
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let adapters = enumerate_dxgi_adapters();
        if let Some(best) = select_gpu_adapter(&adapters, mode) {
            log::info(&format!(
                "onnx: selected DirectML GPU #{} '{}' ({} MB dedicated VRAM)",
                best.device_id,
                best.name,
                best.dedicated_vram_bytes >> 20
            ));
            return ExecutionBackend::DirectMl {
                device_id: best.device_id,
            };
        }
        let summary: Vec<String> = adapters
            .iter()
            .filter(|a| !a.is_software && a.vendor_id != MICROSOFT_VENDOR_ID)
            .map(|a| format!("'{}' ({} MB)", a.name, a.dedicated_vram_bytes >> 20))
            .collect();
        if summary.is_empty() {
            log::info("onnx: no hardware GPU detected via DXGI, using CPU execution provider");
        } else {
            log::info(&format!(
                "onnx: keeping CPU execution provider (detected GPUs below {} MB dedicated VRAM threshold: {})",
                MIN_DEDICATED_VRAM_BYTES >> 20,
                summary.join(", ")
            ));
        }
        ExecutionBackend::Cpu
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        log::info("onnx: selected CoreML execution provider (Apple Silicon)");
        ExecutionBackend::CoreMl
    }

    #[cfg(not(any(
        all(windows, target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        ExecutionBackend::Cpu
    }
}

/// Active preferred execution backend (falls back to `Cpu` once `disable_gpu_for_process` is called).
pub(crate) fn preferred_backend() -> ExecutionBackend {
    if is_gpu_disabled() {
        return ExecutionBackend::Cpu;
    }
    *DETECTED_BACKEND.get_or_init(detect_backend)
}

// ---------------------------------------------------------------- shared ONNX compute gate

/// Priority-aware mutual exclusion for CPU-heavy ONNX Runtime inference across `vocals` and `upscale`.
///
/// Both `vocals` and `upscale` configure ONNX Runtime with `intra_threads()` (`cores - 1`). Without
/// coordination, saving a background image during a vocal-removal batch runs both models simultaneously,
/// oversubscribing CPU cores 2× and thrashing L3 caches. Vocal removal acquires a `normal` guard per
/// ~3 s chunk, while background upscaling (~1–2 s) acquires a `high` guard that preempts the next chunk
/// so `save_song` never waits behind a long vocal queue.
struct ComputeGateState {
    busy: bool,
    high_waiters: usize,
}

pub(crate) struct OnnxComputeGate {
    lock: Mutex<ComputeGateState>,
    cvar: Condvar,
}

pub(crate) struct OnnxComputeGuard<'a> {
    gate: &'a OnnxComputeGate,
}

impl OnnxComputeGate {
    pub(crate) const fn new() -> Self {
        Self {
            lock: Mutex::new(ComputeGateState {
                busy: false,
                high_waiters: 0,
            }),
            cvar: Condvar::new(),
        }
    }

    /// Acquire the compute gate at normal priority (yields to any waiting high-priority job).
    pub(crate) fn acquire_normal(&self) -> OnnxComputeGuard<'_> {
        let mut state = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while state.busy || state.high_waiters > 0 {
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.busy = true;
        OnnxComputeGuard { gate: self }
    }

    /// Acquire the compute gate at high priority (runs immediately after the active chunk finishes).
    pub(crate) fn acquire_high(&self) -> OnnxComputeGuard<'_> {
        let mut state = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        state.high_waiters += 1;
        while state.busy {
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.high_waiters -= 1;
        state.busy = true;
        OnnxComputeGuard { gate: self }
    }
}

impl Drop for OnnxComputeGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.lock.lock().unwrap_or_else(|e| e.into_inner());
        state.busy = false;
        self.gate.cvar.notify_all();
    }
}

static ONNX_COMPUTE_GATE: OnnxComputeGate = OnnxComputeGate::new();

pub(crate) fn acquire_onnx_compute_normal() -> OnnxComputeGuard<'static> {
    ONNX_COMPUTE_GATE.acquire_normal()
}

pub(crate) fn acquire_onnx_compute_high() -> OnnxComputeGuard<'static> {
    ONNX_COMPUTE_GATE.acquire_high()
}

// ---------------------------------------------------------------- setup & downloads

/// Where the components are
#[derive(Clone)]
pub struct Ready {
    pub library: PathBuf,
    pub model: PathBuf,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("sing-along-studio/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(120))
        .build()
        .expect("HTTP client")
}

/// Download `url` to `dest`, verified against `sha256`; written under a temporary name and renamed into place.
async fn download(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha256: &str,
    label: &str,
    expected_bytes: u64,
    report: Report<'_>,
) -> Result<(), String> {
    use std::io::Write;
    log::info(&format!("Downloading {} from {}", label, url));
    let mut response = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {} for {}", response.status().as_u16(), url));
    }
    let total = response.content_length().unwrap_or(expected_bytes).max(1);
    let part = dest.with_extension("part");
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let (mut done, mut last_report) = (0u64, 0u64);
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        done += chunk.len() as u64;
        if done - last_report > 1 << 20 {
            last_report = done;
            report(
                &format!("מוריד {} ({} מתוך {} MB)", label, done >> 20, total >> 20),
                Some((done as f64 / total as f64).min(1.0)),
            );
        }
    }
    drop(file);
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    if actual != sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}: checksum mismatch", label));
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

/// Extract one or more `(archive_member, output_file_name)` entries from a ZIP/JAR/WHL archive into `dest_dir`.
#[cfg(any(all(windows, target_arch = "x86_64"), test))]
fn extract_members(
    archive: &Path,
    members: &[(&str, &str)],
    dest_dir: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    for &(member, file_name) in members {
        let dest = dest_dir.join(file_name);
        let part = dest.with_extension("part");
        let mut entry = zip.by_name(member).map_err(|e| e.to_string())?;
        let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        if let Err(e) = std::io::copy(&mut entry, &mut out) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(e.to_string());
        }
        drop(out);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
        std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Take one file out of a ZIP/JAR archive.
fn extract_member(archive: &Path, member: &str, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let part = dest.with_extension("part");
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut entry = zip.by_name(member).map_err(|e| e.to_string())?;
    let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    if let Err(e) = std::io::copy(&mut entry, &mut out) {
        drop(out);
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    drop(out);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn directml_ready_on_disk(bin: &Path) -> bool {
    let dml_dir = bin.join(DIRECTML_DIR);
    DIRECTML_MEMBERS
        .iter()
        .all(|(_, file_name)| dml_dir.join(file_name).is_file())
}

/// True when both ONNX Runtime (for the active backend) and the vocal-removal model are already downloaded on disk.
pub fn is_ready_on_disk() -> bool {
    let Some(runtime) = RUNTIME.as_ref() else {
        return false;
    };
    let bin = &paths().bin;
    if !bin.join(MODEL_FILE).is_file() {
        return false;
    }
    if loaded_runtime_path().is_some() {
        return true;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if matches!(preferred_backend(), ExecutionBackend::DirectMl { .. }) {
        return directml_ready_on_disk(bin);
    }
    bin.join(runtime.file).is_file()
}

/// Download `url` to `dest`, verified against `sha256`, reusing the shared HTTP client.
pub(crate) async fn download_verified(
    url: &str,
    dest: &Path,
    sha256: &str,
    label: &str,
    expected_bytes: u64,
    report: Report<'_>,
) -> Result<(), String> {
    let http = http_client();
    download(&http, url, dest, sha256, label, expected_bytes, report).await
}

#[cfg(all(windows, target_arch = "x86_64"))]
async fn ensure_directml_runtime(bin: &Path, report: Report<'_>) -> Result<PathBuf, String> {
    let dml_dir = bin.join(DIRECTML_DIR);
    let library = dml_dir.join("onnxruntime.dll");
    if !directml_ready_on_disk(bin) {
        let http = http_client();
        let started = std::time::Instant::now();
        let archive = bin.join("onnxruntime-directml-download.whl");
        let step: Result<(), String> = async {
            download(
                &http,
                DIRECTML_URL,
                &archive,
                DIRECTML_SHA256,
                "רכיב ההאצה הגרפית (DirectML)",
                DIRECTML_BYTES,
                report,
            )
            .await
            .map_err(|e| format!("DirectML download failed: {}", e))?;
            report("מתקין את רכיב ההאצה הגרפית (DirectML)", None);
            let result = extract_members(&archive, DIRECTML_MEMBERS, &dml_dir);
            let _ = std::fs::remove_file(&archive);
            result.map_err(|e| format!("DirectML install failed: {}", e))
        }
        .await;
        crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
            tool: "onnxruntime_directml".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            output_bytes: std::fs::metadata(&library).ok().map(|m| m.len()),
            error_message: step.as_ref().err().cloned(),
        });
        step?;
    }
    let check_path = library.clone();
    tokio::task::spawn_blocking(move || init_runtime(&check_path))
        .await
        .map_err(|e| e.to_string())??;
    Ok(library)
}

/// Ensure the platform ONNX Runtime shared library is installed under `<home>/bin` (downloading if missing).
/// On Windows x86_64 with a capable discrete GPU, downloads and verifies the official DirectML build first;
/// if anything fails, disables GPU acceleration for the process and falls back transparently to the CPU build.
pub(crate) async fn ensure_runtime(report: Report<'_>) -> Result<PathBuf, String> {
    let runtime = RUNTIME
        .as_ref()
        .ok_or("רכיב ההרצה ONNX Runtime אינו נתמך במערכת ההפעלה הזו")?;
    let _guard = SETUP_LOCK.lock().await;
    if let Some(loaded) = loaded_runtime_path() {
        return Ok(loaded);
    }
    let bin = paths().bin.clone();
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;

    #[cfg(all(windows, target_arch = "x86_64"))]
    if matches!(preferred_backend(), ExecutionBackend::DirectMl { .. }) {
        match ensure_directml_runtime(&bin, report).await {
            Ok(library) => return Ok(library),
            Err(e) => {
                disable_gpu_for_process(&format!("DirectML runtime unavailable: {}", e));
            }
        }
    }

    let library = bin.join(runtime.file);
    if !library.is_file() {
        let http = http_client();
        let started = std::time::Instant::now();
        let archive = bin.join("onnxruntime-download.jar");
        let step: Result<(), String> = async {
            download(
                &http,
                RUNTIME_URL,
                &archive,
                RUNTIME_SHA256,
                "רכיב ההרצה (ONNX Runtime)",
                RUNTIME_BYTES,
                report,
            )
            .await
            .map_err(|e| format!("הורדת רכיב ההרצה נכשלה: {}", e))?;
            report("מתקין את רכיב ההרצה", None);
            let result = extract_member(&archive, runtime.member, &library);
            let _ = std::fs::remove_file(&archive);
            result.map_err(|e| format!("התקנת רכיב ההרצה נכשלה: {}", e))
        }
        .await;
        crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
            tool: "onnxruntime".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            output_bytes: std::fs::metadata(&library).ok().map(|m| m.len()),
            error_message: step.as_ref().err().cloned(),
        });
        step?;
    }
    Ok(library)
}

/// The ONNX Runtime library and the 2-stem MDX-Net model, downloading whichever is missing (~100 MB total first time).
pub async fn ensure_ready(report: Report<'_>) -> Result<Ready, String> {
    let library = ensure_runtime(report).await?;
    let _guard = SETUP_LOCK.lock().await;
    let bin = paths().bin.clone();
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let model = bin.join(MODEL_FILE);
    if !model.is_file() {
        let http = http_client();
        let started = std::time::Instant::now();
        let step = download(
            &http,
            MODEL_URL,
            &model,
            MODEL_SHA256,
            "מודל הסרת השירה (MDX-Net)",
            MODEL_BYTES,
            report,
        )
        .await
        .map_err(|e| format!("הורדת מודל הסרת השירה נכשלה: {}", e));
        crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
            tool: "mdx_net".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            output_bytes: std::fs::metadata(&model).ok().map(|m| m.len()),
            error_message: step.as_ref().err().cloned(),
        });
        step?;
        // Reclaim ~316 MB from the retired htdemucs model once the new 2-stem model is verified on disk.
        let legacy = bin.join(LEGACY_MODEL_FILE);
        if legacy.is_file() && std::fs::remove_file(&legacy).is_ok() {
            log::info(
                "vocals: removed legacy htdemucs.onnx after installing UVR-MDX-NET-Inst_HQ_4.onnx",
            );
        }
    }
    Ok(Ready { library, model })
}

/// Tracks the successfully loaded ONNX Runtime shared library path (only set on success, so a
/// failed DirectML load can still fall back cleanly to loading the CPU library in the same process).
static ORT_INIT: Mutex<Option<PathBuf>> = Mutex::new(None);

fn loaded_runtime_path() -> Option<PathBuf> {
    ORT_INIT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) fn init_runtime(library: &Path) -> Result<(), String> {
    let mut guard = ORT_INIT.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return Ok(());
    }
    // Preload sibling DirectML DLLs before `ort::init_from` so Windows resolves our bundled
    // DirectML 1.15.4 DLL instead of an outdated inbox System32 copy.
    if let Some(dir) = library.parent() {
        for dep in ["DirectML.dll", "onnxruntime_providers_shared.dll"] {
            let p = dir.join(dep);
            if p.is_file() {
                if let Err(e) = ort::util::preload_dylib(&p) {
                    log::warn(&format!("onnx: preload {} failed: {}", p.display(), e));
                }
            }
        }
    }
    ort::init_from(library)
        .map(|builder| {
            builder.commit();
        })
        .map_err(|e| format!("טעינת רכיב ההרצה נכשלה: {}", e))?;
    *guard = Some(library.to_path_buf());
    Ok(())
}

// ---------------------------------------------------------------- MDX-Net STFT / iSTFT

/// Reusable centered Hann-windowed STFT / iSTFT matching PyTorch's `torch.stft(..., center=True,
/// pad_mode='reflect')` and `torch.istft(..., center=True)` as used by UVR's MDX-Net models.
struct MdxStft {
    n_fft: usize,
    hop_length: usize,
    dim_f: usize,
    dim_t: usize,
    chunk_size: usize,
    hann: Vec<f32>,
    inv_win_sum: Vec<f32>,
    fft_fwd: Arc<dyn Fft<f32>>,
    fft_inv: Arc<dyn Fft<f32>>,
    padded_buf: Vec<f32>,
    fft_buf: Vec<Complex<f32>>,
    fft_scratch: Vec<Complex<f32>>,
    istft_acc: Vec<f32>,
}

impl MdxStft {
    fn new(n_fft: usize, hop_length: usize, dim_f: usize, dim_t: usize) -> Self {
        assert!(n_fft.is_multiple_of(2) && n_fft >= 4);
        assert!(dim_t >= 2);
        let chunk_size = hop_length * (dim_t - 1);
        let pad = n_fft / 2;
        let padded_len = chunk_size + n_fft;

        // Periodic Hann window matching `torch.hann_window(n_fft, periodic=True)`.
        let hann: Vec<f32> = (0..n_fft)
            .map(|n| {
                (0.5 * (1.0 - (2.0 * std::f64::consts::PI * n as f64 / n_fft as f64).cos())) as f32
            })
            .collect();

        // Precompute squared-window overlap-add denominator across all `dim_t` frames.
        let mut win_sum = vec![0.0f32; padded_len];
        for t in 0..dim_t {
            let offset = t * hop_length;
            for (n, &w) in hann.iter().enumerate() {
                win_sum[offset + n] += w * w;
            }
        }
        let inv_win_sum: Vec<f32> = win_sum[pad..pad + chunk_size]
            .iter()
            .map(|&s| if s > 1e-11 { 1.0 / s } else { 0.0 })
            .collect();

        let mut planner = FftPlanner::<f32>::new();
        let fft_fwd = planner.plan_fft_forward(n_fft);
        let fft_inv = planner.plan_fft_inverse(n_fft);
        let scratch_len = fft_fwd
            .get_inplace_scratch_len()
            .max(fft_inv.get_inplace_scratch_len());

        Self {
            n_fft,
            hop_length,
            dim_f,
            dim_t,
            chunk_size,
            hann,
            inv_win_sum,
            fft_fwd,
            fft_inv,
            padded_buf: vec![0.0f32; padded_len],
            fft_buf: vec![Complex::new(0.0f32, 0.0); n_fft],
            fft_scratch: vec![Complex::new(0.0f32, 0.0); scratch_len],
            istft_acc: vec![0.0f32; padded_len],
        }
    }

    /// Fill `self.padded_buf` with `pad = n_fft / 2` reflect-padded samples on each side of `signal`.
    fn reflect_pad(&mut self, signal: &[f32]) {
        let len = signal.len();
        let pad = self.n_fft / 2;
        debug_assert_eq!(len, self.chunk_size);

        // Reflect around index 0 (not repeating index 0): x[pad], x[pad-1], ..., x[1]
        for (i, dst) in self.padded_buf[..pad].iter_mut().enumerate() {
            *dst = signal[reflect_index(pad - i, len)];
        }
        self.padded_buf[pad..pad + len].copy_from_slice(signal);
        // Reflect around index len-1 (not repeating len-1): x[len-2], x[len-3], ...
        for (i, dst) in self.padded_buf[pad + len..pad + len + pad]
            .iter_mut()
            .enumerate()
        {
            *dst = signal[reflect_index(len.saturating_sub(2).saturating_sub(i), len)];
        }
    }

    /// Compute the `[4, dim_f, dim_t]` spectrogram tensor (`[L_re, L_im, R_re, R_im]`) for a stereo
    /// chunk of length `chunk_size`. Optionally zeroes the first `zero_low_bins` frequency bins.
    fn forward_stereo(
        &mut self,
        left: &[f32],
        right: &[f32],
        zero_low_bins: usize,
        out: &mut [f32],
    ) {
        let plane = self.dim_f * self.dim_t;
        debug_assert_eq!(out.len(), 4 * plane);
        let channels = [left, right];

        for (ch, signal) in channels.iter().enumerate() {
            self.reflect_pad(signal);
            let re_base = (2 * ch) * plane;
            let im_base = (2 * ch + 1) * plane;

            for t in 0..self.dim_t {
                let offset = t * self.hop_length;
                for n in 0..self.n_fft {
                    self.fft_buf[n] = Complex::new(self.padded_buf[offset + n] * self.hann[n], 0.0);
                }
                self.fft_fwd
                    .process_with_scratch(&mut self.fft_buf, &mut self.fft_scratch);

                for f in 0..zero_low_bins.min(self.dim_f) {
                    let idx = f * self.dim_t + t;
                    out[re_base + idx] = 0.0;
                    out[im_base + idx] = 0.0;
                }
                for f in zero_low_bins.min(self.dim_f)..self.dim_f {
                    let idx = f * self.dim_t + t;
                    let c = self.fft_buf[f];
                    out[re_base + idx] = c.re;
                    out[im_base + idx] = c.im;
                }
            }
        }
    }

    /// Reconstruct a stereo waveform `[2][chunk_size]` from a `[4, dim_f, dim_t]` spectrogram tensor.
    fn inverse_stereo(&mut self, spec: &[f32]) -> Channels {
        let plane = self.dim_f * self.dim_t;
        debug_assert_eq!(spec.len(), 4 * plane);
        let pad = self.n_fft / 2;
        let nyquist = self.n_fft / 2;
        let inv_n = 1.0f32 / self.n_fft as f32;
        let mut out = vec![vec![0.0f32; self.chunk_size]; 2];

        for (ch, out_ch) in out.iter_mut().enumerate() {
            self.istft_acc.fill(0.0);
            let re_base = (2 * ch) * plane;
            let im_base = (2 * ch + 1) * plane;

            for t in 0..self.dim_t {
                for f in 0..self.dim_f {
                    let idx = f * self.dim_t + t;
                    self.fft_buf[f] = Complex::new(spec[re_base + idx], spec[im_base + idx]);
                }
                for f in self.dim_f..=nyquist {
                    self.fft_buf[f] = Complex::new(0.0, 0.0);
                }
                // Real-valued signal spectrum has zero imaginary part at DC and Nyquist.
                self.fft_buf[0].im = 0.0;
                self.fft_buf[nyquist].im = 0.0;
                // Hermitian symmetry for negative frequencies.
                for f in 1..nyquist {
                    self.fft_buf[self.n_fft - f] = self.fft_buf[f].conj();
                }

                self.fft_inv
                    .process_with_scratch(&mut self.fft_buf, &mut self.fft_scratch);

                let offset = t * self.hop_length;
                for n in 0..self.n_fft {
                    self.istft_acc[offset + n] += self.fft_buf[n].re * inv_n * self.hann[n];
                }
            }

            for i in 0..self.chunk_size {
                out_ch[i] = self.istft_acc[pad + i] * self.inv_win_sum[i];
            }
        }

        out
    }
}

/// Safe reflect index into `0..len` (identical to `idx` when `idx < len`).
#[inline]
fn reflect_index(idx: usize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let period = 2 * (len - 1);
    let r = idx % period;
    if r < len {
        r
    } else {
        period - r
    }
}

// ---------------------------------------------------------------- overlap-add chunking

/// Stereo at the model's rate
fn to_model_input(pcm: &Pcm) -> Vec<Vec<f32>> {
    let resampled = audio::resample(pcm, SAMPLE_RATE);
    let ch = resampled.channels.max(1);
    let frames = resampled.samples.len() / ch;
    let channel = |c: usize| -> Vec<f32> {
        (0..frames)
            .map(|f| resampled.samples[f * ch + c.min(ch - 1)])
            .collect()
    };
    vec![channel(0), channel(1)]
}

/// Blend weight of each sample inside the artifact-free `gen_size` interior of a chunk:
/// ramps up and down over `fade` samples and stays 1.0 in the middle.
fn interior_window(gen_size: usize, fade: usize) -> Vec<f32> {
    let mut w = vec![1.0f32; gen_size];
    let effective_fade = fade.min(gen_size / 2);
    for i in 0..effective_fade {
        // Never exactly 0 so the very first and last samples of the audio keep positive weight.
        let t = (i + 1) as f32 / (effective_fade + 1) as f32;
        // Smooth half-cosine ramp avoids first-derivative kinks at cross-fade edges.
        let ramp = 0.5 * (1.0 - (std::f32::consts::PI * t).cos());
        w[i] = ramp;
        w[gen_size - 1 - i] = ramp;
    }
    w
}

/// One block of audio per channel
type Channels = Vec<Vec<f32>>;
/// Per-chunk stereo separation callback: takes `(left, right)` of length `chunk_size` and returns separated `[2][chunk_size]`.
type ChunkModel<'a> = &'a mut dyn FnMut(&[f32], &[f32]) -> Result<Channels, String>;

/// Cut stereo `channels` (equal lengths) into overlapping chunks of `chunk_size` samples with `trim`
/// padding on each end, run `model` on each chunk (returning `[2][chunk_size]`), discard the outer
/// `trim` STFT boundary samples, and cross-fade the interior `gen_size` regions over `fade` samples.
/// Checks `is_cancelled` before each chunk and calls `progress(done, total)` after each chunk.
#[allow(clippy::too_many_arguments)]
fn overlap_add_trimmed(
    channels: &[Vec<f32>],
    chunk_size: usize,
    trim: usize,
    fade: usize,
    model: ChunkModel<'_>,
    progress: &mut dyn FnMut(usize, usize),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Channels, String> {
    let total = channels[0].len();
    if total == 0 {
        return Ok(vec![Vec::new(); channels.len()]);
    }
    let gen_size = chunk_size - 2 * trim;
    let stride = (gen_size - fade).max(1);
    let chunks = if total <= gen_size {
        1
    } else {
        1 + (total - gen_size).div_ceil(stride)
    };
    let window = interior_window(gen_size, fade);

    // Pad audio by `trim` zeros on both ends so chunk 0's interior starts at sample 0 and the
    // final chunk's right STFT boundary sits in zero padding beyond `total`.
    let padded_len = total + 2 * trim;
    let mut padded = vec![vec![0.0f32; padded_len]; 2];
    for c in 0..2 {
        padded[c][trim..trim + total].copy_from_slice(&channels[c]);
    }

    let mut out = vec![vec![0.0f32; total]; 2];
    let mut weight = vec![0.0f32; total];
    let mut chunk_l = vec![0.0f32; chunk_size];
    let mut chunk_r = vec![0.0f32; chunk_size];

    for i in 0..chunks {
        if is_cancelled() {
            return Err(CANCELLED_ERROR.to_string());
        }
        let start = i * stride;
        let copy_end = (start + chunk_size).min(padded_len);
        let copy_len = copy_end.saturating_sub(start);

        chunk_l.fill(0.0);
        chunk_r.fill(0.0);
        if copy_len > 0 {
            chunk_l[..copy_len].copy_from_slice(&padded[0][start..copy_end]);
            chunk_r[..copy_len].copy_from_slice(&padded[1][start..copy_end]);
        }

        let separated = model(&chunk_l, &chunk_r)?;
        if separated.len() != 2
            || separated[0].len() != chunk_size
            || separated[1].len() != chunk_size
        {
            return Err("הסרת השירה נכשלה: פלט לא צפוי מהמודל".into());
        }

        // Only accumulate the artifact-free `[trim .. trim + gen_size]` interior onto `out[start..]`.
        let valid_len = gen_size.min(total.saturating_sub(start));
        for k in 0..valid_len {
            let w = window[k];
            out[0][start + k] += separated[0][trim + k] * w;
            out[1][start + k] += separated[1][trim + k] * w;
            weight[start + k] += w;
        }
        progress(i + 1, chunks);
    }

    for channel in out.iter_mut() {
        for (v, w) in channel.iter_mut().zip(&weight) {
            *v /= w.max(1e-8);
        }
    }
    Ok(out)
}

fn ort_err<R>(e: ort::Error<R>) -> String {
    format!("הסרת השירה נכשלה: {}", e)
}

/// Intra-op thread count for ONNX Runtime: leaves 1 core free on machines with >2 logical cores so desktop UI and
/// Studio audio playback stay smooth while reviewing songs during a background batch.
pub fn intra_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    if cores > 2 {
        cores - 1
    } else {
        cores
    }
}

/// Create a CPU-only ONNX Runtime session (`Level3` optimization + `intra_threads()`).
pub(crate) fn create_cpu_session(
    library: &Path,
    model: &Path,
) -> Result<ort::session::Session, String> {
    use ort::session::{builder::GraphOptimizationLevel, Session};

    init_runtime(library)?;
    // Level3 fuses conv+BN+layout transforms into NCHWc AVX kernels: loads in <1 s and runs ~2.3× faster than Level1.
    Session::builder()
        .map_err(ort_err)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(ort_err)?
        .with_intra_threads(intra_threads())
        .map_err(ort_err)?
        .commit_from_file(model)
        .map_err(ort_err)
}

fn try_create_gpu_session(
    library: &Path,
    model: &Path,
    backend: ExecutionBackend,
    static_batch_dim: Option<&str>,
) -> Result<ort::session::Session, String> {
    use ort::session::{builder::GraphOptimizationLevel, Session};

    init_runtime(library)?;
    match backend {
        ExecutionBackend::DirectMl { device_id } => {
            // DirectML requires sequential execution and memory pattern disabled; overriding the
            // dynamic batch symbol to 1 lets DirectML pre-allocate static command lists.
            let mut builder = Session::builder()
                .map_err(ort_err)?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(ort_err)?
                .with_memory_pattern(false)
                .map_err(ort_err)?
                .with_parallel_execution(false)
                .map_err(ort_err)?;
            if let Some(dim) = static_batch_dim {
                builder = builder.with_dimension_override(dim, 1).map_err(ort_err)?;
            }
            builder
                .with_execution_providers([ort::ep::DirectML::default()
                    .with_device_id(device_id)
                    .build()
                    .error_on_failure()])
                .map_err(ort_err)?
                .commit_from_file(model)
                .map_err(ort_err)
        }
        ExecutionBackend::CoreMl => {
            let mut builder = Session::builder()
                .map_err(ort_err)?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(ort_err)?;
            if let Some(dim) = static_batch_dim {
                builder = builder.with_dimension_override(dim, 1).map_err(ort_err)?;
            }
            builder
                .with_execution_providers([ort::ep::CoreML::default()
                    .with_compute_units(ort::ep::coreml::ComputeUnits::All)
                    .build()
                    .error_on_failure()])
                .map_err(ort_err)?
                .commit_from_file(model)
                .map_err(ort_err)
        }
        ExecutionBackend::Cpu => create_cpu_session(library, model),
    }
}

/// Create an ONNX Runtime session using the preferred execution backend (DirectML/CoreML when
/// eligible), falling back automatically to CPU if GPU session initialization fails.
pub(crate) fn create_session(
    library: &Path,
    model: &Path,
    static_batch_dim: Option<&str>,
) -> Result<(ort::session::Session, ExecutionBackend), String> {
    let model_name = model
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.onnx");
    let backend = preferred_backend();
    if backend != ExecutionBackend::Cpu {
        match try_create_gpu_session(library, model, backend, static_batch_dim) {
            Ok(session) => {
                log::info(&format!(
                    "onnx: loaded {} on {}",
                    model_name,
                    backend.label()
                ));
                return Ok((session, backend));
            }
            Err(e) => {
                disable_gpu_for_process(&format!(
                    "{} session init failed for {}: {}",
                    backend.label(),
                    model_name,
                    e
                ));
            }
        }
    }
    let session = create_cpu_session(library, model)?;
    log::info(&format!(
        "onnx: loaded {} on CPU ({} threads)",
        model_name,
        intra_threads()
    ));
    Ok((session, ExecutionBackend::Cpu))
}

/// A loaded ONNX Runtime MDX-Net session + reusable FFT plans that stay warm across back-to-back songs in `vocal_queue`.
pub struct VocalSession {
    session: ort::session::Session,
    stft: MdxStft,
    spec_buf: Vec<f32>,
    library_path: PathBuf,
    model_path: PathBuf,
    backend: ExecutionBackend,
}

impl VocalSession {
    pub fn model_path(&self) -> &Path {
        &self.model_path
    }

    /// True if this warm session still matches `model_path` and hasn't been invalidated by a GPU fallback.
    pub fn is_compatible(&self, model_path: &Path) -> bool {
        self.model_path == model_path
            && (self.backend == ExecutionBackend::Cpu || !is_gpu_disabled())
    }
}

/// Load and optimize the 2-stem MDX-Net ONNX session (GPU when available, CPU fallback). Call from a blocking thread.
pub fn load_session(ready: &Ready) -> Result<VocalSession, String> {
    let (session, backend) = create_session(&ready.library, &ready.model, Some("batch_size"))?;
    Ok(VocalSession {
        session,
        stft: MdxStft::new(N_FFT, HOP_LENGTH, DIM_F, DIM_T),
        spec_buf: vec![0.0f32; 4 * DIM_F * DIM_T],
        library_path: ready.library.clone(),
        model_path: ready.model.clone(),
        backend,
    })
}

fn run_mdx_chunk(
    session: &mut ort::session::Session,
    stft: &mut MdxStft,
    spec_buf: &[f32],
) -> Result<Channels, String> {
    use ort::value::TensorRef;

    let tensor =
        TensorRef::from_array_view(([1usize, 4, DIM_F, DIM_T], spec_buf)).map_err(ort_err)?;
    let outputs = session
        .run(ort::inputs!["input" => tensor])
        .map_err(ort_err)?;
    let (shape, data) = outputs["output"]
        .try_extract_tensor::<f32>()
        .map_err(ort_err)?;
    if shape.len() != 4 || shape[1] != 4 || shape[2] as usize != DIM_F || shape[3] as usize != DIM_T
    {
        return Err(format!(
            "הסרת השירה נכשלה: פלט לא צפוי מהמודל ({:?})",
            shape
        ));
    }

    Ok(stft.inverse_stereo(data))
}

/// Run vocal removal using an already-loaded `VocalSession` (stereo, 44.1 kHz). Call from a blocking thread.
pub fn remove_vocals_with_session(
    vocal_session: &mut VocalSession,
    recording: &Pcm,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Pcm, String> {
    remove_vocals_with_session_cancellable(vocal_session, recording, progress, &|| false)
}

/// Run vocal removal using an already-loaded `VocalSession`, checking `is_cancelled` between chunks.
/// Each chunk acquires the shared ONNX compute gate at normal priority so short background upscales
/// can preempt between chunks without oversubscribing CPU cores or GPU VRAM.
pub fn remove_vocals_with_session_cancellable(
    vocal_session: &mut VocalSession,
    recording: &Pcm,
    progress: &mut dyn FnMut(usize, usize),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Pcm, String> {
    let mut channels = to_model_input(recording);

    // Peak-normalize to [-1, 1] before MDX-Net inference and restore original peak afterwards,
    // matching UVR's separation pipeline so quiet or hot recordings sit in the model's trained range.
    let peak = channels
        .iter()
        .flat_map(|c| c.iter())
        .fold(0.0f32, |acc, &v| acc.max(v.abs()));
    if peak > 1e-6 {
        let inv_peak = 1.0 / peak;
        for ch in &mut channels {
            for s in ch.iter_mut() {
                *s *= inv_peak;
            }
        }
    }

    let mut run = |left: &[f32], right: &[f32]| -> Result<Channels, String> {
        // Acquire compute gate per chunk so high-priority background upscaling can slip in cleanly between chunks.
        let _compute_guard = acquire_onnx_compute_normal();
        if is_cancelled() {
            return Err(CANCELLED_ERROR.to_string());
        }

        vocal_session
            .stft
            .forward_stereo(left, right, ZERO_LOW_BINS, &mut vocal_session.spec_buf);

        match run_mdx_chunk(
            &mut vocal_session.session,
            &mut vocal_session.stft,
            &vocal_session.spec_buf,
        ) {
            Ok(out) => Ok(out),
            Err(err) if vocal_session.backend != ExecutionBackend::Cpu => {
                disable_gpu_for_process(&format!(
                    "{} vocal inference failed: {}",
                    vocal_session.backend.label(),
                    err
                ));
                vocal_session.session =
                    create_cpu_session(&vocal_session.library_path, &vocal_session.model_path)?;
                vocal_session.backend = ExecutionBackend::Cpu;
                run_mdx_chunk(
                    &mut vocal_session.session,
                    &mut vocal_session.stft,
                    &vocal_session.spec_buf,
                )
            }
            Err(err) => Err(err),
        }
    };

    let mut instrumental = overlap_add_trimmed(
        &channels,
        CHUNK_SIZE,
        TRIM,
        FADE,
        &mut run,
        progress,
        is_cancelled,
    )?;

    if peak > 1e-6 {
        for ch in &mut instrumental {
            for s in ch.iter_mut() {
                *s *= peak;
            }
        }
    }

    let frames = instrumental[0].len();
    let mut samples = Vec::with_capacity(frames * 2);
    for (left, right) in instrumental[0].iter().zip(&instrumental[1]) {
        samples.push(*left);
        samples.push(*right);
    }
    Ok(Pcm {
        rate: SAMPLE_RATE,
        channels: 2,
        samples,
    })
}

/// The recording without its vocals (stereo, 44.1 kHz). Call from a blocking thread.
pub fn remove_vocals(
    ready: &Ready,
    recording: &Pcm,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Pcm, String> {
    let mut session = load_session(ready)?;
    remove_vocals_with_session(&mut session, recording, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn chunks_blend_back_into_the_original() {
        // Identity "model" with small geometry: blended result must equal input for all lengths.
        let (chunk_size, trim, fade) = (256usize, 32usize, 24usize);
        let gen_size = chunk_size - 2 * trim;
        let stride = gen_size - fade;
        for total in [10usize, 100, gen_size, gen_size + 5, 3 * gen_size + 77] {
            let left: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.013).sin()).collect();
            let right: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.021).cos()).collect();
            let mut calls = 0;
            let out = overlap_add_trimmed(
                &[left.clone(), right.clone()],
                chunk_size,
                trim,
                fade,
                &mut |l: &[f32], r: &[f32]| Ok(vec![l.to_vec(), r.to_vec()]),
                &mut |_, _| calls += 1,
                &|| false,
            )
            .unwrap();
            assert_eq!(out[0].len(), total);
            let worst = (0..total)
                .map(|i| {
                    (out[0][i] - left[i])
                        .abs()
                        .max((out[1][i] - right[i]).abs())
                })
                .fold(0.0f32, f32::max);
            assert!(worst < 1e-5, "length {}: worst error {}", total, worst);
            let expected_calls = if total <= gen_size {
                1
            } else {
                1 + (total - gen_size).div_ceil(stride)
            };
            assert_eq!(calls, expected_calls);
        }
    }

    #[test]
    fn overlap_add_aborts_promptly_when_cancelled() {
        let total = GEN_SIZE * 3;
        let left = vec![0.1f32; total];
        let right = vec![-0.1f32; total];
        let calls = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        let res = overlap_add_trimmed(
            &[left, right],
            CHUNK_SIZE,
            TRIM,
            FADE,
            &mut |l, r| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    cancel.store(true, Ordering::SeqCst);
                }
                Ok(vec![l.to_vec(), r.to_vec()])
            },
            &mut |_, _| {},
            &|| cancel.load(Ordering::SeqCst),
        );
        assert_eq!(res.unwrap_err(), CANCELLED_ERROR);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn mdx_stft_roundtrips_stereo_signal_accurately() {
        // Test with the exact 5:1 FFT-to-hop ratio used by UVR-MDX-NET-Inst_HQ_4 (5120 / 1024 = 5).
        let (n_fft, hop, dim_f, dim_t) = (320usize, 64usize, 160usize, 16usize);
        let mut stft = MdxStft::new(n_fft, hop, dim_f, dim_t);
        let len = stft.chunk_size;
        let left: Vec<f32> = (0..len)
            .map(|i| (i as f32 * 0.07).sin() * 0.6 + (i as f32 * 0.23).cos() * 0.3)
            .collect();
        let right: Vec<f32> = (0..len)
            .map(|i| (i as f32 * 0.11).cos() * 0.5 - (i as f32 * 0.19).sin() * 0.25)
            .collect();
        let mut spec = vec![0.0f32; 4 * dim_f * dim_t];
        stft.forward_stereo(&left, &right, 0, &mut spec);
        let rebuilt = stft.inverse_stereo(&spec);
        assert_eq!(rebuilt[0].len(), len);
        assert_eq!(rebuilt[1].len(), len);
        let worst = (0..len)
            .map(|i| {
                (rebuilt[0][i] - left[i])
                    .abs()
                    .max((rebuilt[1][i] - right[i]).abs())
            })
            .fold(0.0f32, f32::max);
        assert!(
            worst < 1e-4,
            "STFT/iSTFT roundtrip error too high: {}",
            worst
        );
    }

    #[test]
    fn onnx_compute_gate_preempts_normal_chunks_for_high_priority_work() {
        let gate = Arc::new(OnnxComputeGate::new());
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Hold normal guard while spawning a high-priority waiter and a second normal waiter.
        let guard0 = gate.acquire_normal();
        let g_high = gate.clone();
        let o_high = order.clone();
        let high_started = Arc::new(AtomicBool::new(false));
        let hs = high_started.clone();
        let t_high = std::thread::spawn(move || {
            hs.store(true, Ordering::SeqCst);
            let _g = g_high.acquire_high();
            o_high.lock().unwrap().push("high");
        });

        // Wait until high-priority thread has registered as waiting.
        while !high_started.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));

        let g_norm = gate.clone();
        let o_norm = order.clone();
        let t_norm = std::thread::spawn(move || {
            let _g = g_norm.acquire_normal();
            o_norm.lock().unwrap().push("normal");
        });
        std::thread::sleep(std::time::Duration::from_millis(20));

        drop(guard0);
        t_high.join().unwrap();
        t_norm.join().unwrap();

        assert_eq!(*order.lock().unwrap(), vec!["high", "normal"]);
    }

    #[test]
    fn mono_input_becomes_stereo() {
        let mono = Pcm {
            rate: SAMPLE_RATE,
            channels: 1,
            samples: vec![0.25; 100],
        };
        let channels = to_model_input(&mono);
        assert_eq!(
            (channels.len(), channels[0].len(), channels[1][5]),
            (2, 100, 0.25)
        );
    }

    #[test]
    fn extracts_member_from_jar() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("runtime.jar");
        {
            let f = std::fs::File::create(&jar).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            zip.start_file(
                "ai/onnxruntime/native/win-x64/onnxruntime.dll",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(b"fake-onnxruntime-binary").unwrap();
            zip.finish().unwrap();
        }
        let dest = dir.path().join("onnxruntime.dll");
        extract_member(&jar, "ai/onnxruntime/native/win-x64/onnxruntime.dll", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"fake-onnxruntime-binary");
        assert!(extract_member(&jar, "missing/member", &dest).is_err());
    }

    #[test]
    fn extracts_multiple_members_from_wheel() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let whl = dir.path().join("ort-dml.whl");
        {
            let f = std::fs::File::create(&whl).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            for (member, content) in [
                ("onnxruntime/capi/DirectML.dll", b"dml-bytes".as_slice()),
                ("onnxruntime/capi/onnxruntime.dll", b"ort-bytes".as_slice()),
            ] {
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        let out_dir = dir.path().join("ort-dml");
        extract_members(
            &whl,
            &[
                ("onnxruntime/capi/DirectML.dll", "DirectML.dll"),
                ("onnxruntime/capi/onnxruntime.dll", "onnxruntime.dll"),
            ],
            &out_dir,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(out_dir.join("DirectML.dll")).unwrap(),
            b"dml-bytes"
        );
        assert_eq!(
            std::fs::read(out_dir.join("onnxruntime.dll")).unwrap(),
            b"ort-bytes"
        );
    }

    #[test]
    fn parses_gpu_mode_env_values() {
        assert_eq!(parse_gpu_mode(None), GpuMode::Auto);
        assert_eq!(parse_gpu_mode(Some("")), GpuMode::Auto);
        assert_eq!(parse_gpu_mode(Some("auto")), GpuMode::Auto);
        assert_eq!(parse_gpu_mode(Some("off")), GpuMode::Off);
        assert_eq!(parse_gpu_mode(Some("0")), GpuMode::Off);
        assert_eq!(parse_gpu_mode(Some("CPU")), GpuMode::Off);
        assert_eq!(parse_gpu_mode(Some("on")), GpuMode::Force);
        assert_eq!(parse_gpu_mode(Some("1")), GpuMode::Force);
        assert_eq!(parse_gpu_mode(Some("  DirectML ")), GpuMode::Force);
    }

    #[test]
    fn selects_discrete_gpu_and_skips_integrated_or_software_adapters() {
        let mb = |n: u64| n * 1024 * 1024;
        let basic_motherboard_pc = vec![
            GpuAdapter {
                device_id: 0,
                name: "Intel(R) UHD Graphics 630".into(),
                vendor_id: 0x8086,
                dedicated_vram_bytes: mb(128),
                is_software: false,
            },
            GpuAdapter {
                device_id: 1,
                name: "Microsoft Basic Render Driver".into(),
                vendor_id: MICROSOFT_VENDOR_ID,
                dedicated_vram_bytes: 0,
                is_software: true,
            },
        ];
        // Motherboard-only PC stays on CPU in Auto mode, and never picks software WARP even when forced.
        assert_eq!(
            select_gpu_adapter(&basic_motherboard_pc, GpuMode::Auto),
            None
        );
        assert_eq!(
            select_gpu_adapter(&basic_motherboard_pc, GpuMode::Force).map(|a| a.device_id),
            Some(0)
        );
        assert_eq!(
            select_gpu_adapter(&basic_motherboard_pc, GpuMode::Off),
            None
        );

        // AMD/Intel 2 GB BIOS UMA integrated GPU also stays on CPU in Auto mode.
        let uma_igpu = vec![GpuAdapter {
            device_id: 0,
            name: "AMD Radeon(TM) Graphics".into(),
            vendor_id: 0x1002,
            dedicated_vram_bytes: mb(2048),
            is_software: false,
        }];
        assert_eq!(select_gpu_adapter(&uma_igpu, GpuMode::Auto), None);

        // Dual-GPU PC (motherboard iGPU at index 0 + discrete RTX at index 1): picks index 1.
        let hybrid_pc = vec![
            GpuAdapter {
                device_id: 0,
                name: "Intel(R) UHD Graphics 770".into(),
                vendor_id: 0x8086,
                dedicated_vram_bytes: mb(128),
                is_software: false,
            },
            GpuAdapter {
                device_id: 1,
                name: "NVIDIA GeForce RTX 4060".into(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: mb(8192),
                is_software: false,
            },
            GpuAdapter {
                device_id: 2,
                name: "Microsoft Basic Render Driver".into(),
                vendor_id: MICROSOFT_VENDOR_ID,
                dedicated_vram_bytes: mb(16384),
                is_software: true,
            },
        ];
        let picked = select_gpu_adapter(&hybrid_pc, GpuMode::Auto).unwrap();
        assert_eq!(picked.device_id, 1);
        assert_eq!(picked.name, "NVIDIA GeForce RTX 4060");
    }
}

#[cfg(test)]
mod real_model {
    use super::*;

    /// Needs the downloaded model and library: `VOCALS_LIB`, `VOCALS_MODEL`, `VOCALS_INPUT`, `VOCALS_OUT` (raw f32 stereo)
    #[test]
    #[ignore]
    fn separate_a_real_recording() {
        let var = |n: &str| std::env::var(n).unwrap();
        let ready = Ready {
            library: var("VOCALS_LIB").into(),
            model: var("VOCALS_MODEL").into(),
        };
        let input = audio::decode(Path::new(&var("VOCALS_INPUT"))).unwrap();
        let t = std::time::Instant::now();
        let out = remove_vocals(&ready, &input, &mut |d, n| {
            eprintln!("chunk {}/{} at {:?}", d, n, t.elapsed())
        })
        .unwrap();
        let bytes: Vec<u8> = out.samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(var("VOCALS_OUT"), bytes).unwrap();
        eprintln!(
            "done in {:?}: {} frames at {} Hz",
            t.elapsed(),
            out.frames(),
            out.rate
        );
    }

    /// Downloads the pinned ONNX Runtime JAR, verifies its SHA-256, extracts the library, and loads it via `ort`.
    #[test]
    #[ignore]
    fn downloads_and_loads_runtime() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let runtime = RUNTIME.as_ref().unwrap();
        let archive = dir.path().join("onnxruntime-download.jar");
        let library = dir.path().join(runtime.file);
        rt.block_on(download(
            &http_client(),
            RUNTIME_URL,
            &archive,
            RUNTIME_SHA256,
            "ONNX Runtime",
            RUNTIME_BYTES,
            &|_, _| {},
        ))
        .unwrap();
        extract_member(&archive, runtime.member, &library).unwrap();
        init_runtime(&library).unwrap();
        ort::session::Session::builder().unwrap();
    }
}
