/// A shortcut with ⌘ on macOS and with Ctrl on other systems.
macro_rules! secondary {
    ($key:literal) => { if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) } };
}

mod act;
mod bench;
mod cards;
mod chart;
mod charts;
mod cluster;
mod dock;
mod drawer;
mod edit;
mod forms;
mod forwards;
mod helm;
mod icons;
mod list;
mod logs;
mod metrics;
mod overview;
mod preferences;
mod repositories;
mod shell;
mod store;
mod terminal;
mod theme;
mod ui;

use std::borrow::Cow;

use gpui_kit::*;

/// The icons of Freelens, then the ones of GPUI Kit.
struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        fn icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("icons/", $name, ".svg") => Some(include_bytes!(concat!("../../../assets/icons/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

icons!(
    "arrow-spinner", "configuration", "crane", "group", "helm", "install", "kube", "license", "logout", "nodes",
    "notice", "push_off", "push_pin", "spinner", "ssh", "storage", "terminal", "user", "users", "wheel", "workloads",
    // Glyphs of the Material Icons font for the menus, which take only drawings.
    "autorenew", "history", "refresh", "bug_report", "create", "delete", "delete_forever", "delete_sweep", "edit", "insert_drive_file", "open_in_browser", "open_with", "pageview",
    "pause_circle_filled", "play_arrow", "play_circle_filled", "play_circle_outline", "star", "stop", "subject",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icon(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Roboto-Light.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-LightItalic.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Roboto-Bold.ttf"),
    include_bytes!("../../../assets/fonts/MaterialIcons-Regular.ttf"),
    include_bytes!("../../../assets/fonts/RobotoMonoNerdFont-Regular.ttf"),
];

fn main() {
    gpui_kit::application().with_assets(Assets).run(|cx| {
        gpui_kit::init(cx);
        terminal::bind_keys(cx);
        dock::bind_keys(cx);
        logs::bind_keys(cx);
        shell::bind_keys(cx);
        if let Err(error) = cx.text_system().add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect()) {
            eprintln!("k8r: cannot load the fonts: {error}");
        }
        let started = store::init(cx).and_then(|()| theme::load(&store::store(cx).read(cx).state.preferences.clone(), "", cx));
        if let Err(error) = started {
            eprintln!("k8r: {error}");
            std::process::exit(1);
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
            titlebar: Some(TitlebarOptions {
                title: Some("k8r".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(14.), px(13.))),
            }),
            ..Default::default()
        };
        if std::env::args().any(|a| a == "--bench") {
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| bench::Bench::new(window, cx))).detach_and_log_err(cx);
        } else {
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| shell::Shell::new(window, cx))).detach_and_log_err(cx);
        }
    });
}
