//! Declarative WinUI 3 UI built with Microsoft's `windows-reactor` crate, styled to match
//! Sing-Along Studio's CSS design system (`original`, `dark`, `light`) instead of stock
//! native grey chrome.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use windows_reactor::{
    Border, Button, CheckBox, Color, ColorPicker, Component, ComponentContext, ComponentTimer,
    CornerRadius, EncodedImage, FontWeight, Grid, GridLength, HorizontalAlignment, Image,
    InputSystemCursorShape, KeyEventInfo, Orientation, ProgressBar, ResourceOverrides,
    RoutedCallback, ScrollBarVisibility, ScrollViewer, Slider, StackPanel, Stretch, TextAlignment,
    TextBlock, TextBox, TextTrimming, TextWrapping, Thickness, VerticalAlignment, View,
    ViewContext, VirtualKey, WindowTheme, WindowVisuals,
};

use crate::song::{Bpm, Song};

use super::palette::{Palette, RgbColor, COLOR_PRESETS};
use super::state::{
    format_minutes_he, format_mm_ss, format_mm_ss_tenths, Action, ActiveModal, AppModel,
    ColorField, DeleteTarget, ExportTarget, KeyAction, SearchTarget, Tab,
};
use super::verses::flat_words;

const FONT_UI: &str = "Heebo, Segoe UI";
const FONT_MONO: &str = "Cascadia Mono, Consolas";

// ---------------------------------------------------------------------------
// Root Component
// ---------------------------------------------------------------------------

pub struct SingAlongApp {
    model: AppModel,
    _rt: tokio::runtime::Runtime,
    _tick_timer: ComponentTimer,
    last_fast_tick: bool,
}

impl Component for SingAlongApp {
    type Input = ();
    type Message = Action;

    fn create(_input: &Self::Input, context: &ComponentContext<Self>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let handle = rt.handle().clone();
        let model = AppModel::new(handle, true);
        let fast = model.needs_fast_tick();
        let delay = if fast {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(250)
        };
        let timer = context.set_timeout(delay, Action::Tick);
        Self {
            model,
            _rt: rt,
            _tick_timer: timer,
            last_fast_tick: fast,
        }
    }

    fn update(&mut self, message: Self::Message, context: &ComponentContext<Self>) {
        let is_tick = matches!(message, Action::Tick);
        self.model.dispatch(message);

        let fast = self.model.needs_fast_tick();
        if is_tick || fast != self.last_fast_tick {
            self.last_fast_tick = fast;
            let delay = if fast {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(250)
            };
            self._tick_timer = context.set_timeout(delay, Action::Tick);
        }
    }

    fn view(&self, _input: &Self::Input, context: &mut ViewContext<Self>) -> View {
        let p = self.model.palette();
        context.window_visuals(WindowVisuals::new().theme(if p.is_light {
            WindowTheme::Light
        } else {
            WindowTheme::Dark
        }));
        let title = if self.model.stage.open {
            format!("Sing-Along Studio — {}", self.model.stage.performance_name)
        } else {
            "Sing-Along Studio".to_string()
        };
        context.window_title(title);

        let sender = context.sender();
        let key_handler = RoutedCallback::new(move |ev: KeyEventInfo| -> bool {
            let mapped = match ev.key {
                VirtualKey::SPACE => Some(KeyAction::Space),
                VirtualKey::LEFT => Some(KeyAction::Left),
                VirtualKey::RIGHT => Some(KeyAction::Right),
                VirtualKey::UP => Some(KeyAction::Up),
                VirtualKey::DOWN => Some(KeyAction::Down),
                VirtualKey::PAGE_UP => Some(KeyAction::PageUp),
                VirtualKey::PAGE_DOWN => Some(KeyAction::PageDown),
                VirtualKey::ESCAPE => Some(KeyAction::Escape),
                _ => None,
            };
            if let Some(k) = mapped {
                let _ = sender.send(Action::KeyPress(k));
                // Consume Space/Escape/arrows on Live Stage; let TextBox handle typing elsewhere
                matches!(k, KeyAction::Escape)
            } else {
                false
            }
        });

        let mut layers: Vec<View> = Vec::with_capacity(4);
        if self.model.stage.open {
            layers.push(render_live_stage(&self.model, p, context));
        } else {
            layers.push(render_main_shell(&self.model, p, context));
        }

        if let Some(modal_view) = render_active_modal(&self.model, p, context) {
            layers.push(modal_view);
        }

        if let Some(toast) = &self.model.toast {
            layers.push(render_toast(toast.message.as_str(), toast.kind, p, context));
        }

        Border::new()
            .background(p.bg.to_reactor())
            .is_tab_stop(true)
            .on_preview_key_down(key_handler)
            .content(Grid::new().children(layers))
            .into()
    }
}

// ---------------------------------------------------------------------------
// Custom Sing-Along Studio Styled Primitives
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Secondary,
    Ghost,
    Ai,
    Danger,
    Gold,
}

fn app_button(
    label: &str,
    kind: BtnKind,
    p: Palette,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    app_button_sized(
        label,
        kind,
        p,
        13.5,
        Thickness::xy(14.0, 7.0),
        true,
        on_click,
        ctx,
    )
}

#[allow(clippy::too_many_arguments)]
fn app_button_sized(
    label: &str,
    kind: BtnKind,
    p: Palette,
    font_size: f64,
    padding: Thickness,
    enabled: bool,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    let (bg, bg_hover, fg, border, border_hover) = match kind {
        BtnKind::Primary => (
            p.primary.to_reactor(),
            p.primary_hover.to_reactor(),
            p.on_primary.to_reactor(),
            p.primary.to_reactor(),
            p.primary_hover.to_reactor(),
        ),
        BtnKind::Secondary => (
            p.fill.to_reactor(),
            p.surface_hover.to_reactor(),
            p.text.to_reactor(),
            p.border.to_reactor(),
            p.border_hover.to_reactor(),
        ),
        BtnKind::Ghost => (
            Color::transparent(),
            p.fill.to_reactor(),
            p.text_secondary.to_reactor(),
            Color::transparent(),
            p.border.to_reactor(),
        ),
        BtnKind::Ai => (
            p.ai_soft.to_reactor(),
            p.surface_hover.to_reactor(),
            p.ai.to_reactor(),
            p.ai.to_reactor(),
            p.ai.to_reactor(),
        ),
        BtnKind::Danger => (
            p.danger_soft.to_reactor(),
            p.danger_border.to_reactor(),
            p.danger.to_reactor(),
            p.danger_border.to_reactor(),
            p.danger.to_reactor(),
        ),
        BtnKind::Gold => (
            p.gold.to_reactor(),
            p.gold_hover.to_reactor(),
            Color::rgb(0x0b, 0x0f, 0x19),
            p.gold.to_reactor(),
            p.gold_hover.to_reactor(),
        ),
    };

    let overrides = ResourceOverrides::new()
        .set("ButtonBackground", bg)
        .set("ButtonBackgroundPointerOver", bg_hover)
        .set("ButtonBackgroundPressed", bg_hover)
        .set("ButtonForeground", fg)
        .set("ButtonForegroundPointerOver", fg)
        .set("ButtonForegroundPressed", fg)
        .set("ButtonBorderBrush", border)
        .set("ButtonBorderBrushPointerOver", border_hover)
        .set("ButtonBorderBrushPressed", border_hover)
        .set("ControlCornerRadius", CornerRadius::uniform(8.0));

    let sender = ctx.sender();
    Button::new()
        .background(bg)
        .padding(padding)
        .resource_overrides(overrides)
        .is_enabled(enabled)
        .content(
            TextBlock::new()
                .text(label)
                .font_family(FONT_UI)
                .font_size(font_size)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(fg),
        )
        .on_click(move || {
            let _ = sender.send(on_click());
        })
}

fn rtl_text(text: &str, size: f64, weight: FontWeight, color: RgbColor) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_family(FONT_UI)
        .font_size(size)
        .font_weight(weight)
        .foreground(color.to_reactor())
        .text_alignment(TextAlignment::Right)
        .text_wrapping(TextWrapping::Wrap)
}

fn card(p: Palette, padding: Thickness, content: impl Into<View>) -> Border {
    Border::new()
        .background(p.surface.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(12.0))
        .padding(padding)
        .content(content)
}

fn pill_badge(text: &str, bg: RgbColor, fg: RgbColor, border: RgbColor) -> Border {
    Border::new()
        .background(bg.to_reactor())
        .border_brush(border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(6.0))
        .padding(Thickness::xy(8.0, 3.0))
        .content(
            TextBlock::new()
                .text(text)
                .font_family(FONT_UI)
                .font_size(11.5)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(fg.to_reactor()),
        )
}

fn rtl_textbox(
    value: &str,
    placeholder: &str,
    p: Palette,
    ltr: bool,
    multiline: bool,
    on_change: impl Fn(String) -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> TextBox {
    let mut tb = TextBox::new()
        .text(value)
        .placeholder_text(placeholder)
        .text_alignment(if ltr {
            TextAlignment::Left
        } else {
            TextAlignment::Right
        })
        .accepts_return(multiline)
        .text_wrapping(if multiline {
            TextWrapping::Wrap
        } else {
            TextWrapping::NoWrap
        })
        .background(p.field.to_reactor())
        .border_brush(p.border_strong.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(8.0))
        .padding(Thickness::xy(10.0, 7.0))
        .on_text_changed(ctx.callback(move |s: Rc<str>| on_change(s.to_string())));
    if multiline {
        tb = tb.min_height(140.0);
    }
    tb
}

fn stage_image_frame(
    bmp: Option<&Arc<[u8]>>,
    placeholder: &str,
    height: f64,
    p: Palette,
) -> Border {
    let inner: View = if let Some(bytes) = bmp {
        Image::new()
            .source_data(EncodedImage::new(Arc::clone(bytes)))
            .stretch(Stretch::Uniform)
            .into()
    } else {
        TextBlock::new()
            .text(placeholder)
            .font_family(FONT_UI)
            .font_size(15.0)
            .foreground(p.text_muted.to_reactor())
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    };

    Border::new()
        .background(Color::rgb(0x05, 0x07, 0x0e))
        .border_brush(p.border_strong.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(12.0))
        .height(height)
        .content(inner)
}

// ---------------------------------------------------------------------------
// Main Application Shell (Top Header + Active Tab Content)
// ---------------------------------------------------------------------------

fn render_main_shell(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let content: View = match model.active_tab {
        Tab::Library => render_library_tab(model, p, ctx),
        Tab::Studio => render_studio_tab(model, p, ctx),
        Tab::Setlist => render_setlist_tab(model, p, ctx),
    };

    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .background(p.bg.to_reactor())
        .children((
            render_header(model, p, ctx).grid_row(0),
            Border::new()
                .grid_row(1)
                .padding(Thickness::xy(20.0, 16.0))
                .content(content),
        ))
        .into()
}

fn render_header(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> Border {
    // Left side: utility buttons + 3-way theme switcher
    let mut left_items: Vec<View> = Vec::new();
    if let Some(ver) = &model.update_banner.available_version {
        if !model.update_banner.dismissed {
            left_items.push(
                app_button_sized(
                    &format!("⬆ עדכון {ver}"),
                    BtnKind::Gold,
                    p,
                    12.0,
                    Thickness::xy(10.0, 5.0),
                    true,
                    || Action::InstallUpdate,
                    ctx,
                )
                .into(),
            );
        }
    }

    let theme_pill = |id: &'static str, label: &'static str| {
        let active = model.theme_mode == id;
        let kind = if active {
            BtnKind::Primary
        } else {
            BtnKind::Ghost
        };
        app_button_sized(
            label,
            kind,
            p,
            12.0,
            Thickness::xy(10.0, 5.0),
            true,
            move || Action::SetThemeMode(id.into()),
            ctx,
        )
    };

    let theme_group = Border::new()
        .background(p.fill.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(10.0))
        .padding(Thickness::uniform(3.0))
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(2.0)
                .children((
                    theme_pill("light", "בהיר"),
                    theme_pill("dark", "כהה"),
                    theme_pill("original", "מקורי"),
                )),
        );

    left_items.push(
        app_button_sized(
            "⚙",
            BtnKind::Ghost,
            p,
            14.0,
            Thickness::xy(9.0, 5.0),
            true,
            || Action::OpenSettings,
            ctx,
        )
        .into(),
    );
    left_items.push(
        app_button_sized(
            "?",
            BtnKind::Ghost,
            p,
            13.5,
            Thickness::xy(9.0, 5.0),
            true,
            || Action::OpenShortcutsHelp,
            ctx,
        )
        .into(),
    );
    left_items.push(theme_group.into());

    // Center: Main navigation tabs (RTL visual order: Setlist | Studio | Library)
    let nav_btn = |tab: Tab, label: &'static str| {
        let active = model.active_tab == tab;
        let bg = if active {
            p.nav_active.to_reactor()
        } else {
            Color::transparent()
        };
        let fg = if active {
            p.nav_active_text.to_reactor()
        } else {
            p.text_secondary.to_reactor()
        };
        let hover = if active {
            p.nav_active.to_reactor()
        } else {
            p.surface_hover.to_reactor()
        };
        let overrides = ResourceOverrides::new()
            .set("ButtonBackground", bg)
            .set("ButtonBackgroundPointerOver", hover)
            .set("ButtonBackgroundPressed", hover)
            .set("ButtonForeground", fg)
            .set("ButtonForegroundPointerOver", fg)
            .set("ButtonForegroundPressed", fg)
            .set("ButtonBorderBrush", Color::transparent())
            .set("ButtonBorderBrushPointerOver", Color::transparent())
            .set("ControlCornerRadius", CornerRadius::uniform(8.0));
        let sender = ctx.sender();
        Button::new()
            .background(bg)
            .padding(Thickness::xy(16.0, 7.0))
            .resource_overrides(overrides)
            .content(
                TextBlock::new()
                    .text(label)
                    .font_family(FONT_UI)
                    .font_size(14.0)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .foreground(fg),
            )
            .on_click(move || {
                let _ = sender.send(Action::SelectTab(tab));
            })
    };

    let nav_bar = Border::new()
        .background(p.fill.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(10.0))
        .padding(Thickness::uniform(4.0))
        .horizontal_alignment(HorizontalAlignment::Center)
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(4.0)
                .children((
                    nav_btn(Tab::Setlist, "רשימת הופעה"),
                    nav_btn(Tab::Studio, "עורך שיר"),
                    nav_btn(Tab::Library, "ספריית שירים"),
                )),
        );

    // Right: Brand logo & title
    let brand = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(10.0)
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .children((
                    TextBlock::new()
                        .text("Sing-Along Studio")
                        .font_family(FONT_UI)
                        .font_size(17.0)
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .foreground(p.primary.to_reactor())
                        .text_alignment(TextAlignment::Right),
                    TextBlock::new()
                        .text("אולפן קריוקי והופעות חי")
                        .font_family(FONT_UI)
                        .font_size(11.0)
                        .foreground(p.text_muted.to_reactor())
                        .text_alignment(TextAlignment::Right),
                )),
            Border::new()
                .background(p.primary.to_reactor())
                .corner_radius(CornerRadius::uniform(10.0))
                .width(36.0)
                .height(36.0)
                .content(
                    TextBlock::new()
                        .text("♪")
                        .font_size(19.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(p.on_primary.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
        ));

    Border::new()
        .background(p.header_bg.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::new(0.0, 0.0, 0.0, 1.0))
        .padding(Thickness::xy(20.0, 10.0))
        .content(
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto, GridLength::STAR])
                .column_spacing(12.0)
                .children((
                    StackPanel::new()
                        .grid_column(0)
                        .orientation(Orientation::Horizontal)
                        .spacing(6.0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children(left_items),
                    nav_bar
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                    brand.grid_column(2),
                )),
        )
}

// ---------------------------------------------------------------------------
// Library Tab
// ---------------------------------------------------------------------------

fn render_library_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    // Action toolbar (left: buttons, right: search + count)
    let mut actions: Vec<View> = vec![
        app_button("+ שיר חדש", BtnKind::Primary, p, || Action::NewSong, ctx).into(),
        app_button(
            "🎬 ייבוא וידאו",
            BtnKind::Secondary,
            p,
            || Action::OpenVideoImport,
            ctx,
        )
        .into(),
        app_button(
            "📄 ייבוא CSV",
            BtnKind::Secondary,
            p,
            || Action::OpenCsvImport,
            ctx,
        )
        .into(),
    ];
    if model.songs.is_empty() && model.library_search.trim().is_empty() {
        actions.push(
            app_button(
                "✨ טען שירים לדוגמה",
                BtnKind::Ai,
                p,
                || Action::SeedSample,
                ctx,
            )
            .into(),
        );
    }

    let search_box = rtl_textbox(
        &model.library_search,
        "חיפוש שיר לפי שם או אמן...",
        p,
        false,
        false,
        Action::SetLibrarySearch,
        ctx,
    )
    .width(320.0);

    let toolbar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(16.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 14.0))
        .children((
            StackPanel::new()
                .grid_column(0)
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children(actions),
            StackPanel::new()
                .grid_column(1)
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    pill_badge(
                        &format!("{} שירים", model.songs.len()),
                        p.fill,
                        p.text_secondary,
                        p.border,
                    ),
                    search_box,
                )),
        ));

    // Song grid (3 cards per row)
    let list_body: View = if model.songs.is_empty() {
        card(
            p,
            Thickness::uniform(40.0),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .children((
                    TextBlock::new()
                        .text(if model.library_search.trim().is_empty() {
                            "הספרייה ריקה עדיין"
                        } else {
                            "לא נמצאו שירים תואמים לחיפוש"
                        })
                        .font_family(FONT_UI)
                        .font_size(20.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(p.text.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center),
                    TextBlock::new()
                        .text("צור שיר חדש, ייבא וידאו מיוטיוב או טען שירי דוגמה כדי להתחיל.")
                        .font_family(FONT_UI)
                        .font_size(14.0)
                        .foreground(p.text_secondary.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(10.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .children((
                            app_button("+ שיר חדש", BtnKind::Primary, p, || Action::NewSong, ctx),
                            app_button(
                                "✨ שירים לדוגמה",
                                BtnKind::Ai,
                                p,
                                || Action::SeedSample,
                                ctx,
                            ),
                        )),
                )),
        )
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        let mut rows: Vec<View> = Vec::new();
        for chunk in model.songs.chunks(3) {
            let mut cols: Vec<View> = Vec::with_capacity(3);
            for (c_idx, song) in chunk.iter().enumerate() {
                // Fill right-to-left (column 2, 1, 0) for natural Hebrew reading order
                let col = (2 - c_idx) as i32;
                cols.push(render_song_card(song, p, ctx).grid_column(col).into());
            }
            rows.push(
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR, GridLength::STAR])
                    .column_spacing(14.0)
                    .children(cols)
                    .into(),
            );
        }
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(14.0)
                    .padding_or_margin_bottom()
                    .children(rows),
            )
            .into()
    };

    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .children((
            toolbar.grid_row(0),
            Border::new().grid_row(1).content(list_body),
        ))
        .into()
}

trait StackPanelExt {
    fn padding_or_margin_bottom(self) -> Self;
}
impl StackPanelExt for StackPanel {
    fn padding_or_margin_bottom(self) -> Self {
        self.margin(Thickness::new(0.0, 0.0, 0.0, 24.0))
    }
}

fn render_song_card(song: &Song, p: Palette, ctx: &ViewContext<SingAlongApp>) -> Border {
    let id_play = song.id.clone();
    let id_stage = song.id.clone();
    let id_edit = song.id.clone();
    let id_pptx = song.id.clone();
    let id_mp4 = song.id.clone();
    let id_del = song.id.clone();
    let title_del = song.title().to_string();

    let mut badges: Vec<View> = Vec::new();
    if let Some(dur) = song.duration {
        if dur > 0.0 {
            badges.push(pill_badge(&format_mm_ss(dur), p.fill, p.text_secondary, p.border).into());
        }
    }
    if let Bpm::Value(b) = song.bpm {
        badges.push(
            pill_badge(
                &format!("{} BPM", b.round() as i64),
                p.warning_soft,
                p.gold,
                p.warning_border,
            )
            .into(),
        );
    }
    if song.is_video() {
        badges.push(pill_badge("🎬 וידאו", p.ai_soft, p.ai, p.ai).into());
    } else if song.has_audio.unwrap_or(false) {
        badges.push(pill_badge("🎵 אודיו", p.success_soft, p.success, p.success).into());
    }
    let timed_count = song
        .verses
        .iter()
        .filter(|v| v.start_time.is_some())
        .count();
    if !song.verses.is_empty() {
        let lbl = if timed_count == song.verses.len() {
            format!("✓ {} בתים", song.verses.len())
        } else {
            format!("{}/{} מתוזמן", timed_count, song.verses.len())
        };
        badges.push(pill_badge(&lbl, p.fill, p.text_soft, p.border).into());
    }

    let accent_hex = song.title_color.as_deref().unwrap_or("#38bdf8");
    let accent = RgbColor::from_hex(accent_hex, p.primary);

    card(
        p,
        Thickness::uniform(14.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children((
                // Top accent stripe + title/artist
                Grid::new()
                    .columns([GridLength::STAR, GridLength::Pixel(4.0)])
                    .column_spacing(10.0)
                    .children((
                        StackPanel::new()
                            .grid_column(0)
                            .orientation(Orientation::Vertical)
                            .spacing(3.0)
                            .children((
                                TextBlock::new()
                                    .text(song.title())
                                    .font_family(FONT_UI)
                                    .font_size(16.5)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(p.text.to_reactor())
                                    .text_alignment(TextAlignment::Right)
                                    .text_trimming(TextTrimming::CharacterEllipsis)
                                    .max_lines(1),
                                TextBlock::new()
                                    .text(if song.artist().is_empty() {
                                        "ללא שם אמן"
                                    } else {
                                        song.artist()
                                    })
                                    .font_family(FONT_UI)
                                    .font_size(13.0)
                                    .foreground(p.text_secondary.to_reactor())
                                    .text_alignment(TextAlignment::Right)
                                    .text_trimming(TextTrimming::CharacterEllipsis)
                                    .max_lines(1),
                            )),
                        Border::new()
                            .grid_column(1)
                            .background(accent.to_reactor())
                            .corner_radius(CornerRadius::uniform(2.0)),
                    )),
                // Metadata badges
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children(badges),
                // Primary actions row
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children((
                        app_button_sized(
                            "🗑",
                            BtnKind::Danger,
                            p,
                            12.5,
                            Thickness::xy(9.0, 5.0),
                            true,
                            move || {
                                Action::OpenConfirmDelete(DeleteTarget::Song {
                                    id: id_del.clone(),
                                    title: title_del.clone(),
                                })
                            },
                            ctx,
                        ),
                        app_button_sized(
                            "MP4",
                            BtnKind::Ghost,
                            p,
                            11.5,
                            Thickness::xy(8.0, 5.0),
                            true,
                            move || Action::OpenVideoExport(ExportTarget::Song(id_mp4.clone())),
                            ctx,
                        ),
                        app_button_sized(
                            "PPTX",
                            BtnKind::Ghost,
                            p,
                            11.5,
                            Thickness::xy(8.0, 5.0),
                            true,
                            move || Action::OpenPptxExport(ExportTarget::Song(id_pptx.clone())),
                            ctx,
                        ),
                        app_button_sized(
                            "✏ עריכה",
                            BtnKind::Secondary,
                            p,
                            12.5,
                            Thickness::xy(10.0, 5.0),
                            true,
                            move || Action::EditSong(id_edit.clone()),
                            ctx,
                        ),
                        app_button_sized(
                            "🎤 במה",
                            BtnKind::Gold,
                            p,
                            12.5,
                            Thickness::xy(10.0, 5.0),
                            true,
                            move || Action::StartStageSingle(id_stage.clone()),
                            ctx,
                        ),
                        app_button_sized(
                            "▶ נגן",
                            BtnKind::Primary,
                            p,
                            12.5,
                            Thickness::xy(12.0, 5.0),
                            true,
                            move || Action::OpenQuickPreview(id_play.clone()),
                            ctx,
                        ),
                    )),
            )),
    )
}

// ---------------------------------------------------------------------------
// Studio Tab
// ---------------------------------------------------------------------------

fn render_studio_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let left_col = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .content(render_studio_left_column(model, p, ctx));

    let right_col = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .content(render_studio_right_column(model, p, ctx));

    Grid::new()
        .columns([GridLength::Star(1.15), GridLength::Star(1.0)])
        .column_spacing(18.0)
        .children((left_col.grid_column(0), right_col.grid_column(1)))
        .into()
}

fn render_studio_right_column(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> StackPanel {
    let st = &model.studio;

    // 1. Song details + Save/Reset bar
    let details_card = card(
        p,
        Thickness::uniform(16.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children((
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR])
                    .children((
                        StackPanel::new()
                            .grid_column(0)
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((
                                app_button("שיר חדש", BtnKind::Ghost, p, || Action::NewSong, ctx),
                                app_button(
                                    "💾 שמור שיר",
                                    BtnKind::Primary,
                                    p,
                                    || Action::StudioSave,
                                    ctx,
                                ),
                            )),
                        rtl_text(
                            if st.editing_id.is_some() {
                                "עריכת שיר"
                            } else {
                                "שיר חדש"
                            },
                            17.0,
                            FontWeight::BOLD,
                            p.text,
                        )
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                    )),
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR])
                    .column_spacing(10.0)
                    .children((
                        rtl_textbox(
                            &st.artist,
                            "שם האמן / מבצע",
                            p,
                            false,
                            false,
                            Action::StudioSetArtist,
                            ctx,
                        )
                        .grid_column(0),
                        rtl_textbox(
                            &st.title,
                            "שם השיר *",
                            p,
                            false,
                            false,
                            Action::StudioSetTitle,
                            ctx,
                        )
                        .grid_column(1),
                    )),
            )),
    );

    // 2. Audio source, YouTube, Mic & Vocal Removal
    let mut audio_rows: Vec<View> = vec![
        rtl_text("🎵 אודיו, יוטיוב והקלטה", 15.0, FontWeight::BOLD, p.text).into(),
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR])
            .column_spacing(8.0)
            .children((
                app_button_sized(
                    if st.busy_youtube {
                        "מוריד..."
                    } else {
                        "הורד"
                    },
                    BtnKind::Secondary,
                    p,
                    12.5,
                    Thickness::xy(12.0, 6.0),
                    !st.busy_youtube,
                    || Action::StudioDownloadYoutubeAudio,
                    ctx,
                )
                .grid_column(0),
                rtl_textbox(
                    &st.youtube_url,
                    "https://youtube.com/watch?v=...",
                    p,
                    true,
                    false,
                    Action::StudioSetYoutubeUrl,
                    ctx,
                )
                .grid_column(1),
            ))
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                app_button_sized(
                    "🎤 חפש זמר (AI)",
                    BtnKind::Ai,
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    true,
                    || Action::StudioOpenYoutubeSearch(SearchTarget::Singer),
                    ctx,
                ),
                app_button_sized(
                    "✨ חפש קריוקי (AI)",
                    BtnKind::Ai,
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    true,
                    || Action::StudioOpenYoutubeSearch(SearchTarget::Karaoke),
                    ctx,
                ),
                app_button_sized(
                    "📁 בחר קובץ אודיו",
                    BtnKind::Secondary,
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    true,
                    || Action::StudioPickAudioFile,
                    ctx,
                ),
            ))
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                app_button_sized(
                    if st.busy_vocals {
                        "מסיר שירה..."
                    } else {
                        "🔇 הסר שירה (AI)"
                    },
                    BtnKind::Secondary,
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    !st.busy_vocals && st.has_any_audio(),
                    || Action::StudioRunVocalRemoval,
                    ctx,
                ),
                app_button_sized(
                    if st.mic_recording {
                        "⏹ עצור הקלטה"
                    } else {
                        "⏺ הקלט מיקרופון"
                    },
                    if st.mic_recording {
                        BtnKind::Danger
                    } else {
                        BtnKind::Secondary
                    },
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    true,
                    || Action::StudioToggleMicRecord,
                    ctx,
                ),
                app_button_sized(
                    if st.mic_monitoring {
                        "כבה ניטור"
                    } else {
                        "🎙 בדוק מיקרופון"
                    },
                    BtnKind::Ghost,
                    p,
                    12.0,
                    Thickness::xy(10.0, 6.0),
                    true,
                    || Action::StudioToggleMicMonitor,
                    ctx,
                ),
            ))
            .into(),
    ];

    if st.mic_monitoring {
        audio_rows.push(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(4.0)
                .children((
                    rtl_text(
                        &format!("עוצמת מיקרופון: {}", st.mic_label),
                        12.0,
                        FontWeight::NORMAL,
                        p.text_secondary,
                    ),
                    ProgressBar::new()
                        .minimum(0.0)
                        .maximum(1.0)
                        .value(st.mic_level as f64),
                ))
                .into(),
        );
    }

    if st.busy_vocals {
        audio_rows.push(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(4.0)
                .children((
                    rtl_text(&st.vocals_status, 12.0, FontWeight::NORMAL, p.ai),
                    ProgressBar::new()
                        .minimum(0.0)
                        .maximum(1.0)
                        .value(st.vocals_progress),
                ))
                .into(),
        );
    }

    let audio_card = card(
        p,
        Thickness::uniform(16.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children(audio_rows),
    );

    // 3. Lyrics Card
    let lyrics_card = card(
        p,
        Thickness::uniform(16.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children((
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR])
                    .children((
                        app_button_sized(
                            if st.busy_ai_lyrics {
                                "מחפש מילים..."
                            } else {
                                "✨ מצא מילים (AI)"
                            },
                            BtnKind::Ai,
                            p,
                            12.0,
                            Thickness::xy(10.0, 5.0),
                            !st.busy_ai_lyrics,
                            || Action::StudioRunAiLyrics,
                            ctx,
                        )
                        .grid_column(0),
                        rtl_text(
                            "📝 מילות השיר (הפרד בתים בשורה ריקה)",
                            15.0,
                            FontWeight::BOLD,
                            p.text,
                        )
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                    )),
                rtl_textbox(
                    &st.lyrics_text,
                    "הדבק כאן את מילות השיר...\n\nבית שני...",
                    p,
                    false,
                    true,
                    Action::StudioSetLyrics,
                    ctx,
                ),
            )),
    );

    // 4. Stage Appearance & Colors Card
    let theme_btn = |id: &'static str, label: &'static str| {
        let active = st.theme == id;
        app_button_sized(
            label,
            if active {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            },
            p,
            12.0,
            Thickness::xy(11.0, 6.0),
            true,
            move || Action::StudioSetTheme(id.into()),
            ctx,
        )
    };

    let swatch_btn = |field: ColorField, hex: &str| {
        let col = RgbColor::from_hex(hex, p.fill);
        let sender = ctx.sender();
        Button::new()
            .background(p.fill.to_reactor())
            .padding(Thickness::xy(8.0, 5.0))
            .resource_overrides(
                ResourceOverrides::new()
                    .set("ButtonBackground", p.fill.to_reactor())
                    .set("ButtonBackgroundPointerOver", p.surface_hover.to_reactor())
                    .set("ButtonBorderBrush", p.border.to_reactor())
                    .set("ControlCornerRadius", CornerRadius::uniform(8.0)),
            )
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .children((
                        TextBlock::new()
                            .text(field.label_he())
                            .font_family(FONT_UI)
                            .font_size(11.5)
                            .foreground(p.text_soft.to_reactor())
                            .vertical_alignment(VerticalAlignment::Center),
                        Border::new()
                            .width(16.0)
                            .height(16.0)
                            .corner_radius(CornerRadius::uniform(4.0))
                            .background(col.to_reactor())
                            .border_brush(p.border_strong.to_reactor())
                            .border_thickness(Thickness::uniform(1.0)),
                    )),
            )
            .on_click(move || {
                let _ = sender.send(Action::StudioOpenColorPicker(field));
            })
    };

    let mut appearance_children: Vec<View> = vec![
        rtl_text("🎨 עיצוב הבמה והרקע", 15.0, FontWeight::BOLD, p.text).into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                theme_btn("ai", "✨ רקע AI"),
                theme_btn("spotlight", "זרקור"),
                theme_btn("aurora", "אורורה"),
                theme_btn("blank", "חלק"),
            ))
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                swatch_btn(ColorField::Highlight, &st.highlight_color),
                swatch_btn(ColorField::Title, &st.title_color),
                swatch_btn(ColorField::Text, &st.text_color),
                swatch_btn(ColorField::Bg, &st.bg_color),
            ))
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                app_button_sized(
                    "נקה תיבת טקסט",
                    BtnKind::Ghost,
                    p,
                    11.0,
                    Thickness::xy(8.0, 5.0),
                    !st.text_bg_color.is_empty(),
                    || Action::StudioClearTextBg,
                    ctx,
                ),
                swatch_btn(ColorField::TextBg, &st.text_bg_color),
                swatch_btn(ColorField::Light, &st.light_color),
                swatch_btn(ColorField::Glow, &st.glow_color),
            ))
            .into(),
    ];

    if st.theme == "ai" {
        appearance_children.push(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .children((
                    app_button_sized(
                        if st.busy_ai_bg {
                            "יוצר רקע..."
                        } else {
                            "✨ צור רקע"
                        },
                        BtnKind::Ai,
                        p,
                        12.0,
                        Thickness::xy(12.0, 6.0),
                        !st.busy_ai_bg,
                        || Action::StudioRunAiBackground,
                        ctx,
                    )
                    .grid_column(0),
                    rtl_textbox(
                        &st.ai_bg_prompt,
                        "תיאור רקע מותאם (אופציונלי)...",
                        p,
                        false,
                        false,
                        Action::StudioSetAiBgPrompt,
                        ctx,
                    )
                    .grid_column(1),
                ))
                .into(),
        );
    }

    let appearance_card = card(
        p,
        Thickness::uniform(16.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children(appearance_children),
    );

    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(14.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 24.0))
        .children((details_card, audio_card, lyrics_card, appearance_card))
}

fn render_studio_left_column(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> StackPanel {
    let st = &model.studio;

    // 1. Live 16:9 Karaoke Slide Preview
    let preview_card = card(
        p,
        Thickness::uniform(12.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children((
                stage_image_frame(
                    st.preview_bmp.as_ref(),
                    "תצוגה מקדימה של שקופית הקריוקי",
                    280.0,
                    p,
                ),
                // Transport slider + times
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                    .column_spacing(10.0)
                    .children((
                        TextBlock::new()
                            .grid_column(0)
                            .text(format_mm_ss(st.current_time))
                            .font_family(FONT_MONO)
                            .font_size(12.5)
                            .foreground(p.text_secondary.to_reactor())
                            .vertical_alignment(VerticalAlignment::Center),
                        Slider::new()
                            .grid_column(1)
                            .minimum(0.0)
                            .maximum(st.duration.max(1.0))
                            .value(st.current_time.clamp(0.0, st.duration.max(1.0)))
                            .step_frequency(0.1)
                            .on_value_changed(ctx.callback(Action::StudioSeek)),
                        TextBlock::new()
                            .grid_column(2)
                            .text(format_mm_ss(st.duration))
                            .font_family(FONT_MONO)
                            .font_size(12.5)
                            .foreground(p.text_muted.to_reactor())
                            .vertical_alignment(VerticalAlignment::Center),
                    )),
                // Transport & Sync toolbar
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children((
                        app_button_sized(
                            "✂ חיתוך",
                            if st.cut_enabled {
                                BtnKind::Gold
                            } else {
                                BtnKind::Ghost
                            },
                            p,
                            12.0,
                            Thickness::xy(10.0, 6.0),
                            st.duration > 0.0,
                            || Action::StudioToggleCut,
                            ctx,
                        ),
                        app_button_sized(
                            "🔍 תמלול",
                            BtnKind::Secondary,
                            p,
                            12.0,
                            Thickness::xy(10.0, 6.0),
                            st.pending_transcript.is_some(),
                            || Action::StudioOpenTranscriptReview,
                            ctx,
                        ),
                        app_button_sized(
                            if st.busy_auto_timing {
                                "מתזמן..."
                            } else {
                                "✨ תזמון אוטומטי"
                            },
                            BtnKind::Ai,
                            p,
                            12.0,
                            Thickness::xy(11.0, 6.0),
                            !st.busy_auto_timing,
                            || Action::StudioRunAutoTiming,
                            ctx,
                        ),
                        app_button_sized(
                            "⏱ סמן בית הבא",
                            BtnKind::Gold,
                            p,
                            12.5,
                            Thickness::xy(12.0, 6.0),
                            !st.verses.is_empty(),
                            || Action::StudioTapSync,
                            ctx,
                        ),
                        app_button_sized(
                            "⏮",
                            BtnKind::Secondary,
                            p,
                            13.0,
                            Thickness::xy(10.0, 6.0),
                            true,
                            || Action::StudioRewind,
                            ctx,
                        ),
                        app_button_sized(
                            if st.is_playing {
                                "⏸ השהה"
                            } else {
                                "▶ נגן"
                            },
                            BtnKind::Primary,
                            p,
                            12.5,
                            Thickness::xy(14.0, 6.0),
                            true,
                            || Action::StudioTogglePlay,
                            ctx,
                        ),
                    )),
            )),
    );

    let mut children: Vec<View> = vec![preview_card.into()];

    // Optional Audio Cut Card
    if st.cut_enabled {
        let cut_card = card(
            p,
            Thickness::uniform(12.0),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    rtl_text(
                        &format!(
                            "✂ חיתוך אודיו: {} — {} (אורך: {})",
                            format_mm_ss_tenths(st.cut.from),
                            format_mm_ss_tenths(st.cut.effective_to(st.duration)),
                            format_mm_ss_tenths(
                                (st.cut.effective_to(st.duration) - st.cut.from).max(0.0)
                            )
                        ),
                        13.5,
                        FontWeight::SEMI_BOLD,
                        p.gold,
                    ),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Right)
                        .children((
                            app_button_sized(
                                "שחזר מלא",
                                BtnKind::Ghost,
                                p,
                                12.0,
                                Thickness::xy(9.0, 5.0),
                                st.has_existing_full_audio,
                                || Action::StudioRestoreFullAudio,
                                ctx,
                            ),
                            app_button_sized(
                                "החל חיתוך",
                                BtnKind::Danger,
                                p,
                                12.0,
                                Thickness::xy(11.0, 5.0),
                                true,
                                || Action::StudioApplyCut,
                                ctx,
                            ),
                            app_button_sized(
                                "סוף כאן",
                                BtnKind::Secondary,
                                p,
                                12.0,
                                Thickness::xy(9.0, 5.0),
                                true,
                                || Action::StudioMarkCutToNow,
                                ctx,
                            ),
                            app_button_sized(
                                "התחלה כאן",
                                BtnKind::Secondary,
                                p,
                                12.0,
                                Thickness::xy(9.0, 5.0),
                                true,
                                || Action::StudioMarkCutFromNow,
                                ctx,
                            ),
                        )),
                )),
        );
        children.push(cut_card.into());
    }

    // 2. Verses & Timing Card
    let mut verse_views: Vec<View> = Vec::new();
    for (idx, v) in st.verses.iter().enumerate() {
        let is_active = st.active_verse == Some(idx);
        let is_selected = st.selected_verse == Some(idx);
        let ts_label = v
            .start_time
            .map(format_mm_ss_tenths)
            .unwrap_or_else(|| "--:--".into());

        let border_col = if is_active {
            p.primary
        } else if is_selected {
            p.gold
        } else {
            p.border
        };

        let mut row_items: Vec<View> = vec![
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .children((
                    StackPanel::new()
                        .grid_column(0)
                        .orientation(Orientation::Horizontal)
                        .spacing(4.0)
                        .children((
                            app_button_sized(
                                "✕",
                                BtnKind::Ghost,
                                p,
                                11.0,
                                Thickness::xy(6.0, 4.0),
                                true,
                                move || Action::StudioRemoveVerse(idx),
                                ctx,
                            ),
                            app_button_sized(
                                if is_selected {
                                    "סגור מילים"
                                } else {
                                    "מילים"
                                },
                                if is_selected {
                                    BtnKind::Gold
                                } else {
                                    BtnKind::Ghost
                                },
                                p,
                                11.0,
                                Thickness::xy(7.0, 4.0),
                                true,
                                move || {
                                    Action::StudioSelectVerse(if is_selected {
                                        None
                                    } else {
                                        Some(idx)
                                    })
                                },
                                ctx,
                            ),
                            app_button_sized(
                                "+0.2s",
                                BtnKind::Ghost,
                                p,
                                11.0,
                                Thickness::xy(6.0, 4.0),
                                v.start_time.is_some(),
                                move || Action::StudioNudgeVerse {
                                    verse_idx: idx,
                                    delta: 0.2,
                                },
                                ctx,
                            ),
                            app_button_sized(
                                "-0.2s",
                                BtnKind::Ghost,
                                p,
                                11.0,
                                Thickness::xy(6.0, 4.0),
                                v.start_time.is_some(),
                                move || Action::StudioNudgeVerse {
                                    verse_idx: idx,
                                    delta: -0.2,
                                },
                                ctx,
                            ),
                            app_button_sized(
                                "⏱",
                                BtnKind::Secondary,
                                p,
                                11.5,
                                Thickness::xy(7.0, 4.0),
                                true,
                                move || Action::StudioStampVerse(idx),
                                ctx,
                            ),
                            app_button_sized(
                                "▶",
                                BtnKind::Secondary,
                                p,
                                11.5,
                                Thickness::xy(7.0, 4.0),
                                v.start_time.is_some(),
                                move || Action::StudioJumpToVerse(idx),
                                ctx,
                            ),
                        )),
                    StackPanel::new()
                        .grid_column(1)
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Right)
                        .children((
                            pill_badge(&ts_label, p.fill, p.primary, p.border),
                            TextBlock::new()
                                .text(format!("#{}", idx + 1))
                                .font_family(FONT_MONO)
                                .font_size(12.0)
                                .foreground(p.text_muted.to_reactor())
                                .vertical_alignment(VerticalAlignment::Center),
                        )),
                ))
                .into(),
            rtl_text(v.text(), 13.5, FontWeight::NORMAL, p.text).into(),
        ];

        // Word-level timing fine-tuner when verse is expanded
        if is_selected {
            let words = flat_words(v);
            if words.is_empty() {
                row_items.push(
                    rtl_text(
                        "אין תזמון ברמת מילה לבית זה — הפעל תזמון אוטומטי לתזמון מילים.",
                        12.0,
                        FontWeight::NORMAL,
                        p.text_muted,
                    )
                    .into(),
                );
            } else {
                let mut w_rows: Vec<View> = Vec::new();
                for (w_idx, fw) in words.iter().enumerate() {
                    let wt = format_mm_ss_tenths(fw.start_time);
                    w_rows.push(
                        Grid::new()
                            .columns([GridLength::Auto, GridLength::STAR])
                            .column_spacing(8.0)
                            .children((
                                StackPanel::new()
                                    .grid_column(0)
                                    .orientation(Orientation::Horizontal)
                                    .spacing(4.0)
                                    .children((
                                        app_button_sized(
                                            "+0.1",
                                            BtnKind::Ghost,
                                            p,
                                            10.5,
                                            Thickness::xy(6.0, 3.0),
                                            true,
                                            move || Action::StudioNudgeWord {
                                                verse_idx: idx,
                                                word_idx: w_idx,
                                                delta: 0.1,
                                            },
                                            ctx,
                                        ),
                                        app_button_sized(
                                            "-0.1",
                                            BtnKind::Ghost,
                                            p,
                                            10.5,
                                            Thickness::xy(6.0, 3.0),
                                            true,
                                            move || Action::StudioNudgeWord {
                                                verse_idx: idx,
                                                word_idx: w_idx,
                                                delta: -0.1,
                                            },
                                            ctx,
                                        ),
                                        pill_badge(&wt, p.surface, p.text_secondary, p.border),
                                    )),
                                rtl_text(&fw.text, 12.5, FontWeight::SEMI_BOLD, p.text_soft)
                                    .grid_column(1)
                                    .vertical_alignment(VerticalAlignment::Center),
                            ))
                            .into(),
                    );
                }
                row_items.push(
                    Border::new()
                        .background(p.surface_muted.to_reactor())
                        .border_brush(p.border.to_reactor())
                        .border_thickness(Thickness::uniform(1.0))
                        .corner_radius(CornerRadius::uniform(8.0))
                        .padding(Thickness::uniform(8.0))
                        .content(
                            StackPanel::new()
                                .orientation(Orientation::Vertical)
                                .spacing(4.0)
                                .children(w_rows),
                        )
                        .into(),
                );
            }
        }

        verse_views.push(
            Border::new()
                .background(if is_active {
                    p.surface_raised.to_reactor()
                } else {
                    p.fill.to_reactor()
                })
                .border_brush(border_col.to_reactor())
                .border_thickness(Thickness::uniform(if is_active || is_selected {
                    1.5
                } else {
                    1.0
                }))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(10.0))
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(6.0)
                        .children(row_items),
                )
                .into(),
        );
    }

    let verses_card = card(
        p,
        Thickness::uniform(14.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(10.0)
            .children((
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR])
                    .children((
                        app_button_sized(
                            "+ הוסף בית",
                            BtnKind::Secondary,
                            p,
                            12.0,
                            Thickness::xy(10.0, 5.0),
                            true,
                            || Action::StudioAddVerse,
                            ctx,
                        )
                        .grid_column(0),
                        rtl_text(
                            &format!("⏱ בתים ותזמון ({})", st.verses.len()),
                            15.0,
                            FontWeight::BOLD,
                            p.text,
                        )
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                    )),
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children(verse_views),
            )),
    );
    children.push(verses_card.into());

    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(14.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 24.0))
        .children(children)
}

// ---------------------------------------------------------------------------
// Setlist / Performances Tab
// ---------------------------------------------------------------------------

fn render_setlist_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let sl = &model.setlist;

    // Top bar: performance switcher + actions
    let mut perf_pills: Vec<View> = Vec::new();
    for perf in &sl.performances {
        let id = perf
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = perf
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("הופעה")
            .to_string();
        let active = sl.editing_id.as_deref() == Some(id.as_str());
        perf_pills.push(
            app_button_sized(
                &name,
                if active {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                p,
                12.5,
                Thickness::xy(12.0, 6.0),
                true,
                move || Action::SetlistSelect(id.clone()),
                ctx,
            )
            .into(),
        );
    }

    let editing_id_pptx = sl.editing_id.clone();
    let editing_id_mp4 = sl.editing_id.clone();
    let editing_id_del = sl.editing_id.clone();
    let editing_name_del = sl.name.clone();

    let mut top_actions: Vec<View> = vec![
        app_button(
            "+ הופעה חדשה",
            BtnKind::Secondary,
            p,
            || Action::SetlistNew,
            ctx,
        )
        .into(),
        app_button(
            "🎤 הפעל הופעה",
            BtnKind::Gold,
            p,
            || Action::StartStageSetlist,
            ctx,
        )
        .into(),
    ];
    if let Some(pid) = editing_id_pptx {
        top_actions.push(
            app_button_sized(
                "PPTX",
                BtnKind::Secondary,
                p,
                12.5,
                Thickness::xy(10.0, 6.0),
                true,
                move || Action::OpenPptxExport(ExportTarget::Performance(pid.clone())),
                ctx,
            )
            .into(),
        );
    }
    if let Some(pid) = editing_id_mp4 {
        top_actions.push(
            app_button_sized(
                "MP4",
                BtnKind::Secondary,
                p,
                12.5,
                Thickness::xy(10.0, 6.0),
                true,
                move || Action::OpenVideoExport(ExportTarget::Performance(pid.clone())),
                ctx,
            )
            .into(),
        );
    }
    if let Some(pid) = editing_id_del {
        top_actions.push(
            app_button_sized(
                "🗑 מחק",
                BtnKind::Danger,
                p,
                12.5,
                Thickness::xy(10.0, 6.0),
                true,
                move || {
                    Action::OpenConfirmDelete(DeleteTarget::Performance {
                        id: pid.clone(),
                        name: editing_name_del.clone(),
                    })
                },
                ctx,
            )
            .into(),
        );
    }

    let top_bar = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR])
        .column_spacing(12.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 14.0))
        .children((
            StackPanel::new()
                .grid_column(0)
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children(top_actions),
            StackPanel::new()
                .grid_column(1)
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children(perf_pills),
        ));

    // Right column: Performance metadata + ordered songs
    let total_dur = model.setlist_total_duration();
    let mut setlist_rows: Vec<View> = Vec::new();
    let total_songs = sl.song_ids.len();
    for (idx, sid) in sl.song_ids.iter().enumerate() {
        let song = model.songs_by_id.get(sid);
        let title = song.map(|s| s.title()).unwrap_or("(שיר שנמחק)");
        let artist = song.map(|s| s.artist()).unwrap_or("");
        let dur_lbl = song
            .and_then(|s| s.duration)
            .map(format_mm_ss)
            .unwrap_or_default();
        let bpm_lbl = song.and_then(|s| match s.bpm {
            Bpm::Value(b) => Some(format!("{} BPM", b.round() as i64)),
            _ => None,
        });

        let mut meta: Vec<View> = Vec::new();
        if !dur_lbl.is_empty() {
            meta.push(pill_badge(&dur_lbl, p.surface, p.text_secondary, p.border).into());
        }
        if let Some(b) = bpm_lbl {
            meta.push(pill_badge(&b, p.warning_soft, p.gold, p.warning_border).into());
        }

        setlist_rows.push(
            Border::new()
                .background(p.fill.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::xy(12.0, 8.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                        .column_spacing(10.0)
                        .children((
                            StackPanel::new()
                                .grid_column(0)
                                .orientation(Orientation::Horizontal)
                                .spacing(4.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    app_button_sized(
                                        "✕",
                                        BtnKind::Danger,
                                        p,
                                        11.0,
                                        Thickness::xy(7.0, 4.0),
                                        true,
                                        move || Action::SetlistRemoveSong(idx),
                                        ctx,
                                    ),
                                    app_button_sized(
                                        "▼",
                                        BtnKind::Ghost,
                                        p,
                                        11.0,
                                        Thickness::xy(7.0, 4.0),
                                        idx + 1 < total_songs,
                                        move || Action::SetlistMoveSong { idx, delta: 1 },
                                        ctx,
                                    ),
                                    app_button_sized(
                                        "▲",
                                        BtnKind::Ghost,
                                        p,
                                        11.0,
                                        Thickness::xy(7.0, 4.0),
                                        idx > 0,
                                        move || Action::SetlistMoveSong { idx, delta: -1 },
                                        ctx,
                                    ),
                                )),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .children((
                                    rtl_text(title, 14.5, FontWeight::BOLD, p.text),
                                    rtl_text(artist, 12.0, FontWeight::NORMAL, p.text_secondary),
                                )),
                            StackPanel::new()
                                .grid_column(2)
                                .orientation(Orientation::Horizontal)
                                .spacing(6.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    StackPanel::new()
                                        .orientation(Orientation::Horizontal)
                                        .spacing(4.0)
                                        .children(meta),
                                    TextBlock::new()
                                        .text(format!("{}.", idx + 1))
                                        .font_family(FONT_MONO)
                                        .font_size(13.0)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(p.primary.to_reactor()),
                                )),
                        )),
                )
                .into(),
        );
    }

    let right_editor = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .content(card(
            p,
            Thickness::uniform(16.0),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(12.0)
                .children((
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .children((
                            app_button_sized(
                                "מיון לפי BPM",
                                BtnKind::Secondary,
                                p,
                                12.0,
                                Thickness::xy(10.0, 5.0),
                                total_songs > 1,
                                || Action::SetlistSortByBpm,
                                ctx,
                            )
                            .grid_column(0),
                            rtl_text(
                                &format!(
                                    "רשימת ההופעה ({total_songs} שירים · {})",
                                    format_minutes_he(total_dur)
                                ),
                                16.0,
                                FontWeight::BOLD,
                                p.text,
                            )
                            .grid_column(1)
                            .vertical_alignment(VerticalAlignment::Center),
                        )),
                    Grid::new()
                        .columns([GridLength::Star(0.7), GridLength::Star(1.3)])
                        .column_spacing(10.0)
                        .children((
                            rtl_textbox(
                                &sl.date,
                                "תאריך (למשל 2026-06-15)",
                                p,
                                false,
                                false,
                                Action::SetlistSetDate,
                                ctx,
                            )
                            .grid_column(0),
                            rtl_textbox(
                                &sl.name,
                                "שם ההופעה",
                                p,
                                false,
                                false,
                                Action::SetlistSetName,
                                ctx,
                            )
                            .grid_column(1),
                        )),
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(8.0)
                        .children(setlist_rows),
                )),
        ));

    // Left column: Searchable library picker
    let q = sl.picker_search.trim().to_lowercase();
    let mut picker_rows: Vec<View> = Vec::new();
    for song in &model.songs {
        if !q.is_empty()
            && !song.title().to_lowercase().contains(&q)
            && !song.artist().to_lowercase().contains(&q)
        {
            continue;
        }
        let sid = song.id.clone();
        picker_rows.push(
            Border::new()
                .background(p.fill.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(8.0))
                .padding(Thickness::xy(10.0, 7.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(8.0)
                        .children((
                            app_button_sized(
                                "+ הוסף",
                                BtnKind::Primary,
                                p,
                                12.0,
                                Thickness::xy(10.0, 4.0),
                                true,
                                move || Action::SetlistAddSong(sid.clone()),
                                ctx,
                            )
                            .grid_column(0),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .children((
                                    rtl_text(song.title(), 13.5, FontWeight::SEMI_BOLD, p.text),
                                    rtl_text(
                                        song.artist(),
                                        11.5,
                                        FontWeight::NORMAL,
                                        p.text_secondary,
                                    ),
                                )),
                        )),
                )
                .into(),
        );
    }

    let left_picker = card(
        p,
        Thickness::uniform(16.0),
        Grid::new()
            .rows([GridLength::Auto, GridLength::Auto, GridLength::STAR])
            .row_spacing(10.0)
            .children((
                rtl_text("הוסף שירים מהספרייה", 15.0, FontWeight::BOLD, p.text).grid_row(0),
                rtl_textbox(
                    &sl.picker_search,
                    "סנן שירים...",
                    p,
                    false,
                    false,
                    Action::SetlistSetPickerSearch,
                    ctx,
                )
                .grid_row(1),
                ScrollViewer::new()
                    .grid_row(2)
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Vertical)
                            .spacing(6.0)
                            .children(picker_rows),
                    ),
            )),
    );

    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .children((
            top_bar.grid_row(0),
            Grid::new()
                .grid_row(1)
                .columns([GridLength::Star(0.85), GridLength::Star(1.25)])
                .column_spacing(16.0)
                .children((left_picker.grid_column(0), right_editor.grid_column(1))),
        ))
        .into()
}

// ---------------------------------------------------------------------------
// Fullscreen Live Stage Overlay
// ---------------------------------------------------------------------------

fn render_live_stage(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let st = &model.stage;
    let song_title = st
        .current_song()
        .map(|s| s.title())
        .unwrap_or("Sing-Along Stage");
    let count_badge = if st.songs.len() > 1 {
        format!("{} / {}", st.song_index + 1, st.songs.len())
    } else {
        String::new()
    };

    let stage_visual: View = if let Some(bmp) = &st.frame_bmp {
        Image::new()
            .source_data(EncodedImage::new(Arc::clone(bmp)))
            .stretch(Stretch::Uniform)
            .into()
    } else {
        TextBlock::new()
            .text(song_title)
            .font_family(FONT_UI)
            .font_size(42.0)
            .font_weight(FontWeight::BOLD)
            .foreground(Color::rgb(0x38, 0xbd, 0xf8))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    };

    // Floating translucent control dock at bottom
    let dock = Border::new()
        .background(Color::argb(215, 11, 15, 25))
        .border_brush(Color::argb(70, 255, 255, 255))
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(14.0))
        .padding(Thickness::xy(18.0, 10.0))
        .margin(Thickness::new(24.0, 0.0, 24.0, 20.0))
        .vertical_alignment(VerticalAlignment::Bottom)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                        .column_spacing(12.0)
                        .children((
                            TextBlock::new()
                                .grid_column(0)
                                .text(format_mm_ss(st.current_time))
                                .font_family(FONT_MONO)
                                .font_size(12.5)
                                .foreground(Color::rgb(220, 225, 235))
                                .vertical_alignment(VerticalAlignment::Center),
                            Slider::new()
                                .grid_column(1)
                                .minimum(0.0)
                                .maximum(st.duration.max(1.0))
                                .value(st.current_time.clamp(0.0, st.duration.max(1.0)))
                                .step_frequency(0.1)
                                .on_value_changed(ctx.callback(Action::StageSeek)),
                            TextBlock::new()
                                .grid_column(2)
                                .text(format_mm_ss(st.duration))
                                .font_family(FONT_MONO)
                                .font_size(12.5)
                                .foreground(Color::rgb(160, 170, 185))
                                .vertical_alignment(VerticalAlignment::Center),
                        )),
                    Grid::new()
                        .columns([GridLength::STAR, GridLength::Auto, GridLength::STAR])
                        .children((
                            StackPanel::new()
                                .grid_column(0)
                                .orientation(Orientation::Horizontal)
                                .spacing(6.0)
                                .children((app_button_sized(
                                    "✕ יציאה (Esc)",
                                    BtnKind::Danger,
                                    p,
                                    12.5,
                                    Thickness::xy(12.0, 6.0),
                                    true,
                                    || Action::StageExit,
                                    ctx,
                                ),)),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .children((
                                    app_button_sized(
                                        "⏭ שיר הבא",
                                        BtnKind::Secondary,
                                        p,
                                        12.0,
                                        Thickness::xy(10.0, 6.0),
                                        st.song_index + 1 < st.songs.len(),
                                        || Action::StageStepSong(1),
                                        ctx,
                                    ),
                                    app_button_sized(
                                        "בית הבא",
                                        BtnKind::Ghost,
                                        p,
                                        12.0,
                                        Thickness::xy(9.0, 6.0),
                                        !st.is_video_song,
                                        || Action::StageStepVerse(1),
                                        ctx,
                                    ),
                                    app_button_sized(
                                        if st.is_playing {
                                            "⏸ השהה"
                                        } else {
                                            "▶ נגן"
                                        },
                                        BtnKind::Primary,
                                        p,
                                        13.5,
                                        Thickness::xy(18.0, 7.0),
                                        true,
                                        || Action::StageTogglePlay,
                                        ctx,
                                    ),
                                    app_button_sized(
                                        "בית קודם",
                                        BtnKind::Ghost,
                                        p,
                                        12.0,
                                        Thickness::xy(9.0, 6.0),
                                        !st.is_video_song,
                                        || Action::StageStepVerse(-1),
                                        ctx,
                                    ),
                                    app_button_sized(
                                        "⏮ שיר קודם",
                                        BtnKind::Secondary,
                                        p,
                                        12.0,
                                        Thickness::xy(10.0, 6.0),
                                        st.song_index > 0,
                                        || Action::StageStepSong(-1),
                                        ctx,
                                    ),
                                )),
                            StackPanel::new()
                                .grid_column(2)
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Right)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    TextBlock::new()
                                        .text(count_badge)
                                        .font_family(FONT_MONO)
                                        .font_size(12.5)
                                        .foreground(Color::rgb(56, 189, 248)),
                                    TextBlock::new()
                                        .text(song_title)
                                        .font_family(FONT_UI)
                                        .font_size(14.5)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(Color::rgb(249, 250, 251)),
                                )),
                        )),
                )),
        );

    Grid::new()
        .background(Color::rgb(0, 0, 0))
        .children((stage_visual, dock))
        .into()
}

// ---------------------------------------------------------------------------
// Modals & Toast
// ---------------------------------------------------------------------------

fn modal_shell(
    title: &str,
    width: f64,
    p: Palette,
    body: impl Into<View>,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let dialog = Border::new()
        .background(p.surface.to_reactor())
        .border_brush(p.border_strong.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(14.0))
        .padding(Thickness::uniform(20.0))
        .width(width)
        .max_height(740.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::STAR])
                .row_spacing(14.0)
                .children((
                    Grid::new()
                        .grid_row(0)
                        .columns([GridLength::Auto, GridLength::STAR])
                        .children((
                            app_button_sized(
                                "✕",
                                BtnKind::Ghost,
                                p,
                                13.0,
                                Thickness::xy(9.0, 4.0),
                                true,
                                || Action::CloseModal,
                                ctx,
                            )
                            .grid_column(0),
                            rtl_text(title, 18.0, FontWeight::BOLD, p.text)
                                .grid_column(1)
                                .vertical_alignment(VerticalAlignment::Center),
                        )),
                    Border::new().grid_row(1).content(body),
                )),
        );

    Border::new()
        .background(p.overlay.to_reactor())
        .content(dialog)
        .into()
}

fn render_active_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> Option<View> {
    match model.modal {
        ActiveModal::None => None,
        ActiveModal::QuickPreview => Some(render_quick_preview_modal(model, p, ctx)),
        ActiveModal::VideoImport => Some(render_video_import_modal(model, p, ctx)),
        ActiveModal::CsvImport => Some(render_csv_import_modal(model, p, ctx)),
        ActiveModal::PptxExport => Some(render_pptx_modal(model, p, ctx)),
        ActiveModal::VideoExport => Some(render_video_export_modal(model, p, ctx)),
        ActiveModal::YoutubeSearch => Some(render_youtube_search_modal(model, p, ctx)),
        ActiveModal::ColorPicker => Some(render_color_picker_modal(model, p, ctx)),
        ActiveModal::TranscriptReview => Some(render_transcript_review_modal(model, p, ctx)),
        ActiveModal::ConfirmDelete => Some(render_confirm_delete_modal(model, p, ctx)),
        ActiveModal::Settings => Some(render_settings_modal(model, p, ctx)),
        ActiveModal::ShortcutsHelp => Some(render_shortcuts_modal(p, ctx)),
    }
}

fn render_quick_preview_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let pv = &model.preview;
    let title = pv
        .song
        .as_ref()
        .map(|s| format!("תצוגה מקדימה — {}", s.title()))
        .unwrap_or_else(|| "תצוגה מקדימה".into());

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            stage_image_frame(pv.frame_bmp.as_ref(), "טוען תצוגה מקדימה...", 360.0, p),
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                .column_spacing(10.0)
                .children((
                    TextBlock::new()
                        .grid_column(0)
                        .text(format_mm_ss(pv.current_time))
                        .font_family(FONT_MONO)
                        .font_size(12.5)
                        .foreground(p.text_secondary.to_reactor())
                        .vertical_alignment(VerticalAlignment::Center),
                    Slider::new()
                        .grid_column(1)
                        .minimum(0.0)
                        .maximum(pv.duration.max(1.0))
                        .value(pv.current_time.clamp(0.0, pv.duration.max(1.0)))
                        .step_frequency(0.1)
                        .on_value_changed(ctx.callback(Action::PreviewSeek)),
                    TextBlock::new()
                        .grid_column(2)
                        .text(format_mm_ss(pv.duration))
                        .font_family(FONT_MONO)
                        .font_size(12.5)
                        .foreground(p.text_muted.to_reactor())
                        .vertical_alignment(VerticalAlignment::Center),
                )),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button("סגור", BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    app_button(
                        "🎤 מסך מלא מיידי",
                        BtnKind::Gold,
                        p,
                        || Action::PreviewToFullscreen,
                        ctx,
                    ),
                    app_button(
                        if pv.is_playing {
                            "⏸ השהה"
                        } else {
                            "▶ נגן"
                        },
                        BtnKind::Primary,
                        p,
                        || Action::PreviewTogglePlay,
                        ctx,
                    ),
                )),
        ));

    modal_shell(&title, 720.0, p, body, ctx)
}

fn render_video_import_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let vi = &model.video_import;
    let source_input: View = if vi.mode_youtube {
        rtl_textbox(
            &vi.youtube_url,
            "https://youtube.com/watch?v=...",
            p,
            true,
            false,
            Action::VideoImportSetYoutubeUrl,
            ctx,
        )
        .into()
    } else {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                rtl_text(
                    vi.local_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("לא נבחר קובץ"),
                    13.0,
                    FontWeight::NORMAL,
                    p.text_secondary,
                ),
                app_button(
                    "📁 בחר קובץ MP4",
                    BtnKind::Secondary,
                    p,
                    || Action::VideoImportPickLocalFile,
                    ctx,
                ),
            ))
            .into()
    };

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button(
                        "קובץ מהמחשב",
                        if !vi.mode_youtube {
                            BtnKind::Primary
                        } else {
                            BtnKind::Secondary
                        },
                        p,
                        || Action::VideoImportSetModeYoutube(false),
                        ctx,
                    ),
                    app_button(
                        "מיוטיוב",
                        if vi.mode_youtube {
                            BtnKind::Primary
                        } else {
                            BtnKind::Secondary
                        },
                        p,
                        || Action::VideoImportSetModeYoutube(true),
                        ctx,
                    ),
                )),
            source_input,
            rtl_textbox(
                &vi.title,
                "שם השיר (אופציונלי ליוטיוב)",
                p,
                false,
                false,
                Action::VideoImportSetTitle,
                ctx,
            ),
            rtl_textbox(
                &vi.artist,
                "שם האמן",
                p,
                false,
                false,
                Action::VideoImportSetArtist,
                ctx,
            ),
            rtl_text(&vi.status, 12.5, FontWeight::NORMAL, p.text_secondary),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button("ביטול", BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    app_button_sized(
                        if vi.busy {
                            "מייבא..."
                        } else {
                            "ייבא וידאו"
                        },
                        BtnKind::Primary,
                        p,
                        13.5,
                        Thickness::xy(16.0, 7.0),
                        !vi.busy,
                        || Action::VideoImportSubmit,
                        ctx,
                    ),
                )),
        ));

    modal_shell("🎬 ייבוא שיר וידאו", 520.0, p, body, ctx)
}

fn render_csv_import_modal(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let ci = &model.csv_import;
    let snap = ci.progress.lock().map(|g| g.clone()).unwrap_or_default();
    let frac = if snap.total > 0 {
        snap.index as f64 / snap.total as f64
    } else {
        0.0
    };

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            rtl_text(
                "בחר קובץ CSV עם עמודות שם שיר ואמן לייבוא אוטומטי מלא של ספרייה.",
                13.5,
                FontWeight::NORMAL,
                p.text_secondary,
            ),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    rtl_text(
                        &if ci.parsed_count > 0 {
                            format!("נמצאו {} שירים בקובץ", ci.parsed_count)
                        } else {
                            "לא נבחר קובץ".into()
                        },
                        13.0,
                        FontWeight::SEMI_BOLD,
                        p.text_soft,
                    ),
                    app_button(
                        "📁 בחר CSV",
                        BtnKind::Secondary,
                        p,
                        || Action::CsvImportPickFile,
                        ctx,
                    ),
                )),
            ProgressBar::new().minimum(0.0).maximum(1.0).value(frac),
            rtl_text(
                &format!(
                    "הושלמו: {} | דולגו: {} | שגיאות: {} | {}",
                    snap.imported, snap.skipped, snap.failed, snap.current_song
                ),
                12.5,
                FontWeight::NORMAL,
                p.text_secondary,
            ),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button("סגור", BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    app_button_sized(
                        if ci.busy {
                            "מייבא..."
                        } else {
                            "התחל ייבוא"
                        },
                        BtnKind::Primary,
                        p,
                        13.5,
                        Thickness::xy(16.0, 7.0),
                        !ci.busy && ci.file_path.is_some(),
                        || Action::CsvImportStart,
                        ctx,
                    ),
                )),
        ));

    modal_shell("📄 ייבוא שירים מ-CSV", 540.0, p, body, ctx)
}

fn render_pptx_modal(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let pm = &model.pptx_modal;
    let mut actions: Vec<View> =
        vec![app_button("סגור", BtnKind::Ghost, p, || Action::CloseModal, ctx).into()];
    if let Some(out) = pm.last_output.clone() {
        actions.push(
            app_button(
                "פתח בתיקייה",
                BtnKind::Secondary,
                p,
                move || Action::RevealExport(out.clone()),
                ctx,
            )
            .into(),
        );
    }
    actions.push(
        app_button_sized(
            if pm.busy {
                "מייצא..."
            } else {
                "ייצא PowerPoint"
            },
            BtnKind::Primary,
            p,
            13.5,
            Thickness::xy(16.0, 7.0),
            !pm.busy,
            || Action::PptxRunExport,
            ctx,
        )
        .into(),
    );

    let body =
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(12.0)
            .children((
                CheckBox::new()
                    .is_checked(pm.word_animation)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .content(rtl_text(
                        "הדגשת מילים מדורגת (קריוקי)",
                        13.5,
                        FontWeight::NORMAL,
                        p.text,
                    ))
                    .on_is_checked_changed(ctx.callback(|v: Option<bool>| {
                        Action::PptxSetWordAnimation(v.unwrap_or(false))
                    })),
                CheckBox::new()
                    .is_checked(pm.wait_for_click)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .content(rtl_text(
                        "המתן ללחיצה לפני כל שיר",
                        13.5,
                        FontWeight::NORMAL,
                        p.text,
                    ))
                    .on_is_checked_changed(ctx.callback(|v: Option<bool>| {
                        Action::PptxSetWaitForClick(v.unwrap_or(false))
                    })),
                rtl_text(&pm.status, 12.5, FontWeight::NORMAL, p.text_secondary),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children(actions),
            ));

    modal_shell("📊 ייצוא מצגת PowerPoint", 480.0, p, body, ctx)
}

fn render_video_export_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let ve = &model.video_export;
    let fps_btn = |fps: f64| {
        let active = (ve.fps - fps).abs() < 0.5;
        app_button_sized(
            &format!("{} FPS", fps as i32),
            if active {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            },
            p,
            12.5,
            Thickness::xy(12.0, 6.0),
            !ve.busy,
            move || Action::VideoExportSetFps(fps),
            ctx,
        )
    };

    let mut actions: Vec<View> =
        vec![app_button("סגור", BtnKind::Ghost, p, || Action::CloseModal, ctx).into()];
    if let Some(out) = ve.last_output.clone() {
        actions.push(
            app_button(
                "פתח בתיקייה",
                BtnKind::Secondary,
                p,
                move || Action::RevealExport(out.clone()),
                ctx,
            )
            .into(),
        );
    }
    actions.push(
        app_button_sized(
            if ve.busy {
                "מרנדר..."
            } else {
                "ייצא MP4"
            },
            BtnKind::Primary,
            p,
            13.5,
            Thickness::xy(16.0, 7.0),
            !ve.busy,
            || Action::VideoExportRun,
            ctx,
        )
        .into(),
    );

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            rtl_text("קצב פריימים (FPS):", 13.5, FontWeight::SEMI_BOLD, p.text),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((fps_btn(60.0), fps_btn(30.0), fps_btn(24.0))),
            ProgressBar::new()
                .minimum(0.0)
                .maximum(1.0)
                .value(model.video_export_fraction()),
            rtl_text(&ve.status, 12.5, FontWeight::NORMAL, p.text_secondary),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children(actions),
        ));

    modal_shell("🎬 ייצוא וידאו MP4", 500.0, p, body, ctx)
}

fn render_youtube_search_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let ys = &model.youtube_search;
    let title = match ys.target {
        SearchTarget::Karaoke => "✨ חיפוש קריוקי ביוטיוב",
        SearchTarget::Singer => "🎤 חיפוש הקלטת זמר ביוטיוב",
    };

    let mut result_views: Vec<View> = Vec::new();
    for (idx, pick) in ys.results.iter().enumerate() {
        result_views.push(
            Border::new()
                .background(p.fill.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(8.0))
                .padding(Thickness::uniform(10.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(10.0)
                        .children((
                            app_button_sized(
                                "בחר והורד",
                                BtnKind::Primary,
                                p,
                                12.0,
                                Thickness::xy(10.0, 5.0),
                                true,
                                move || Action::YoutubeSearchPick(idx),
                                ctx,
                            )
                            .grid_column(0),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .children((
                                    rtl_text(&pick.title, 13.5, FontWeight::SEMI_BOLD, p.text),
                                    rtl_text(
                                        &format!("{} · {}", pick.channel, pick.duration_label),
                                        11.5,
                                        FontWeight::NORMAL,
                                        p.text_secondary,
                                    ),
                                )),
                        )),
                )
                .into(),
        );
    }

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(10.0)
        .children((
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .children((
                    app_button_sized(
                        if ys.busy { "מחפש..." } else { "חפש" },
                        BtnKind::Primary,
                        p,
                        12.5,
                        Thickness::xy(14.0, 6.0),
                        !ys.busy,
                        || Action::YoutubeSearchRun,
                        ctx,
                    )
                    .grid_column(0),
                    rtl_textbox(
                        &ys.extra_query,
                        "הערה נוספת לחיפוש (למשל סולם נמוך / אקוסטי)...",
                        p,
                        false,
                        false,
                        Action::YoutubeSearchSetExtra,
                        ctx,
                    )
                    .grid_column(1),
                )),
            rtl_text(&ys.status, 12.5, FontWeight::NORMAL, p.text_secondary),
            ScrollViewer::new()
                .max_height(340.0)
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(8.0)
                        .children(result_views),
                ),
        ));

    modal_shell(title, 620.0, p, body, ctx)
}

fn render_color_picker_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let cp = &model.color_picker;

    let mut swatches: Vec<View> = Vec::new();
    for (hex, _name) in COLOR_PRESETS {
        let col = RgbColor::from_hex(hex, p.primary);
        let sender = ctx.sender();
        swatches.push(
            Border::new()
                .width(26.0)
                .height(26.0)
                .corner_radius(CornerRadius::uniform(6.0))
                .background(col.to_reactor())
                .border_brush(p.border_strong.to_reactor())
                .border_thickness(Thickness::uniform(1.5))
                .pointer_cursor(InputSystemCursorShape::Hand)
                .on_pointer_pressed(move |_| {
                    let _ = sender.send(Action::ColorPickerSetRgb(col));
                })
                .into(),
        );
    }

    let body =
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(12.0)
            .children((
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children(swatches),
                ColorPicker::new()
                    .color(cp.color.to_reactor())
                    .is_alpha_enabled(false)
                    .is_hex_input_visible(true)
                    .is_color_slider_visible(true)
                    .is_color_channel_text_input_visible(false)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .on_color_changed(ctx.callback(|c: Color| {
                        Action::ColorPickerSetRgb(RgbColor::rgb(c.r, c.g, c.b))
                    })),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children((
                        app_button("ביטול", BtnKind::Ghost, p, || Action::CloseModal, ctx),
                        app_button(
                            "החל צבע",
                            BtnKind::Primary,
                            p,
                            || Action::ColorPickerApply,
                            ctx,
                        ),
                    )),
            ));

    modal_shell(
        &format!("🎨 בחירת {}", cp.field.label_he()),
        460.0,
        p,
        body,
        ctx,
    )
}

fn render_transcript_review_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let tr = &model.transcript_review;
    let mut rows: Vec<View> = Vec::new();
    for (idx, entry) in tr.entries.iter().enumerate() {
        let differs = !entry.matched;
        if tr.filter_changed_only && !differs {
            continue;
        }
        let heard_lbl = if entry.heard.is_empty() {
            "לא זוהה".to_string()
        } else {
            format!("שמע: {}", entry.heard)
        };
        rows.push(
            Border::new()
                .background(if differs {
                    p.warning_soft.to_reactor()
                } else {
                    p.fill.to_reactor()
                })
                .border_brush(if differs {
                    p.warning_border.to_reactor()
                } else {
                    p.border.to_reactor()
                })
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(8.0))
                .padding(Thickness::xy(10.0, 6.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(8.0)
                        .children((
                            app_button_sized(
                                &heard_lbl,
                                BtnKind::Secondary,
                                p,
                                11.5,
                                Thickness::xy(9.0, 4.0),
                                !entry.heard.is_empty(),
                                move || Action::ReviewUseHeard(idx),
                                ctx,
                            )
                            .grid_column(0),
                            rtl_textbox(
                                &entry.edited,
                                "",
                                p,
                                false,
                                false,
                                move |text| Action::ReviewSetWordText { idx, text },
                                ctx,
                            )
                            .grid_column(1),
                        )),
                )
                .into(),
        );
    }

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(10.0)
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((app_button_sized(
                    if tr.filter_changed_only {
                        "הצג את כל המילים"
                    } else {
                        "הצג רק הבדלים"
                    },
                    BtnKind::Secondary,
                    p,
                    12.0,
                    Thickness::xy(10.0, 5.0),
                    true,
                    || Action::ReviewToggleChangedOnly,
                    ctx,
                ),)),
            ScrollViewer::new()
                .max_height(380.0)
                .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(6.0)
                        .children(rows),
                ),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button("ביטול", BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    app_button(
                        "החל תיקונים",
                        BtnKind::Primary,
                        p,
                        || Action::ReviewApply,
                        ctx,
                    ),
                )),
        ));

    modal_shell("🔍 בדיקת תמלול ומילים", 620.0, p, body, ctx)
}

fn render_confirm_delete_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let prompt = match &model.confirm_delete {
        Some(DeleteTarget::Song { title, .. }) => {
            format!("למחוק לצמיתות את השיר \"{title}\"?")
        }
        Some(DeleteTarget::Performance { name, .. }) => {
            format!("למחוק לצמיתות את ההופעה \"{name}\"?")
        }
        None => "לאשר מחיקה?".into(),
    };

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(14.0)
        .children((
            rtl_text(&prompt, 15.0, FontWeight::NORMAL, p.text),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    app_button("ביטול", BtnKind::Secondary, p, || Action::CloseModal, ctx),
                    app_button("🗑 מחק", BtnKind::Danger, p, || Action::ConfirmDelete, ctx),
                )),
        ));

    modal_shell("אישור מחיקה", 420.0, p, body, ctx)
}

fn render_settings_modal(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let paths = crate::config::paths();
    let key_status = if model.api_key_configured() {
        "✓ מוגדר ומוכן לשימוש"
    } else {
        "✕ לא מוגדר (הוסף GEMINI_API_KEY בקובץ .env)"
    };
    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(10.0)
        .children((
            rtl_text(
                &format!("תיקיית ספרייה: {}", paths.data.display()),
                13.0,
                FontWeight::NORMAL,
                p.text_soft,
            ),
            rtl_text(
                &format!("מפתח Gemini AI: {key_status}"),
                13.0,
                FontWeight::SEMI_BOLD,
                if model.api_key_configured() {
                    p.success
                } else {
                    p.warning
                },
            ),
            rtl_text(
                "מנוע ממשק: WinUI 3 (windows-reactor) · מנוע מדיה: Windows Media Foundation",
                12.5,
                FontWeight::NORMAL,
                p.text_secondary,
            ),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((app_button(
                    "סגור",
                    BtnKind::Primary,
                    p,
                    || Action::CloseModal,
                    ctx,
                ),)),
        ));

    modal_shell("⚙ הגדרות ומצב מערכת", 520.0, p, body, ctx)
}

fn render_shortcuts_modal(p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let items = [
        ("Space", "נגן / השהה (במה ותצוגה מקדימה)"),
        ("← / →", "קדימה / אחורה 5 שניות"),
        ("↑ / ↓", "בית קודם / בית הבא"),
        ("PageUp / PageDown", "שיר קודם / שיר הבא בהופעה"),
        ("Esc", "יציאה ממסך מלא או סגירת חלון"),
    ];
    let mut rows: Vec<View> = Vec::new();
    for (k, desc) in items {
        rows.push(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(12.0)
                .children((
                    pill_badge(k, p.fill, p.primary, p.border).grid_column(0),
                    rtl_text(desc, 13.5, FontWeight::NORMAL, p.text_soft)
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .into(),
        );
    }
    rows.push(
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .horizontal_alignment(HorizontalAlignment::Right)
            .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
            .children((app_button(
                "הבנתי",
                BtnKind::Primary,
                p,
                || Action::CloseModal,
                ctx,
            ),))
            .into(),
    );

    modal_shell(
        "⌨ קיצורי מקלדת",
        460.0,
        p,
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(8.0)
            .children(rows),
        ctx,
    )
}

fn render_toast(msg: &str, kind: &str, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let (bg, border, fg) = match kind {
        "success" => (p.surface_raised, p.success, p.success),
        "error" => (p.surface_raised, p.danger, p.danger),
        _ => (p.surface_raised, p.primary, p.text),
    };
    let sender = ctx.sender();
    Border::new()
        .background(bg.to_reactor())
        .border_brush(border.to_reactor())
        .border_thickness(Thickness::uniform(1.5))
        .corner_radius(CornerRadius::uniform(10.0))
        .padding(Thickness::xy(18.0, 10.0))
        .margin(Thickness::new(0.0, 0.0, 0.0, 24.0))
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Bottom)
        .pointer_cursor(InputSystemCursorShape::Hand)
        .on_pointer_pressed(move |_| {
            let _ = sender.send(Action::DismissToast);
        })
        .content(
            TextBlock::new()
                .text(msg)
                .font_family(FONT_UI)
                .font_size(13.5)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(fg.to_reactor()),
        )
        .into()
}
