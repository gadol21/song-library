//! Design tokens matching `app/static/css/style.css` across all three themes:
//! `original` (navy, cyan, gold), `dark` (neutral charcoal), and `light` (crisp white/grey).
//!
//! Kept platform-agnostic so `state.rs` and unit tests can inspect exact palette colors on
//! Linux and Windows, with a zero-cost `to_reactor()` conversion on Windows.

use crate::theme::{hex_to_rgb, is_hex_color};

/// Platform-agnostic ARGB color matching CSS tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbColor {
    pub a: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { a: 255, r, g, b }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { a, r, g, b }
    }

    pub const fn transparent() -> Self {
        Self {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        }
    }

    /// Parses `#RRGGBB` (or `#RGB`) into an opaque `RgbColor`, returning `fallback` on invalid input.
    pub fn from_hex(hex: &str, fallback: Self) -> Self {
        let trimmed = hex.trim();
        if is_hex_color(trimmed) {
            let (r, g, b) = hex_to_rgb(trimmed);
            return Self::rgb(r, g, b);
        }
        let s = trimmed.strip_prefix('#').unwrap_or(trimmed);
        if s.len() == 3 {
            let bytes: Vec<u8> = s
                .chars()
                .filter_map(|c| c.to_digit(16).map(|d| (d * 17) as u8))
                .collect();
            if bytes.len() == 3 {
                return Self::rgb(bytes[0], bytes[1], bytes[2]);
            }
        }
        fallback
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    #[cfg(windows)]
    pub const fn to_reactor(self) -> windows_reactor::Color {
        windows_reactor::Color::argb(self.a, self.r, self.g, self.b)
    }
}

/// Complete role-based color palette for Sing-Along Studio (`app/static/css/style.css`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub is_light: bool,

    // Surfaces
    pub bg: RgbColor,
    pub surface_muted: RgbColor,
    pub surface: RgbColor,
    pub surface_raised: RgbColor,
    pub surface_hover: RgbColor,
    pub field: RgbColor,
    pub fill: RgbColor,
    pub fill_strong: RgbColor,
    pub header_bg: RgbColor,
    pub nav_active: RgbColor,
    pub nav_active_text: RgbColor,
    pub overlay: RgbColor,

    // Borders
    pub border: RgbColor,
    pub border_strong: RgbColor,
    pub border_hover: RgbColor,

    // Text
    pub text: RgbColor,
    pub text_soft: RgbColor,
    pub text_secondary: RgbColor,
    pub text_muted: RgbColor,

    // Accents
    pub primary: RgbColor,
    pub primary_hover: RgbColor,
    pub on_primary: RgbColor,
    pub focus: RgbColor,
    pub ai: RgbColor,
    pub ai_soft: RgbColor,
    pub gold: RgbColor,
    pub gold_hover: RgbColor,

    // States
    pub success: RgbColor,
    pub success_soft: RgbColor,
    pub danger: RgbColor,
    pub danger_soft: RgbColor,
    pub danger_border: RgbColor,
    pub warning: RgbColor,
    pub warning_soft: RgbColor,
    pub warning_border: RgbColor,
}

impl Palette {
    /// Returns the exact CSS token palette for `"original"`, `"dark"`, or `"light"`.
    pub const fn for_theme(mode: &str) -> Self {
        match mode.as_bytes() {
            b"dark" => Self::dark(),
            b"light" => Self::light(),
            _ => Self::original(),
        }
    }

    /// `:root[data-theme="original"]` — navy, cyan (`#38bdf8`), gold (`#f59e0b`).
    pub const fn original() -> Self {
        Self {
            is_light: false,

            bg: RgbColor::rgb(0x0b, 0x0f, 0x19),
            surface_muted: RgbColor::rgb(0x0b, 0x0f, 0x19),
            surface: RgbColor::rgb(0x11, 0x18, 0x27),
            surface_raised: RgbColor::rgb(0x1f, 0x29, 0x37),
            surface_hover: RgbColor::rgb(0x37, 0x41, 0x51),
            field: RgbColor::rgb(0x0b, 0x0f, 0x19),
            fill: RgbColor::rgb(0x1f, 0x29, 0x37),
            fill_strong: RgbColor::rgb(0x37, 0x41, 0x51),
            header_bg: RgbColor::rgb(0x11, 0x18, 0x27),
            nav_active: RgbColor::rgb(0x38, 0xbd, 0xf8),
            nav_active_text: RgbColor::rgb(0x0b, 0x0f, 0x19),
            overlay: RgbColor::rgba(0, 0, 0, 204),

            border: RgbColor::rgb(0x37, 0x41, 0x51),
            border_strong: RgbColor::rgb(0x37, 0x41, 0x51),
            border_hover: RgbColor::rgb(0x4b, 0x55, 0x63),

            text: RgbColor::rgb(0xf9, 0xfa, 0xfb),
            text_soft: RgbColor::rgb(0xe5, 0xe7, 0xeb),
            text_secondary: RgbColor::rgb(0x9c, 0xa3, 0xaf),
            text_muted: RgbColor::rgb(0x6b, 0x72, 0x80),

            primary: RgbColor::rgb(0x38, 0xbd, 0xf8),
            primary_hover: RgbColor::rgb(0x0e, 0xa5, 0xe9),
            on_primary: RgbColor::rgb(0x0b, 0x0f, 0x19),
            focus: RgbColor::rgb(0x38, 0xbd, 0xf8),
            ai: RgbColor::rgb(0xa7, 0x8b, 0xfa),
            ai_soft: RgbColor::rgba(0xa7, 0x8b, 0xfa, 34),
            gold: RgbColor::rgb(0xf5, 0x9e, 0x0b),
            gold_hover: RgbColor::rgb(0xd9, 0x77, 0x06),

            success: RgbColor::rgb(0x10, 0xb9, 0x81),
            success_soft: RgbColor::rgba(0x10, 0xb9, 0x81, 32),
            danger: RgbColor::rgb(0xf8, 0x71, 0x71),
            danger_soft: RgbColor::rgba(0xef, 0x44, 0x44, 38),
            danger_border: RgbColor::rgba(0xef, 0x44, 0x44, 80),
            warning: RgbColor::rgb(0xf5, 0x9e, 0x0b),
            warning_soft: RgbColor::rgba(0xf5, 0x9e, 0x0b, 28),
            warning_border: RgbColor::rgb(0xf5, 0x9e, 0x0b),
        }
    }

    /// `:root[data-theme="dark"]` — neutral charcoal with pure white primary actions.
    pub const fn dark() -> Self {
        Self {
            is_light: false,

            bg: RgbColor::rgb(0x16, 0x16, 0x16),
            surface_muted: RgbColor::rgb(0x11, 0x11, 0x11),
            surface: RgbColor::rgb(0x22, 0x22, 0x22),
            surface_raised: RgbColor::rgb(0x2b, 0x2b, 0x2b),
            surface_hover: RgbColor::rgb(0x33, 0x33, 0x33),
            field: RgbColor::rgb(0x11, 0x11, 0x11),
            fill: RgbColor::rgb(0x30, 0x30, 0x30),
            fill_strong: RgbColor::rgb(0x3d, 0x3d, 0x3d),
            header_bg: RgbColor::rgba(0x16, 0x16, 0x16, 235),
            nav_active: RgbColor::rgb(0x3d, 0x3d, 0x3d),
            nav_active_text: RgbColor::rgb(0xff, 0xff, 0xff),
            overlay: RgbColor::rgba(0, 0, 0, 165),

            border: RgbColor::rgb(0x33, 0x33, 0x33),
            border_strong: RgbColor::rgb(0x45, 0x45, 0x45),
            border_hover: RgbColor::rgb(0x73, 0x73, 0x73),

            text: RgbColor::rgb(0xff, 0xff, 0xff),
            text_soft: RgbColor::rgb(0xf2, 0xf2, 0xf2),
            text_secondary: RgbColor::rgb(0xd0, 0xd0, 0xd0),
            text_muted: RgbColor::rgb(0xa3, 0xa3, 0xa3),

            primary: RgbColor::rgb(0xff, 0xff, 0xff),
            primary_hover: RgbColor::rgb(0xe0, 0xe0, 0xe0),
            on_primary: RgbColor::rgb(0x10, 0x10, 0x10),
            focus: RgbColor::rgb(0x6c, 0xb6, 0xff),
            ai: RgbColor::rgb(0xb8, 0xa4, 0xff),
            ai_soft: RgbColor::rgba(0xb8, 0xa4, 0xff, 34),
            gold: RgbColor::rgb(0xff, 0xd1, 0x66),
            gold_hover: RgbColor::rgb(0xf4, 0xb9, 0x3b),

            success: RgbColor::rgb(0x6e, 0xe7, 0xa0),
            success_soft: RgbColor::rgba(0x6e, 0xe7, 0xa0, 32),
            danger: RgbColor::rgb(0xff, 0x8a, 0x8a),
            danger_soft: RgbColor::rgba(0xff, 0x8a, 0x8a, 32),
            danger_border: RgbColor::rgba(0xff, 0x8a, 0x8a, 102),
            warning: RgbColor::rgb(0xff, 0xd1, 0x66),
            warning_soft: RgbColor::rgba(0xff, 0xd1, 0x66, 28),
            warning_border: RgbColor::rgba(0xff, 0xd1, 0x66, 90),
        }
    }

    /// `:root[data-theme="light"]` — white surfaces on light grey, near-black primary.
    pub const fn light() -> Self {
        Self {
            is_light: true,

            bg: RgbColor::rgb(0xf7, 0xf7, 0xf8),
            surface_muted: RgbColor::rgb(0xf7, 0xf7, 0xf8),
            surface: RgbColor::rgb(0xff, 0xff, 0xff),
            surface_raised: RgbColor::rgb(0xff, 0xff, 0xff),
            surface_hover: RgbColor::rgb(0xf0, 0xf0, 0xf2),
            field: RgbColor::rgb(0xff, 0xff, 0xff),
            fill: RgbColor::rgb(0xf0, 0xf0, 0xf2),
            fill_strong: RgbColor::rgb(0xe2, 0xe2, 0xe6),
            header_bg: RgbColor::rgba(0xff, 0xff, 0xff, 235),
            nav_active: RgbColor::rgb(0x18, 0x18, 0x1b),
            nav_active_text: RgbColor::rgb(0xff, 0xff, 0xff),
            overlay: RgbColor::rgba(0x0f, 0x0f, 0x11, 108),

            border: RgbColor::rgb(0xe2, 0xe2, 0xe6),
            border_strong: RgbColor::rgb(0xd0, 0xd0, 0xd6),
            border_hover: RgbColor::rgb(0xa1, 0xa1, 0xaa),

            text: RgbColor::rgb(0x18, 0x18, 0x1b),
            text_soft: RgbColor::rgb(0x3f, 0x3f, 0x46),
            text_secondary: RgbColor::rgb(0x71, 0x71, 0x7a),
            text_muted: RgbColor::rgb(0xa1, 0xa1, 0xaa),

            primary: RgbColor::rgb(0x18, 0x18, 0x1b),
            primary_hover: RgbColor::rgb(0x3f, 0x3f, 0x46),
            on_primary: RgbColor::rgb(0xff, 0xff, 0xff),
            focus: RgbColor::rgb(0x25, 0x63, 0xeb),
            ai: RgbColor::rgb(0x7c, 0x3a, 0xed),
            ai_soft: RgbColor::rgba(0x7c, 0x3a, 0xed, 24),
            gold: RgbColor::rgb(0xd9, 0x77, 0x06),
            gold_hover: RgbColor::rgb(0xb4, 0x53, 0x09),

            success: RgbColor::rgb(0x16, 0xa3, 0x4a),
            success_soft: RgbColor::rgb(0xf0, 0xfd, 0xf4),
            danger: RgbColor::rgb(0xdc, 0x26, 0x26),
            danger_soft: RgbColor::rgb(0xfe, 0xf2, 0xf2),
            danger_border: RgbColor::rgb(0xfe, 0xca, 0xca),
            warning: RgbColor::rgb(0xb4, 0x53, 0x09),
            warning_soft: RgbColor::rgb(0xff, 0xfb, 0xeb),
            warning_border: RgbColor::rgb(0xfd, 0xe6, 0x8a),
        }
    }
}

/// Curated stage color swatches for the Color Picker modal.
pub const COLOR_PRESETS: &[(&str, &str)] = &[
    ("#0f172a", "כחול לילה"),
    ("#09090b", "שחור פחם"),
    ("#1e1b4b", "אינדיגו עמוק"),
    ("#312e81", "סגול מלכותי"),
    ("#064e3b", "אזמרגד כהה"),
    ("#450a0a", "בורדו עמוק"),
    ("#ffffff", "לבן נקי"),
    ("#f8fafc", "לבן שלג"),
    ("#38bdf8", "תכלת ניאון"),
    ("#f59e0b", "זהב חם"),
    ("#fde047", "צהוב במה"),
    ("#a78bfa", "לבנדר"),
    ("#34d399", "מנטה"),
    ("#fb7185", "ורוד קורל"),
];
