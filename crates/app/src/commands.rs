//! What the user can do from the menu of the system, with a shortcut and from the command palette.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::component::list::{List, ListDelegate, ListItem, ListState};
use gpui_kit::component::{IndexPath, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::drawer::link;
use crate::shell::{Page, Shell};
use crate::store::{Update, store};
use crate::theme::pal;
use crate::ui::px;

actions!(
    rens,
    [About, OpenPreferences, Hide, HideOthers, Quit, NewCluster, CloseWindow, GoBack, GoForward, OpenCatalog, OpenTerminal, OpenPalette, Reload, ActualSize, ZoomIn, ZoomOut, OpenWelcome, OpenLicenses]
);

/// The window with the shell. The actions of the menu come without one.
struct Main(AnyWindowHandle, WeakEntity<Shell>);

impl Global for Main {}

pub fn set_main(window: &Window, cx: &mut Context<Shell>) {
    let main = Main(window.window_handle(), cx.weak_entity());
    cx.set_global(main);
}

type Act = fn(&mut Shell, &mut Window, &mut Context<Shell>);

/// The action works also when nothing in the window has the focus. Without a window it opens one.
fn on<A: Action>(act: Act, cx: &mut App) {
    cx.on_action(move |_: &A, cx| {
        // The window is in use until the action ends.
        cx.defer(move |cx| {
            let main = cx.try_global::<Main>().map(|m| (m.0, m.1.clone()));
            let done = main.is_some_and(|(window, shell)| window.update(cx, |_, window, cx| shell.update(cx, |shell, cx| act(shell, window, cx))).is_ok_and(|done| done.is_ok()));
            if !done {
                crate::open_main(cx);
            }
        });
    });
}

fn zoom(cx: &mut App, zoom: fn(&rens_core::state::Preferences) -> u32) {
    store(cx).update(cx, |store, cx| store.change(cx, |state| state.preferences.zoom = zoom(&state.preferences)));
}

pub fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    on::<About>(|_, window, cx| about(window, cx), cx);
    on::<OpenLicenses>(|_, window, cx| message("Licenses", concat!(include_str!("../../../NOTICE"), "\n\n", include_str!("../../../assets/LICENSE-freelens")).into(), window, cx), cx);
    on::<OpenPreferences>(|shell, window, cx| shell.go(Page::Preferences, window, cx), cx);
    on::<NewCluster>(|shell, window, cx| shell.go(Page::AddCluster, window, cx), cx);
    on::<OpenCatalog>(|shell, window, cx| shell.go(Page::Catalog, window, cx), cx);
    on::<OpenTerminal>(|shell, window, cx| shell.go(Page::Terminal, window, cx), cx);
    on::<OpenWelcome>(|shell, window, cx| shell.go(Page::Welcome, window, cx), cx);
    on::<GoBack>(|shell, window, cx| shell.step(true, window, cx), cx);
    on::<GoForward>(|shell, window, cx| shell.step(false, window, cx), cx);
    on::<Reload>(Shell::reload, cx);
    on::<OpenPalette>(|shell, window, cx| {
        let commands = shell.commands(cx);
        shell.open_palette("Type a command or search...", commands, window, cx);
    }, cx);
    on::<CloseWindow>(|_, window, _| window.remove_window(), cx);
    on::<ActualSize>(|_, _, cx| zoom(cx, |_| 100), cx);
    on::<ZoomIn>(|_, _, cx| zoom(cx, |p| p.next_zoom(true)), cx);
    on::<ZoomOut>(|_, _, cx| zoom(cx, |p| p.next_zoom(false)), cx);
    cx.bind_keys([
        KeyBinding::new(secondary!(","), OpenPreferences, None),
        KeyBinding::new(secondary!("q"), Quit, None),
        KeyBinding::new(secondary!("shift-a"), NewCluster, None),
        KeyBinding::new(secondary!("shift-w"), CloseWindow, None),
        KeyBinding::new(secondary!("shift-c"), OpenCatalog, None),
        KeyBinding::new(secondary!("shift-p"), OpenPalette, None),
        KeyBinding::new(secondary!("["), GoBack, None),
        KeyBinding::new(secondary!("]"), GoForward, None),
        KeyBinding::new(secondary!("r"), Reload, None),
        KeyBinding::new(secondary!("0"), ActualSize, None),
        KeyBinding::new(secondary!("="), ZoomIn, None),
        KeyBinding::new(secondary!("+"), ZoomIn, None),
        KeyBinding::new(secondary!("-"), ZoomOut, None),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-h", Hide, None), KeyBinding::new("alt-cmd-h", HideOthers, None)]);
    }
    let line = MenuItem::separator;
    cx.set_menus([
        Menu::new("Rens").items([
            MenuItem::action("About Rens", About),
            line(),
            MenuItem::action("Preferences", OpenPreferences),
            line(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            line(),
            MenuItem::action("Hide Rens", Hide),
            MenuItem::action("Hide Others", HideOthers),
            line(),
            MenuItem::action("Quit", Quit),
        ]),
        Menu::new("File").items([MenuItem::action("Add Cluster", NewCluster), line(), MenuItem::action("Close Window", CloseWindow)]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            line(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            line(),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Catalog", OpenCatalog),
            MenuItem::action("Command Palette...", OpenPalette),
            line(),
            MenuItem::action("Back", GoBack),
            MenuItem::action("Forward", GoForward),
            MenuItem::action("Reload", Reload),
            line(),
            MenuItem::action("Actual Size", ActualSize),
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
        ]),
        Menu::new("Help").items([MenuItem::action("Welcome", OpenWelcome), MenuItem::action("Licenses", OpenLicenses)]),
    ]);
}

fn message(title: &'static str, text: SharedString, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |dialog, _, _| dialog.title(title).width(px(560.)).child(div().id("text").max_h(px(420.)).overflow_y_scroll().child(text.clone())));
}

fn about(window: &mut Window, cx: &mut App) {
    store(cx).update(cx, |store, cx| store.check_update(cx));
    let icon = crate::icons::small(include_bytes!("../../../assets/app/about.png"), 192).map(Arc::new);
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let color = pal(cx).primary;
        let line = |title: &'static str, text: &'static str, url: &'static str| {
            div().flex().gap(px(8.)).child(div().w(px(80.)).child(title)).child(link(title.into(), text.into(), color).on_click(move |_, _, cx| cx.open_url(url)).test_support())
        };
        let update = match &store(cx).read(cx).update {
            Update::Unknown | Update::Checking => div().child("Checking for a new version ..."),
            Update::None => div().child("This is the latest version."),
            Update::Newer(version) => {
                let page = rens_core::update::page(version);
                div().child(link("new-version".into(), format!("Rens {version} is available"), color).on_click(move |_, _, cx| cx.open_url(&page)).test_support())
            }
            Update::Failed(error) => div().child(format!("The check for a new version failed: {error}")),
        };
        dialog.title("About Rens").width(px(460.)).child(
            div().id("about").flex().gap(px(20.)).children(icon.clone().map(|icon| img(icon).flex_none().size(px(96.)))).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().font_weight(FontWeight::BOLD).child(concat!("Rens ", env!("CARGO_PKG_VERSION"))))
                    .child(update)
                    .child("A native desktop app for Kubernetes. Its look and its functions follow Freelens.")
                    .child(line("Author", "rvvg", "https://github.com/rvvg"))
                    .child(line("Repository", "github.com/rvvg/rens", "https://github.com/rvvg/rens"))
                    .child(line("License", "Apache-2.0", "https://github.com/rvvg/rens/blob/main/LICENSE")),
            ),
        )
    });
}

type Run = dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>);

/// One line of the palette.
pub struct Command {
    pub title: String,
    /// Other names in lower case, such as `po` for the pods.
    pub aliases: Vec<String>,
    pub run: Rc<Run>,
}

impl Command {
    pub fn new(title: impl Into<String>, run: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static) -> Self {
        Self { title: title.into(), aliases: Vec::new(), run: Rc::new(run) }
    }
}

/// Whether the letters of `text` are in `title`, each one behind the last or at the start of a word: `ns` and `netp` fit "Network Policies".
fn has_letters(title: &str, text: &str) -> bool {
    let text: Vec<_> = text.chars().filter(|c| *c != ' ').collect();
    // How many letters are found: with the last one just before this place, and in any way.
    let (mut open, mut any) = (vec![false; text.len() + 1], vec![false; text.len() + 1]);
    any[0] = true;
    let mut was_letter = false;
    for letter in title.chars() {
        let mut next = vec![false; text.len() + 1];
        for (n, wanted) in text.iter().enumerate() {
            next[n + 1] = *wanted == letter && (open[n] || any[n] && !was_letter);
        }
        any.iter_mut().zip(&next).for_each(|(any, next)| *any |= next);
        (open, was_letter) = (next, letter.is_alphanumeric());
    }
    any[text.len()]
}

/// The places of the commands for the text. One with exactly this other name comes first, and one with only the letters of the text comes last.
fn matching(commands: &[Command], text: &str) -> Vec<usize> {
    let text = text.trim().to_lowercase();
    let rank = |c: &Command| {
        let title = c.title.to_lowercase();
        if c.aliases.contains(&text) {
            Some(0)
        } else if title.contains(&text) || c.aliases.iter().any(|a| a.starts_with(&text)) {
            Some(1)
        } else {
            has_letters(&title, &text).then_some(2)
        }
    };
    let mut found: Vec<_> = commands.iter().enumerate().filter_map(|(ix, c)| Some((rank(c)?, ix))).collect();
    found.sort_unstable();
    found.into_iter().map(|(_, ix)| ix).collect()
}

/// The open palette, its hint and the element that had the focus before.
pub type OpenedPalette = (Entity<ListState<Palette>>, &'static str, Option<FocusHandle>);

pub struct Palette {
    shell: WeakEntity<Shell>,
    commands: Vec<Command>,
    shown: Vec<usize>,
    chosen: usize,
}

impl Palette {
    pub fn open(commands: Vec<Command>, window: &mut Window, cx: &mut Context<Shell>) -> Entity<ListState<Self>> {
        let shell = cx.weak_entity();
        let list = cx.new(|cx| {
            let shown = (0..commands.len()).collect();
            let mut list = ListState::new(Self { shell, commands, shown, chosen: 0 }, window, cx).searchable(true);
            list.set_selected_index(Some(IndexPath::default()), window, cx);
            list
        });
        list.update(cx, |list, cx| list.focus(window, cx));
        list
    }

    fn close(&self, window: &mut Window, cx: &mut App, then: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static) {
        let shell = self.shell.clone();
        // The list is in use until its event ends.
        window.defer(cx, move |window, cx| {
            // Without the shell there is no palette either.
            _ = shell.update(cx, |shell, cx| {
                shell.close_palette(window, cx);
                then(shell, window, cx);
            });
        });
    }
}

impl ListDelegate for Palette {
    type Item = ListItem;

    fn perform_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<ListState<Self>>) -> Task<()> {
        self.shown = matching(&self.commands, query);
        cx.defer_in(window, |list, window, cx| list.set_selected_index(Some(IndexPath::default()), window, cx));
        Task::ready(())
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.shown.len()
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Option<ListItem> {
        let p = pal(cx);
        let command = self.commands.get(*self.shown.get(ix.row)?)?;
        let is_chosen = ix.row == self.chosen;
        let line = div().h(px(38.)).px(px(18.)).flex().items_center().child(div().truncate().child(command.title.clone()));
        let line = if is_chosen { line.bg(p.primary).text_color(p.sidebar_active_color) } else { line.hover(|s| s.bg(p.sidebar_item_hover_background)) };
        Some(ListItem::new(ix).accessibility_label(command.title.clone()).h(px(38.)).p_0().child(line))
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<ListState<Self>>) -> impl IntoElement {
        div().p(px(12.)).text_color(pal(cx).text_color_secondary).child("No command has this name.")
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, cx: &mut Context<ListState<Self>>) {
        self.chosen = ix.map_or(0, |ix| ix.row);
        cx.notify();
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(command) = self.shown.get(self.chosen).and_then(|ix| self.commands.get(*ix)) else { return };
        let run = command.run.clone();
        self.close(window, cx, move |shell, window, cx| run(shell, window, cx));
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        self.close(window, cx, |_, _, _| {});
    }
}

/// The palette at the top of the window. A click beside it closes it.
pub fn render(list: &Entity<ListState<Palette>>, placeholder: &'static str, cx: &mut Context<Shell>) -> impl IntoElement + use<> {
    let p = pal(cx);
    let content = div()
        .id("command-palette")
        .w(px(640.))
        .h(px(420.))
        .rounded(px(8.))
        .overflow_hidden()
        .bg(p.layout_background)
        .shadow_lg()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(List::new(list).search_placeholder(placeholder));
    deferred(div().absolute().inset_0().occlude().pt(px(20.)).flex().justify_center().items_start().on_mouse_down(MouseButton::Left, cx.listener(|shell, _, window, cx| shell.close_palette(window, cx))).child(content)).with_priority(1)
}

/// The short names that kubectl has for the built-in kinds.
pub fn short_name(kind: &str) -> Option<&'static str> {
    const NAMES: [(&str, &str); 26] = [
        ("Pod", "po"),
        ("Service", "svc"),
        ("Deployment", "deploy"),
        ("ReplicaSet", "rs"),
        ("StatefulSet", "sts"),
        ("DaemonSet", "ds"),
        ("CronJob", "cj"),
        ("ReplicationController", "rc"),
        ("ConfigMap", "cm"),
        ("Namespace", "ns"),
        ("Node", "no"),
        ("Event", "ev"),
        ("Ingress", "ing"),
        ("Endpoints", "ep"),
        ("NetworkPolicy", "netpol"),
        ("PersistentVolumeClaim", "pvc"),
        ("PersistentVolume", "pv"),
        ("StorageClass", "sc"),
        ("ServiceAccount", "sa"),
        ("HorizontalPodAutoscaler", "hpa"),
        ("VerticalPodAutoscaler", "vpa"),
        ("PodDisruptionBudget", "pdb"),
        ("PriorityClass", "pc"),
        ("ResourceQuota", "quota"),
        ("LimitRange", "limits"),
        ("CustomResourceDefinition", "crd"),
    ];
    NAMES.iter().find(|(k, _)| *k == kind).map(|(_, short)| *short)
}

#[cfg(test)]
mod tests {
    use super::{Command, matching};

    #[test]
    fn finds_commands() {
        let command = |title: &str, aliases: &[&str]| Command { aliases: aliases.iter().map(ToString::to_string).collect(), ..Command::new(title, |_, _, _| {}) };
        let all = [command("Catalog: Open", &[]), command("Hotbar: Rename", &[]), command("Workloads: Pods", &["pods", "po"]), command("Policy", &["policies"])];
        assert_eq!(matching(&all, ""), [0, 1, 2, 3]);
        assert_eq!(matching(&all, " PO "), [2, 3]);
        assert_eq!(matching(&all, "ods"), [2]);
        assert!(matching(&all, "x").is_empty());
        let all = [command("Network: Network Policies", &[]), command("Config: Pod Disruption Budgets", &[]), command("Network: Endpoints", &["np"])];
        assert_eq!(matching(&all, "np"), [2, 0]);
        assert_eq!(matching(&all, "net pol"), [0]);
        assert_eq!(matching(&all, "poddis"), [1]);
        // A letter in the middle of a word is not enough.
        assert!(matching(&all, "ntp").is_empty());
    }
}
