//! Freelens theme files: parsing, fallback to the default theme and the accent colour.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::files;

/// `0xRRGGBBAA`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    /// `#rgb`, `#rrggbb` or `#rrggbbaa`, the forms a theme file may use.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        match digits.len() {
            3 => {
                let (r, g, b) = (value >> 8 & 0xf, value >> 4 & 0xf, value & 0xf);
                Some(Self((r * 17) << 24 | (g * 17) << 16 | (b * 17) << 8 | 0xff))
            }
            6 => Some(Self(value << 8 | 0xff)),
            8 => Some(Self(value)),
            _ => None,
        }
    }

    /// Relative luminance as WCAG defines it.
    fn luminance(self) -> f64 {
        let channel = |shift: u32| {
            let v = f64::from(self.0 >> shift & 0xff) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8)
    }

    fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// Declares a set of colour tokens, so a misspelt token does not compile.
macro_rules! tokens {
    ($name:ident { $($field:ident),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name<C = Color> { $(pub $field: C),* }

        impl<C> $name<C> {
            pub fn map<D>(self, f: impl Fn(C) -> D) -> $name<D> {
                $name { $($field: f(self.$field)),* }
            }
        }

        impl $name {
            const NAMES: &[&str] = &[$(stringify!($field)),*];

            /// Every token the file leaves out comes from `base`.
            fn read(values: &HashMap<String, String>, base: Option<&Self>) -> Result<Self> {
                Ok(Self { $($field: token(values, stringify!($field), base.map(|b| b.$field))?),* })
            }
        }
    };
}

tokens!(Palette {
        blue, magenta, golden, half_gray, primary, text_color_primary, text_color_secondary,
        text_color_tertiary, text_color_accent, text_color_dimmed, text_color_on_primary,
        border_color, border_faint_color, main_background, secondary_background, content_color,
        layout_background, layout_tabs_background, layout_tabs_active_color, layout_tabs_line_color,
        sidebar_background, sidebar_logo_background, sidebar_active_color,
        sidebar_submenu_active_color, sidebar_item_hover_background, badge_background_color,
        button_primary_background, button_default_background, button_light_background,
        button_accent_background, button_disabled_background, table_bgc_stripe, table_bgc_selected,
        table_header_background, table_header_color, table_selected_row_color, helm_logo_background,
        helm_stable_repo, helm_incubator_repo, helm_description_hr,
        helm_description_blockquote_color, helm_description_blockquote_border,
        helm_description_blockquote_background, helm_description_headers, helm_description_h6,
        helm_description_td_border, helm_description_tr_background,
        helm_description_code_background, helm_description_pre_background,
        helm_description_pre_color, color_success, color_ok, color_info, color_error,
        color_soft_error, color_warning, color_vague, color_terminated, dock_head_background,
        dock_info_background, dock_info_border_color, dock_editor_background, dock_editor_tag,
        dock_editor_keyword, dock_editor_comment, dock_editor_active_line_background,
        dock_badge_background, dock_tab_border_color, dock_tab_active_background, logs_background,
        logs_foreground, log_row_hover_background, dialog_text_color, dialog_background,
        dialog_header_background, dialog_footer_background, drawer_toggler_background,
        drawer_title_text, drawer_subtitle_background, drawer_item_name_color,
        drawer_item_value_color, cluster_menu_background, cluster_menu_border_color,
        cluster_menu_cell_background, cluster_menu_cell_outline, cluster_settings_background,
        add_cluster_icon_color, box_shadow, icon_active_color, icon_active_background,
        filter_area_background, chart_live_bar_background, chart_stripes_color,
        chart_capacity_color, pie_chart_default_color, input_option_hover_color,
        input_control_background, input_control_border, input_control_hover_border,
        line_progress_background, radio_active_background, menu_active_background,
        menu_selected_option_bgc, canvas_background, scroll_bar_color, settings_background,
        settings_color, nav_selected_background, nav_hover_color, hr_color, tooltip_background,
});

tokens!(TerminalPalette {
        background, foreground, cursor, cursor_accent, selection_background,
        selection_inactive_background, black, red, green, yellow, blue, magenta, cyan, white,
        bright_black, bright_red, bright_green, bright_yellow, bright_blue, bright_magenta,
        bright_cyan, bright_white,
});

fn token(values: &HashMap<String, String>, field: &str, base: Option<Color>) -> Result<Color> {
    let name = camel(field);
    match values.get(&name) {
        Some(text) => {
            Color::parse(text).ok_or_else(|| Error::Theme(format!("{name}: \"{text}\" is not a color")))
        }
        None => base.ok_or_else(|| Error::Theme(format!("{name} is missing"))),
    }
}

fn camel(snake: &str) -> String {
    let mut out = String::with_capacity(snake.len());
    let mut upper = false;
    for c in snake.chars() {
        match c {
            '_' => upper = true,
            c if upper => {
                out.extend(c.to_uppercase());
                upper = false;
            }
            c => out.push(c),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Dark,
    Light,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThemeFile {
    api_version: String,
    kind: String,
    metadata: Metadata,
    spec: Spec,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    dark: Option<VariantSpec>,
    light: Option<VariantSpec>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VariantSpec {
    colors: HashMap<String, String>,
    terminal_colors: HashMap<String, String>,
    editor: EditorSpec,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditorSpec {
    colors: HashMap<String, String>,
}

/// One theme in one variant, complete.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub variant: Variant,
    pub colors: Palette,
    pub terminal: TerminalPalette,
    pub editor_background: Color,
    pub editor_foreground: Color,
}

pub struct ThemeSource {
    pub name: String,
    pub display_name: String,
    spec: Spec,
}

const DEFAULT: &str = include_str!("../../../assets/themes/freelens.theme.yaml");

pub const BUILT_IN: &[&str] = &[
    DEFAULT,
    include_str!("../../../assets/themes/ayu.theme.yaml"),
    include_str!("../../../assets/themes/ayu-mirage.theme.yaml"),
    include_str!("../../../assets/themes/catppuccin.theme.yaml"),
    include_str!("../../../assets/themes/dracula.theme.yaml"),
    include_str!("../../../assets/themes/graphite.theme.yaml"),
    include_str!("../../../assets/themes/high-contrast.theme.yaml"),
    include_str!("../../../assets/themes/solarized.theme.yaml"),
];

/// The accents Freelens offers, in its order.
pub const ACCENTS: &[(&str, Color)] = &[
    ("Red", Color(0xa55a5aff)),
    ("Orange", Color(0x926b4fff)),
    ("Olive", Color(0x777341ff)),
    ("Green", Color(0x4d8051ff)),
    ("Teal", Color(0x00a7a0ff)),
    ("Cyan", Color(0x00bcd4ff)),
    ("Sky", Color(0x29b6f6ff)),
    ("Blue", Color(0x2196f3ff)),
    ("Indigo", Color(0x5c6bc0ff)),
    ("Violet", Color(0x7c4dffff)),
    ("Purple", Color(0x9c27b0ff)),
    ("Lavender", Color(0xb39ddbff)),
    ("Pink", Color(0xd81b60ff)),
    ("Rose", Color(0xf06292ff)),
    ("Gray", Color(0x6c757dff)),
];

/// The themes of the app and of the user, and the files that are no themes.
pub struct Themes {
    /// The path is the file of a theme of the user.
    pub all: Vec<(ThemeSource, Option<PathBuf>)>,
    /// The name of a file and what is wrong with it.
    pub invalid: Vec<(String, String)>,
}

/// A larger file is not a theme.
pub const LIMIT: usize = 1 << 20;

fn is_theme_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["yaml", "yml", "json"].contains(&e))
}

impl Themes {
    /// Reads the folder of the user. A missing folder means that there are no own themes.
    pub fn read(folder: &Path) -> Self {
        // The built-in files are checked by a test.
        let mut all: Vec<_> = BUILT_IN.iter().filter_map(|yaml| Some((ThemeSource::parse(yaml).ok()?, None))).collect();
        let mut invalid = Vec::new();
        let mut paths: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_theme_file(p)).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match files::read_text(&path, LIMIT as u64).and_then(|text| ThemeSource::checked(&text)) {
                Ok(theme) if all.iter().any(|(t, _)| t.name == theme.name) => invalid.push((name, format!("another theme has the name {}", theme.name))),
                Ok(theme) => all.push((theme, Some(path))),
                Err(error) => invalid.push((name, error.to_string())),
            }
        }
        Self { all, invalid }
    }

    /// The theme with this name, or the default one.
    pub fn find(&self, name: &str) -> Option<&ThemeSource> {
        self.all.iter().find(|(t, _)| t.name == name).or(self.all.first()).map(|(t, _)| t)
    }
}

/// The file of a theme of the app.
pub fn built_in(name: &str) -> Option<&'static str> {
    BUILT_IN.iter().copied().find(|yaml| ThemeSource::parse(yaml).is_ok_and(|t| t.name == name))
}

/// Where a theme with this name is kept.
pub fn file_of(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.theme.yaml"))
}

impl ThemeSource {
    /// A theme from outside. Its name becomes a file name, and all its colours must be readable.
    pub fn checked(yaml: &str) -> Result<Self> {
        let theme = Self::parse(yaml)?;
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        if theme.name.is_empty() || theme.name.len() > 63 || theme.name.starts_with('.') || !theme.name.chars().all(is_plain) {
            return Err(Error::Theme("metadata.name has 1 to 63 letters, digits, hyphens, dots or underscores".into()));
        }
        for variant in theme.variants() {
            theme.resolve(variant, None)?;
        }
        Ok(theme)
    }

    pub fn variants(&self) -> Vec<Variant> {
        let dark = self.spec.dark.is_some().then_some(Variant::Dark);
        dark.into_iter().chain(self.spec.light.is_some().then_some(Variant::Light)).collect()
    }

    /// The names that have no meaning here, because they have a mistake or belong to a newer version.
    pub fn unknown(&self) -> Vec<String> {
        let mut out = Vec::new();
        for spec in [&self.spec.dark, &self.spec.light].into_iter().flatten() {
            for (values, names) in [(&spec.colors, Palette::NAMES), (&spec.terminal_colors, TerminalPalette::NAMES)] {
                out.extend(values.keys().filter(|key| !names.iter().any(|n| camel(n) == **key)).cloned());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The description and the author in one line.
    pub fn about(&self) -> String {
        let author = if self.spec.author.is_empty() { String::new() } else { format!("by {}", self.spec.author) };
        [self.spec.description.clone(), author].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
    }

    pub fn parse(yaml: &str) -> Result<Self> {
        let file: ThemeFile = serde_saphyr::from_str(yaml).map_err(|e| {
            // The next lines show a part of the file.
            let text = e.to_string();
            Error::Theme(text.lines().next().unwrap_or_default().trim_start_matches("error: ").to_owned())
        })?;
        if file.api_version != "freelens.app/v1" || file.kind != "Theme" {
            return Err(Error::Theme(format!(
                "expected kind Theme of freelens.app/v1, found {} of {}",
                file.kind, file.api_version
            )));
        }
        if file.spec.dark.is_none() && file.spec.light.is_none() {
            return Err(Error::Theme("the theme has neither a dark nor a light variant".into()));
        }
        Ok(Self { name: file.metadata.name, display_name: file.spec.display_name.clone(), spec: file.spec })
    }

    /// A theme with one variant is always shown in that variant.
    pub fn resolve(&self, wanted: Variant, accent: Option<Color>) -> Result<Theme> {
        let default = Self::parse(DEFAULT)?;
        let base = default.complete(wanted, None)?;
        let theme = match (&self.spec.dark, &self.spec.light, wanted) {
            (None, _, Variant::Dark) => self.complete(Variant::Light, Some(&default.complete(Variant::Light, None)?)),
            (_, None, Variant::Light) => self.complete(Variant::Dark, Some(&default.complete(Variant::Dark, None)?)),
            _ => self.complete(wanted, Some(&base)),
        }?;
        Ok(match accent {
            Some(accent) if accent != theme.colors.primary => theme.with_accent(accent),
            _ => theme,
        })
    }

    fn complete(&self, variant: Variant, base: Option<&Theme>) -> Result<Theme> {
        let spec = match variant {
            Variant::Dark => &self.spec.dark,
            Variant::Light => &self.spec.light,
        };
        let empty = VariantSpec::default();
        let spec = spec.as_ref().unwrap_or(&empty);
        let editor = |key: &str, fallback: u32, base: Option<Color>| {
            spec.editor.colors.get(key).and_then(|c| Color::parse(c)).or(base).unwrap_or(Color(fallback))
        };
        let (background, foreground) = match variant {
            Variant::Dark => (0x1e1e1eff, 0xd4d4d4ff),
            Variant::Light => (0xffffffff, 0x000000ff),
        };
        Ok(Theme {
            variant,
            colors: Palette::read(&spec.colors, base.map(|b| &b.colors))?,
            terminal: TerminalPalette::read(&spec.terminal_colors, base.map(|b| &b.terminal))?,
            editor_background: editor("editor.background", background, base.map(|b| b.editor_background)),
            editor_foreground: editor("editor.foreground", foreground, base.map(|b| b.editor_foreground)),
        })
    }
}

impl Theme {
    fn with_accent(mut self, accent: Color) -> Self {
        let (white, dark) = (Color(0xffffffff), Color(0x1e2124ff));
        let text = if accent.contrast(dark) > accent.contrast(white) { dark } else { white };
        let c = &mut self.colors;
        c.blue = accent;
        c.primary = accent;
        c.button_primary_background = accent;
        c.menu_active_background = accent;
        c.helm_stable_repo = accent;
        if self.variant == Variant::Light {
            c.sidebar_submenu_active_color = accent;
        }
        c.text_color_on_primary = text;
        c.sidebar_active_color = text;
        c.drawer_title_text = text;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_of_the_user() {
        let folder = std::env::temp_dir().join(format!("rens-themes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let own = "apiVersion: freelens.app/v1\nkind: Theme\nmetadata: {name: own}\nspec: {displayName: Own, author: Me, dark: {colors: {primary: '#102030', primry: '#102030'}}}";
        let files = [("a.yaml", own.to_owned()), ("b.yml", own.to_owned()), ("c.yaml", own.replace("own}", "../x}")), ("d.json", "{".into()), ("e.yaml", own.replace("own}", "e}").replace("#102030", "red-ish")), ("f.txt", "no".into())];
        files.iter().for_each(|(name, text)| std::fs::write(folder.join(name), text).unwrap());
        let themes = Themes::read(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(themes.all.len(), BUILT_IN.len() + 1);
        assert_eq!(themes.find("own").map(|t| (t.about(), t.variants(), t.unknown())), Some(("by Me".into(), vec![Variant::Dark], vec!["primry".to_owned()])));
        assert_eq!(themes.find("gone").map(|t| t.name.as_str()), Some("freelens"));
        assert_eq!(themes.invalid.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["b.yml", "c.yaml", "d.json", "e.yaml"]);
    }

    #[test]
    fn every_built_in_theme_resolves_in_both_variants() {
        assert_eq!(Themes::read(Path::new("/no/such")).all.len(), BUILT_IN.len());
        for source in BUILT_IN {
            let theme = ThemeSource::parse(source).unwrap();
            for variant in [Variant::Dark, Variant::Light] {
                theme.resolve(variant, None).unwrap();
            }
        }
    }

    #[test]
    fn default_colors_match_the_file() {
        let theme = ThemeSource::parse(DEFAULT).unwrap().resolve(Variant::Dark, None).unwrap();
        assert_eq!(theme.colors.primary, Color(0x00a7a0ff));
        assert_eq!(theme.colors.half_gray, Color(0x87909c80));
        assert_eq!(theme.colors.helm_description_blockquote_color, Color(0xbbbbbbff));
        assert_eq!(theme.terminal.bright_white, Color(0xeeeeecff));
        assert_eq!(theme.editor_background, Color(0x191919ff));
    }

    #[test]
    fn a_partial_theme_falls_back_and_keeps_its_only_variant() {
        let yaml = "apiVersion: freelens.app/v1\nkind: Theme\nmetadata: {name: x}\nspec:\n  displayName: X\n  dark:\n    colors:\n      primary: \"#fff\"\n";
        let theme = ThemeSource::parse(yaml).unwrap().resolve(Variant::Light, None).unwrap();
        assert_eq!(theme.variant, Variant::Dark);
        assert_eq!(theme.colors.primary, Color(0xffffffff));
        assert_eq!(theme.colors.main_background, Color(0x1e2124ff));
    }

    #[test]
    fn bad_files_are_refused() {
        for yaml in ["", "a: 1", "[]", "apiVersion: v2\nkind: Theme\nmetadata: {name: x}\nspec: {displayName: X, dark: {}}"] {
            assert!(ThemeSource::parse(yaml).is_err(), "{yaml}");
        }
        assert_eq!(Color::parse("#12"), None);
        assert_eq!(Color::parse("red"), None);
        assert_eq!(Color::parse("#+12345"), None);
    }

    #[test]
    fn accent_picks_readable_text() {
        let source = ThemeSource::parse(DEFAULT).unwrap();
        let light_accent = source.resolve(Variant::Dark, Some(Color(0xb39ddbff))).unwrap();
        assert_eq!(light_accent.colors.text_color_on_primary, Color(0x1e2124ff));
        assert_eq!(light_accent.colors.color_info, Color(0x00a7a0ff));
    }
}
