//! Performance colors.

use serde_json::Value;

use crate::py::Dict;
use crate::song::Song;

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

/// #RRGGBB as (r, g, b). Invalid strings return (0, 0, 0).
pub fn hex_to_rgb(color: &str) -> (u8, u8, u8) {
    if !is_hex_color(color) {
        return (0, 0, 0);
    }
    let c = |i: usize| u8::from_str_radix(&color[i..i + 2], 16).unwrap_or(0);
    (c(1), c(3), c(5))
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
}
