//! The active Freelens theme as GPUI colours, and its projection onto GPUI Kit components.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{Theme as KitTheme, ThemeMode};
use gpui_kit::*;
use k8r_core::model::Tone;
use k8r_core::state::Preferences;
use k8r_core::theme::{BUILT_IN, Color, Palette, TerminalPalette, Theme, ThemeSource, Variant};
use crate::ui::{self, px};

pub struct ActiveTheme {
    colors: Rc<Palette<Hsla>>,
    pub terminal: TerminalPalette<Hsla>,
    pub editor_background: Hsla,
}

impl Global for ActiveTheme {}

pub fn hsla(color: Color) -> Hsla {
    rgba(color.0).into()
}

/// The palette of the active theme.
pub fn pal(cx: &App) -> Rc<Palette<Hsla>> {
    cx.global::<ActiveTheme>().colors.clone()
}

pub fn tone(tone: Tone, cx: &App) -> Hsla {
    let p = pal(cx);
    match tone {
        Tone::Plain => p.text_color_primary,
        Tone::Ok => p.color_ok,
        Tone::Success => p.color_success,
        Tone::Info => p.color_info,
        Tone::Warning => p.color_warning,
        Tone::Error => p.color_error,
        Tone::SoftError => p.color_soft_error,
        Tone::Vague => p.color_vague,
        Tone::Terminated => p.color_terminated,
        Tone::Hex(rgb) => rgba(rgb << 8 | 0xff).into(),
    }
}

/// Applies the theme of the preferences. A name that is not known gives the default theme.
pub fn load(preferences: &Preferences, cx: &mut App) -> k8r_core::Result<()> {
    let dark = match preferences.theme_variant.as_str() {
        "dark" => true,
        "light" => false,
        _ => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
    };
    ui::set_zoom(preferences.zoom());
    let (variant, accent) =
        if dark { (Variant::Dark, &preferences.accent_color_dark) } else { (Variant::Light, &preferences.accent_color_light) };
    let sources = BUILT_IN.iter().map(|yaml| ThemeSource::parse(yaml)).collect::<k8r_core::Result<Vec<_>>>()?;
    let source = sources.iter().find(|s| s.name == preferences.theme).or(sources.first());
    if let Some(source) = source {
        apply(source.resolve(variant, Color::parse(accent))?, cx);
    }
    Ok(())
}

fn apply(theme: Theme, cx: &mut App) {
    let mode = if theme.variant == Variant::Dark { ThemeMode::Dark } else { ThemeMode::Light };
    KitTheme::change(mode, None, cx);
    let (editor_bg, editor_fg) = (hsla(theme.editor_background), hsla(theme.editor_foreground));
    let p = theme.colors.map(hsla);
    KitTheme::update(cx, |kit| {
        kit.font_family = "Roboto".into();
        kit.mono_font_family = "RobotoMono Nerd Font".into();
        kit.font_size = px(14.);
        kit.mono_font_size = px(12.);
        kit.radius = px(3.);
        kit.radius_lg = px(3.);
        let c = &mut kit.colors;
        c.background = p.content_color;
        c.foreground = p.text_color_primary;
        c.border = p.border_faint_color;
        c.input = p.input_control_border;
        c.primary = p.button_primary_background;
        c.primary_hover = p.button_primary_background.opacity(0.9);
        c.primary_active = p.button_primary_background.opacity(0.8);
        c.primary_foreground = p.text_color_on_primary;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.accent = p.menu_active_background;
        c.accent_foreground = p.text_color_on_primary;
        c.muted = p.layout_background;
        c.muted_foreground = p.text_color_dimmed;
        c.popover = p.content_color;
        c.popover_foreground = p.text_color_primary;
        c.link = p.primary;
        c.link_hover = p.text_color_accent;
        c.ring = p.primary;
        c.caret = p.text_color_accent;
        c.danger = p.color_error;
        c.success = p.color_success;
        c.warning = p.color_warning;
        c.info = p.color_info;
        c.scrollbar_thumb = p.scroll_bar_color;
        c.scrollbar_thumb_hover = p.scroll_bar_color;
        c.selection = p.primary.opacity(0.35);
        c.tab_bar = p.layout_tabs_background;
        let style = &mut Arc::make_mut(&mut kit.highlight_theme).style;
        style.editor_background = Some(editor_bg);
        style.editor_foreground = Some(editor_fg);
    });
    cx.set_global(ActiveTheme { colors: Rc::new(p), terminal: theme.terminal.map(hsla), editor_background: editor_bg });
}
