//! Removing the singer's voice from a recording, so a version with a singer is all a song needs.
//!
//! The model is htdemucs (Meta's Hybrid Transformer Demucs, MIT) exported to ONNX by `adowu/htdemucs-onnx`: it takes a
//! 7.8 s stereo 44.1 kHz waveform and returns four stems (drums, bass, other, vocals); the spectrogram work is inside the
//! graph. The instrumental is drums + bass + other. Longer audio is cut in overlapping chunks that are blended with a
//! linear cross-fade, as the reference `infer.py` does. Compared with the PyTorch Demucs on a test song the output
//! differs by about -72 dB, and the loudness normalisation Demucs applies makes no difference.
//!
//! Like yt-dlp, the heavy parts are not in the program: ONNX Runtime (loaded at run time, so the exe stays one small
//! file) and the 316 MB model are downloaded on first use into `<home>/bin`, checked against pinned SHA-256 values.
//! The fp16-weights variant is half the size but takes ~45 s longer to load every time, so the fp32 file is used.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::audio::{self, Pcm};
use crate::config::paths;
use crate::log;

pub const SAMPLE_RATE: u32 = 44_100;
/// What the model takes: 7.8 s of stereo audio
const SEGMENT: usize = 343_980;
const OVERLAP: usize = SEGMENT / 4;

const MODEL_FILE: &str = "htdemucs.onnx";
/// Pinned to a commit of the Hugging Face repo, so the file cannot change under us
const MODEL_URL: &str = "https://huggingface.co/adowu/htdemucs-onnx/resolve/e6b688a9a9f977e2efaba79d0f18b9b0cfc606ea/htdemucs.onnx";
const MODEL_SHA256: &str = "68d0bf16428ef66e692cdff8a9ccf28f1ef3f69440d57e58605a4cc55fcc5e74";
const MODEL_BYTES: u64 = 316_446_953;

/// Official Microsoft ONNX Runtime package on Maven Central (a ZIP carrying the native libraries
/// for all supported desktop platforms; GitHub releases return 404 while microsoft/onnxruntime is private).
const RUNTIME_URL: &str = "https://repo1.maven.org/maven2/com/microsoft/onnxruntime/onnxruntime/1.28.0/onnxruntime-1.28.0.jar";
const RUNTIME_SHA256: &str = "3a9dc00bed7ee467ded8a257f99fc216570d385f8b06053570d33e9b5d7c7a37";
const RUNTIME_BYTES: u64 = 43_019_975;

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

/// True when both ONNX Runtime and the htdemucs model are already downloaded on disk.
pub fn is_ready_on_disk() -> bool {
    let Some(runtime) = RUNTIME.as_ref() else {
        return false;
    };
    let bin = &paths().bin;
    bin.join(runtime.file).is_file() && bin.join(MODEL_FILE).is_file()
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

/// Ensure the platform ONNX Runtime shared library is installed under `<home>/bin` (downloading if missing).
pub(crate) async fn ensure_runtime(report: Report<'_>) -> Result<PathBuf, String> {
    let runtime = RUNTIME
        .as_ref()
        .ok_or("רכיב ההרצה ONNX Runtime אינו נתמך במערכת ההפעלה הזו")?;
    let _guard = SETUP_LOCK.lock().await;
    let bin = paths().bin.clone();
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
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

/// The ONNX Runtime library and the model, downloading whichever is missing (about 360 MB the first time).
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
            "מודל הסרת השירה",
            MODEL_BYTES,
            report,
        )
        .await
        .map_err(|e| format!("הורדת מודל הסרת השירה נכשלה: {}", e));
        crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
            tool: "htdemucs".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            output_bytes: std::fs::metadata(&model).ok().map(|m| m.len()),
            error_message: step.as_ref().err().cloned(),
        });
        step?;
    }
    Ok(Ready { library, model })
}

static ORT_INIT: OnceLock<Result<(), String>> = OnceLock::new();

pub(crate) fn init_runtime(library: &Path) -> Result<(), String> {
    ORT_INIT
        .get_or_init(|| {
            ort::init_from(library)
                .map(|builder| {
                    builder.commit();
                })
                .map_err(|e| format!("טעינת רכיב ההרצה נכשלה: {}", e))
        })
        .clone()
}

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

/// Blend weight of each sample of a chunk: ramps up and down over the overlap, 1 in the middle
fn chunk_window() -> Vec<f32> {
    let mut w = vec![1.0f32; SEGMENT];
    for i in 0..OVERLAP {
        // Never exactly 0, so the very first and last samples of the audio are not lost
        let fade = (i + 1) as f32 / (OVERLAP + 1) as f32;
        w[i] = fade;
        w[SEGMENT - 1 - i] = fade;
    }
    w
}

/// One block of audio per channel
type Channels = Vec<Vec<f32>>;

/// Cut `channels` (equal lengths) into overlapping chunks of SEGMENT samples, run `model` on each (it returns the
/// instrumental of the chunk, SEGMENT samples per channel) and blend the results. `progress(done, total)` is called
/// after each chunk.
fn overlap_add(
    channels: &[Vec<f32>],
    model: &mut dyn FnMut(&[f32]) -> Result<Channels, String>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Channels, String> {
    let total = channels[0].len();
    let stride = SEGMENT - OVERLAP;
    let chunks = total.div_ceil(stride).max(1);
    let window = chunk_window();
    let mut out = vec![vec![0.0f32; total]; channels.len()];
    let mut weight = vec![0.0f32; total];
    for i in 0..chunks {
        let (start, end) = (i * stride, (i * stride + SEGMENT).min(total));
        let len = end - start;
        // Channel-major (2, SEGMENT), zero-padded at the end of the audio
        let mut input = vec![0.0f32; channels.len() * SEGMENT];
        for (c, samples) in channels.iter().enumerate() {
            input[c * SEGMENT..c * SEGMENT + len].copy_from_slice(&samples[start..end]);
        }
        let stems = model(&input)?;
        for (c, chunk) in stems.iter().enumerate() {
            for k in 0..len {
                out[c][start + k] += chunk[k] * window[k];
            }
        }
        for k in 0..len {
            weight[start + k] += window[k];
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

/// A loaded ONNX Runtime `htdemucs` session that can be reused across back-to-back songs in `vocal_queue`
/// (avoiding the ~15 s graph load/optimization cost on every song).
pub struct VocalSession {
    session: ort::session::Session,
    model_path: PathBuf,
}

impl VocalSession {
    pub fn model_path(&self) -> &Path {
        &self.model_path
    }
}

/// Load and optimize the `htdemucs` ONNX session (takes ~15 s). Call from a blocking thread.
pub fn load_session(ready: &Ready) -> Result<VocalSession, String> {
    use ort::session::{builder::GraphOptimizationLevel, Session};

    init_runtime(&ready.library)?;
    // Basic optimisation loads in 15 s; the full one takes 25 s and runs no faster
    let session = Session::builder()
        .map_err(ort_err)?
        .with_optimization_level(GraphOptimizationLevel::Level1)
        .map_err(ort_err)?
        .with_intra_threads(intra_threads())
        .map_err(ort_err)?
        .commit_from_file(&ready.model)
        .map_err(ort_err)?;
    Ok(VocalSession {
        session,
        model_path: ready.model.clone(),
    })
}

/// Run vocal removal using an already-loaded `VocalSession` (stereo, 44.1 kHz). Call from a blocking thread.
pub fn remove_vocals_with_session(
    vocal_session: &mut VocalSession,
    recording: &Pcm,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Pcm, String> {
    use ort::value::Tensor;

    let channels = to_model_input(recording);
    let mut run = |input: &[f32]| -> Result<Vec<Vec<f32>>, String> {
        let tensor = Tensor::from_array(([1usize, 2, SEGMENT], input.to_vec())).map_err(ort_err)?;
        let outputs = vocal_session
            .session
            .run(ort::inputs!["mix" => tensor])
            .map_err(ort_err)?;
        let (shape, data) = outputs["stems"]
            .try_extract_tensor::<f32>()
            .map_err(ort_err)?;
        if shape.len() != 4 || shape[1] != 4 || shape[2] != 2 || shape[3] as usize != SEGMENT {
            return Err(format!(
                "הסרת השירה נכשלה: פלט לא צפוי מהמודל ({:?})",
                shape
            ));
        }
        // Stems are [drums, bass, other, vocals]; the instrumental is the first three
        let stem = |s: usize, c: usize| &data[(s * 2 + c) * SEGMENT..(s * 2 + c + 1) * SEGMENT];
        Ok((0..2)
            .map(|c| {
                (0..SEGMENT)
                    .map(|k| stem(0, c)[k] + stem(1, c)[k] + stem(2, c)[k])
                    .collect()
            })
            .collect())
    };
    let instrumental = overlap_add(&channels, &mut run, progress)?;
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

/// The recording without its vocals (stereo, 44.1 kHz). Runs for a minute or two: call it from a blocking thread.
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

    #[test]
    fn chunks_blend_back_into_the_original() {
        // A "model" that returns what it is given: the blended result must equal the input, whatever the length
        for total in [1000usize, SEGMENT, SEGMENT + 5, 3 * SEGMENT + 123] {
            let left: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.001).sin()).collect();
            let right: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.002).cos()).collect();
            let mut calls = 0;
            let out = overlap_add(
                &[left.clone(), right.clone()],
                &mut |input: &[f32]| Ok(vec![input[..SEGMENT].to_vec(), input[SEGMENT..].to_vec()]),
                &mut |_, _| calls += 1,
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
            assert!(worst < 1e-4, "length {}: worst error {}", total, worst);
            assert_eq!(calls, total.div_ceil(SEGMENT - OVERLAP).max(1));
        }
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
