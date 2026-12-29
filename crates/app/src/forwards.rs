//! Port-forwards of a cluster: the programs that run, the page with the list and the dialog.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::ask;
use rens_core::details::Port;
use rens_core::forward::{Forward, Wanted};
use rens_core::kinds::Column;
use rens_core::model::{Cell, ObjectRef, Row, Tone};
use rens_core::state::PortForward;

use crate::dock::Dock;
use crate::store::store;
use crate::ui::{self, px};

/// What forwards now, by the key of the port. A dropped one ends.
#[derive(Default)]
pub struct Forwards {
    running: HashMap<String, Forward>,
    /// The starts that are not ready, with their numbers. The result of any other start is old.
    starts: HashMap<String, (u64, PortForward)>,
    next: u64,
}

/// Names a port of an object. A cluster has one forward for each.
pub fn key(forward: &PortForward) -> String {
    format!("{}/{}/{}/{}", forward.kind, forward.namespace, forward.name, forward.port)
}

/// A new forward for a port from the details of an object.
pub fn of_port(port: &Port) -> PortForward {
    PortForward {
        namespace: port.target.namespace.as_deref().unwrap_or_default().to_owned(),
        kind: port.target.kind.to_string(),
        name: port.target.name.to_string(),
        port: port.port,
        local: 0,
        address: "localhost".into(),
        https: port.label.starts_with("https:"),
        active: false,
    }
}

fn address(forward: &PortForward) -> &str {
    let own = forward.address.trim();
    if own.is_empty() { "localhost" } else { own }
}

fn url(forward: &PortForward) -> String {
    let first = address(forward).split(',').next().unwrap_or_default().trim();
    // The browser cannot open the address that means "all".
    let host = match first {
        "0.0.0.0" | "::" => "localhost".to_owned(),
        v6 if v6.contains(':') => format!("[{v6}]"),
        other => other.to_owned(),
    };
    format!("{}://{host}:{}", if forward.https { "https" } else { "http" }, forward.local)
}

impl Forwards {
    fn begin(&mut self, id: String, forward: PortForward) -> u64 {
        self.next += 1;
        self.starts.insert(id, (self.next, forward));
        self.next
    }

    /// `false` when this start is old: the user stopped it, removed it or started it again.
    fn finish(&mut self, id: &str, number: u64) -> bool {
        let is_new = self.starts.get(id).is_some_and(|(own, _)| *own == number);
        if is_new {
            self.starts.remove(id);
        }
        is_new
    }
}

impl Dock {
    /// All forwards that the user made in this cluster, and whether each one runs.
    pub fn forwards(&self, cx: &App) -> Vec<(PortForward, bool)> {
        let Some(link) = &self.link else { return Vec::new() };
        let saved = store(cx).read(cx).view(&link.entry.id).port_forwards;
        saved.into_iter().map(|f| (f.clone(), self.forwards.running.contains_key(&key(&f)))).collect()
    }

    pub fn forward(&self, key_of: &str, cx: &App) -> Option<(PortForward, bool)> {
        self.forwards(cx).into_iter().find(|(f, _)| key(f) == key_of)
    }

    fn change_forwards(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut Vec<PortForward>)) {
        if let Some(link) = &self.link {
            store(cx).update(cx, |store, cx| store.change_view(&link.entry.id, cx, |view| change(&mut view.port_forwards)));
        }
        cx.notify();
    }

    /// Starts the forwards that ran when the user left the cluster.
    pub fn restart_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work: Vec<_> = self.forwards(cx).into_iter().filter(|(f, _)| f.active).map(|(f, _)| self.launch(f, window, cx)).collect();
        if work.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let failed = futures::future::join_all(work).await.iter().any(Result::is_err);
            if failed {
                let note = Notification::error("One or more port-forwards could not be started");
                // The cluster can be disconnected before the forwards run.
                _ = this.update_in(cx, |_, window, cx| window.push_notification(note, cx));
            }
        })
        .detach();
    }

    pub fn start_forward(&mut self, forward: PortForward, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Two forwards cannot have the same local port.
        if self.forwards.starts.get(&key(&forward)).is_some_and(|(_, other)| *other == forward) {
            return;
        }
        let work = self.launch(forward.clone(), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            _ = this.update_in(cx, |_, window, cx| match result {
                Ok(Some(started)) if open => cx.open_url(&url(&started)),
                Ok(_) => {}
                Err(error) => {
                    let port = if forward.local == 0 { "the local port".into() } else { format!("the local port {}", forward.local) };
                    let text = format!("Error occurred starting port-forward, {port} may not be available or the {} {} may not be reachable. {error}", forward.kind, forward.name);
                    window.push_notification(Notification::error(text), cx);
                }
            });
        })
        .detach();
    }

    /// Starts a forward and saves it with the local port that it got.
    /// `None` when the user stopped it, removed it or started it again before it was ready.
    fn launch(&mut self, forward: PortForward, window: &mut Window, cx: &mut Context<Self>) -> Task<Result<Option<PortForward>, String>> {
        let id = key(&forward);
        // The old one can hold the port.
        self.forwards.running.remove(&id);
        let number = self.forwards.begin(id.clone(), forward.clone());
        let connection = self.link.as_ref().map(|link| link.cluster.connection.clone());
        cx.spawn_in(window, async move |this, cx| {
            let mut forward = forward;
            let wanted = Wanted {
                namespace: forward.namespace.clone(),
                kind: forward.kind.clone(),
                name: forward.name.clone(),
                port: forward.port,
                local: forward.local,
                addresses: address(&forward).to_owned(),
            };
            let started = async {
                let closed = || "The cluster is disconnected.".to_owned();
                let (connection, own) = (connection.ok_or_else(closed)?, wanted.clone());
                if let Some(started) = ask(async move { Forward::start(connection, own).await }).await.map_err(|e| e.to_string())? {
                    return Ok(started);
                }
                let cli = this.update(cx, |this, cx| this.cli(cx)).map_err(|_| closed())?.await?;
                ask(async move { Forward::with_kubectl(&cli, &wanted).await }).await.map_err(|e| e.to_string())
            };
            let started = started.await;
            if let Ok(running) = &started {
                (forward.local, forward.active) = (running.port, true);
            } else {
                forward.active = false;
            }
            let saved = forward.clone();
            let kept = this.update(cx, |this, cx| {
                if !this.forwards.finish(&id, number) {
                    // This also ends the program.
                    return Ok(false);
                }
                let result = started.map(|running| _ = this.forwards.running.insert(id.clone(), running));
                this.change_forwards(cx, |all| match all.iter_mut().find(|f| key(f) == id) {
                    Some(old) => *old = saved,
                    None => all.push(saved),
                });
                result.map(|()| true)
            });
            kept.unwrap_or_else(|_| Err("The cluster is disconnected.".into())).map(|is_new| is_new.then_some(forward))
        })
    }

    pub fn stop_forward(&mut self, id: &str, cx: &mut Context<Self>) {
        self.forwards.starts.remove(id);
        self.forwards.running.remove(id);
        self.change_forwards(cx, |all| all.iter_mut().filter(|f| key(f) == id).for_each(|f| f.active = false));
    }

    pub fn remove_forward(&mut self, id: &str, cx: &mut Context<Self>) {
        self.forwards.starts.remove(id);
        self.forwards.running.remove(id);
        self.change_forwards(cx, |all| all.retain(|f| key(f) != id));
    }

    pub fn remove_forwards(&mut self, keys: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let ports: Vec<_> = keys.iter().filter_map(|k| self.forward(k, cx)).map(|(f, _)| f.local.to_string()).collect();
        if ports.is_empty() {
            return;
        }
        self.confirm(format!("Stop forwarding from {}?", ports.join(", ")), "Remove", window, cx, move |dock, _, cx| {
            for key in &keys {
                dock.remove_forward(key, cx);
            }
        });
    }

    pub fn open_forward(&self, id: &str, cx: &mut App) {
        if let Some((forward, true)) = self.forward(id, cx) {
            cx.open_url(&url(&forward));
        }
    }

    pub fn has_ended_forwards(&mut self) -> bool {
        self.forwards.running.values_mut().any(|f| !f.is_running())
    }

    /// Starts the forwards of kubectl again after the connection was lost. The others go on with the new connection.
    pub fn renew_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut all: Vec<_> = self.forwards.running.iter().filter(|(_, f)| f.is_kubectl()).filter_map(|(id, _)| self.forward(id, cx)).map(|(forward, _)| forward).collect();
        all.extend(self.forwards.starts.drain().map(|(_, (_, forward))| forward));
        for forward in all {
            self.start_forward(forward, false, window, cx);
        }
    }

    /// Finds the forwards that ended, for example because the pod is gone.
    pub fn check_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ended: Vec<_> = self.forwards.running.iter_mut().filter_map(|(id, f)| (!f.is_running()).then(|| id.clone())).collect();
        for id in ended {
            if let Some((forward, _)) = self.forward(&id, cx) {
                let text = format!("The port-forward to {} {} ended. The connection or the pod may be gone.", forward.kind, forward.name);
                window.push_notification(Notification::warning(text), cx);
            }
            self.stop_forward(&id, cx);
        }
    }

    /// Asks for the local port and the other settings of a new or an old forward.
    pub fn forward_dialog(&mut self, forward: PortForward, window: &mut Window, cx: &mut Context<Self>) {
        let known = self.forward(&key(&forward), cx).is_some();
        let local = if forward.local == 0 { String::new() } else { forward.local.to_string() };
        let addresses = cx.new(|cx| InputState::new(window, cx).placeholder("localhost").default_value(address(&forward).to_owned()));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("Random").default_value(local));
        port.update(cx, |port, cx| port.focus(window, cx));
        let form = cx.new(|_| ForwardForm { addresses, port, https: forward.https, open: !known, error: None });
        let dock = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (dock, fields, forward) = (dock.clone(), form.clone(), forward.clone());
            dialog
                .title(format!("Port Forwarding for {}", forward.name))
                .width(px(420.))
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text(if known { "Modify" } else { "Start" }).show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let read = fields.update(cx, |form, cx| form.read(forward.clone(), cx));
                    let Some((forward, open)) = read else { return false };
                    // The cluster can be disconnected while the dialog is open.
                    _ = dock.update(cx, |dock, cx| dock.start_forward(forward, open, window, cx));
                    true
                })
        });
    }
}

/// The menu of a row in the list of the forwards.
pub fn popup(dock: &Entity<Dock>, id: &str, window: &mut Window, cx: &mut App) -> Option<Entity<PopupMenu>> {
    let (forward, active) = dock.read(cx).forward(id, cx)?;
    let (dock, id) = (dock.downgrade(), id.to_owned());
    type Act = fn(&mut Dock, &str, PortForward, &mut Window, &mut Context<Dock>);
    let mut items: Vec<(&str, &str, Act)> = Vec::new();
    if active {
        items.push(("open_in_browser", "Open", |dock, id, _, _, cx| dock.open_forward(id, cx)));
    }
    items.push(("edit", "Edit", |dock, _, forward, window, cx| dock.forward_dialog(forward, window, cx)));
    items.push(if active {
        ("stop", "Stop", |dock, id, _, _, cx| dock.stop_forward(id, cx))
    } else {
        ("play_arrow", "Start", |dock, _, forward, window, cx| dock.start_forward(forward, false, window, cx))
    });
    items.push(("delete", "Remove", |dock, id, _, window, cx| dock.remove_forwards(vec![id.to_owned()], window, cx)));
    Some(PopupMenu::build(window, cx, move |mut menu, _, _| {
        for (icon, title, act) in items {
            let (dock, id, forward) = (dock.clone(), id.clone(), forward.clone());
            // The cluster can be disconnected while the menu is open.
            menu = menu.item(ui::menu_item(icon, title).on_click(move |_, window, cx| _ = dock.update(cx, |dock, cx| act(dock, &id, forward.clone(), window, cx))));
        }
        menu
    }))
}

struct ForwardForm {
    addresses: Entity<InputState>,
    port: Entity<InputState>,
    https: bool,
    open: bool,
    error: Option<&'static str>,
}

impl ForwardForm {
    /// The forward with the settings of the form, or `None` when a field is wrong.
    fn read(&mut self, forward: PortForward, cx: &mut Context<Self>) -> Option<(PortForward, bool)> {
        let text = self.port.read(cx).value();
        let port = if text.trim().is_empty() { Some(0) } else { text.trim().parse().ok() };
        self.error = port.is_none().then_some("The local port is a number from 0 to 65535.");
        cx.notify();
        let address = self.addresses.read(cx).value().trim().to_owned();
        Some((PortForward { local: port?, address, https: self.https, ..forward }, self.open))
    }
}

impl Render for ForwardForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (https, open) = (self.https, self.open);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().flex().flex_col().gap(px(4.)).child("Addresses to listen on (comma separated):").child(Input::new(&self.addresses)))
            .child(div().flex().flex_col().gap(px(4.)).child("Local port to forward from:").child(Input::new(&self.port)))
            .child(
                ui::check("forward-https", "https", https, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.https = !https;
                        cx.notify();
                    }))
                    .test_support(),
            )
            .child(
                ui::check("forward-open", "Open in Browser", open, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open = !open;
                        cx.notify();
                    }))
                    .test_support(),
            )
            .children(self.error.map(|e| div().text_color(crate::theme::pal(cx).color_error).child(e)))
    }
}

pub const TABLE: &str = "port_forwards";

pub fn columns() -> Arc<[Column]> {
    let column = |(id, title, grow): (&'static str, &'static str, f32)| Column { id: id.into(), title: title.into(), grow, sortable: true, hidden: false, right: false };
    [
        ("name", "Name", 2.),
        ("namespace", "Namespace", 1.),
        ("kind", "Kind", 1.),
        ("port", "Pod Port", 1.),
        ("forwardPort", "Local Port", 1.),
        ("protocol", "Protocol", 1.),
        ("address", "Address", 1.),
        ("status", "Status", 1.),
    ]
    .map(column)
    .into()
}

/// The object that a forward goes to.
pub fn target(forward: &PortForward) -> ObjectRef {
    ObjectRef { api_version: "v1".into(), kind: forward.kind.as_str().into(), namespace: Some(forward.namespace.as_str().into()), name: forward.name.as_str().into() }
}

pub fn row(forward: &PortForward, active: bool) -> Arc<Row> {
    let number = |n: u16| if n == 0 { Cell::Empty } else { Cell::int(n.into()) };
    Arc::new(Row {
        uid: key(forward).into(),
        name: forward.name.as_str().into(),
        namespace: Some(forward.namespace.as_str().into()),
        cells: [
            Cell::text(forward.name.as_str()),
            Cell::Namespace(forward.namespace.as_str().into()),
            Cell::text(forward.kind.as_str()),
            number(forward.port),
            number(forward.local),
            Cell::text(if forward.https { "https" } else { "http" }),
            Cell::text(address(forward)),
            if active { Cell::Status("Active".into(), Tone::Ok) } else { Cell::Status("Disabled".into(), Tone::SoftError) },
        ]
        .into(),
        labels: Box::default(),
        owners: Box::default(),
        claims: Box::default(),
        search: format!("{} {}", forward.port, forward.local).into(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Forwards, PortForward, url};

    #[test]
    fn the_address_for_the_browser() {
        let forward = |address: &str, https| PortForward { local: 8080, address: address.into(), https, ..Default::default() };
        assert_eq!(url(&forward("", false)), "http://localhost:8080");
        assert_eq!(url(&forward("0.0.0.0, 10.0.0.1", true)), "https://localhost:8080");
        assert_eq!(url(&forward("::1", false)), "http://[::1]:8080");
        assert_eq!(url(&forward("127.0.0.1", false)), "http://127.0.0.1:8080");
    }

    #[test]
    fn an_old_start_has_no_result() {
        let mut forwards = Forwards::default();
        let first = forwards.begin("a".into(), PortForward::default());
        let second = forwards.begin("a".into(), PortForward::default());
        assert!(!forwards.finish("a", first));
        assert!(forwards.finish("a", second));
        assert!(!forwards.finish("a", second));
        let removed = forwards.begin("a".into(), PortForward::default());
        forwards.starts.remove("a");
        assert!(!forwards.finish("a", removed));
    }
}
