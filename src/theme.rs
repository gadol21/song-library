//! Performance colors.

use serde_json::Value;

use crate::py::Dict;
use crate::song::Song;

/// Default text background color for newly created songs (keep in sync with `DEFAULT_TEXT_BG_COLOR` in `app/ts/colors.ts`).
pub const DEFAULT_TEXT_BG_COLOR: &str = "#ffffff";

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub bg_color: String,
    pub text_color: String,
    pub title_color: String,
    /// A box drawn behind the text so it reads against the background; `None` = transparent
    pub text_bg_color: Option<String>,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            bg_color: "#0B1120".into(),    // Deep midnight
            text_color: "#FFFFFF".into(),  // High contrast white
            title_color: "#38BDF8".into(), // Vibrant sky
            text_bg_color: None,
        }
    }
}

pub fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Theme colors from a performance dict, falling back to defaults for missing or invalid values.
pub fn resolve_theme(source: Option<&Dict>) -> Theme {
    let mut theme = Theme::default();
    if let Some(src) = source {
        for (key, slot) in [
            ("bg_color", &mut theme.bg_color),
            ("text_color", &mut theme.text_color),
            ("title_color", &mut theme.title_color),
        ] {
            if let Some(Value::String(v)) = src.get(key) {
                if is_hex_color(v) {
                    *slot = v.to_uppercase();
                }
            }
        }
    }
    theme
}

impl Theme {
    /// The colors a song is shown in: its own `bg_color`, `text_color` and `title_color` where it has valid ones,
    /// otherwise these (the show's, or the defaults).
    pub fn for_song(&self, song: &Song) -> Theme {
        let mut theme = self.clone();
        for (own, slot) in [
            (&song.bg_color, &mut theme.bg_color),
            (&song.text_color, &mut theme.text_color),
            (&song.title_color, &mut theme.title_color),
        ] {
            if let Some(c) = own.as_deref().filter(|c| is_hex_color(c)) {
                *slot = c.to_uppercase();
            }
        }
        theme.text_bg_color = song
            .text_bg_color
            .as_deref()
            .filter(|c| is_hex_color(c))
            .map(str::to_uppercase);
        theme
    }
}

/// The karaoke highlight color: the song's `highlight_color` if it has a valid one, else gold for light text and crimson for
/// dark text (the sung words must stand out from the unsung ones on either kind of background).
pub fn highlight_color(song: &Song, text_color: &str) -> String {
    if let Some(c) = song.highlight_color.as_deref().filter(|c| is_hex_color(c)) {
        return c.to_uppercase();
    }
    let (r, g, b) = hex_to_rgb(text_color);
    let light = 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64 >= 128.0;
    (if light { "#FFD84D" } else { "#D81B60" }).into()
}

/// #RRGGBB as (r, g, b).
pub fn hex_to_rgb(color: &str) -> (u8, u8, u8) {
    let c = |i: usize| u8::from_str_radix(&color[i..i + 2], 16).unwrap_or(0);
    (c(1), c(3), c(5))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    ((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0)
}

fn next_unit_f64() -> f64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(1);
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(now_nanos);
    hasher.write_u64(seq);
    hasher.write_u32(std::process::id());
    ((hasher.finish() >> 11) as f64) / ((1u64 << 53) as f64)
}

/// Deterministic helper for [`random_dark_color`] taking a `[0, 1)` generator.
/// Keep in sync with `randomDarkColor` in `app/ts/colors.ts`.
pub fn random_dark_color_with(mut random: impl FnMut() -> f64) -> String {
    let h = random().rem_euclid(1.0) * 360.0;
    let s = 0.25 + random() * 0.55;
    let l = 0.12 + random() * 0.14;
    let (mut r, mut g, mut b) = hsl_to_rgb(h, s, l);
    let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
    if lum > 0.22 {
        let scale = 0.22 / lum;
        r *= scale;
        g *= scale;
        b *= scale;
    }
    let to_byte = |n: f64| n.round().clamp(0.0, 255.0) as u8;
    format!("#{:02x}{:02x}{:02x}", to_byte(r), to_byte(g), to_byte(b))
}

/// A randomized dark `#rrggbb` color (clearly dark across all hues, rich enough not to be plain black).
/// Matches `randomDarkColor` in `app/ts/colors.ts`.
pub fn random_dark_color() -> String {
    random_dark_color_with(next_unit_f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_song_can_set_its_own_colors() {
        let show = Theme::default();
        let mut song = Song::default();
        assert_eq!(show.for_song(&song), show);
        song.text_color = Some("#112233".into());
        song.bg_color = Some("#abcdef".into());
        let themed = show.for_song(&song);
        assert_eq!(
            (themed.text_color.as_str(), themed.bg_color.as_str()),
            ("#112233", "#ABCDEF")
        );
        assert_eq!(themed.title_color, show.title_color);
        song.text_color = Some("red".into());
        assert_eq!(show.for_song(&song).text_color, show.text_color);
    }

    #[test]
    fn the_text_background_is_transparent_unless_the_song_sets_one() {
        let show = Theme::default();
        let mut song = Song::default();
        assert_eq!(show.for_song(&song).text_bg_color, None);
        song.text_bg_color = Some("#102030".into());
        assert_eq!(
            show.for_song(&song).text_bg_color.as_deref(),
            Some("#102030")
        );
        song.text_bg_color = Some("nope".into());
        assert_eq!(show.for_song(&song).text_bg_color, None);
    }

    #[test]
    fn random_dark_color_always_picks_a_valid_genuinely_dark_color_across_all_hues() {
        for h in 0..24 {
            for s in [0.0, 0.5, 0.999] {
                for l in [0.0, 0.5, 0.999] {
                    let values = [h as f64 / 24.0, s, l];
                    let mut i = 0;
                    let color = random_dark_color_with(|| {
                        let v = values[i];
                        i += 1;
                        v
                    });
                    assert!(is_hex_color(&color), "expected #rrggbb, got {color}");
                    assert_eq!(color, color.to_lowercase());
                    let (r, g, b) = hex_to_rgb(&color);
                    let lum = (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
                    assert!(
                        (0.03..=0.23).contains(&lum),
                        "expected dark luminance for {color}, got {lum}"
                    );
                    let max_ch = r.max(g).max(b);
                    assert!(
                        (38..=125).contains(&max_ch),
                        "expected dark non-black channels for {color}, max was {max_ch}"
                    );
                }
            }
        }
    }

    #[test]
    fn random_dark_color_varies_across_calls_and_triggers_dark_text_highlight() {
        let seen: std::collections::HashSet<String> =
            (0..20).map(|_| random_dark_color()).collect();
        assert!(
            seen.len() > 5,
            "expected varied random colors, got only {}",
            seen.len()
        );
        for color in &seen {
            assert!(is_hex_color(color));
            assert_eq!(highlight_color(&Song::default(), color), "#D81B60");
        }
    }
}
