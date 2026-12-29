//! What happens when the user chooses an action for an object: its menu, the dialogs and the tabs of the dock.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::future::Either;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Editor, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Selectable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{Delete, NODE_SHELL_NAMESPACE, NodeShell, Target, ask, run, unique_name};
use rens_core::cli::{self, Cli};
use rens_core::json::Json;
use rens_core::menu::{self, Action, Debug};
use rens_core::kubeconfig::Entry;
use rens_core::{Error, Result, edit, files};
use serde_json::Value;

use crate::dock::Dock;
use crate::list::brick;
use crate::logs::LogView;
use crate::store::store;
use crate::terminal::{Keep, Program};
use crate::theme::pal;
use crate::ui::{self, px};

/// Runs after the user confirmed a dialog.
type Confirmed = Box<dyn Fn(&mut Dock, &mut Window, &mut Context<Dock>)>;

/// The menu of an object, for its row in a list.
pub fn popup(dock: &Entity<Dock>, object: Value, window: &mut Window, cx: &mut App) -> Entity<PopupMenu> {
    let (dock, object) = (dock.downgrade(), Arc::new(object));
    PopupMenu::build(window, cx, move |mut menu, window, cx| {
        // The cluster can be disconnected while the menu opens.
        let items = dock.upgrade().map(|dock| dock.read(cx).items(&object)).unwrap_or_default();
        for item in items {
            if item.denied {
                menu = menu.item(ui::menu_item(item.icon, denied(item.title)).disabled(true));
                continue;
            }
            if item.containers.len() < 2 {
                menu = menu.item(ui::menu_item(item.icon, item.title).on_click(act(&dock, &object, item.action)));
                continue;
            }
            let (dock, object) = (dock.clone(), object.clone());
            menu = menu.submenu_with_icon(Some(ui::drawing(item.icon)), item.title, window, cx, move |mut menu, _, _| {
                for (title, state, action) in item.containers.clone() {
                    menu = menu.item(container_item(title, state).on_click(act(&dock, &object, action)));
                }
                menu
            });
        }
        menu
    })
}

/// The text of an action that the role of the user does not allow.
pub fn denied(title: &str) -> String {
    format!("{title} (not allowed by your role)")
}

/// Asks for a place, and writes a file there that only the user can read.
fn save_private(name: &str, text: SharedString, window: &mut Window, cx: &mut App) {
    let answer = cx.prompt_for_new_path(&files::home().join("Downloads"), Some(name));
    window
        .spawn(cx, async move |cx| {
            let note = match answer.await {
                Ok(Ok(Some(path))) => match files::write_private(&path, text.as_bytes()) {
                    Ok(()) => Notification::success(format!("The file is {}.", path.display())),
                    Err(error) => Notification::error(format!("The file was not saved: {error}")),
                },
                Ok(Err(error)) => Notification::error(error.to_string()),
                // The user cancelled the dialog.
                _ => return,
            };
            // Without a window nobody can read the message.
            _ = cx.update(|window, cx| window.push_notification(note, cx));
        })
        .detach();
}

fn act(dock: &WeakEntity<Dock>, object: &Arc<Value>, action: Action) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let (dock, object) = (dock.clone(), object.clone());
    // The cluster can be disconnected while the menu is open.
    move |_, window, cx| _ = dock.update(cx, |dock, cx| dock.act(&object, action.clone(), window, cx))
}

/// A container with the square of its state.
pub fn container_item(title: String, state: rens_core::model::Brick) -> PopupMenuItem {
    let name = title.clone();
    PopupMenuItem::element(move |_, cx| div().flex().items_center().gap(px(8.)).child(brick(&state, cx)).child(title.clone())).accessibility_label(name)
}

/// `namespace/name`, or the name of an object without a namespace.
fn full_name(target: &Target) -> String {
    target.namespace.as_ref().map_or_else(|| target.name.clone(), |n| format!("{n}/{}", target.name))
}

/// The first five of the texts, and how many more there are.
fn some_of(all: impl ExactSizeIterator<Item = String>) -> String {
    let count = all.len();
    let names = all.take(5).collect::<Vec<_>>().join(", ");
    match count {
        0 | 1 => names,
        2..=5 => format!("({count} objects): {names}"),
        _ => format!("({count} objects): {names} and {} more", count - 5),
    }
}

/// What stays because of the role of the user. Empty when nothing does.
fn refusal(denied: impl ExactSizeIterator<Item = String>) -> String {
    if denied.len() == 0 { String::new() } else { format!("Your role does not allow you to remove {}.", some_of(denied)) }
}

/// Deletes the objects, a few at one time, and shows how many are done. The end has one message for all errors.
fn remove(targets: Vec<Target>, window: &mut Window, cx: &mut Context<Dock>) {
    struct Removal;
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    // Each removal has a message of its own.
    let id = NUMBER.fetch_add(1, Ordering::Relaxed);
    let (count, done) = (targets.len(), Arc::new(AtomicUsize::new(0)));
    let work = run({
        let done = done.clone();
        async move {
            let one = |target: Target| {
                let done = done.clone();
                async move {
                    let result = target.delete(Delete::Normal).await;
                    done.fetch_add(1, Ordering::Relaxed);
                    result.err().map(|error| format!("{}: {error}", full_name(&target)))
                }
            };
            Ok(futures::stream::iter(targets).map(one).buffer_unordered(8).filter_map(std::future::ready).collect::<Vec<_>>().await)
        }
    });
    cx.spawn_in(window, async move |_, cx| {
        let mut work = std::pin::pin!(work);
        let errors = loop {
            let timer = cx.background_executor().timer(Duration::from_secs(1));
            match futures::future::select(work.as_mut(), timer).await {
                Either::Left((result, _)) => break result.unwrap_or_else(|error| vec![error.to_string()]),
                Either::Right(_) => {
                    let text = format!("Removing: {} of {count} are done ...", done.load(Ordering::Relaxed));
                    // Without a window nobody can read the message.
                    _ = cx.update(|window, cx| window.push_notification(Notification::info(text).id1::<Removal>(id).autohide(false), cx));
                }
            }
        };
        let note = match errors.as_slice() {
            [] => Notification::success(if count == 1 { "The object is removed.".to_owned() } else { format!("{count} objects are removed.") }),
            some => Notification::error(format!("{} of {count} objects were not removed.\n{}", some.len(), some.iter().take(5).cloned().collect::<Vec<_>>().join("\n"))).autohide(false),
        };
        _ = cx.update(|window, cx| window.push_notification(note.id1::<Removal>(id), cx));
    })
    .detach();
}

impl Dock {
    pub fn target(&self, object: &Value) -> Option<Target> {
        let cluster = &self.link.as_ref()?.cluster;
        let api = cluster.api(object.str("/apiVersion"), object.str("/kind"))?.clone();
        let namespace = Some(object.str("/metadata/namespace").to_owned()).filter(|n| !n.is_empty());
        let uid = Some(object.str("/metadata/uid").to_owned()).filter(|uid| !uid.is_empty());
        Some(Target { client: cluster.client.clone(), api, namespace, name: object.str("/metadata/name").to_owned(), uid })
    }

    pub fn act(&mut self, object: &Value, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(link), Some(target)) = (self.link.clone(), self.target(object)) else { return };
        let (kind, name) = (target.api.kind.clone(), target.name.clone());
        let namespace = target.namespace.clone().unwrap_or_default();
        match action {
            Action::Edit => crate::edit::open(self, target, window, cx),
            Action::Logs(container) => {
                let view = cx.new(|cx| LogView::new(link, object, container, window, cx));
                let title = view.read(cx).title();
                self.open_logs(title, view, cx);
            }
            Action::Shell(container) => {
                let args = menu::shell(&namespace, &name, &container);
                let start = self.kubectl(args, Some((namespace.clone(), name.clone(), container)), cx);
                self.open_terminal(format!("Pod: {name} (namespace: {namespace})"), "Connecting ...", false, start, window, cx);
            }
            Action::Attach(container) => {
                let start = self.kubectl(menu::attach(&namespace, &name, &container), None, cx);
                self.open_terminal(format!("Pod: {name} (namespace: {namespace}) [Attached]"), "Connecting ...", false, start, window, cx);
            }
            Action::NodeShell => self.node_shell(target, window, cx),
            Action::Debug => self.debug_dialog(object, target, window, cx),
            Action::StopDebug(container) => {
                let text = format!("Stop the debug container {container}? Its terminals end. The pod lists the stopped container until the pod is deleted.");
                self.confirm(text, "Stop", window, cx, move |dock, window, cx| {
                    let (cli, target, container) = (dock.cli(cx), target.clone(), container.clone());
                    dock.change(async move { cli.await.map_err(Error::Command)?.stop_debug(&target, &container).await }, window, cx);
                });
            }
            Action::Cordon(on) => self.change(async move { target.cordon(on).await }, window, cx),
            Action::Drain => {
                let text = format!("Are you sure you want to drain {name}?\nA pod without a controller is deleted for ever. The data in emptyDir volumes is deleted too.");
                self.confirm(text, "Drain Node", window, cx, move |dock, window, cx| {
                    let start = dock.kubectl(menu::drain(&name), None, cx);
                    dock.open_terminal(crate::dock::drain_title(&name), "Starting ...", true, start, window, cx);
                });
            }
            Action::StopDrain => self.stop_drain(&name, window, cx),
            Action::Restart => {
                let text = format!("Are you sure you want to restart {} {name}?", if kind == "Deployment" { "deployment" } else { &kind });
                self.confirm(text, "Restart", window, cx, move |dock, window, cx| {
                    let target = target.clone();
                    dock.change(async move { target.restart().await }, window, cx);
                });
            }
            Action::Suspend(on) => {
                let verb = if on { "Suspend" } else { "Resume" };
                self.confirm(format!("{verb} {kind} {name}?"), verb, window, cx, move |dock, window, cx| {
                    let target = target.clone();
                    dock.change(async move { target.suspend(on).await }, window, cx);
                });
            }
            Action::DefaultIngressClass => self.change(async move { target.make_default_ingress_class().await }, window, cx),
            Action::Kubeconfig => self.kubeconfig_dialog(target, link.entry, window, cx),
            Action::Trigger => self.trigger_dialog(target, window, cx),
            Action::Scale => self.scale_dialog(target, window, cx),
            Action::Delete(how) => {
                let cluster = self.cluster_name(cx);
                let text = format!("{} {kind} {} from {cluster}?", how.title(), full_name(&target));
                self.confirm(text, how.title(), window, cx, move |dock, window, cx| {
                    let target = target.clone();
                    dock.change(async move { target.delete(how).await }, window, cx);
                });
            }
        }
    }

    fn cluster_name(&self, cx: &App) -> String {
        self.link.as_ref().map(|link| crate::cluster::display_name(&store(cx).read(cx).settings(&link.entry.id).preferences.cluster_name, &link.entry)).unwrap_or_default()
    }

    /// Deletes the marked rows of a list.
    pub fn remove_all(&mut self, targets: Vec<Target>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cluster) = self.link.as_ref().map(|link| link.cluster.clone()).filter(|_| !targets.is_empty()) else { return };
        let work = ask(async move { Ok(cluster.split_deletable(targets).await) });
        self.after_split(work, full_name, window, cx, |this, targets, note, window, cx| {
            let Some(first) = targets.first() else { return };
            let text = format!("Remove {} {} from {}?{note}", first.api.kind, some_of(targets.iter().map(full_name)), this.cluster_name(cx));
            this.confirm(text, "Remove", window, cx, move |_, window, cx| remove(targets.clone(), window, cx));
        });
    }

    /// Goes on with the things that the user may remove, and a note about the others. Without any it only says so.
    pub fn after_split<T: 'static>(
        &mut self,
        work: impl Future<Output = Result<(Vec<T>, Vec<T>)>> + 'static,
        name: impl Fn(&T) -> String + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<T>, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self._removal = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The cluster can be disconnected before the answer comes.
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok((allowed, denied)) => {
                    let note = refusal(denied.iter().map(name));
                    if allowed.is_empty() {
                        return window.push_notification(Notification::error(note), cx);
                    }
                    let note = if note.is_empty() { note } else { format!("\n{note}") };
                    then(this, allowed, note, window, cx);
                }
                Err(error) => window.push_notification(Notification::error(error.to_string()), cx),
            });
        });
    }

    pub fn confirm(&self, text: String, ok: &'static str, window: &mut Window, cx: &mut Context<Self>, then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) {
        let (dock, then) = (cx.entity().downgrade(), std::rc::Rc::<Confirmed>::new(Box::new(then)));
        let text = SharedString::from(text);
        // Enter confirms a dialog without the danger variant.
        let danger = ok != "Resume";
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (dock, then) = (dock.clone(), then.clone());
            let props = DialogButtonProps::default().ok_text(ok).show_cancel(true);
            dialog
                .title(ok)
                .description(text.clone())
                .button_props(if danger { props.ok_variant(ButtonVariant::Danger) } else { props })
                .on_ok(move |_, window, cx| {
                    // The cluster can be disconnected while the dialog is open.
                    _ = dock.update(cx, |dock, cx| then(dock, window, cx));
                    true
                })
        });
    }

    /// Sends a change to the cluster. The lists show its result, and a message shows an error.
    pub fn change(&self, work: impl Future<Output = Result<()>> + Send + 'static, window: &mut Window, cx: &mut Context<Self>) {
        let work = run(work);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = work.await {
                // Without the cluster nobody waits for the answer.
                _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(error.to_string()), cx));
            }
        })
        .detach();
    }

    /// Runs kubectl in a terminal. `shell` names the namespace, the pod and the container whose shell must end with the tab.
    fn kubectl(&self, args: Vec<String>, shell: Option<(String, String, String)>, cx: &mut Context<Self>) -> crate::dock::Start {
        let cli = self.cli(cx);
        cx.spawn(async move |_, _| {
            let cli = cli.await?;
            let mut keep = Keep { _files: Some(Box::new(cli.clone())), hang_up: None };
            if let Some((namespace, pod, container)) = shell {
                let cli = cli.clone();
                keep.hang_up = Some(Box::new(move |pid| {
                    let Some(pid) = pid else { return };
                    let args = menu::hang_up(&namespace, &pod, &container, pid);
                    // It fails when the shell or its container has ended already.
                    cli::before_quit(async move { _ = cli.run(&args).await });
                }));
            }
            Ok((program(&cli, args), keep))
        })
    }

    fn node_shell(&mut self, node: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = &self.link else { return };
        let settings = store(cx).read(cx).settings(&link.entry.id).preferences;
        let title = format!("Node: {}", node.name);
        let cli = self.cli(cx);
        let start = cx.spawn(async move |_, _| {
            let cli = cli.await?;
            let shell = run(async move { NodeShell::start(&node, [settings.node_shell_image.trim(), settings.node_shell_windows_image.trim()], settings.image_pull_secret.trim()).await }).await.map_err(|e| e.to_string())?;
            let args = ["attach", "-q", "-i", "-t", "-n", NODE_SHELL_NAMESPACE, &shell.name].map(ToOwned::to_owned).to_vec();
            Ok((program(&cli, args), Keep { _files: Some(Box::new((shell, cli))), hang_up: None }))
        });
        self.open_terminal(title, "Starting a pod for the shell on this node ...", false, start, window, cx);
    }

    fn trigger_dialog(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        // The name of a pod of the job is longer than the one of the job.
        let short: String = target.name.chars().take(49).collect();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(unique_name(&format!("{short}-manual"))));
        let (dock, error) = (cx.entity().downgrade(), std::rc::Rc::new(std::cell::Cell::new(false)));
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let (dock, field, target, failed) = (dock.clone(), name.clone(), target.clone(), error.clone());
            let note = error.get().then(|| div().text_color(pal(cx).color_error).child("The name has 1 to 63 lower-case letters, digits and hyphens."));
            dialog
                .title(format!("Trigger CronJob {}", target.name))
                .width(px(420.))
                .child(div().flex().flex_col().gap(px(4.)).child("Job name:").child(Input::new(&name)).children(note))
                .button_props(DialogButtonProps::default().ok_text("Trigger").show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let job = field.read(cx).value().trim().to_owned();
                    failed.set(!is_name(&job));
                    if failed.get() {
                        window.refresh();
                        return false;
                    }
                    let target = target.clone();
                    // The cluster can be disconnected while the dialog is open.
                    _ = dock.update(cx, |dock, cx| dock.change(async move { target.trigger(&job).await }, window, cx));
                    true
                })
        });
    }

    fn kubeconfig_dialog(&mut self, target: Target, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("{} kubeconfig", target.name);
        let work = ask(async move { target.kubeconfig(&entry.context, &entry.server).await });
        cx.spawn_in(window, async move |this, cx| {
            let text = work.await;
            // Without the cluster nobody waits for the answer.
            _ = this.update_in(cx, |_, window, cx| {
                let text = match text {
                    Ok(text) => SharedString::from(text),
                    Err(error) => return window.push_notification(Notification::error(error.to_string()), cx),
                };
                let editor = cx.new(|cx| ui::yaml_editor(window, cx).default_value(text.clone()));
                window.open_alert_dialog(cx, move |dialog, _, _| {
                    let (copied, saved) = (text.clone(), text.clone());
                    dialog
                        .title(title.clone())
                        .width(px(700.))
                        .child(div().h(px(360.)).child(Editor::new(&editor).disabled(true).h(relative(1.))))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(Button::new("copy").outline().label("Copy to clipboard").on_click(move |_, window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                                    window.push_notification(Notification::success("Config copied to clipboard"), cx);
                                }))
                                .child(Button::new("download").outline().label("Download file").on_click(move |_, window, cx| save_private("config", saved.clone(), window, cx))),
                        )
                        .button_props(DialogButtonProps::default().ok_text("Close"))
                });
            });
        })
        .detach();
    }

    fn scale_dialog(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let work = ask({
            let target = target.clone();
            async move { target.replicas().await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let current = work.await;
            _ = this.update_in(cx, |_, window, cx| {
                let current = match current {
                    Ok(current) => current,
                    Err(error) => return window.push_notification(Notification::error(error.to_string()), cx),
                };
                let (form, dock) = (cx.new(|cx| ScaleForm::new(current, window, cx)), cx.entity().downgrade());
                window.open_alert_dialog(cx, move |dialog, _, _| {
                    let (dock, fields, target) = (dock.clone(), form.clone(), target.clone());
                    dialog
                        .title(format!("Scale {} {}", target.api.kind, target.name))
                        .width(px(440.))
                        .child(form.clone())
                        .button_props(DialogButtonProps::default().ok_text("Scale").show_cancel(true))
                        .on_ok(move |_, window, cx| {
                            let (Some(wanted), target) = (fields.read(cx).desired(cx), target.clone()) else { return false };
                            // The cluster can be disconnected while the dialog is open.
                            _ = dock.update(cx, |dock, cx| dock.change(async move { target.scale(wanted).await }, window, cx));
                            true
                        })
                });
            });
        })
        .detach();
    }

    fn debug_dialog(&mut self, pod: &Value, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(problem) = menu::debug_problem(pod) {
            return window.push_notification(Notification::warning(problem), cx);
        }
        let Some(link) = &self.link else { return };
        let store = store(cx).read(cx);
        let cluster = store.settings(&link.entry.id).preferences.debug_container_image;
        let own = menu::own_debug_image(&cluster, &store.state.preferences.debug_container_image);
        let (has_versions, image) = (own.is_none(), own.map_or_else(|| debug_image("balanced"), ToOwned::to_owned));
        let containers: Vec<_> = pod.list("/spec/containers").iter().map(|c| c.str("/name").to_owned()).collect();
        let names: Vec<_> = containers.iter().map(String::as_str).collect();
        let chosen = rens_core::logs::default_container(pod, &names).unwrap_or_default().to_owned();
        let form = cx.new(|cx| DebugForm {
            containers: containers.clone(),
            target: chosen,
            image: cx.new(|cx| InputState::new(window, cx).default_value(image)),
            has_versions,
            profile: "",
            env: cx.new(|cx| TextareaState::new(window, cx).rows(3).placeholder("NAME: value")),
            custom: cx.new(|cx| TextareaState::new(window, cx).rows(4).placeholder("securityContext:\n  runAsUser: 0")),
            error: None,
        });
        let dock = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (dock, fields, pod) = (dock.clone(), form.clone(), target.clone());
            dialog
                .title(format!("Debug {}", target.name))
                .width(px(520.))
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text("Start debugging").show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let read = fields.update(cx, |form, cx| {
                        let read = form.read(cx);
                        form.error = read.as_ref().err().cloned();
                        cx.notify();
                        read
                    });
                    let Ok(debug) = read else { return false };
                    // The cluster can be disconnected while the dialog is open.
                    _ = dock.update(cx, |dock, cx| dock.debug(pod.clone(), debug, window, cx));
                    true
                })
        });
    }

    fn debug(&mut self, pod: Target, debug: Debug, window: &mut Window, cx: &mut Context<Self>) {
        let namespace = pod.namespace.clone().unwrap_or_default();
        let title = format!("Debug: {} (namespace: {namespace})", pod.name);
        let cli = self.cli(cx);
        let start = cx.spawn(async move |_, _| {
            let cli = cli.await?;
            let args = menu::attach(&namespace, &pod.name, &debug.name);
            let (own, stop) = (cli.clone(), menu::stop_debug(&namespace, &pod.name, &debug.name));
            run(async move { own.debug(&pod, &debug).await }).await.map_err(|e| e.to_string())?;
            let own = cli.clone();
            // It fails when the container has ended already.
            let hang_up = Box::new(move |_| cli::before_quit(async move { _ = own.run(&stop).await }));
            Ok((program(&cli, args), Keep { _files: Some(Box::new(cli)), hang_up: Some(hang_up) }))
        });
        self.open_terminal(title, "Starting the debug container ...", false, start, window, cx);
    }
}

fn program(cli: &Cli, args: Vec<String>) -> Program {
    debug_assert!(cli::is_allowed(&args), "see VERBS: kubectl {args:?}");
    Program { path: cli.kubectl.display().to_string(), args, env: cli.env.clone(), folder: "/".into() }
}

/// A name of an object that can be a part of a host name.
fn is_name(name: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    name.len() <= 63 && edge(name.chars().next()) && edge(name.chars().last()) && name.chars().all(|c| c == '-' || edge(Some(c)))
}

struct ScaleForm {
    current: i32,
    /// The number that counts. The slider only helps to set it.
    number: Entity<InputState>,
    slider: Entity<SliderState>,
    _events: [Subscription; 2],
}

/// A text that is a number of replicas.
fn replicas(text: &str) -> Option<i32> {
    text.trim().parse().ok().filter(|n| *n >= 0)
}

impl ScaleForm {
    fn new(current: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let max = if current <= 50 { 100 } else { current.saturating_mul(2) };
        let slider = cx.new(|_| SliderState::new().min(0.).max(max as f32).step(1.).default_value(current as f32));
        let number = cx.new(|cx| InputState::new(window, cx).default_value(current.to_string()));
        // `set_value` sends no event, so the two do not answer each other.
        let _events = [
            cx.subscribe_in(&slider, window, |this, slider, _: &SliderEvent, window, cx| {
                let wanted = slider.read(cx).value().end().round() as i32;
                this.number.update(cx, |number, cx| number.set_value(wanted.to_string(), window, cx));
                cx.notify();
            }),
            cx.subscribe_in(&number, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.move_slider(window, cx);
                }
            }),
        ];
        Self { current, number, slider, _events }
    }

    /// `None` when the text is not a number of replicas.
    fn desired(&self, cx: &App) -> Option<i32> {
        replicas(&self.number.read(cx).value())
    }

    /// A number after the end of the slider is good too.
    fn move_slider(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wanted) = self.desired(cx) {
            self.slider.update(cx, |slider, cx| slider.set_value((wanted as f32).min(slider.max_value()), window, cx));
        }
        cx.notify();
    }

    fn step(&self, by: i32, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.desired(cx).unwrap_or(self.current).saturating_add(by).max(0);
        self.number.update(cx, |number, cx| number.set_value(wanted.to_string(), window, cx));
        self.move_slider(window, cx);
    }
}

impl Render for ScaleForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desired = self.desired(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(format!("Current replica scale: {}", self.current))
            .child(div().flex().items_center().gap(px(12.)).child("Desired number of replicas:").child(div().w(px(110.)).child(Input::new(&self.number).aria_label("Desired number of replicas"))))
            .when(desired.is_none(), |el| el.child(div().text_color(pal(cx).color_error).child("Enter a whole number, 0 or more.")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(Slider::new(&self.slider)))
                    .child(ui::icon_button("fewer", "remove", "One less", ui::ICON_SMALL, cx).on_click(cx.listener(|this, _, window, cx| this.step(-1, window, cx))).test_support())
                    .child(ui::icon_button("more", "add", "One more", ui::ICON_SMALL, cx).on_click(cx.listener(|this, _, window, cx| this.step(1, window, cx))).test_support()),
            )
            .when(self.current < 10 && desired.is_some_and(|n| n > 90), |el| {
                let warning = "High number of replicas may cause cluster performance issues";
                el.child(div().flex().gap(px(8.)).text_color(pal(cx).color_warning).child(ui::material("warning", ui::ICON_SMALL)).child(warning))
            })
    }
}

fn debug_image(version: &str) -> String {
    format!("{}:{version}", menu::DEBUG_IMAGE)
}

struct DebugForm {
    containers: Vec<String>,
    target: String,
    image: Entity<InputState>,
    /// The user did not set an image of their own.
    has_versions: bool,
    /// Empty: the default of kubectl.
    profile: &'static str,
    env: Entity<TextareaState>,
    custom: Entity<TextareaState>,
    error: Option<String>,
}

impl DebugForm {
    fn read(&self, cx: &App) -> std::result::Result<Debug, String> {
        let image = self.image.read(cx).value().trim().to_owned();
        if image.is_empty() || image.starts_with('-') || image.contains(char::is_whitespace) {
            return Err("Enter the name of an image.".into());
        }
        let custom = custom_spec(&self.env.read(cx).value(), &self.custom.read(cx).value())?;
        Ok(Debug { name: unique_name("debugger"), image, target: self.target.clone(), profile: self.profile.into(), custom })
    }
}

/// Puts the variables into the part of the container spec that the user wrote.
fn custom_spec(env: &str, custom: &str) -> std::result::Result<Value, String> {
    let map = |name: &str, text: &str| match text.trim() {
        "" => Ok(serde_json::Map::new()),
        text => match edit::parse(text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(format!("{name}: write a map, such as `name: value`.")),
            Err(error) => Err(format!("{name}: {error}")),
        },
    };
    let mut spec = map("Custom container spec", custom)?;
    let mut list = Vec::new();
    for (key, value) in map("Environment variables", env)? {
        let value = match value {
            Value::Null => String::new(),
            Value::String(text) => text,
            Value::Array(_) | Value::Object(_) => return Err(format!("Environment variables: the value of {key} must be a text.")),
            other => other.to_string(),
        };
        list.push(serde_json::json!({"name": key, "value": value}));
    }
    if !list.is_empty() {
        match spec.entry("env").or_insert_with(|| Value::Array(Vec::new())) {
            Value::Array(own) => own.extend(list),
            _ => return Err("Custom container spec: `env` must be a list.".into()),
        }
    }
    Ok(if spec.is_empty() { Value::Null } else { Value::Object(spec) })
}

impl Render for DebugForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let field = |name: &'static str, input: AnyElement| div().flex().flex_col().gap(px(4.)).child(name).child(input);
        let profile = |name: &str| if name.is_empty() { "kubectl default".to_owned() } else { name.to_owned() };
        let (containers, chosen, weak) = (self.containers.clone(), self.target.clone(), this.clone());
        let target = Button::new("debug-target").outline().label(self.target.clone()).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for name in &containers {
                let (weak, own) = (weak.clone(), name.clone());
                // The dialog can be closed while its menu is open.
                menu = menu.item(PopupMenuItem::new(name.clone()).checked(*name == chosen).on_click(move |_, _, cx| _ = weak.update(cx, |this, cx| {
                    this.target.clone_from(&own);
                    cx.notify();
                })));
            }
            menu
        });
        let current = self.profile;
        let profiles = Button::new("debug-profile").outline().label(profile(current)).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for name in menu::PROFILES {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(profile(name)).checked(name == current).on_click(move |_, _, cx| _ = this.update(cx, |this, cx| {
                    this.profile = name;
                    cx.notify();
                })));
            }
            menu
        });
        let (image, now) = (self.image.clone(), self.image.read(cx).value());
        let versions = self.has_versions.then(|| {
            ButtonGroup::new("debug-version")
                .outline()
                .children(menu::DEBUG_VERSIONS.map(|version| Button::new(version).label(version).selected(now.trim() == debug_image(version))))
                .on_click(move |chosen, window, cx| {
                    if let Some(version) = chosen.first().and_then(|ix| menu::DEBUG_VERSIONS.get(*ix)) {
                        image.update(cx, |image, cx| image.set_value(debug_image(version), window, cx));
                    }
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("Target container", target.into_any_element()))
            .children(versions.map(|versions| field("Version", versions.into_any_element())))
            .child(field("Image", Input::new(&self.image).into_any_element()))
            .child(field("Profile", profiles.into_any_element()))
            .child(field("Environment variables (YAML)", Textarea::new(&self.env).into_any_element()))
            .child(field("Custom container spec (YAML)", Textarea::new(&self.custom).into_any_element()))
            .children(self.error.clone().map(|e| div().text_color(pal(cx).color_error).child(e)))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext, test::TestWindowExt};
    use serde_json::{Value, json};

    use super::{custom_spec, is_name};

    #[test]
    fn variables_go_into_the_container_spec() {
        assert_eq!(custom_spec("", " \n").unwrap(), Value::Null);
        let spec = custom_spec("A: 1\nB: two\nC:", "securityContext: {runAsUser: 0}\nenv: [{name: X, value: y}]").unwrap();
        assert_eq!(spec["securityContext"]["runAsUser"], 0);
        assert_eq!(spec["env"], json!([{"name": "X", "value": "y"}, {"name": "A", "value": "1"}, {"name": "B", "value": "two"}, {"name": "C", "value": ""}]));
        for (env, custom) in [("- a", ""), ("A: {b: c}", ""), ("A: 1", "env: text"), ("", "just text"), ("a: [", "")] {
            assert!(custom_spec(env, custom).is_err(), "{env:?} {custom:?}");
        }
    }

    #[test]
    fn a_refusal_names_what_stays() {
        let of = |names: &[&str]| super::refusal(names.iter().map(ToString::to_string));
        assert_eq!(of(&[]), "");
        assert_eq!(of(&["demo/a"]), "Your role does not allow you to remove demo/a.");
        assert!(of(&["a", "b", "c", "d", "e", "f"]).ends_with("(6 objects): a, b, c, d, e and 1 more."));
    }

    #[gpui_kit::test]
    fn the_scale_takes_a_number_after_the_end_of_the_slider(cx: &mut gpui_kit::TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (form, window) = crate::store::test_window(profile.path(), cx, |window, cx| super::ScaleForm::new(3, window, cx));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("more", cx);
            assert_eq!(form.read(cx).desired(cx), Some(4));
            let field = form.read(cx).number.clone();
            field.update(cx, |field, cx| {
                field.set_value("50", window, cx);
                field.focus(window, cx);
            });
            window.render_frame(cx);
            window.press("end", cx);
            window.input("0", cx);
        }).unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let form = form.read(cx);
            assert_eq!((form.desired(cx), form.slider.read(cx).value().end()), (Some(500), 100.));
        });
    }

    #[test]
    fn a_number_of_replicas() {
        assert_eq!([" 500 ", "0", "", "-1", "1.5", "99999999999", "x"].map(super::replicas), [Some(500), Some(0), None, None, None, None, None]);
    }

    #[test]
    fn names_of_jobs() {
        assert!(["a", "job-1", &"x".repeat(63)].iter().all(|n| is_name(n)));
        assert!(["", "-a", "a-", "A", "a_b", "ж", &"x".repeat(64)].iter().all(|n| !is_name(n)));
    }
}
