//! AI-generated slide background: Gemini's image model paints a picture for a song from its title, artist and lyrics.
//!
//! The lyrics are shown as large text in the middle of the slide, so the prompt tells the model the text's color and
//! asks for a clear, sharp (never blurred) and uncluttered center with strong contrast against it (and no letters of its own). The picture is
//! kept at its native 16:9 2K resolution (`background.jpg` or `background.png`) for crisp PowerPoint slides and downscaled to 1920x1080 only for MP4 video export.

use serde_json::{json, Map, Value};

use crate::background;
use crate::gemini::{self, Client, GeminiError};
use crate::theme::hex_to_rgb;

/// Gemini's image generation model ("Nano Banana 3")
pub const IMAGE_MODEL: &str = "gemini-nano-banana-3";

/// Requested resolution tier (`"2K"` -> 2720x1530 at 16:9, avoiding upscaling to 1920x1080)
const IMAGE_SIZE: &str = "2K";

/// Paid-tier prices of `gemini-nano-banana-3` in USD per 1M tokens.
/// Source: https://ai.google.dev/gemini-api/docs/pricing
const INPUT_PRICE_PER_MILLION: f64 = 1.5;
const THINKING_PRICE_PER_MILLION: f64 = 7.5;
const OUTPUT_PRICE_PER_MILLION: f64 = 30.0;

/// Lyrics are cut to this many characters in the prompt (it only needs the mood and imagery)
const MAX_LYRICS_CHARS: usize = 2500;

fn is_light(hex: &str) -> bool {
    let (r, g, b) = hex_to_rgb(hex);
    0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64 >= 128.0
}

/// The prompt for the picture. `text_color` is the color (#RRGGBB) the lyrics will have on the slide.
pub fn build_prompt(
    title: &str,
    artist: &str,
    lyrics: &str,
    extra: &str,
    text_color: &str,
) -> String {
    let light = is_light(text_color);
    let (tone, avoid) = if light {
        (
            "dark or deep and muted (dark blues, purples, charcoal, deep greens, warm darks)",
            "light, bright or white",
        )
    } else {
        (
            "light and soft (pastels, cream, pale tints)",
            "dark or black",
        )
    };
    let lyrics: String = lyrics.trim().chars().take(MAX_LYRICS_CHARS).collect();
    let mut prompt = format!(
        "Create an artistic, painterly background illustration for a presentation slide shown at a sing-along event, for the song \"{title}\"{by}.\n\
\n\
Style (unless the user's additional wishes below request a different style, such as a photograph): a rich, expressive hand-painted / digital art illustration (painterly brushstrokes, storybook or album-cover aesthetic, stylized lighting and color harmony — NOT a realistic photograph).\n\
\n\
The slide is a wide 16:9 landscape. The song's lyrics will be displayed on top of the image as large text in the CENTER of the slide, in the color {color} ({shade}). Because of that:\n\
- The whole illustration, the center included, must be crisp, clear and cleanly rendered. Do NOT blur, fog, haze or smear the center, and do not use a depth-of-field or soft-focus effect or a washed-out, faded or semi-transparent overlay there.\n\
- Keep the central area uncluttered, with no bright or busy elements: fill it with a clear, clean, simple continuation of the painted scene (open sky, calm water, a smooth painted backdrop, a gentle gradient, a quiet landscape) rather than a blur.\n\
- Do NOT put any text, letters, numbers, captions, signs, banners, frames, boxes or placeholder shapes in the center or anywhere else.\n\
- The picture must contrast strongly with the {color} text: make the image overall {tone}, and especially the center. Do not use {color}, or any {avoid} tones similar to it, in the center.\n\
- Put any richer detail, color and interest toward the edges and corners, like a vignette or frame.\n\
- Do NOT include any logos or watermarks.\n\
\n\
Make it an artistic, atmospheric illustration that captures the mood, theme and imagery of the song and its lyrics.\n",
        title = title,
        by = if artist.trim().is_empty() { String::new() } else { format!(" by {}", artist.trim()) },
        color = text_color.to_uppercase(),
        shade = if light { "a light color" } else { "a dark color" },
        tone = tone,
        avoid = avoid,
    );
    if !lyrics.is_empty() {
        prompt.push_str(&format!(
            "\nThe song's lyrics, for inspiration:\n\"\"\"\n{}\n\"\"\"\n",
            lyrics
        ));
    }
    if !extra.trim().is_empty() {
        prompt.push_str(&format!(
            "\nAdditional wishes from the user (follow them as long as they do not conflict with the readability requirements above): {}\n",
            extra.trim()
        ));
    }
    prompt
}

/// The request body: 2K image output only, in a 16:9 frame.
pub fn build_request(prompt: &str) -> Value {
    json!({
        "contents": [{"parts": [{"text": prompt}], "role": "user"}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {"aspectRatio": "16:9", "imageSize": IMAGE_SIZE},
        },
    })
}

/// The first picture in the answer (mime type, base64 data).
fn find_image(response: &Value) -> Option<(String, String)> {
    let parts = response
        .get("candidates")?
        .get(0)?
        .get("content")?
        .get("parts")?
        .as_array()?;
    parts.iter().find_map(|p| {
        let data = p.get("inlineData").or_else(|| p.get("inline_data"))?;
        let b64 = data.get("data")?.as_str()?;
        let mime = data
            .get("mimeType")
            .or_else(|| data.get("mime_type"))
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        Some((mime.to_string(), b64.to_string()))
    })
}

fn why_no_image(response: &Value) -> String {
    if let Some(reason) = response
        .get("promptFeedback")
        .and_then(|f| f.get("blockReason"))
        .and_then(Value::as_str)
    {
        return format!(
            "Gemini סירב ליצור תמונה לבקשה הזו ({}). נסה לשנות את הבקשה הנוספת.",
            reason
        );
    }
    let candidate = response.get("candidates").and_then(|c| c.get(0));
    let finish = candidate
        .and_then(|c| c.get("finishReason"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let said = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    match (finish, said.trim()) {
        (_, text) if !text.is_empty() => format!("Gemini לא החזיר תמונה: {}", text),
        ("", _) | ("STOP", _) => "Gemini לא החזיר תמונה. נסה שוב.".into(),
        (reason, _) => format!(
            "Gemini לא החזיר תמונה ({}). נסה שוב או שנה את הבקשה.",
            reason
        ),
    }
}

/// Extract (input_tokens, image_output_tokens, thinking_and_text_tokens) from `usageMetadata`.
/// Image tokens are billed at the image-output rate; thinking and any non-image candidate tokens
/// are billed at the lower text/thinking rate.
fn token_counts(usage: &Value) -> (i64, i64, i64) {
    let count = |k: &str| usage.get(k).and_then(Value::as_i64).unwrap_or(0);
    let input_tokens = count("promptTokenCount");
    let candidates_tokens = count("candidatesTokenCount");
    let thoughts_tokens = count("thoughtsTokenCount");
    let image_from_details = usage
        .get("candidatesTokensDetails")
        .and_then(Value::as_array)
        .map(|details| {
            details
                .iter()
                .filter(|d| {
                    d.get("modality")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m.eq_ignore_ascii_case("IMAGE"))
                })
                .filter_map(|d| d.get("tokenCount").and_then(Value::as_i64))
                .sum::<i64>()
        })
        .filter(|&n| n > 0);
    let image_output_tokens = image_from_details.unwrap_or(candidates_tokens);
    let thinking_tokens = thoughts_tokens + (candidates_tokens - image_output_tokens).max(0);
    (input_tokens, image_output_tokens, thinking_tokens)
}

/// Cost of one request, with the same keys the other AI features report (so the page shows it the same way).
pub fn compute_cost(
    input_tokens: i64,
    image_output_tokens: i64,
    thinking_tokens: i64,
) -> Map<String, Value> {
    let input_cost = input_tokens as f64 / 1_000_000.0 * INPUT_PRICE_PER_MILLION;
    let image_cost = image_output_tokens as f64 / 1_000_000.0 * OUTPUT_PRICE_PER_MILLION;
    let thinking_cost = thinking_tokens as f64 / 1_000_000.0 * THINKING_PRICE_PER_MILLION;
    let output_cost = image_cost + thinking_cost;
    let mut cost = Map::new();
    cost.insert("model".into(), json!(IMAGE_MODEL));
    cost.insert("input_tokens".into(), json!(input_tokens));
    cost.insert("output_tokens".into(), json!(image_output_tokens));
    cost.insert("thinking_tokens".into(), json!(thinking_tokens));
    cost.insert(
        "input_price_per_million".into(),
        json!(INPUT_PRICE_PER_MILLION),
    );
    cost.insert(
        "output_price_per_million".into(),
        json!(OUTPUT_PRICE_PER_MILLION),
    );
    cost.insert(
        "thinking_price_per_million".into(),
        json!(THINKING_PRICE_PER_MILLION),
    );
    cost.insert("input_cost_usd".into(), json!(input_cost));
    cost.insert("thinking_cost_usd".into(), json!(thinking_cost));
    cost.insert("output_cost_usd".into(), json!(output_cost));
    cost.insert("total_cost_usd".into(), json!(input_cost + output_cost));
    cost
}

/// Generate a background. Returns {"png_base64", "cost"}: the picture as a 1920x1080 PNG, and what the request cost.
pub async fn generate_background(
    title: &str,
    artist: &str,
    lyrics: &str,
    extra: &str,
    text_color: &str,
) -> Result<Map<String, Value>, GeminiError> {
    generate_background_with_cost(title, artist, lyrics, extra, text_color, &mut None).await
}

/// Like [`generate_background`], also recording the Gemini token cost into `incurred_cost` as soon
/// as the model responds so refusals or invalid images still report their spend, and emitting
/// `telemetry::record_background_generation`.
pub async fn generate_background_with_cost(
    title: &str,
    artist: &str,
    lyrics: &str,
    extra: &str,
    text_color: &str,
    incurred_cost: &mut Option<Map<String, Value>>,
) -> Result<Map<String, Value>, GeminiError> {
    let started = std::time::Instant::now();
    let res =
        generate_background_inner(title, artist, lyrics, extra, text_color, incurred_cost).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    crate::telemetry::record_background_generation(
        title,
        artist,
        !extra.trim().is_empty(),
        text_color,
        elapsed_ms,
        incurred_cost.as_ref(),
        res.as_ref().map_err(|e| e.0.as_str()),
    );
    res
}

async fn generate_background_inner(
    title: &str,
    artist: &str,
    lyrics: &str,
    extra: &str,
    text_color: &str,
    incurred_cost: &mut Option<Map<String, Value>>,
) -> Result<Map<String, Value>, GeminiError> {
    let client = Client::new(gemini::api_key()?);
    let body = build_request(&build_prompt(title, artist, lyrics, extra, text_color));
    let response = client.generate_content_with(IMAGE_MODEL, &body).await?;
    let usage = response
        .get("usageMetadata")
        .cloned()
        .unwrap_or(Value::Null);
    let (input_tokens, image_output_tokens, thinking_tokens) = token_counts(&usage);
    let cost = compute_cost(input_tokens, image_output_tokens, thinking_tokens);
    *incurred_cost = Some(cost.clone());

    let (_mime, b64) = find_image(&response).ok_or_else(|| GeminiError(why_no_image(&response)))?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes())
        .map_err(|_| GeminiError("Gemini החזיר תמונה לא תקינה. נסה שוב.".into()))?;
    let (mime, image) = background::normalize_image(&bytes)
        .map_err(|e| GeminiError(format!("לא ניתן לקרוא את התמונה ש-Gemini יצר: {}", e)))?;

    let mut out = Map::new();
    out.insert(
        "png_base64".into(),
        json!(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &image
        )),
    );
    out.insert("mime_type".into(), json!(mime));
    out.insert("cost".into(), Value::Object(cost));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_names_the_text_color_and_the_center() {
        let p = build_prompt("הללו", "אהוד בנאי", "שורה אחת\nשורה שתיים", "", "#ffffff");
        assert!(
            p.contains("#FFFFFF")
                && p.contains("CENTER")
                && p.contains("הללו")
                && p.contains("שורה שתיים")
        );
        assert!(p.contains("dark or deep"));
        assert!(p.contains("painterly") && p.contains("NOT a realistic photograph"));
        assert!(!p.contains("Additional wishes"));
    }

    #[test]
    fn dark_text_asks_for_a_light_picture_and_extra_wishes_are_added() {
        let p = build_prompt("Song", "", "la", "a beach at dusk", "#101010");
        assert!(p.contains("light and soft") && p.contains("a beach at dusk"));
        assert!(!p.contains(" by "));
    }

    #[test]
    fn request_asks_for_2k_16_9_image() {
        let req = build_request("hello");
        assert_eq!(
            req["generationConfig"]["imageConfig"],
            json!({"aspectRatio": "16:9", "imageSize": "2K"})
        );
    }

    #[test]
    fn cost_matches_the_price_list() {
        // Real 2K call on gemini-nano-banana-3: 749 input, 1,680 image output, 1,299 thinking
        let usage = json!({
            "promptTokenCount": 749,
            "candidatesTokenCount": 1680,
            "thoughtsTokenCount": 1299,
            "candidatesTokensDetails": [{"modality": "IMAGE", "tokenCount": 1680}]
        });
        let (input, image, thinking) = token_counts(&usage);
        assert_eq!((input, image, thinking), (749, 1680, 1299));
        let c = compute_cost(input, image, thinking);
        let total = c["total_cost_usd"].as_f64().unwrap();
        // 749 * 1.5e-6 + 1680 * 30e-6 + 1299 * 7.5e-6 = 0.0011235 + 0.0504 + 0.0097425 = 0.061266
        assert!((total - 0.061_266).abs() < 1e-6, "{}", total);
        assert_eq!(c["model"], json!("gemini-nano-banana-3"));
        assert_eq!(c["output_price_per_million"], json!(30.0));
        assert_eq!(c["thinking_price_per_million"], json!(7.5));
        assert!((c["thinking_cost_usd"].as_f64().unwrap() - 0.009_742_5).abs() < 1e-6);
    }

    #[test]
    fn finds_the_image_part() {
        let r = json!({"candidates": [{"content": {"parts": [{"text": "x"}, {"inlineData": {"mimeType": "image/jpeg", "data": "QUJD"}}]}}]});
        assert_eq!(find_image(&r), Some(("image/jpeg".into(), "QUJD".into())));
        assert!(find_image(&json!({"candidates": []})).is_none());
    }
}
