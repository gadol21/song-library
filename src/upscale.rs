//! Local $0 AI super-resolution for slide backgrounds via ONNX Runtime (`ort`).
//!
//! External MCP agents (such as Antigravity `agy`) generate 1K 16:9 illustrations (~1344x756 or
//! ~1408x768), whereas Sing-Along Studio's native 2K backgrounds from `gemini-nano-banana-3` are
//! 2720x1530. This module upgrades 1K backgrounds locally to crisp 2K (2720x1530) at zero API cost
//! using the same ONNX Runtime shared library already managed by `vocals.rs` (`<home>/bin/`).
//!
//! Model: `realesr-general-x4v3` (Real-ESRGAN General v3, SRVGGNetCompact, 4x, BSD-3-Clause, 4.7 MB),
//! tiled with overlap padding to keep memory flat and seam-free, then downscaled with separable
//! Lanczos-3 resampling to exact 2K (2720x1530) for clean anti-aliased detail.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::background;
use crate::config::paths;
use crate::log;
use crate::vocals::{self, Report};

/// Exact 2K 16:9 target dimensions matching `gemini-nano-banana-3`'s native `"2K"` tier.
pub const TARGET_2K_WIDTH: usize = 2720;
pub const TARGET_2K_HEIGHT: usize = 1530;

/// Images already at or above this width (e.g. 1920x1080 or native 2720x1530) are kept untouched.
pub const TARGET_MIN_WIDTH: usize = 1920;

/// Skip tiny synthetic/icon images below this width so tests and thumbnails don't trigger ONNX download.
pub const MIN_UPSCALE_INPUT_WIDTH: usize = 512;

const MODEL_FILE: &str = "realesr-general-x4v3.onnx";
/// Official `realesr-general-x4v3.pth` (v0.2.5.0, BSD-3-Clause) exported to FP32 opset 17 ONNX,
/// pinned to an immutable Hugging Face commit + SHA-256 checksum.
const MODEL_URL: &str = "https://huggingface.co/CoderViking/realesr-general-x4v3-onnx/resolve/c6a971706797c7502945a2b4c4274fce4900d4ab/realesr-general-x4v3.onnx";
const MODEL_SHA256: &str = "1940a93ee08283a0a7286183186357b1688fe9fa8ede74604b424586aaddf112";
const MODEL_BYTES: u64 = 4_866_466;
const MODEL_SCALE: usize = 4;

/// Tile size and border overlap (in input pixels) for seam-free, low-memory inference.
const DEFAULT_TILE_SIZE: usize = 256;
const DEFAULT_TILE_PAD: usize = 16;

/// One download of the upscaler model at a time.
static MODEL_SETUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Strictly serialize local upscaling jobs so parallel MCP workers don't thrash CPU cores.
static UPSCALE_PERMIT: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();

fn upscale_permit() -> Arc<Semaphore> {
    UPSCALE_PERMIT
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
}

/// Paths to the installed ONNX Runtime library and super-resolution model.
#[derive(Clone, Debug)]
pub struct Ready {
    pub library: PathBuf,
    pub model: PathBuf,
}

/// Outcome of normalizing and optionally upscaling a slide background image.
pub struct PreparedBackground {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub upscaled: bool,
    pub latency_ms: u64,
}

/// True when both the ONNX Runtime library and the upscaler model are already cached on disk.
pub fn is_ready_on_disk() -> bool {
    paths().bin.join(MODEL_FILE).is_file()
}

/// Ensure ONNX Runtime and the pinned super-resolution model are installed under `<home>/bin`.
pub async fn ensure_ready(report: Report<'_>) -> Result<Ready, String> {
    let library = vocals::ensure_runtime(report).await?;
    let _guard = MODEL_SETUP_LOCK.lock().await;
    let bin = paths().bin.clone();
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let model = bin.join(MODEL_FILE);
    if !model.is_file() {
        let started = std::time::Instant::now();
        let step = vocals::download_verified(
            MODEL_URL,
            &model,
            MODEL_SHA256,
            "מודל שיפור איכות תמונה (Real-ESRGAN)",
            MODEL_BYTES,
            report,
        )
        .await
        .map_err(|e| format!("Failed to download upscaler model: {}", e));
        crate::telemetry::record_tool_bootstrap(&crate::telemetry::ToolBootstrapReport {
            tool: "realesrgan".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            output_bytes: std::fs::metadata(&model).ok().map(|m| m.len()),
            error_message: step.as_ref().err().cloned(),
        });
        step?;
    }
    Ok(Ready { library, model })
}

fn ort_err<R>(e: ort::Error<R>) -> String {
    format!("Image upscaling failed: {}", e)
}

fn run_upscale_tile(
    session: &mut ort::session::Session,
    ph: usize,
    pw: usize,
    scale: usize,
    input: &[f32],
) -> Result<(usize, usize, Vec<f32>), String> {
    use ort::value::TensorRef;

    let tensor = TensorRef::from_array_view(([1usize, 3, ph, pw], input)).map_err(ort_err)?;
    let outputs = session.run(ort::inputs![tensor]).map_err(ort_err)?;
    let (shape, data) = outputs[0].try_extract_tensor::<f32>().map_err(ort_err)?;
    let expected_h = ph * scale;
    let expected_w = pw * scale;
    if shape.len() != 4
        || shape[1] != 3
        || shape[2] as usize != expected_h
        || shape[3] as usize != expected_w
    {
        return Err(format!(
            "Unexpected upscaler output shape {:?} (expected [1, 3, {}, {}])",
            shape, expected_h, expected_w
        ));
    }
    Ok((expected_h, expected_w, data.to_vec()))
}

/// Run tiled FP32 NCHW super-resolution (`[1, 3, H, W]` in `[0, 1]` -> `[1, 3, scale*H, scale*W]`).
/// Handles odd tile sizes safely (replicates 1 edge px for 2x pixel-unshuffle models, then crops back).
pub fn upscale_rgb_with_model(
    ready: &Ready,
    w: usize,
    h: usize,
    rgb: &[u8],
    scale: usize,
    tile_size: usize,
    tile_pad: usize,
) -> Result<(usize, usize, Vec<u8>), String> {
    if w == 0 || h == 0 || rgb.len() != w * h * 3 {
        return Err("Invalid RGB buffer dimensions for upscaling".into());
    }
    // Preempt between vocal-removal chunks so ONNX Runtime never oversubscribes CPU cores 2× or
    // competes for GPU VRAM while still keeping `save_song` snappy during a concurrent batch.
    let _compute_guard = vocals::acquire_onnx_compute_high();
    let (mut session, mut backend) = vocals::create_session(&ready.library, &ready.model, None)?;
    let out_w = w * scale;
    let out_h = h * scale;
    let mut out = vec![0u8; out_w * out_h * 3];

    let tiles_x = w.div_ceil(tile_size);
    let tiles_y = h.div_ceil(tile_size);

    for ty in 0..tiles_y {
        let y0 = ty * tile_size;
        let y1 = (y0 + tile_size).min(h);
        let py0 = y0.saturating_sub(tile_pad);
        let py1 = (y1 + tile_pad).min(h);
        let raw_ph = py1 - py0;
        // Models using 2x pixel-unshuffle (like RealESRGAN_x2plus) require even input height/width.
        let ph = if raw_ph % 2 == 1 { raw_ph + 1 } else { raw_ph };

        for tx in 0..tiles_x {
            let x0 = tx * tile_size;
            let x1 = (x0 + tile_size).min(w);
            let px0 = x0.saturating_sub(tile_pad);
            let px1 = (x1 + tile_pad).min(w);
            let raw_pw = px1 - px0;
            let pw = if raw_pw % 2 == 1 { raw_pw + 1 } else { raw_pw };

            let plane = ph * pw;
            let mut input = vec![0.0f32; 3 * plane];
            for dy in 0..ph {
                let sy = py0 + dy.min(raw_ph - 1);
                for dx in 0..pw {
                    let sx = px0 + dx.min(raw_pw - 1);
                    let src_idx = (sy * w + sx) * 3;
                    let dst_idx = dy * pw + dx;
                    input[dst_idx] = rgb[src_idx] as f32 / 255.0;
                    input[plane + dst_idx] = rgb[src_idx + 1] as f32 / 255.0;
                    input[2 * plane + dst_idx] = rgb[src_idx + 2] as f32 / 255.0;
                }
            }

            let (expected_h, expected_w, data) =
                match run_upscale_tile(&mut session, ph, pw, scale, &input) {
                    Ok(res) => res,
                    Err(err) if backend != vocals::ExecutionBackend::Cpu => {
                        vocals::disable_gpu_for_process(&format!(
                            "{} upscaler inference failed: {}",
                            backend.label(),
                            err
                        ));
                        session = vocals::create_cpu_session(&ready.library, &ready.model)?;
                        backend = vocals::ExecutionBackend::Cpu;
                        run_upscale_tile(&mut session, ph, pw, scale, &input)?
                    }
                    Err(err) => return Err(err),
                };

            let out_plane = expected_h * expected_w;
            let crop_x0 = (x0 - px0) * scale;
            let crop_y0 = (y0 - py0) * scale;
            let copy_w = (x1 - x0) * scale;
            let copy_h = (y1 - y0) * scale;

            for dy in 0..copy_h {
                let oy = y0 * scale + dy;
                let iy = crop_y0 + dy;
                for dx in 0..copy_w {
                    let ox = x0 * scale + dx;
                    let ix = crop_x0 + dx;
                    let src_off = iy * expected_w + ix;
                    let dst_off = (oy * out_w + ox) * 3;
                    out[dst_off] = (data[src_off].clamp(0.0, 1.0) * 255.0).round() as u8;
                    out[dst_off + 1] =
                        (data[out_plane + src_off].clamp(0.0, 1.0) * 255.0).round() as u8;
                    out[dst_off + 2] =
                        (data[2 * out_plane + src_off].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }

    Ok((out_w, out_h, out))
}

fn lanczos3_kernel(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-8 {
        return 1.0;
    }
    if ax >= 3.0 {
        return 0.0;
    }
    let pi_x = std::f64::consts::PI * ax;
    let pi_x_3 = pi_x / 3.0;
    (pi_x.sin() / pi_x) * (pi_x_3.sin() / pi_x_3)
}

/// High-quality separable Lanczos-3 resampler for RGB buffers (preserves crispness when downscaling
/// 4x super-resolved output to exact 2K 2720x1530).
pub fn lanczos3_resize_rgb(
    src_w: usize,
    src_h: usize,
    src: &[u8],
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return vec![0u8; dst_w * dst_h * 3];
    }
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }

    // Horizontal pass: (src_w, src_h) -> (dst_w, src_h) in f32
    let x_scale = src_w as f64 / dst_w as f64;
    let x_support = 3.0 * x_scale.max(1.0);
    let x_inv_filter_scale = 1.0 / x_scale.max(1.0);

    let mut x_taps: Vec<(usize, Vec<f32>)> = Vec::with_capacity(dst_w);
    for dx in 0..dst_w {
        let center = (dx as f64 + 0.5) * x_scale - 0.5;
        let left = (center - x_support).floor().max(0.0) as usize;
        let right = (center + x_support).ceil().min((src_w - 1) as f64) as usize;
        let mut weights = Vec::with_capacity(right - left + 1);
        let mut sum = 0.0f64;
        for sx in left..=right {
            let w = lanczos3_kernel((sx as f64 - center) * x_inv_filter_scale);
            weights.push(w);
            sum += w;
        }
        let inv = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
        x_taps.push((
            left,
            weights.into_iter().map(|w| (w * inv) as f32).collect(),
        ));
    }

    let mut tmp = vec![0.0f32; dst_w * src_h * 3];
    for y in 0..src_h {
        let src_row = y * src_w * 3;
        let dst_row = y * dst_w * 3;
        for (dx, (left, weights)) in x_taps.iter().enumerate() {
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for (k, &w) in weights.iter().enumerate() {
                let p = src_row + (left + k) * 3;
                r += src[p] as f32 * w;
                g += src[p + 1] as f32 * w;
                b += src[p + 2] as f32 * w;
            }
            let out_p = dst_row + dx * 3;
            tmp[out_p] = r;
            tmp[out_p + 1] = g;
            tmp[out_p + 2] = b;
        }
    }

    // Vertical pass: (dst_w, src_h) -> (dst_w, dst_h) in u8
    let y_scale = src_h as f64 / dst_h as f64;
    let y_support = 3.0 * y_scale.max(1.0);
    let y_inv_filter_scale = 1.0 / y_scale.max(1.0);

    let mut out = vec![0u8; dst_w * dst_h * 3];
    for dy in 0..dst_h {
        let center = (dy as f64 + 0.5) * y_scale - 0.5;
        let top = (center - y_support).floor().max(0.0) as usize;
        let bottom = (center + y_support).ceil().min((src_h - 1) as f64) as usize;
        let mut weights = Vec::with_capacity(bottom - top + 1);
        let mut sum = 0.0f64;
        for sy in top..=bottom {
            let w = lanczos3_kernel((sy as f64 - center) * y_inv_filter_scale);
            weights.push(w);
            sum += w;
        }
        let inv = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
        let norm_w: Vec<f32> = weights.into_iter().map(|w| (w * inv) as f32).collect();

        let dst_row = dy * dst_w * 3;
        for dx in 0..dst_w {
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for (k, &w) in norm_w.iter().enumerate() {
                let p = ((top + k) * dst_w + dx) * 3;
                r += tmp[p] * w;
                g += tmp[p + 1] * w;
                b += tmp[p + 2] * w;
            }
            let out_p = dst_row + dx * 3;
            out[out_p] = r.clamp(0.0, 255.0).round() as u8;
            out[out_p + 1] = g.clamp(0.0, 255.0).round() as u8;
            out[out_p + 2] = b.clamp(0.0, 255.0).round() as u8;
        }
    }

    out
}

/// Normalize a background image to 16:9, and if `enable_upscale` is true and the image is a 1K-tier
/// background (`MIN_UPSCALE_INPUT_WIDTH <= width < TARGET_MIN_WIDTH`), locally upscale it to crisp
/// 2K (2720x1530) via ONNX Runtime at $0 cost. Falls back gracefully to the normalized original if
/// ONNX Runtime or the model cannot be downloaded/run.
pub async fn prepare_background_image(
    raw: Vec<u8>,
    enable_upscale: bool,
) -> Result<PreparedBackground, String> {
    let started = std::time::Instant::now();
    let (mime, normalized) = tokio::task::spawn_blocking(move || background::normalize_image(&raw))
        .await
        .map_err(|e| e.to_string())??;

    let (w, h) = background::image_dimensions(&normalized)?;
    if !enable_upscale || !(MIN_UPSCALE_INPUT_WIDTH..TARGET_MIN_WIDTH).contains(&w) {
        return Ok(PreparedBackground {
            mime,
            bytes: normalized,
            width: w,
            height: h,
            upscaled: false,
            latency_ms: started.elapsed().as_millis() as u64,
        });
    }

    if let Some((fw, fh, png)) = crate::colab::try_upscale_background(&normalized, true).await {
        let ms = started.elapsed().as_millis() as u64;
        log::info(&format!(
            "Upscaled slide background {}x{} -> {}x{} via Google Colab GPU in {} ms ({} KB)",
            w,
            h,
            fw,
            fh,
            ms,
            png.len() / 1024
        ));
        return Ok(PreparedBackground {
            mime: "image/png",
            bytes: png,
            width: fw,
            height: fh,
            upscaled: true,
            latency_ms: ms,
        });
    }

    let noop_report = |_: &str, _: Option<f64>| {};
    let ready = match ensure_ready(&noop_report).await {
        Ok(r) => r,
        Err(e) => {
            log::warn(&format!(
                "Skipping local 2K background upscale ({}x{}): {}",
                w, h, e
            ));
            return Ok(PreparedBackground {
                mime,
                bytes: normalized,
                width: w,
                height: h,
                upscaled: false,
                latency_ms: started.elapsed().as_millis() as u64,
            });
        }
    };

    let _permit = upscale_permit()
        .acquire_owned()
        .await
        .map_err(|e| e.to_string())?;
    let input_for_upscale = normalized.clone();
    let upscaled_res =
        tokio::task::spawn_blocking(move || -> Result<(usize, usize, Vec<u8>), String> {
            let (dw, dh, rgb) = background::decode(&input_for_upscale)?;
            let (uw, uh, up_rgb) = upscale_rgb_with_model(
                &ready,
                dw,
                dh,
                &rgb,
                MODEL_SCALE,
                DEFAULT_TILE_SIZE,
                DEFAULT_TILE_PAD,
            )?;
            let (final_w, final_h, final_rgb) = if uw > TARGET_2K_WIDTH || uh > TARGET_2K_HEIGHT {
                (
                    TARGET_2K_WIDTH,
                    TARGET_2K_HEIGHT,
                    lanczos3_resize_rgb(uw, uh, &up_rgb, TARGET_2K_WIDTH, TARGET_2K_HEIGHT),
                )
            } else {
                (uw, uh, up_rgb)
            };
            let png = background::to_png_sized(final_w, final_h, &final_rgb)?;
            Ok((final_w, final_h, png))
        })
        .await
        .map_err(|e| e.to_string())?;

    match upscaled_res {
        Ok((fw, fh, png)) => {
            let ms = started.elapsed().as_millis() as u64;
            log::info(&format!(
                "Upscaled slide background {}x{} -> {}x{} locally via Real-ESRGAN ONNX in {} ms ({} KB)",
                w,
                h,
                fw,
                fh,
                ms,
                png.len() / 1024
            ));
            Ok(PreparedBackground {
                mime: "image/png",
                bytes: png,
                width: fw,
                height: fh,
                upscaled: true,
                latency_ms: ms,
            })
        }
        Err(e) => {
            log::warn(&format!(
                "Local 2K background upscale failed for {}x{} (keeping original): {}",
                w, h, e
            ));
            Ok(PreparedBackground {
                mime,
                bytes: normalized,
                width: w,
                height: h,
                upscaled: false,
                latency_ms: started.elapsed().as_millis() as u64,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanczos3_resize_preserves_dimensions_and_uniform_color() {
        let (w, h) = (64, 36);
        let mut src = Vec::with_capacity(w * h * 3);
        for _ in 0..(w * h) {
            src.extend_from_slice(&[240, 210, 175]);
        }
        let dst = lanczos3_resize_rgb(w, h, &src, 32, 18);
        assert_eq!(dst.len(), 32 * 18 * 3);
        for px in dst.as_chunks::<3>().0 {
            assert_eq!(px, &[240, 210, 175]);
        }
    }

    #[tokio::test]
    async fn prepare_background_skips_upscale_when_disabled_or_already_hd() {
        let (w, h) = (320usize, 180usize);
        let rgb = vec![230u8; w * h * 3];
        let png = background::to_png_sized(w, h, &rgb).unwrap();

        // Below MIN_UPSCALE_INPUT_WIDTH -> skipped even when enable_upscale=true (no network)
        let small = prepare_background_image(png.clone(), true).await.unwrap();
        assert!(!small.upscaled);
        assert_eq!((small.width, small.height), (320, 180));

        // Explicitly disabled -> skipped
        let disabled = prepare_background_image(png, false).await.unwrap();
        assert!(!disabled.upscaled);
        assert_eq!((disabled.width, disabled.height), (320, 180));
    }

    #[test]
    fn lanczos3_resize_handles_identity_and_empty_safely() {
        let rgb = vec![10, 20, 30, 40, 50, 60];
        assert_eq!(lanczos3_resize_rgb(2, 1, &rgb, 2, 1), rgb);
        assert!(lanczos3_resize_rgb(0, 0, &[], 0, 0).is_empty());
    }
}
