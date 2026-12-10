//! Declarative WinUI 3 UI built with Microsoft's `windows-reactor` crate, mirroring
//! Sing-Along Studio's web UI (`app/static/index.html` + `app/static/css/style.css`)
//! with exact Lucide SVG line icons, `1320px` centered layout, page headers, `.card-cover`
//! song cards, numbered Studio panels, 3-tile Setlist export grid, and all three themes
//! (`original`, `dark`, `light`).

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

use super::icons::{lucide_icon, IconName};
use super::palette::{Palette, RgbColor, COLOR_PRESETS};
use super::state::{
    format_minutes_he, format_mm_ss, format_mm_ss_tenths, Action, ActiveModal, AppModel,
    ColorField, DeleteTarget, ExportTarget, KeyAction, SearchTarget, Tab,
};
use super::verses::flat_words;

const FONT_UI: &str = "Heebo, Segoe UI";
const FONT_MONO: &str = "Cascadia Mono, Consolas";
const MAX_CONTENT_W: f64 = 1320.0;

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
            "Sing-Along Studio | אולפן שירה בציבור וקריוקי".to_string()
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
// Custom Sing-Along Studio Styled Primitives (matching style.css)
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

fn button_colors(kind: BtnKind, p: Palette) -> (RgbColor, RgbColor, RgbColor, RgbColor, RgbColor) {
    match kind {
        BtnKind::Primary => (
            p.primary,
            p.primary_hover,
            p.on_primary,
            p.primary,
            p.primary_hover,
        ),
        BtnKind::Secondary => (p.fill, p.surface_hover, p.text, p.border, p.border_hover),
        BtnKind::Ghost => (
            RgbColor::transparent(),
            p.fill,
            p.text_secondary,
            RgbColor::transparent(),
            RgbColor::transparent(),
        ),
        BtnKind::Ai => (
            p.ai_btn_bg,
            p.ai_btn_hover,
            p.ai_btn_fg,
            if p.is_original {
                RgbColor::transparent()
            } else {
                p.border
            },
            if p.is_original {
                RgbColor::transparent()
            } else {
                p.ai
            },
        ),
        BtnKind::Danger => (
            p.danger_soft,
            p.danger_border,
            p.danger,
            p.danger_border,
            p.danger,
        ),
        BtnKind::Gold => {
            if p.is_original {
                (p.gold, p.gold_hover, p.on_primary, p.gold, p.gold_hover)
            } else {
                (
                    p.primary,
                    p.primary_hover,
                    p.on_primary,
                    p.primary,
                    p.primary_hover,
                )
            }
        }
    }
}

fn button_overrides(
    bg: RgbColor,
    bg_hover: RgbColor,
    fg: RgbColor,
    border: RgbColor,
    border_hover: RgbColor,
    radius: f64,
    p: Palette,
) -> ResourceOverrides {
    ResourceOverrides::new()
        .set("ButtonBackground", bg.to_reactor())
        .set("ButtonBackgroundPointerOver", bg_hover.to_reactor())
        .set("ButtonBackgroundPressed", bg_hover.to_reactor())
        .set("ButtonBackgroundDisabled", p.disabled_bg.to_reactor())
        .set("ButtonForeground", fg.to_reactor())
        .set("ButtonForegroundPointerOver", fg.to_reactor())
        .set("ButtonForegroundPressed", fg.to_reactor())
        .set("ButtonForegroundDisabled", p.disabled_fg.to_reactor())
        .set("ButtonBorderBrush", border.to_reactor())
        .set("ButtonBorderBrushPointerOver", border_hover.to_reactor())
        .set("ButtonBorderBrushPressed", border_hover.to_reactor())
        .set("ButtonBorderBrushDisabled", p.disabled_border.to_reactor())
        .set("ControlCornerRadius", CornerRadius::uniform(radius))
}

fn btn_text(
    label: &str,
    icon: Option<IconName>,
    kind: BtnKind,
    p: Palette,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    btn_styled(
        label,
        icon,
        kind,
        p,
        13.5,
        Thickness::xy(14.0, 8.0),
        9.0,
        true,
        on_click,
        ctx,
    )
}

fn btn_sm(
    label: &str,
    icon: Option<IconName>,
    kind: BtnKind,
    p: Palette,
    enabled: bool,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    btn_styled(
        label,
        icon,
        kind,
        p,
        12.5,
        Thickness::xy(10.0, 5.5),
        8.0,
        enabled,
        on_click,
        ctx,
    )
}

#[allow(clippy::too_many_arguments)]
fn btn_styled(
    label: &str,
    icon: Option<IconName>,
    kind: BtnKind,
    p: Palette,
    font_size: f64,
    padding: Thickness,
    radius: f64,
    enabled: bool,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    let (bg, bg_hover, fg, border, border_hover) = button_colors(kind, p);
    let fg_effective = if enabled { fg } else { p.disabled_fg };
    let overrides = button_overrides(bg, bg_hover, fg, border, border_hover, radius, p);

    // Visual RTL order inside horizontal buttons: label on left, icon on right
    let content: View = if let Some(ic) = icon {
        let icon_sz = (font_size + 1.5).clamp(13.0, 18.0);
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                TextBlock::new()
                    .text(label)
                    .font_family(FONT_UI)
                    .font_size(font_size)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .foreground(fg_effective.to_reactor())
                    .vertical_alignment(VerticalAlignment::Center),
                lucide_icon(ic, icon_sz, fg_effective),
            ))
            .into()
    } else {
        TextBlock::new()
            .text(label)
            .font_family(FONT_UI)
            .font_size(font_size)
            .font_weight(FontWeight::SEMI_BOLD)
            .foreground(fg_effective.to_reactor())
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    };

    let sender = ctx.sender();
    Button::new()
        .background(if enabled {
            bg.to_reactor()
        } else {
            p.disabled_bg.to_reactor()
        })
        .padding(padding)
        .resource_overrides(overrides)
        .is_enabled(enabled)
        .content(content)
        .on_click(move || {
            let _ = sender.send(on_click());
        })
}

#[allow(clippy::too_many_arguments)]
fn icon_only_btn(
    icon: IconName,
    kind: BtnKind,
    size: f64,
    icon_size: f64,
    p: Palette,
    enabled: bool,
    on_click: impl Fn() -> Action + 'static,
    ctx: &ViewContext<SingAlongApp>,
) -> Button {
    let (bg, bg_hover, fg, border, border_hover) = button_colors(kind, p);
    let fg_eff = if enabled { fg } else { p.disabled_fg };
    let overrides = button_overrides(bg, bg_hover, fg, border, border_hover, 8.0, p);
    let sender = ctx.sender();
    Button::new()
        .width(size)
        .height(size)
        .padding(Thickness::uniform(0.0))
        .background(if enabled {
            bg.to_reactor()
        } else {
            p.disabled_bg.to_reactor()
        })
        .resource_overrides(overrides)
        .is_enabled(enabled)
        .content(lucide_icon(icon, icon_size, fg_eff))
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

fn panel(p: Palette, padding: Thickness, content: impl Into<View>) -> Border {
    Border::new()
        .background(p.surface.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(14.0))
        .padding(padding)
        .content(content)
}

fn divider(p: Palette) -> Border {
    Border::new()
        .height(1.0)
        .background(p.border.to_reactor())
        .margin(Thickness::xy(0.0, 6.0))
}

fn step_heading(step: &str, title: &str, p: Palette) -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(10.0)
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            TextBlock::new()
                .text(title)
                .font_family(FONT_UI)
                .font_size(15.5)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(p.panel_title_text.to_reactor())
                .vertical_alignment(VerticalAlignment::Center),
            Border::new()
                .width(24.0)
                .height(24.0)
                .corner_radius(CornerRadius::uniform(12.0))
                .background(p.step_bg.to_reactor())
                .content(
                    TextBlock::new()
                        .text(step)
                        .font_family(FONT_UI)
                        .font_size(12.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(p.step_fg.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
        ))
}

fn page_header(title: &str, subtitle: &str, actions: Vec<View>, p: Palette) -> Border {
    let bottom_thickness = if p.is_original { 1.0 } else { 0.0 };
    Border::new()
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::new(0.0, 0.0, 0.0, bottom_thickness))
        .padding(Thickness::new(
            0.0,
            0.0,
            0.0,
            if p.is_original { 14.0 } else { 6.0 },
        ))
        .margin(Thickness::new(0.0, 0.0, 0.0, 16.0))
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(16.0)
                .children((
                    StackPanel::new()
                        .grid_column(0)
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .vertical_alignment(VerticalAlignment::Bottom)
                        .children(actions),
                    StackPanel::new()
                        .grid_column(1)
                        .orientation(Orientation::Vertical)
                        .spacing(4.0)
                        .children((
                            rtl_text(title, 24.0, FontWeight::BOLD, p.text),
                            rtl_text(subtitle, 13.5, FontWeight::NORMAL, p.text_secondary),
                        )),
                )),
        )
}

fn meta_chip(
    label: &str,
    icon: Option<IconName>,
    bg: RgbColor,
    fg: RgbColor,
    border: RgbColor,
) -> Border {
    let inner: View = if let Some(ic) = icon {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(5.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                TextBlock::new()
                    .text(label)
                    .font_family(FONT_UI)
                    .font_size(12.0)
                    .font_weight(FontWeight::MEDIUM)
                    .foreground(fg.to_reactor())
                    .vertical_alignment(VerticalAlignment::Center),
                lucide_icon(ic, 12.5, fg),
            ))
            .into()
    } else {
        TextBlock::new()
            .text(label)
            .font_family(FONT_UI)
            .font_size(12.0)
            .font_weight(FontWeight::SEMI_BOLD)
            .foreground(fg.to_reactor())
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    };

    Border::new()
        .background(bg.to_reactor())
        .border_brush(border.to_reactor())
        .border_thickness(Thickness::uniform(if border.a == 0 { 0.0 } else { 1.0 }))
        .corner_radius(CornerRadius::uniform(7.0))
        .padding(Thickness::xy(9.0, 4.0))
        .content(inner)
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
        .padding(Thickness::xy(12.0, 7.0))
        .on_text_changed(ctx.callback(move |s: Rc<str>| on_change(s.to_string())));
    if multiline {
        tb = tb.min_height(160.0);
    } else {
        tb = tb.min_height(38.0);
    }
    tb
}

fn labeled_field(label: &str, input: impl Into<View>, p: Palette) -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(5.0)
        .children((
            rtl_text(label, 12.5, FontWeight::MEDIUM, p.text_secondary),
            input.into(),
        ))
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
            .font_size(14.5)
            .foreground(p.text_muted.to_reactor())
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    };

    Border::new()
        .background(Color::rgb(0x05, 0x07, 0x0e))
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(12.0))
        .height(height)
        .content(inner)
}

// ---------------------------------------------------------------------------
// Main Application Shell (Sticky 64px Header + Centered 1320px Content)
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
                .padding(Thickness::new(24.0, 20.0, 24.0, 20.0))
                .content(
                    Border::new()
                        .max_width(MAX_CONTENT_W)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(content),
                ),
        ))
        .into()
}

fn render_header(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> Border {
    // Segmented nav bar matching .nav-tabs (RTL visual order: הופעה | אולפן תזמון | ספרייה)
    let nav_btn = |tab: Tab, label: &'static str, icon: IconName| {
        let active = model.active_tab == tab;
        let bg = if active {
            p.nav_active
        } else {
            RgbColor::transparent()
        };
        let fg = if active {
            p.nav_active_text
        } else {
            p.text_secondary
        };
        let hover = if active {
            p.nav_active
        } else {
            p.surface_hover
        };
        let overrides = button_overrides(
            bg,
            hover,
            fg,
            RgbColor::transparent(),
            RgbColor::transparent(),
            8.0,
            p,
        );
        let sender = ctx.sender();
        Button::new()
            .background(bg.to_reactor())
            .padding(Thickness::xy(14.0, 7.0))
            .resource_overrides(overrides)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        TextBlock::new()
                            .text(label)
                            .font_family(FONT_UI)
                            .font_size(13.5)
                            .font_weight(if active {
                                FontWeight::BOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .foreground(fg.to_reactor())
                            .vertical_alignment(VerticalAlignment::Center),
                        lucide_icon(icon, 14.5, fg),
                    )),
            )
            .on_click(move || {
                let _ = sender.send(Action::SelectTab(tab));
            })
    };

    let nav_tabs = Border::new()
        .background(p.fill.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(11.0))
        .padding(Thickness::uniform(3.0))
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(2.0)
                .children((
                    nav_btn(Tab::Setlist, "הופעה", IconName::List),
                    nav_btn(Tab::Studio, "אולפן תזמון", IconName::Wave),
                    nav_btn(Tab::Library, "ספרייה", IconName::Library),
                )),
        );

    let theme_pill = |id: &'static str, label: &'static str| {
        let active = model.theme_mode == id;
        btn_styled(
            label,
            None,
            if active {
                BtnKind::Primary
            } else {
                BtnKind::Ghost
            },
            p,
            12.0,
            Thickness::xy(9.0, 5.0),
            7.0,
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

    let mut left_group: Vec<View> = Vec::new();
    left_group.push(
        icon_only_btn(
            IconName::Sliders,
            BtnKind::Ghost,
            34.0,
            15.0,
            p,
            true,
            || Action::OpenSettings,
            ctx,
        )
        .into(),
    );
    left_group.push(
        icon_only_btn(
            IconName::Help,
            BtnKind::Ghost,
            34.0,
            15.0,
            p,
            true,
            || Action::OpenShortcutsHelp,
            ctx,
        )
        .into(),
    );
    left_group.push(theme_group.into());
    if let Some(ver) = &model.update_banner.available_version {
        if !model.update_banner.dismissed {
            left_group.push(
                btn_sm(
                    &format!("עדכון {ver}"),
                    Some(IconName::Download),
                    BtnKind::Gold,
                    p,
                    true,
                    || Action::InstallUpdate,
                    ctx,
                )
                .into(),
            );
        }
    }
    left_group.push(nav_tabs.into());

    // Brand on right (matches .logo in index.html)
    let brand = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(11.0)
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    TextBlock::new()
                        .text("Sing-Along Studio")
                        .font_family(FONT_UI)
                        .font_size(16.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(p.text.to_reactor())
                        .text_alignment(TextAlignment::Right),
                    TextBlock::new()
                        .text("שירה בציבור וקריוקי")
                        .font_family(FONT_UI)
                        .font_size(12.0)
                        .foreground(p.text_secondary.to_reactor())
                        .text_alignment(TextAlignment::Right),
                )),
            Border::new()
                .width(36.0)
                .height(36.0)
                .corner_radius(CornerRadius::uniform(10.0))
                .background(p.logo_bg.to_reactor())
                .content(
                    lucide_icon(IconName::Mic, 18.0, p.logo_fg)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
        ));

    Border::new()
        .background(p.header_bg.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::new(0.0, 0.0, 0.0, 1.0))
        .height(64.0)
        .padding(Thickness::xy(24.0, 0.0))
        .content(
            Border::new()
                .max_width(MAX_CONTENT_W)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(16.0)
                        .children((
                            StackPanel::new()
                                .grid_column(0)
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children(left_group),
                            brand.grid_column(1),
                        )),
                ),
        )
}

// ---------------------------------------------------------------------------
// TAB 1: Library (matches #tab-library & library.ts)
// ---------------------------------------------------------------------------

fn render_library_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let mut header_actions: Vec<View> = vec![
        btn_text(
            "שיר חדש",
            Some(IconName::Plus),
            BtnKind::Gold,
            p,
            || Action::NewSong,
            ctx,
        )
        .into(),
        btn_text(
            "ייבוא רשימה מ-CSV",
            Some(IconName::Table),
            BtnKind::Secondary,
            p,
            || Action::OpenCsvImport,
            ctx,
        )
        .into(),
        btn_text(
            "ייבוא סרטון קריוקי",
            Some(IconName::Film),
            BtnKind::Secondary,
            p,
            || Action::OpenVideoImport,
            ctx,
        )
        .into(),
    ];
    if model.songs.is_empty() && model.library_search.trim().is_empty() {
        header_actions.push(
            btn_text(
                "שירים לדוגמה",
                Some(IconName::Sparkles),
                BtnKind::Ai,
                p,
                || Action::SeedSample,
                ctx,
            )
            .into(),
        );
    }

    let hdr = page_header(
        "ספריית השירים",
        "כל שיר נשמר עם קובץ שמע, מילים ותזמון לכל בית.",
        header_actions,
        p,
    );

    // Separate toolbar row for search (matches .toolbar in index.html)
    let search_bar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .margin(Thickness::new(0.0, 0.0, 0.0, 16.0))
        .children((
            Border::new().grid_column(1).width(380.0).content(
                Grid::new()
                    .columns([GridLength::STAR, GridLength::Auto])
                    .column_spacing(8.0)
                    .children((
                        rtl_textbox(
                            &model.library_search,
                            "חיפוש לפי שם שיר או אמן",
                            p,
                            false,
                            false,
                            Action::SetLibrarySearch,
                            ctx,
                        )
                        .grid_column(0),
                        Border::new()
                            .grid_column(1)
                            .vertical_alignment(VerticalAlignment::Center)
                            .content(lucide_icon(IconName::Search, 16.0, p.text_muted)),
                    )),
            ),
            meta_chip(
                &format!("{} שירים", model.songs.len()),
                None,
                p.fill,
                p.text_secondary,
                RgbColor::transparent(),
            )
            .grid_column(0)
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Center),
        ));

    let body: View = if model.songs.is_empty() {
        panel(
            p,
            Thickness::uniform(48.0),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .children((
                    Border::new()
                        .width(48.0)
                        .height(48.0)
                        .corner_radius(CornerRadius::uniform(12.0))
                        .background(p.fill.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .content(
                            lucide_icon(IconName::Music, 22.0, p.text_secondary)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                    TextBlock::new()
                        .text(if model.library_search.trim().is_empty() {
                            "הספרייה ריקה"
                        } else {
                            "לא נמצאו שירים תואמים"
                        })
                        .font_family(FONT_UI)
                        .font_size(18.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .foreground(p.text.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center),
                    TextBlock::new()
                        .text("צור שיר חדש באולפן, ייבא סרטון קריוקי או טען שירי דוגמה.")
                        .font_family(FONT_UI)
                        .font_size(13.5)
                        .foreground(p.text_secondary.to_reactor())
                        .horizontal_alignment(HorizontalAlignment::Center),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(10.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .margin(Thickness::new(0.0, 6.0, 0.0, 0.0))
                        .children((
                            btn_text(
                                "שיר חדש",
                                Some(IconName::Plus),
                                BtnKind::Gold,
                                p,
                                || Action::NewSong,
                                ctx,
                            ),
                            btn_text(
                                "טען שירי דוגמה",
                                Some(IconName::Sparkles),
                                BtnKind::Ai,
                                p,
                                || Action::SeedSample,
                                ctx,
                            ),
                        )),
                )),
        )
        .vertical_alignment(VerticalAlignment::Top)
        .into()
    } else {
        let mut rows: Vec<View> = Vec::new();
        for chunk in model.songs.chunks(3) {
            let mut cols: Vec<View> = Vec::with_capacity(3);
            for (c_idx, song) in chunk.iter().enumerate() {
                let col = (2 - c_idx) as i32;
                cols.push(render_song_card(song, p, ctx).grid_column(col).into());
            }
            rows.push(
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR, GridLength::STAR])
                    .column_spacing(16.0)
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
                    .spacing(16.0)
                    .margin(Thickness::new(0.0, 0.0, 0.0, 24.0))
                    .children(rows),
            )
            .into()
    };

    Grid::new()
        .rows([GridLength::Auto, GridLength::Auto, GridLength::STAR])
        .children((
            hdr.grid_row(0),
            search_bar.grid_row(1),
            Border::new().grid_row(2).content(body),
        ))
        .into()
}

fn render_song_card(song: &Song, p: Palette, ctx: &ViewContext<SingAlongApp>) -> Border {
    let id_play = song.id.clone();
    let id_stage = song.id.clone();
    let id_edit = song.id.clone();
    let id_pptx = song.id.clone();
    let id_mp4 = song.id.clone();
    let id_del = song.id.clone();
    let title_del = song.title().to_string();
    let is_video = song.is_video();

    // .card-cover (48×48 clickable square on right — opens Quick Preview like web UI!)
    let cover_overrides = button_overrides(
        p.fill,
        p.primary,
        p.text_secondary,
        p.border,
        p.primary,
        10.0,
        p,
    );
    let sender_cover = ctx.sender();
    let cover_btn = Button::new()
        .width(48.0)
        .height(48.0)
        .padding(Thickness::uniform(0.0))
        .background(p.fill.to_reactor())
        .resource_overrides(cover_overrides)
        .content(lucide_icon(
            if is_video {
                IconName::Video
            } else {
                IconName::Music
            },
            20.0,
            p.text_secondary,
        ))
        .on_click(move || {
            let _ = sender_cover.send(Action::OpenQuickPreview(id_play.clone()));
        });

    let mut header_children: Vec<View> = Vec::new();
    if is_video {
        header_children.push(
            meta_chip(
                "סרטון קריוקי",
                Some(IconName::Video),
                p.video_badge_bg,
                p.video_badge_fg,
                RgbColor::transparent(),
            )
            .grid_column(0)
            .vertical_alignment(VerticalAlignment::Top)
            .into(),
        );
    }
    header_children.push(
        StackPanel::new()
            .grid_column(1)
            .orientation(Orientation::Vertical)
            .spacing(3.0)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                TextBlock::new()
                    .text(song.title())
                    .font_family(FONT_UI)
                    .font_size(16.0)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .foreground(p.text.to_reactor())
                    .text_alignment(TextAlignment::Right)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .max_lines(1),
                TextBlock::new()
                    .text(if song.artist().is_empty() {
                        "אמן לא צוין"
                    } else {
                        song.artist()
                    })
                    .font_family(FONT_UI)
                    .font_size(13.5)
                    .foreground(p.artist_text.to_reactor())
                    .text_alignment(TextAlignment::Right)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .max_lines(1),
            ))
            .into(),
    );
    header_children.push(cover_btn.grid_column(2).into());

    let card_header = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .column_spacing(12.0)
        .children(header_children);

    // .card-meta chips (exact match to library.ts!)
    let mut chips: Vec<View> = Vec::new();
    if let Bpm::Value(b) = song.bpm {
        chips.push(
            meta_chip(
                &format!("{} BPM", b.round() as i64),
                None,
                p.bpm_bg,
                p.bpm_fg,
                RgbColor::transparent(),
            )
            .into(),
        );
    }
    if let Some(dur) = song.duration {
        if dur > 0.0 {
            chips.push(
                meta_chip(
                    &format_mm_ss(dur),
                    Some(IconName::Clock),
                    p.fill,
                    p.text_secondary,
                    RgbColor::transparent(),
                )
                .into(),
            );
        }
    }
    if is_video {
        chips.push(
            meta_chip(
                "מוצג כמו שהוא",
                Some(IconName::Video),
                p.fill,
                p.text_secondary,
                RgbColor::transparent(),
            )
            .into(),
        );
    } else {
        if !song.has_audio.unwrap_or(false) {
            chips.push(
                meta_chip(
                    "ללא שמע",
                    Some(IconName::Mute),
                    RgbColor::transparent(),
                    p.text_muted,
                    RgbColor::transparent(),
                )
                .into(),
            );
        }
        chips.push(
            meta_chip(
                &format!("{} בתים", song.verses.len()),
                Some(IconName::Text),
                p.fill,
                p.text_secondary,
                RgbColor::transparent(),
            )
            .into(),
        );
    }

    // .card-actions with top divider (far left: trash icon; right: ערוך, מצגת, וידאו, במה)
    let card_actions = Border::new()
        .border_brush(p.fill.to_reactor())
        .border_thickness(Thickness::new(0.0, 1.0, 0.0, 0.0))
        .padding(Thickness::new(0.0, 11.0, 0.0, 0.0))
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                .children((
                    icon_only_btn(
                        IconName::Trash,
                        BtnKind::Danger,
                        32.0,
                        14.0,
                        p,
                        true,
                        move || {
                            Action::OpenConfirmDelete(DeleteTarget::Song {
                                id: id_del.clone(),
                                title: title_del.clone(),
                            })
                        },
                        ctx,
                    )
                    .grid_column(0),
                    StackPanel::new()
                        .grid_column(2)
                        .orientation(Orientation::Horizontal)
                        .spacing(4.0)
                        .children((
                            btn_sm(
                                "במה",
                                Some(IconName::Screen),
                                BtnKind::Ghost,
                                p,
                                true,
                                move || Action::StartStageSingle(id_stage.clone()),
                                ctx,
                            ),
                            btn_sm(
                                "וידאו",
                                Some(IconName::Video),
                                BtnKind::Ghost,
                                p,
                                true,
                                move || Action::OpenVideoExport(ExportTarget::Song(id_mp4.clone())),
                                ctx,
                            ),
                            btn_sm(
                                "מצגת",
                                Some(IconName::Slides),
                                BtnKind::Ghost,
                                p,
                                true,
                                move || Action::OpenPptxExport(ExportTarget::Song(id_pptx.clone())),
                                ctx,
                            ),
                            btn_sm(
                                "ערוך",
                                Some(IconName::Edit),
                                BtnKind::Secondary,
                                p,
                                true,
                                move || Action::EditSong(id_edit.clone()),
                                ctx,
                            ),
                        )),
                )),
        );

    panel(
        p,
        Thickness::new(18.0, 18.0, 18.0, 14.0),
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(12.0)
            .children((
                card_header,
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children(chips),
                card_actions,
            )),
    )
}

// ---------------------------------------------------------------------------
// TAB 2: Tap-to-Sync Studio (matches #tab-studio: two equal .panel columns)
// ---------------------------------------------------------------------------

fn render_studio_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let edit_id_mp4 = model.studio.editing_id.clone();

    let mut page_actions: Vec<View> = vec![
        btn_text(
            "שמור בספרייה",
            Some(IconName::Save),
            BtnKind::Primary,
            p,
            || Action::StudioSave,
            ctx,
        )
        .into(),
        btn_text(
            "ייצוא וידאו",
            Some(IconName::Video),
            BtnKind::Gold,
            p,
            move || {
                if let Some(id) = edit_id_mp4.clone() {
                    Action::OpenVideoExport(ExportTarget::Song(id))
                } else {
                    Action::StudioSave
                }
            },
            ctx,
        )
        .into(),
        btn_text(
            "איפוס",
            Some(IconName::Restart),
            BtnKind::Ghost,
            p,
            || Action::NewSong,
            ctx,
        )
        .into(),
    ];
    // Reverse order so primary Save sits leftmost / prominent in RTL page-actions
    page_actions.reverse();

    let hdr = page_header(
        "אולפן תזמון",
        "טען שמע, הדבק מילים, נגן את השיר והקש רווח בתחילת כל בית.",
        page_actions,
        p,
    );

    let left_panel = panel(
        p,
        Thickness::uniform(22.0),
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .content(render_studio_left_panel(model, p, ctx)),
    );

    let right_panel = panel(
        p,
        Thickness::uniform(22.0),
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .content(render_studio_right_panel(model, p, ctx)),
    );

    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .children((
            hdr.grid_row(0),
            Grid::new()
                .grid_row(1)
                .columns([GridLength::STAR, GridLength::STAR])
                .column_spacing(20.0)
                .children((left_panel.grid_column(0), right_panel.grid_column(1))),
        ))
        .into()
}

fn render_studio_right_panel(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> StackPanel {
    let st = &model.studio;

    // Step 1: Song Details
    let details = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            step_heading("1", "פרטי השיר", p),
            Grid::new()
                .columns([GridLength::STAR, GridLength::STAR])
                .column_spacing(12.0)
                .children((
                    labeled_field(
                        "אמן / מבצע",
                        rtl_textbox(
                            &st.artist,
                            "למשל: רמי קלינשטיין",
                            p,
                            false,
                            false,
                            Action::StudioSetArtist,
                            ctx,
                        ),
                        p,
                    )
                    .grid_column(0),
                    labeled_field(
                        "שם השיר",
                        rtl_textbox(
                            &st.title,
                            "למשל: עוד לא תמו כל פלאייך",
                            p,
                            false,
                            false,
                            Action::StudioSetTitle,
                            ctx,
                        ),
                        p,
                    )
                    .grid_column(1),
                )),
        ));

    // Step 2: Audio & Recording
    let mut audio_items: Vec<View> = vec![
        step_heading("2", "שמע", p).into(),
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR])
            .column_spacing(8.0)
            .children((
                btn_sm(
                    if st.busy_youtube {
                        "מוריד..."
                    } else {
                        "הורד MP3"
                    },
                    Some(IconName::Download),
                    BtnKind::Secondary,
                    p,
                    !st.busy_youtube,
                    || Action::StudioDownloadYoutubeAudio,
                    ctx,
                )
                .grid_column(0),
                rtl_textbox(
                    &st.youtube_url,
                    "https://www.youtube.com/watch?v=...",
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
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                btn_sm(
                    "מצא קליפ מקורי",
                    Some(IconName::Search),
                    BtnKind::Ai,
                    p,
                    true,
                    || Action::StudioOpenYoutubeSearch(SearchTarget::Singer),
                    ctx,
                ),
                btn_sm(
                    "מצא גרסת קריוקי",
                    Some(IconName::Search),
                    BtnKind::Ai,
                    p,
                    true,
                    || Action::StudioOpenYoutubeSearch(SearchTarget::Karaoke),
                    ctx,
                ),
                btn_sm(
                    "בחר קובץ שמע",
                    Some(IconName::Upload),
                    BtnKind::Secondary,
                    p,
                    true,
                    || Action::StudioPickAudioFile,
                    ctx,
                ),
            ))
            .into(),
        // Derive / Mic row
        Border::new()
            .background(p.surface_muted.to_reactor())
            .border_brush(p.border.to_reactor())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(10.0))
            .padding(Thickness::uniform(12.0))
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children((
                        btn_sm(
                            if st.busy_vocals {
                                "מסיר שירה..."
                            } else {
                                "הסר שירה"
                            },
                            Some(IconName::Scissors),
                            BtnKind::Secondary,
                            p,
                            !st.busy_vocals && st.has_any_audio(),
                            || Action::StudioRunVocalRemoval,
                            ctx,
                        ),
                        btn_sm(
                            if st.mic_recording {
                                "עצור הקלטה"
                            } else {
                                "הקלט מיקרופון"
                            },
                            Some(IconName::Mic),
                            if st.mic_recording {
                                BtnKind::Danger
                            } else {
                                BtnKind::Secondary
                            },
                            p,
                            true,
                            || Action::StudioToggleMicRecord,
                            ctx,
                        ),
                        btn_sm(
                            if st.mic_monitoring {
                                "כבה ניטור"
                            } else {
                                "בדיקת מיקרופון"
                            },
                            Some(IconName::Activity),
                            BtnKind::Ghost,
                            p,
                            true,
                            || Action::StudioToggleMicMonitor,
                            ctx,
                        ),
                    )),
            )
            .into(),
    ];

    if st.mic_monitoring {
        audio_items.push(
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
        audio_items.push(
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

    // Step 3: Lyrics
    let lyrics = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(10.0)
        .children((
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .children((
                    btn_sm(
                        if st.busy_ai_lyrics {
                            "מחפש..."
                        } else {
                            "מצא מילים · AI"
                        },
                        Some(IconName::Sparkles),
                        BtnKind::Ai,
                        p,
                        !st.busy_ai_lyrics,
                        || Action::StudioRunAiLyrics,
                        ctx,
                    )
                    .grid_column(0),
                    step_heading("3", "מילים", p).grid_column(1),
                )),
            rtl_textbox(
                &st.lyrics_text,
                "הדבק כאן את מילות השיר. שורה ריקה מפרידה בין בתים.",
                p,
                false,
                true,
                Action::StudioSetLyrics,
                ctx,
            ),
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .children((
                    rtl_text(
                        "שורה ריקה = בית חדש. עריכה שומרת את התזמון של בתים שלא השתנו.",
                        11.5,
                        FontWeight::NORMAL,
                        p.text_muted,
                    )
                    .grid_column(0)
                    .vertical_alignment(VerticalAlignment::Center),
                    meta_chip(
                        &format!("זוהו {} בתים", st.verses.len()),
                        None,
                        p.fill,
                        p.text_secondary,
                        RgbColor::transparent(),
                    )
                    .grid_column(1),
                )),
        ));

    // Step 4: Song Theme & Colors (4 theme cards matching .theme-options in index.html)
    let theme_card =
        |id: &'static str, name: &'static str, desc: &'static str, swatch_col: RgbColor| {
            let active = st.theme == id;
            let sender = ctx.sender();
            Border::new()
                .background(p.surface_muted.to_reactor())
                .border_brush(if active {
                    p.primary.to_reactor()
                } else {
                    p.border.to_reactor()
                })
                .border_thickness(Thickness::uniform(if active { 2.0 } else { 1.0 }))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(10.0))
                .pointer_cursor(InputSystemCursorShape::Hand)
                .on_pointer_pressed(move |_| {
                    let _ = sender.send(Action::StudioSetTheme(id.into()));
                })
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(6.0)
                        .children((
                            Border::new()
                                .height(28.0)
                                .corner_radius(CornerRadius::uniform(6.0))
                                .background(swatch_col.to_reactor())
                                .content(if id == "ai" {
                                    View::from(
                                        lucide_icon(
                                            IconName::Sparkles,
                                            14.0,
                                            RgbColor::rgb(255, 255, 255),
                                        )
                                        .horizontal_alignment(HorizontalAlignment::Center)
                                        .vertical_alignment(VerticalAlignment::Center),
                                    )
                                } else {
                                    View::from(Border::new())
                                }),
                            rtl_text(name, 12.5, FontWeight::SEMI_BOLD, p.text),
                            rtl_text(desc, 11.0, FontWeight::NORMAL, p.text_muted),
                        )),
                )
        };

    let swatch_btn = |field: ColorField, hex: &str| {
        let col = RgbColor::from_hex(hex, p.fill);
        let sender = ctx.sender();
        let overrides = button_overrides(
            p.surface_muted,
            p.surface_hover,
            p.text_soft,
            p.border,
            p.border_hover,
            8.0,
            p,
        );
        Button::new()
            .background(p.surface_muted.to_reactor())
            .padding(Thickness::xy(9.0, 5.0))
            .resource_overrides(overrides)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(7.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        TextBlock::new()
                            .text(field.label_he())
                            .font_family(FONT_UI)
                            .font_size(12.0)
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

    let mut theme_items: Vec<View> = vec![
        step_heading("4", "עיצוב השיר", p).into(),
        Grid::new()
            .columns([
                GridLength::STAR,
                GridLength::STAR,
                GridLength::STAR,
                GridLength::STAR,
            ])
            .column_spacing(8.0)
            .children((
                theme_card("ai", "רקע מותאם AI", "נוצר לפי השיר", p.ai_btn_bg).grid_column(0),
                theme_card(
                    "spotlight",
                    "Spotlight",
                    "זרקור על במה",
                    RgbColor::rgb(0x1e, 0x29, 0x3b),
                )
                .grid_column(1),
                theme_card(
                    "aurora",
                    "Aurora Glow",
                    "זוהר צבעוני",
                    RgbColor::rgb(0x1d, 0x3b, 0x5c),
                )
                .grid_column(2),
                theme_card("blank", "חלק", "צבע אחיד", RgbColor::rgb(0x0b, 0x11, 0x20))
                    .grid_column(3),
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
                btn_sm(
                    "נקה רקע טקסט",
                    Some(IconName::X),
                    BtnKind::Ghost,
                    p,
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
        theme_items.push(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .children((
                    btn_sm(
                        if st.busy_ai_bg {
                            "יוצר..."
                        } else {
                            "צור רקע · AI"
                        },
                        Some(IconName::Sparkles),
                        BtnKind::Ai,
                        p,
                        !st.busy_ai_bg,
                        || Action::StudioRunAiBackground,
                        ctx,
                    )
                    .grid_column(0),
                    rtl_textbox(
                        &st.ai_bg_prompt,
                        "הנחיות נוספות לתמונה (למשל: חוף ים בשקיעה)",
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

    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(16.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 12.0))
        .children((
            details,
            divider(p),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(10.0)
                .children(audio_items),
            divider(p),
            lyrics,
            divider(p),
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(10.0)
                .children(theme_items),
        ))
}

fn render_studio_left_panel(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> StackPanel {
    let st = &model.studio;

    // Step 5 Header + AI Auto-Timing + Transcript Review
    let mut timing_btns: Vec<View> = vec![btn_sm(
        if st.busy_auto_timing {
            "מתזמן..."
        } else {
            "תזמון מילים אוטומטי"
        },
        Some(IconName::Sparkles),
        BtnKind::Ai,
        p,
        !st.busy_auto_timing,
        || Action::StudioRunAutoTiming,
        ctx,
    )
    .into()];
    if st.pending_transcript.is_some() {
        timing_btns.push(
            btn_sm(
                "בדיקת תמלול",
                Some(IconName::Check),
                BtnKind::Secondary,
                p,
                true,
                || Action::StudioOpenTranscriptReview,
                ctx,
            )
            .into(),
        );
    }

    let step5_header = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR])
        .children((
            StackPanel::new()
                .grid_column(0)
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children(timing_btns),
            step_heading("5", "תזמון ותצוגה מקדימה", p).grid_column(1),
        ));

    // .transport box matching style.css (dark slate bg, 2px border, pill orange tap-button)
    let tap_enabled = !st.verses.is_empty();
    let tap_overrides = button_overrides(
        p.tap_bg,
        p.tap_hover,
        p.tap_fg,
        RgbColor::transparent(),
        RgbColor::transparent(),
        24.0,
        p,
    );
    let tap_fg_eff = if tap_enabled { p.tap_fg } else { p.disabled_fg };
    let sender_tap = ctx.sender();
    let tap_button = Button::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(if tap_enabled {
            p.tap_bg.to_reactor()
        } else {
            p.disabled_bg.to_reactor()
        })
        .padding(Thickness::xy(18.0, 11.0))
        .resource_overrides(tap_overrides)
        .is_enabled(tap_enabled)
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    Border::new()
                        .background(Color::argb(46, 255, 255, 255))
                        .border_brush(Color::argb(90, 255, 255, 255))
                        .border_thickness(Thickness::uniform(1.0))
                        .corner_radius(CornerRadius::uniform(5.0))
                        .padding(Thickness::xy(7.0, 2.0))
                        .content(
                            TextBlock::new()
                                .text("רווח")
                                .font_family(FONT_UI)
                                .font_size(11.5)
                                .font_weight(FontWeight::SEMI_BOLD)
                                .foreground(tap_fg_eff.to_reactor()),
                        ),
                    TextBlock::new()
                        .text("סמן תחילת בית הבא")
                        .font_family(FONT_UI)
                        .font_size(14.5)
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .foreground(tap_fg_eff.to_reactor()),
                    lucide_icon(IconName::Zap, 16.0, tap_fg_eff),
                )),
        )
        .on_click(move || {
            let _ = sender_tap.send(Action::StudioTapSync);
        });

    let transport = Border::new()
        .background(p.transport_bg.to_reactor())
        .border_brush(p.border.to_reactor())
        .border_thickness(Thickness::uniform(if p.is_original { 2.0 } else { 1.0 }))
        .corner_radius(CornerRadius::uniform(14.0))
        .padding(Thickness::uniform(14.0))
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(12.0)
                .children((
                    Grid::new()
                        .columns([
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::STAR,
                            GridLength::Auto,
                            GridLength::Auto,
                        ])
                        .column_spacing(8.0)
                        .children((
                            icon_only_btn(
                                if st.is_playing {
                                    IconName::Pause
                                } else {
                                    IconName::Play
                                },
                                BtnKind::Primary,
                                36.0,
                                16.0,
                                p,
                                true,
                                || Action::StudioTogglePlay,
                                ctx,
                            )
                            .grid_column(0),
                            icon_only_btn(
                                IconName::Restart,
                                BtnKind::Secondary,
                                36.0,
                                15.0,
                                p,
                                true,
                                || Action::StudioRewind,
                                ctx,
                            )
                            .grid_column(1),
                            Slider::new()
                                .grid_column(2)
                                .minimum(0.0)
                                .maximum(st.duration.max(1.0))
                                .value(st.current_time.clamp(0.0, st.duration.max(1.0)))
                                .step_frequency(0.1)
                                .vertical_alignment(VerticalAlignment::Center)
                                .on_value_changed(ctx.callback(Action::StudioSeek)),
                            TextBlock::new()
                                .grid_column(3)
                                .text(format!(
                                    "{} / {}",
                                    format_mm_ss_tenths(st.current_time),
                                    format_mm_ss_tenths(st.duration)
                                ))
                                .font_family(FONT_MONO)
                                .font_size(12.0)
                                .font_weight(FontWeight::SEMI_BOLD)
                                .foreground(if p.is_original {
                                    p.primary.to_reactor()
                                } else {
                                    p.text_secondary.to_reactor()
                                })
                                .vertical_alignment(VerticalAlignment::Center),
                            icon_only_btn(
                                IconName::Scissors,
                                if st.cut_enabled {
                                    BtnKind::Gold
                                } else {
                                    BtnKind::Ghost
                                },
                                34.0,
                                15.0,
                                p,
                                st.duration > 0.0,
                                || Action::StudioToggleCut,
                                ctx,
                            )
                            .grid_column(4),
                        )),
                    tap_button,
                )),
        );

    let mut left_children: Vec<View> = vec![step5_header.into(), transport.into()];

    if st.cut_enabled {
        left_children.push(
            Border::new()
                .background(p.surface_muted.to_reactor())
                .border_brush(p.warning_border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(12.0))
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(8.0)
                        .children((
                            rtl_text(
                                &format!(
                                    "חיתוך השיר: {} — {} (אורך: {})",
                                    format_mm_ss_tenths(st.cut.from),
                                    format_mm_ss_tenths(st.cut.effective_to(st.duration)),
                                    format_mm_ss_tenths(
                                        (st.cut.effective_to(st.duration) - st.cut.from).max(0.0)
                                    )
                                ),
                                13.0,
                                FontWeight::SEMI_BOLD,
                                p.gold,
                            ),
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(6.0)
                                .horizontal_alignment(HorizontalAlignment::Right)
                                .children((
                                    btn_sm(
                                        "שחזר מלא",
                                        Some(IconName::Restart),
                                        BtnKind::Ghost,
                                        p,
                                        st.has_existing_full_audio,
                                        || Action::StudioRestoreFullAudio,
                                        ctx,
                                    ),
                                    btn_sm(
                                        "החל חיתוך",
                                        Some(IconName::Check),
                                        BtnKind::Danger,
                                        p,
                                        true,
                                        || Action::StudioApplyCut,
                                        ctx,
                                    ),
                                    btn_sm(
                                        "חתוך סוף מכאן",
                                        Some(IconName::Scissors),
                                        BtnKind::Secondary,
                                        p,
                                        true,
                                        || Action::StudioMarkCutToNow,
                                        ctx,
                                    ),
                                    btn_sm(
                                        "חתוך התחלה עד כאן",
                                        Some(IconName::Scissors),
                                        BtnKind::Secondary,
                                        p,
                                        true,
                                        || Action::StudioMarkCutFromNow,
                                        ctx,
                                    ),
                                )),
                        )),
                )
                .into(),
        );
    }

    // Live Stage Mini-Preview (exact 16:9 StageSlideRenderer)
    left_children.push(
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(6.0)
            .children((
                rtl_text(
                    "תצוגה מקדימה",
                    12.5,
                    FontWeight::SEMI_BOLD,
                    p.text_secondary,
                ),
                stage_image_frame(
                    st.preview_bmp.as_ref(),
                    "המילים יופיעו כאן בזמן אמת...",
                    250.0,
                    p,
                ),
            ))
            .into(),
    );

    // Verses & timings list
    let mut verse_views: Vec<View> = Vec::new();
    for (idx, v) in st.verses.iter().enumerate() {
        let is_active = st.active_verse == Some(idx);
        let is_selected = st.selected_verse == Some(idx);
        let is_timed = v.start_time.is_some();
        let ts_label = v
            .start_time
            .map(format_mm_ss_tenths)
            .unwrap_or_else(|| "--:--".into());

        let (item_bg, item_border, badge_bg, badge_fg) = if is_active && p.is_original {
            (
                RgbColor::rgba(0xf5, 0x9e, 0x0b, 22),
                p.gold,
                p.gold,
                p.on_primary,
            )
        } else if is_active {
            (p.surface_raised, p.primary, p.primary, p.on_primary)
        } else if is_timed && p.is_original {
            (p.surface_muted, p.success, p.success, p.on_primary)
        } else {
            (p.surface_muted, p.border, p.fill, p.text_secondary)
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
                            icon_only_btn(
                                IconName::X,
                                BtnKind::Ghost,
                                28.0,
                                12.0,
                                p,
                                true,
                                move || Action::StudioRemoveVerse(idx),
                                ctx,
                            ),
                            btn_sm(
                                if is_selected {
                                    "סגור מילים"
                                } else {
                                    "מילים"
                                },
                                None,
                                if is_selected {
                                    BtnKind::Gold
                                } else {
                                    BtnKind::Ghost
                                },
                                p,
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
                            btn_sm(
                                "+0.2s",
                                None,
                                BtnKind::Ghost,
                                p,
                                is_timed,
                                move || Action::StudioNudgeVerse {
                                    verse_idx: idx,
                                    delta: 0.2,
                                },
                                ctx,
                            ),
                            btn_sm(
                                "-0.2s",
                                None,
                                BtnKind::Ghost,
                                p,
                                is_timed,
                                move || Action::StudioNudgeVerse {
                                    verse_idx: idx,
                                    delta: -0.2,
                                },
                                ctx,
                            ),
                            icon_only_btn(
                                IconName::Clock,
                                BtnKind::Secondary,
                                28.0,
                                13.0,
                                p,
                                true,
                                move || Action::StudioStampVerse(idx),
                                ctx,
                            ),
                            icon_only_btn(
                                IconName::Play,
                                BtnKind::Secondary,
                                28.0,
                                12.0,
                                p,
                                is_timed,
                                move || Action::StudioJumpToVerse(idx),
                                ctx,
                            ),
                        )),
                    StackPanel::new()
                        .grid_column(1)
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .horizontal_alignment(HorizontalAlignment::Right)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children((
                            meta_chip(
                                &ts_label,
                                None,
                                p.fill,
                                if p.is_original {
                                    p.primary
                                } else {
                                    p.text_secondary
                                },
                                RgbColor::transparent(),
                            ),
                            Border::new()
                                .width(24.0)
                                .height(24.0)
                                .corner_radius(CornerRadius::uniform(12.0))
                                .background(badge_bg.to_reactor())
                                .content(
                                    TextBlock::new()
                                        .text(format!("{}", idx + 1))
                                        .font_family(FONT_MONO)
                                        .font_size(11.5)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(badge_fg.to_reactor())
                                        .horizontal_alignment(HorizontalAlignment::Center)
                                        .vertical_alignment(VerticalAlignment::Center),
                                ),
                        )),
                ))
                .into(),
            rtl_text(v.text(), 13.5, FontWeight::NORMAL, p.text).into(),
        ];

        if is_selected {
            let words = flat_words(v);
            if words.is_empty() {
                row_items.push(
                    rtl_text(
                        "אין תזמון ברמת מילה לבית זה — הפעל תזמון מילים אוטומטי.",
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
                                        btn_sm(
                                            "+0.1",
                                            None,
                                            BtnKind::Ghost,
                                            p,
                                            true,
                                            move || Action::StudioNudgeWord {
                                                verse_idx: idx,
                                                word_idx: w_idx,
                                                delta: 0.1,
                                            },
                                            ctx,
                                        ),
                                        btn_sm(
                                            "-0.1",
                                            None,
                                            BtnKind::Ghost,
                                            p,
                                            true,
                                            move || Action::StudioNudgeWord {
                                                verse_idx: idx,
                                                word_idx: w_idx,
                                                delta: -0.1,
                                            },
                                            ctx,
                                        ),
                                        meta_chip(&wt, None, p.surface, p.text_secondary, p.border),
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
                        .background(p.surface.to_reactor())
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
                .background(item_bg.to_reactor())
                .border_brush(item_border.to_reactor())
                .border_thickness(Thickness::uniform(if is_active { 1.5 } else { 1.0 }))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(11.0))
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(6.0)
                        .children(row_items),
                )
                .into(),
        );
    }

    left_children.push(
        StackPanel::new()
            .orientation(Orientation::Vertical)
            .spacing(8.0)
            .children((
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR])
                    .children((
                        btn_sm(
                            "הוסף בית",
                            Some(IconName::Plus),
                            BtnKind::Ghost,
                            p,
                            true,
                            || Action::StudioAddVerse,
                            ctx,
                        )
                        .grid_column(0),
                        rtl_text(
                            &format!("בתים ותזמונים ({})", st.verses.len()),
                            13.0,
                            FontWeight::SEMI_BOLD,
                            p.text_secondary,
                        )
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center),
                    )),
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children(verse_views),
            ))
            .into(),
    );

    StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(16.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, 12.0))
        .children(left_children)
}

// ---------------------------------------------------------------------------
// TAB 3: Setlist / Performance Builder (matches #tab-setlist + 3 export tiles)
// ---------------------------------------------------------------------------

fn render_setlist_tab(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let sl = &model.setlist;

    let editing_id_del = sl.editing_id.clone();
    let editing_name_del = sl.name.clone();

    let mut header_actions: Vec<View> = vec![btn_text(
        "הופעה חדשה",
        Some(IconName::Plus),
        BtnKind::Primary,
        p,
        || Action::SetlistNew,
        ctx,
    )
    .into()];
    if let Some(pid) = editing_id_del {
        header_actions.push(
            btn_text(
                "מחק הופעה",
                Some(IconName::Trash),
                BtnKind::Danger,
                p,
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

    let hdr = page_header(
        "עריכת הופעה",
        "בחר הופעה או צור חדשה, סדר את השירים מהספרייה, וייצא מצגת, סרטון או במה חיה.",
        header_actions,
        p,
    );

    // Performance selector pills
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
            btn_sm(
                &name,
                None,
                if active {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                },
                p,
                true,
                move || Action::SetlistSelect(id.clone()),
                ctx,
            )
            .into(),
        );
    }

    // Right panel (3fr): performance details + queue + 3-tile export grid
    let total_songs = sl.song_ids.len();
    let total_dur = model.setlist_total_duration();
    let mut queue_rows: Vec<View> = Vec::new();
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
            meta.push(
                meta_chip(
                    &dur_lbl,
                    None,
                    p.surface,
                    p.text_secondary,
                    RgbColor::transparent(),
                )
                .into(),
            );
        }
        if let Some(b) = bpm_lbl {
            meta.push(meta_chip(&b, None, p.bpm_bg, p.bpm_fg, RgbColor::transparent()).into());
        }

        queue_rows.push(
            Border::new()
                .background(p.surface_muted.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::xy(12.0, 10.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                        .column_spacing(12.0)
                        .children((
                            StackPanel::new()
                                .grid_column(0)
                                .orientation(Orientation::Horizontal)
                                .spacing(4.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    icon_only_btn(
                                        IconName::Trash,
                                        BtnKind::Danger,
                                        28.0,
                                        13.0,
                                        p,
                                        true,
                                        move || Action::SetlistRemoveSong(idx),
                                        ctx,
                                    ),
                                    icon_only_btn(
                                        IconName::Down,
                                        BtnKind::Ghost,
                                        28.0,
                                        13.0,
                                        p,
                                        idx + 1 < total_songs,
                                        move || Action::SetlistMoveSong { idx, delta: 1 },
                                        ctx,
                                    ),
                                    icon_only_btn(
                                        IconName::Up,
                                        BtnKind::Ghost,
                                        28.0,
                                        13.0,
                                        p,
                                        idx > 0,
                                        move || Action::SetlistMoveSong { idx, delta: -1 },
                                        ctx,
                                    ),
                                )),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .spacing(2.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    TextBlock::new()
                                        .text(title)
                                        .font_family(FONT_UI)
                                        .font_size(14.5)
                                        .font_weight(FontWeight::SEMI_BOLD)
                                        .foreground(p.text.to_reactor())
                                        .text_alignment(TextAlignment::Right)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .max_lines(1),
                                    TextBlock::new()
                                        .text(artist)
                                        .font_family(FONT_UI)
                                        .font_size(12.5)
                                        .foreground(p.artist_text.to_reactor())
                                        .text_alignment(TextAlignment::Right)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .max_lines(1),
                                )),
                            StackPanel::new()
                                .grid_column(2)
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    StackPanel::new()
                                        .orientation(Orientation::Horizontal)
                                        .spacing(5.0)
                                        .children(meta),
                                    TextBlock::new()
                                        .text(format!("{}", idx + 1))
                                        .font_family(FONT_MONO)
                                        .font_size(13.0)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(p.primary.to_reactor())
                                        .vertical_alignment(VerticalAlignment::Center),
                                )),
                        )),
                )
                .into(),
        );
    }

    // Iconic 3-tile export & launch grid (.export-grid in index.html & style.css!)
    let export_tile = |title: &'static str,
                       desc: &'static str,
                       icon: IconName,
                       bg: RgbColor,
                       hover: RgbColor,
                       fg: RgbColor,
                       desc_fg: RgbColor,
                       border: RgbColor,
                       icon_box_bg: RgbColor,
                       enabled: bool,
                       on_click: Box<dyn Fn() -> Action + 'static>| {
        let overrides = button_overrides(bg, hover, fg, border, border, 12.0, p);
        let sender = ctx.sender();
        Button::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .background(bg.to_reactor())
            .padding(Thickness::uniform(14.0))
            .resource_overrides(overrides)
            .is_enabled(enabled)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .children((
                        Border::new()
                            .width(34.0)
                            .height(34.0)
                            .corner_radius(CornerRadius::uniform(8.0))
                            .background(icon_box_bg.to_reactor())
                            .horizontal_alignment(HorizontalAlignment::Right)
                            .content(
                                lucide_icon(icon, 17.0, fg)
                                    .horizontal_alignment(HorizontalAlignment::Center)
                                    .vertical_alignment(VerticalAlignment::Center),
                            ),
                        rtl_text(title, 14.0, FontWeight::BOLD, fg),
                        rtl_text(desc, 11.5, FontWeight::NORMAL, desc_fg),
                    )),
            )
            .on_click(move || {
                let _ = sender.send(on_click());
            })
    };

    let pid_pptx = sl.editing_id.clone();
    let pid_mp4 = sl.editing_id.clone();

    let tile_pptx = export_tile(
        "מצגת PowerPoint",
        "קובץ .pptx עם שמע",
        IconName::Slides,
        if p.is_original { p.gold } else { p.fill },
        if p.is_original {
            p.gold_hover
        } else {
            p.surface_hover
        },
        if p.is_original { p.on_primary } else { p.text },
        if p.is_original {
            RgbColor::rgba(0x0b, 0x0f, 0x19, 185)
        } else {
            p.text_secondary
        },
        if p.is_original { p.gold } else { p.border },
        if p.is_original {
            RgbColor::rgba(0xff, 0xff, 0xff, 55)
        } else {
            p.surface
        },
        pid_pptx.is_some() && total_songs > 0,
        Box::new(move || {
            Action::OpenPptxExport(ExportTarget::Performance(
                pid_pptx.clone().unwrap_or_default(),
            ))
        }),
    );

    let tile_mp4 = export_tile(
        "סרטון קריוקי",
        "קובץ .mp4 של כל ההופעה",
        IconName::Video,
        p.export_video_bg,
        p.export_video_hover,
        p.export_video_fg,
        if p.is_original {
            RgbColor::rgba(0xff, 0xff, 0xff, 195)
        } else {
            p.text_secondary
        },
        if p.is_original {
            RgbColor::transparent()
        } else {
            p.border
        },
        if p.is_original {
            RgbColor::rgba(0xff, 0xff, 0xff, 46)
        } else {
            p.surface
        },
        pid_mp4.is_some() && total_songs > 0,
        Box::new(move || {
            Action::OpenVideoExport(ExportTarget::Performance(
                pid_mp4.clone().unwrap_or_default(),
            ))
        }),
    );

    let tile_stage = export_tile(
        "מצב במה חי",
        "מסך מלא עם מוזיקה",
        IconName::Screen,
        if p.is_original {
            RgbColor::rgba(0x38, 0xbd, 0xf8, 16)
        } else {
            p.primary
        },
        if p.is_original {
            RgbColor::rgba(0x38, 0xbd, 0xf8, 36)
        } else {
            p.primary_hover
        },
        if p.is_original {
            p.primary
        } else {
            p.on_primary
        },
        if p.is_original {
            p.text_secondary
        } else {
            p.on_primary
        },
        p.primary,
        if p.is_original {
            RgbColor::rgba(0x38, 0xbd, 0xf8, 36)
        } else {
            RgbColor::rgba(0xff, 0xff, 0xff, 40)
        },
        total_songs > 0,
        Box::new(|| Action::StartStageSetlist),
    );

    let export_grid = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(8.0)
        .margin(Thickness::new(0.0, 12.0, 0.0, 0.0))
        .children((
            rtl_text(
                "ייצוא והפעלה",
                12.5,
                FontWeight::SEMI_BOLD,
                p.text_secondary,
            ),
            Grid::new()
                .columns([GridLength::STAR, GridLength::STAR, GridLength::STAR])
                .column_spacing(10.0)
                .children((
                    tile_stage.grid_column(0),
                    tile_mp4.grid_column(1),
                    tile_pptx.grid_column(2),
                )),
        ));

    let right_panel = panel(
        p,
        Thickness::uniform(22.0),
        Grid::new()
            .rows([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
            ])
            .row_spacing(14.0)
            .children((
                Grid::new()
                    .grid_row(0)
                    .columns([GridLength::Star(0.7), GridLength::Star(1.3)])
                    .column_spacing(12.0)
                    .children((
                        labeled_field(
                            "תאריך",
                            rtl_textbox(
                                &sl.date,
                                "DD/MM/YYYY",
                                p,
                                true,
                                false,
                                Action::SetlistSetDate,
                                ctx,
                            ),
                            p,
                        )
                        .grid_column(0),
                        labeled_field(
                            "שם ההופעה / האירוע",
                            rtl_textbox(
                                &sl.name,
                                "למשל: ערב שירי ארץ ישראל",
                                p,
                                false,
                                false,
                                Action::SetlistSetName,
                                ctx,
                            ),
                            p,
                        )
                        .grid_column(1),
                    )),
                Grid::new()
                    .grid_row(1)
                    .columns([GridLength::Auto, GridLength::STAR])
                    .children((
                        btn_sm(
                            "סדר לפי BPM",
                            Some(IconName::Activity),
                            BtnKind::Ghost,
                            p,
                            total_songs > 1,
                            || Action::SetlistSortByBpm,
                            ctx,
                        )
                        .grid_column(0),
                        StackPanel::new()
                            .grid_column(1)
                            .orientation(Orientation::Horizontal)
                            .spacing(10.0)
                            .horizontal_alignment(HorizontalAlignment::Right)
                            .vertical_alignment(VerticalAlignment::Center)
                            .children((
                                meta_chip(
                                    &format_minutes_he(total_dur),
                                    Some(IconName::Clock),
                                    p.fill,
                                    p.text_secondary,
                                    RgbColor::transparent(),
                                ),
                                rtl_text(
                                    &format!("{total_songs} שירים"),
                                    13.5,
                                    FontWeight::SEMI_BOLD,
                                    p.text,
                                )
                                .vertical_alignment(VerticalAlignment::Center),
                            )),
                    )),
                ScrollViewer::new()
                    .grid_row(2)
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                    .content(
                        StackPanel::new()
                            .orientation(Orientation::Vertical)
                            .spacing(8.0)
                            .children(queue_rows),
                    ),
                export_grid.grid_row(3),
            )),
    );

    // Left panel (2fr): Available songs from library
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
                .background(p.surface_muted.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::xy(12.0, 9.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(10.0)
                        .children((
                            btn_sm(
                                "הוסף",
                                Some(IconName::Plus),
                                BtnKind::Secondary,
                                p,
                                true,
                                move || Action::SetlistAddSong(sid.clone()),
                                ctx,
                            )
                            .grid_column(0),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .spacing(2.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    TextBlock::new()
                                        .text(song.title())
                                        .font_family(FONT_UI)
                                        .font_size(14.0)
                                        .font_weight(FontWeight::SEMI_BOLD)
                                        .foreground(p.text.to_reactor())
                                        .text_alignment(TextAlignment::Right)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .max_lines(1),
                                    TextBlock::new()
                                        .text(song.artist())
                                        .font_family(FONT_UI)
                                        .font_size(12.0)
                                        .foreground(p.artist_text.to_reactor())
                                        .text_alignment(TextAlignment::Right)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .max_lines(1),
                                )),
                        )),
                )
                .into(),
        );
    }

    let left_panel = panel(
        p,
        Thickness::uniform(22.0),
        Grid::new()
            .rows([GridLength::Auto, GridLength::Auto, GridLength::STAR])
            .row_spacing(12.0)
            .children((
                rtl_text(
                    "הוספה מהספרייה",
                    16.0,
                    FontWeight::SEMI_BOLD,
                    p.panel_title_text,
                )
                .grid_row(0),
                rtl_textbox(
                    &sl.picker_search,
                    "סינון שירים",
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
                            .spacing(8.0)
                            .children(picker_rows),
                    ),
            )),
    );

    Grid::new()
        .rows([GridLength::Auto, GridLength::Auto, GridLength::STAR])
        .children((
            hdr.grid_row(0),
            StackPanel::new()
                .grid_row(1)
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .margin(Thickness::new(0.0, 0.0, 0.0, 14.0))
                .children(perf_pills),
            Grid::new()
                .grid_row(2)
                .columns([GridLength::Star(2.0), GridLength::Star(3.0)])
                .column_spacing(20.0)
                .children((left_panel.grid_column(0), right_panel.grid_column(1))),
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
    let song_artist = st.current_song().map(|s| s.artist()).unwrap_or("");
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

    let dock = Border::new()
        .background(Color::argb(220, 11, 15, 25))
        .border_brush(Color::argb(65, 255, 255, 255))
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(16.0))
        .padding(Thickness::xy(20.0, 12.0))
        .margin(Thickness::new(28.0, 0.0, 28.0, 22.0))
        .max_width(1040.0)
        .vertical_alignment(VerticalAlignment::Bottom)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(10.0)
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
                                .children((btn_sm(
                                    "יציאה (Esc)",
                                    Some(IconName::X),
                                    BtnKind::Danger,
                                    p,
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
                                    icon_only_btn(
                                        IconName::Next,
                                        BtnKind::Secondary,
                                        36.0,
                                        15.0,
                                        p,
                                        st.song_index + 1 < st.songs.len(),
                                        || Action::StageStepSong(1),
                                        ctx,
                                    ),
                                    btn_sm(
                                        "בית הבא",
                                        None,
                                        BtnKind::Ghost,
                                        p,
                                        !st.is_video_song,
                                        || Action::StageStepVerse(1),
                                        ctx,
                                    ),
                                    icon_only_btn(
                                        if st.is_playing {
                                            IconName::Pause
                                        } else {
                                            IconName::Play
                                        },
                                        BtnKind::Gold,
                                        44.0,
                                        18.0,
                                        p,
                                        true,
                                        || Action::StageTogglePlay,
                                        ctx,
                                    ),
                                    btn_sm(
                                        "בית קודם",
                                        None,
                                        BtnKind::Ghost,
                                        p,
                                        !st.is_video_song,
                                        || Action::StageStepVerse(-1),
                                        ctx,
                                    ),
                                    icon_only_btn(
                                        IconName::Prev,
                                        BtnKind::Secondary,
                                        36.0,
                                        15.0,
                                        p,
                                        st.song_index > 0,
                                        || Action::StageStepSong(-1),
                                        ctx,
                                    ),
                                )),
                            StackPanel::new()
                                .grid_column(2)
                                .orientation(Orientation::Vertical)
                                .horizontal_alignment(HorizontalAlignment::Right)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    TextBlock::new()
                                        .text(if count_badge.is_empty() {
                                            song_title.to_string()
                                        } else {
                                            format!("{song_title} ({count_badge})")
                                        })
                                        .font_family(FONT_UI)
                                        .font_size(14.0)
                                        .font_weight(FontWeight::BOLD)
                                        .foreground(Color::rgb(249, 250, 251))
                                        .text_alignment(TextAlignment::Right),
                                    TextBlock::new()
                                        .text(song_artist)
                                        .font_family(FONT_UI)
                                        .font_size(12.0)
                                        .foreground(p.artist_text.to_reactor())
                                        .text_alignment(TextAlignment::Right),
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
        .padding(Thickness::uniform(22.0))
        .width(width)
        .max_height(740.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .content(
            Grid::new()
                .rows([GridLength::Auto, GridLength::STAR])
                .row_spacing(16.0)
                .children((
                    Grid::new()
                        .grid_row(0)
                        .columns([GridLength::Auto, GridLength::STAR])
                        .children((
                            icon_only_btn(
                                IconName::X,
                                BtnKind::Ghost,
                                32.0,
                                15.0,
                                p,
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
        .map(|s| s.title().to_string())
        .unwrap_or_else(|| "תצוגה מקדימה".into());
    let artist = pv
        .song
        .as_ref()
        .map(|s| s.artist().to_string())
        .unwrap_or_default();

    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(12.0)
        .children((
            rtl_text(&artist, 13.5, FontWeight::MEDIUM, p.artist_text),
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
                    btn_text("סגור", None, BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    btn_text(
                        "מסך מלא",
                        Some(IconName::Screen),
                        BtnKind::Gold,
                        p,
                        || Action::PreviewToFullscreen,
                        ctx,
                    ),
                    btn_text(
                        if pv.is_playing { "השהה" } else { "נגן" },
                        Some(if pv.is_playing {
                            IconName::Pause
                        } else {
                            IconName::Play
                        }),
                        BtnKind::Primary,
                        p,
                        || Action::PreviewTogglePlay,
                        ctx,
                    ),
                )),
        ));

    modal_shell(&title, 740.0, p, body, ctx)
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
            "https://www.youtube.com/watch?v=...",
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
            .spacing(10.0)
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
                )
                .vertical_alignment(VerticalAlignment::Center),
                btn_text(
                    "בחר קובץ MP4",
                    Some(IconName::Upload),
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
                    btn_sm(
                        "קובץ מהמחשב",
                        Some(IconName::Upload),
                        if !vi.mode_youtube {
                            BtnKind::Primary
                        } else {
                            BtnKind::Secondary
                        },
                        p,
                        true,
                        || Action::VideoImportSetModeYoutube(false),
                        ctx,
                    ),
                    btn_sm(
                        "מיוטיוב",
                        Some(IconName::Youtube),
                        if vi.mode_youtube {
                            BtnKind::Primary
                        } else {
                            BtnKind::Secondary
                        },
                        p,
                        true,
                        || Action::VideoImportSetModeYoutube(true),
                        ctx,
                    ),
                )),
            source_input,
            labeled_field(
                "שם השיר",
                rtl_textbox(
                    &vi.title,
                    "אופציונלי ליוטיוב",
                    p,
                    false,
                    false,
                    Action::VideoImportSetTitle,
                    ctx,
                ),
                p,
            ),
            labeled_field(
                "שם האמן",
                rtl_textbox(
                    &vi.artist,
                    "",
                    p,
                    false,
                    false,
                    Action::VideoImportSetArtist,
                    ctx,
                ),
                p,
            ),
            rtl_text(&vi.status, 12.5, FontWeight::NORMAL, p.text_secondary),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .children((
                    btn_text("ביטול", None, BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    btn_styled(
                        if vi.busy {
                            "מייבא..."
                        } else {
                            "ייבא סרטון"
                        },
                        Some(IconName::Film),
                        BtnKind::Primary,
                        p,
                        13.5,
                        Thickness::xy(16.0, 8.0),
                        9.0,
                        !vi.busy,
                        || Action::VideoImportSubmit,
                        ctx,
                    ),
                )),
        ));

    modal_shell("ייבוא סרטון קריוקי", 520.0, p, body, ctx)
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
                    )
                    .vertical_alignment(VerticalAlignment::Center),
                    btn_text(
                        "בחר קובץ CSV",
                        Some(IconName::Upload),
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
                    btn_text("סגור", None, BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    btn_styled(
                        if ci.busy {
                            "מייבא..."
                        } else {
                            "התחל ייבוא"
                        },
                        Some(IconName::Table),
                        BtnKind::Primary,
                        p,
                        13.5,
                        Thickness::xy(16.0, 8.0),
                        9.0,
                        !ci.busy && ci.file_path.is_some(),
                        || Action::CsvImportStart,
                        ctx,
                    ),
                )),
        ));

    modal_shell("ייבוא רשימה מ-CSV", 540.0, p, body, ctx)
}

fn render_pptx_modal(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let pm = &model.pptx_modal;
    let mut actions: Vec<View> =
        vec![btn_text("סגור", None, BtnKind::Ghost, p, || Action::CloseModal, ctx).into()];
    if let Some(out) = pm.last_output.clone() {
        actions.push(
            btn_text(
                "פתח בתיקייה",
                Some(IconName::Download),
                BtnKind::Secondary,
                p,
                move || Action::RevealExport(out.clone()),
                ctx,
            )
            .into(),
        );
    }
    actions.push(
        btn_styled(
            if pm.busy {
                "מייצא..."
            } else {
                "ייצא PowerPoint"
            },
            Some(IconName::Slides),
            BtnKind::Gold,
            p,
            13.5,
            Thickness::xy(16.0, 8.0),
            9.0,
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

    modal_shell("ייצוא מצגת PowerPoint", 480.0, p, body, ctx)
}

fn render_video_export_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let ve = &model.video_export;
    let fps_btn = |fps: f64| {
        let active = (ve.fps - fps).abs() < 0.5;
        btn_sm(
            &format!("{} FPS", fps as i32),
            None,
            if active {
                BtnKind::Primary
            } else {
                BtnKind::Secondary
            },
            p,
            !ve.busy,
            move || Action::VideoExportSetFps(fps),
            ctx,
        )
    };

    let mut actions: Vec<View> =
        vec![btn_text("סגור", None, BtnKind::Ghost, p, || Action::CloseModal, ctx).into()];
    if let Some(out) = ve.last_output.clone() {
        actions.push(
            btn_text(
                "פתח בתיקייה",
                Some(IconName::Download),
                BtnKind::Secondary,
                p,
                move || Action::RevealExport(out.clone()),
                ctx,
            )
            .into(),
        );
    }
    actions.push(
        btn_styled(
            if ve.busy {
                "מרנדר..."
            } else {
                "ייצא MP4"
            },
            Some(IconName::Video),
            BtnKind::Primary,
            p,
            13.5,
            Thickness::xy(16.0, 8.0),
            9.0,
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

    modal_shell("ייצוא סרטון קריוקי MP4", 500.0, p, body, ctx)
}

fn render_youtube_search_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let ys = &model.youtube_search;
    let title = match ys.target {
        SearchTarget::Karaoke => "חיפוש גרסת קריוקי ביוטיוב",
        SearchTarget::Singer => "חיפוש הקליפ המקורי ביוטיוב",
    };

    let mut result_views: Vec<View> = Vec::new();
    for (idx, pick) in ys.results.iter().enumerate() {
        result_views.push(
            Border::new()
                .background(p.surface_muted.to_reactor())
                .border_brush(p.border.to_reactor())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(11.0))
                .content(
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::STAR])
                        .column_spacing(10.0)
                        .children((
                            btn_sm(
                                "בחר והורד",
                                Some(IconName::Download),
                                BtnKind::Primary,
                                p,
                                true,
                                move || Action::YoutubeSearchPick(idx),
                                ctx,
                            )
                            .grid_column(0),
                            StackPanel::new()
                                .grid_column(1)
                                .orientation(Orientation::Vertical)
                                .spacing(2.0)
                                .children((
                                    rtl_text(&pick.title, 13.5, FontWeight::SEMI_BOLD, p.text),
                                    rtl_text(
                                        &format!("{} · {}", pick.channel, pick.duration),
                                        12.0,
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
                    btn_sm(
                        if ys.busy { "מחפש..." } else { "חפש" },
                        Some(IconName::Search),
                        BtnKind::Ai,
                        p,
                        !ys.busy,
                        || Action::YoutubeSearchRun,
                        ctx,
                    )
                    .grid_column(0),
                    rtl_textbox(
                        &ys.extra_query,
                        "בקשה מיוחדת (למשל: acoustic)",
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
                        btn_text("ביטול", None, BtnKind::Ghost, p, || Action::CloseModal, ctx),
                        btn_text(
                            "החל צבע",
                            Some(IconName::Check),
                            BtnKind::Primary,
                            p,
                            || Action::ColorPickerApply,
                            ctx,
                        ),
                    )),
            ));

    modal_shell(
        &format!("בחירת {}", cp.field.label_he()),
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
                    p.surface_muted.to_reactor()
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
                            btn_sm(
                                &heard_lbl,
                                None,
                                BtnKind::Secondary,
                                p,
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
                .children((btn_sm(
                    if tr.filter_changed_only {
                        "הצג את כל המילים"
                    } else {
                        "הצג רק הבדלים"
                    },
                    None,
                    BtnKind::Secondary,
                    p,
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
                    btn_text("ביטול", None, BtnKind::Ghost, p, || Action::CloseModal, ctx),
                    btn_text(
                        "החל תיקונים",
                        Some(IconName::Check),
                        BtnKind::Primary,
                        p,
                        || Action::ReviewApply,
                        ctx,
                    ),
                )),
        ));

    modal_shell("בדיקת תמלול ומילים", 620.0, p, body, ctx)
}

fn render_confirm_delete_modal(
    model: &AppModel,
    p: Palette,
    ctx: &ViewContext<SingAlongApp>,
) -> View {
    let prompt = match &model.confirm_delete {
        Some(DeleteTarget::Song { title, .. }) => format!("למחוק לצמיתות את השיר \"{title}\"?"),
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
                    btn_text(
                        "ביטול",
                        None,
                        BtnKind::Secondary,
                        p,
                        || Action::CloseModal,
                        ctx,
                    ),
                    btn_text(
                        "מחק",
                        Some(IconName::Trash),
                        BtnKind::Danger,
                        p,
                        || Action::ConfirmDelete,
                        ctx,
                    ),
                )),
        ));

    modal_shell("אישור מחיקה", 420.0, p, body, ctx)
}

fn render_settings_modal(model: &AppModel, p: Palette, ctx: &ViewContext<SingAlongApp>) -> View {
    let paths = crate::config::paths();
    let key_status = if model.api_key_configured() {
        "מוגדר ומוכן לשימוש"
    } else {
        "לא מוגדר (הוסף GEMINI_API_KEY בקובץ .env)"
    };
    let body = StackPanel::new()
        .orientation(Orientation::Vertical)
        .spacing(10.0)
        .children((
            rtl_text(
                &format!("תיקיית ספרייה: {}", paths.home.display()),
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
                .children((btn_text(
                    "סגור",
                    None,
                    BtnKind::Primary,
                    p,
                    || Action::CloseModal,
                    ctx,
                ),)),
        ));

    modal_shell("הגדרות ומצב מערכת", 520.0, p, body, ctx)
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
                    meta_chip(k, None, p.fill, p.primary, p.border).grid_column(0),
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
            .children((btn_text(
                "הבנתי",
                None,
                BtnKind::Primary,
                p,
                || Action::CloseModal,
                ctx,
            ),))
            .into(),
    );

    modal_shell(
        "קיצורי מקלדת",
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
    let accent = match kind {
        "success" => p.success,
        "error" => p.danger,
        _ => p.primary,
    };
    let sender = ctx.sender();
    Border::new()
        .background(p.surface_raised.to_reactor())
        .border_brush(accent.to_reactor())
        .border_thickness(Thickness::new(1.0, 1.0, 4.0, 1.0))
        .corner_radius(CornerRadius::uniform(10.0))
        .padding(Thickness::xy(18.0, 11.0))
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
                .foreground(p.text.to_reactor()),
        )
        .into()
}
