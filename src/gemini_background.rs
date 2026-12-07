//! AI-generated slide background: Gemini's image model paints a picture for a song from its title, artist and lyrics.
//!
//! The lyrics are shown as large text in the middle of the slide, so the prompt tells the model the text's color and
//! asks for a clear, sharp (never blurred) and uncluttered center with strong contrast against it (and no letters of its own). The picture is
//! cropped to 16:9 at 1920x1080 and stored as the song's `background.png` by the caller.

use serde_json::{json, Map, Value};

use crate::background;
use crate::gemini::{self, Client, GeminiError};
use crate::theme::hex_to_rgb;

/// Gemini's image generation model ("Nano Banana")
pub const IMAGE_MODEL: &str = "gemini-3.1-flash-image";

/// Price of the image model in USD per 1M tokens: (input, output). Output is where the picture is billed.
/// Given by the owner (October 2026); update here if Google changes it.
const INPUT_PRICE_PER_MILLION: f64 = 0.5;
const OUTPUT_PRICE_PER_MILLION: f64 = 60.0;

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
        "Create a background image for a presentation slide shown at a sing-along event, for the song \"{title}\"{by}.\n\
\n\
The slide is a wide 16:9 landscape. The song's lyrics will be displayed on top of the image as large text in the CENTER of the slide, in the color {color} ({shade}). Because of that:\n\
- The whole picture, the center included, must be sharp, crisp and in focus, like a clear high-resolution photograph or illustration. Do NOT blur, fog, haze or smear the center, and do not use a depth-of-field or soft-focus effect or a washed-out, faded or semi-transparent overlay there.\n\
- Keep the central area uncluttered, with no bright or busy elements: fill it with a clear, clean, simple continuation of the scene (open sky, calm water, a smooth wall, a gentle gradient, a quiet landscape) rather than a blur.\n\
- Do NOT put any text, letters, numbers, captions, signs, banners, frames, boxes or placeholder shapes in the center or anywhere else.\n\
- The picture must contrast strongly with the {color} text: make the image overall {tone}, and especially the center. Do not use {color}, or any {avoid} tones similar to it, in the center.\n\
- Put any richer detail, color and interest toward the edges and corners, like a vignette or frame.\n\
- Do NOT include any logos or watermarks.\n\
\n\
Make it an artistic, atmospheric picture that captures the mood, theme and imagery of the song and its lyrics.\n",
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

/// The request body: image output only, in a 16:9 frame.
pub fn build_request(prompt: &str) -> Value {
    json!({
        "contents": [{"parts": [{"text": prompt}], "role": "user"}],
        "generationConfig": {"responseModalities": ["IMAGE"], "imageConfig": {"aspectRatio": "16:9"}},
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

/// Cost of one request, with the same keys the other AI features report (so the page shows it the same way).
pub fn compute_cost(input_tokens: i64, output_tokens: i64) -> Map<String, Value> {
    let input_cost = input_tokens as f64 / 1_000_000.0 * INPUT_PRICE_PER_MILLION;
    let output_cost = output_tokens as f64 / 1_000_000.0 * OUTPUT_PRICE_PER_MILLION;
    let mut cost = Map::new();
    cost.insert("model".into(), json!(IMAGE_MODEL));
    cost.insert("input_tokens".into(), json!(input_tokens));
    cost.insert("output_tokens".into(), json!(output_tokens));
    cost.insert(
        "input_price_per_million".into(),
        json!(INPUT_PRICE_PER_MILLION),
    );
    cost.insert(
        "output_price_per_million".into(),
        json!(OUTPUT_PRICE_PER_MILLION),
    );
    cost.insert("input_cost_usd".into(), json!(input_cost));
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
/// as the model responds so refusals or invalid images still report their spend.
pub async fn generate_background_with_cost(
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
    let count = |k: &str| usage.get(k).and_then(Value::as_i64).unwrap_or(0);
    // Thinking tokens, if the model used any, are billed as output
    let output_tokens = count("candidatesTokenCount") + count("thoughtsTokenCount");
    let cost = compute_cost(count("promptTokenCount"), output_tokens);
    *incurred_cost = Some(cost.clone());

    let (_mime, b64) = find_image(&response).ok_or_else(|| GeminiError(why_no_image(&response)))?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.as_bytes())
        .map_err(|_| GeminiError("Gemini החזיר תמונה לא תקינה. נסה שוב.".into()))?;
    let png = background::normalize_to_png(&bytes)
        .map_err(|e| GeminiError(format!("לא ניתן לקרוא את התמונה ש-Gemini יצר: {}", e)))?;

    let mut out = Map::new();
    out.insert(
        "png_base64".into(),
        json!(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &png
        )),
    );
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
        assert!(!p.contains("Additional wishes"));
    }

    #[test]
    fn dark_text_asks_for_a_light_picture_and_extra_wishes_are_added() {
        let p = build_prompt("Song", "", "la", "a beach at dusk", "#101010");
        assert!(p.contains("light and soft") && p.contains("a beach at dusk"));
        assert!(!p.contains(" by "));
    }

    #[test]
    fn cost_matches_the_price_list() {
        // The test call: 316 input and 1,461 output tokens
        let c = compute_cost(316, 1461);
        let total = c["total_cost_usd"].as_f64().unwrap();
        assert!((total - 0.087_818).abs() < 1e-6, "{}", total);
        assert_eq!(c["output_price_per_million"], json!(60.0));
    }

    #[test]
    fn finds_the_image_part() {
        let r = json!({"candidates": [{"content": {"parts": [{"text": "x"}, {"inlineData": {"mimeType": "image/jpeg", "data": "QUJD"}}]}}]});
        assert_eq!(find_image(&r), Some(("image/jpeg".into(), "QUJD".into())));
        assert!(find_image(&json!({"candidates": []})).is_none());
    }
}
