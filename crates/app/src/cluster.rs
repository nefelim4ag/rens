//! The screen of one cluster: the connection, the sidebar and the open list.

mod create;
mod favorites;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use k8r_core::actions::{Target, run};
use k8r_core::cluster::{ApiResource, Cluster, RUNTIME, connect};
use k8r_core::helm::{Chart, RELEASES as RELEASE_LABELS, Release, latest};
use k8r_core::kinds::{Kind, Menu, group_of};
use k8r_core::kubeconfig::Entry;
use k8r_core::model::{Cell, ObjectRef, Row};
use k8r_core::overview::{Pod, Requests, fill_node, fill_pod, requests};
use k8r_core::prometheus::{Answer, Prometheus, Range, Scope};
use k8r_core::state::Favorite;
use k8r_core::usage::{self, Usages};
use k8r_core::watch::{self, Items, Kept, Query, Update};

use crate::act;
use crate::charts::{self, ChartDrawer};
use crate::commands::{Command, OpenPalette, short_name};
use crate::dock::{Dock, Link, ShowRelease};
use crate::drawer::Drawer;
use crate::forwards;
use crate::helm::{self, ReleaseDrawer};
use crate::icons::Icons;
use crate::list::{Layout, ListEvent, ListView, now};
use crate::overview::{ClusterOverview, OpenSettings, WorkloadsOverview};
use crate::repositories;
use crate::store::store;
use crate::theme::pal;
use crate::ui::{self, px};

const SIDEBAR_WIDTH: f32 = 200.;
const FAVORITES: &str = "sidebar-item-favorites";
/// Seconds between two checks of the kinds and of the permissions.
const REFRESH: u64 = 15 * 60;
const DRAWER_WIDTH: f32 = 725.;
/// The page of the port-forwards. The API has no such kind.
const FORWARDS: &str = "port-forwards";
const FORWARDS_TITLE: &str = "Port Forwarding";
const CLUSTER: &str = "cluster-overview";
const WORKLOADS: &str = "workloads-overview";
const RELEASES: &str = "helm-releases";
const CHARTS: &str = "helm-charts";

/// What the rows of a list are.
#[derive(Clone)]
enum Rows {
    Kind(ApiResource),
    Forwards,
    Releases,
    Charts,
}

/// The items of the sidebar with the order that Freelens gives them.
const ORDER: [(&str, i64); 12] = [
    (FAVORITES, 0),
    ("sidebar-item-cluster-overview", 10),
    ("sidebar-item-nodes", 20),
    ("sidebar-item-workloads", 30),
    ("sidebar-item-config", 40),
    ("sidebar-item-network", 50),
    ("sidebar-item-storage", 60),
    ("sidebar-item-namespaces", 70),
    ("sidebar-item-events", 80),
    ("sidebar-item-helm", 90),
    ("sidebar-item-user-management", 100),
    ("sidebar-item-custom-resources", 110),
];

/// The item of the sidebar that the user drags.
struct DragItem(&'static str);

/// The name of the thing that the user drags, next to the pointer.
struct DragName(SharedString);

impl Render for DragName {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(3.)).bg(p.primary).text_color(white()).child(self.0.clone())
    }
}

/// The groups of the sidebar: the kinds, the id of Freelens, the title and the icon.
const GROUPS: [(Menu, &str, &str, &str); 7] = [
    (Menu::Workloads, "sidebar-item-workloads", "Workloads", "workloads"),
    (Menu::Config, "sidebar-item-config", "Config", "list"),
    (Menu::Network, "sidebar-item-network", "Network", "device_hub"),
    (Menu::Storage, "sidebar-item-storage", "Storage", "storage"),
    (Menu::Helm, "sidebar-item-helm", "Helm", "helm"),
    (Menu::Access, "sidebar-item-user-management", "Access Control", "security"),
    (Menu::Custom, "sidebar-item-custom-resources", "Custom Resources", "extension"),
];

/// The pages of a group that show no kind of the API.
fn own_pages(menu: Menu) -> &'static [(&'static str, &'static str)] {
    match menu {
        Menu::Workloads => &[(WORKLOADS, "Overview")],
        Menu::Network => &[(FORWARDS, FORWARDS_TITLE)],
        Menu::Helm => &[(CHARTS, "Charts"), (RELEASES, "Releases")],
        _ => &[],
    }
}

/// The open panel at the right side.
struct Panel {
    view: AnyView,
    /// The view, when it shows an object.
    object: Option<Entity<Drawer>>,
    release: Option<Entity<ReleaseDrawer>>,
    _events: Subscription,
}

/// A page that is not a list.
enum Overview {
    Cluster(Entity<ClusterOverview>),
    Workloads(Entity<WorkloadsOverview>),
}

enum Status {
    Connecting,
    Failed(SharedString),
    Ready(Arc<Cluster>),
}

/// The connection is lost.
pub struct Trouble {
    pub since: i64,
    pub error: SharedString,
    /// The kubeconfig has another address. What is open here must not change the cluster there.
    pub moved: bool,
    tries: usize,
}

/// Seconds between the tries to connect again.
const DELAYS: [u64; 5] = [2, 5, 10, 20, 30];
/// Seconds between the checks of a connection that works.
const CHECK: u64 = 10;
/// The same for a cluster that is not on the screen.
const HIDDEN: u64 = 60;

pub struct ClusterPane {
    pub entry: Entry,
    status: Status,
    log: Vec<SharedString>,
    /// `group/Kind` of the open list.
    page: String,
    list: Option<Entity<ListView>>,
    /// The table and the namespaces of `list`, when its rows are worth to keep.
    keeps: Option<(String, Vec<String>)>,
    kept: Kept,
    /// The columns of the custom resources that were open.
    customs: HashMap<String, Arc<Kind>>,
    /// Shown in place of the list.
    overview: Option<Overview>,
    source: Option<Arc<Prometheus>>,
    /// When the pane was on the screen the last time.
    seen: Instant,
    trouble: Option<Trouble>,
    /// The last time that the connection was checked.
    checked: Instant,
    checking: bool,
    /// The last check started because a forward ended.
    asked: bool,
    _link: Task<()>,
    /// The tabs under the list, while the cluster is connected.
    dock: Option<Entity<Dock>>,
    /// The open menu of a row and its place.
    menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    drawer: Option<Panel>,
    /// The rows of the open list of releases or of charts, by the uid of their row.
    releases: BTreeMap<Arc<str>, Arc<Release>>,
    charts: BTreeMap<Arc<str>, Chart>,
    /// The release that opens when it is in the list.
    wanted: Option<String>,
    drawer_width: f32,
    namespaces: Entity<NamespaceFilter>,
    expanded: BTreeMap<String, bool>,
    sidebar_width: f32,
    _connect: Task<()>,
    _refresh: Task<()>,
    _names: Task<()>,
    _preload: Task<()>,
    _watch: Task<()>,
    /// Fills the cells of the list that come from other objects.
    _extra: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _list_events: Vec<Subscription>,
    _dock: Option<[Subscription; 2]>,
    _menu: Task<()>,
}

struct ResizeSidebar;

struct OpenRepositories;

/// Sits in the head of the list of charts.
struct RepositoriesButton;

impl EventEmitter<OpenRepositories> for RepositoriesButton {}

impl Render for RepositoriesButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("repositories").outline().label("Repositories").on_click(cx.listener(|_, _, _, cx| cx.emit(OpenRepositories)))
    }
}
struct ResizeDrawer;

/// A line under a group of the sidebar.
struct Child {
    /// The page it opens, or the id of the group that it opens and closes.
    id: String,
    title: SharedString,
    is_group: bool,
    deep: bool,
}

impl Child {
    fn page(id: String, title: impl Into<SharedString>) -> Self {
        Self { id, title: title.into(), is_group: false, deep: false }
    }
}

fn key(group: &str, kind: &str) -> String {
    format!("{group}/{kind}")
}

/// The page of the cluster that the user leaves for another page of the same cluster.
pub struct PageLeft(pub String);

impl EventEmitter<PageLeft> for ClusterPane {}
impl EventEmitter<OpenSettings> for ClusterPane {}

impl ClusterPane {
    pub fn new(entry: Entry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = store(cx).read(cx).view(&entry.id);
        let namespaces = cx.new(|cx| NamespaceFilter::new(view.namespaces, window, cx));
        let changed = cx.subscribe_in(&namespaces, window, |this, filter, _: &NamespacesChanged, window, cx| {
            let selected = filter.read(cx).selected.clone();
            store(cx).update(cx, |store, cx| store.change_view(&this.entry.id, cx, |view| view.namespaces = selected));
            this.reopen(window, cx);
        });
        let mut this = Self {
            entry,
            status: Status::Connecting,
            log: Vec::new(),
            page: if view.last_page.is_empty() { CLUSTER.into() } else { view.last_page },
            list: None,
            keeps: None,
            kept: Kept::default(),
            customs: HashMap::new(),
            overview: None,
            source: None,
            seen: Instant::now(),
            trouble: None,
            checked: Instant::now(),
            checking: false,
            asked: false,
            _link: Task::ready(()),
            dock: None,
            menu: None,
            drawer: None,
            releases: BTreeMap::new(),
            charts: BTreeMap::new(),
            wanted: None,
            drawer_width: DRAWER_WIDTH,
            namespaces,
            expanded: view.expanded,
            sidebar_width: if view.sidebar_width < 100. { SIDEBAR_WIDTH } else { view.sidebar_width.min(600.) },
            _connect: Task::ready(()),
            _refresh: Task::ready(()),
            _names: Task::ready(()),
            _preload: Task::ready(()),
            _watch: Task::ready(()),
            _extra: Vec::new(),
            _subscriptions: vec![changed],
            _list_events: Vec::new(),
            _dock: None,
            _menu: Task::ready(()),
        };
        this.connect(window, cx);
        this
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.status, Status::Ready(_))
    }

    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        self._refresh = Task::ready(());
        self._link = Task::ready(());
        (self.trouble, self.checking, self.checked) = (None, false, Instant::now());
        self._names = Task::ready(());
        self._preload = Task::ready(());
        self.log.clear();
        self.close_list(cx);
        self.kept = Kept::default();
        self.customs.clear();
        self.source = None;
        self.drawer = None;
        self.menu = None;
        self.dock = None;
        let store = store(cx).read(cx);
        // The address in the kubeconfig can be another one now.
        if let Some(entry) = store.entries.iter().find(|e| e.id == self.entry.id) {
            self.entry = entry.clone();
        }
        let (settings, env, entry) = (store.settings(&self.entry.id), store.env(), self.entry.clone());
        let (progress, mut texts) = mpsc::unbounded::<String>();
        self._connect = cx.spawn_in(window, async move |this, cx| {
            let work = async move {
                let env = env.await.map_err(|e| e.to_string())?;
                let task = RUNTIME.spawn(async move {
                    connect(&entry.path, &entry.context, &settings, &env, |text| {
                        // The screen can be closed before the connection is ready.
                        _ = progress.unbounded_send(text.to_owned());
                    })
                    .await
                });
                // Without this a closed screen would leave the request running.
                let _stop = StopOnDrop(task.abort_handle());
                task.await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
            };
            let show = async {
                while let Some(text) = texts.next().await {
                    _ = this.update(cx, |this, cx| {
                        this.log.push(text.into());
                        cx.notify();
                    });
                }
            };
            let (result, ()) = futures::join!(work, show);
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(cluster) => {
                        this.namespaces.update(cx, |filter, _| filter.all.clone_from(&cluster.namespaces));
                        this.follow_names(&cluster, cx);
                        let cluster = Arc::new(cluster);
                        this.open_dock(Link { cluster: cluster.clone(), entry: this.entry.clone() }, window, cx);
                        this.status = Status::Ready(cluster);
                        this.refresh(cx);
                        this.reopen(window, cx);
                        this.preload(cx);
                    }
                    Err(error) => this.status = Status::Failed(error.into()),
                }
                cx.notify();
            });
        });
    }

    /// Keeps the names in the namespace filter up to date.
    fn follow_names(&mut self, cluster: &Cluster, cx: &mut Context<Self>) {
        let Some(kind) = cluster.kind("", "Namespace").filter(|_| !cluster.namespaces_are_fixed).cloned() else { return };
        let mut updates = watch::list(cluster.client.clone(), kind, Query::default());
        self._names = cx.spawn(async move |this, cx| {
            let mut rows = Items::default();
            while let Some(update) = updates.updates.next().await {
                // After a failure the names stay as they were.
                if rows.apply(update).is_err() {
                    continue;
                }
                let mut names: Vec<_> = rows.iter().map(|row| row.name.to_string()).collect();
                names.sort_unstable();
                let shown = this.update(cx, |this, cx| {
                    this.namespaces.update(cx, |filter, cx| {
                        filter.all = names;
                        cx.notify();
                    });
                });
                if shown.is_err() {
                    return;
                }
            }
        });
    }

    fn open_dock(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        let dock = cx.new(|cx| Dock::new(Some(link), cx));
        dock.update(cx, |dock, cx| dock.restart_forwards(window, cx));
        let changed = cx.observe(&dock, |this, _, cx| {
            if this.page == FORWARDS {
                this.show_forwards(cx);
            }
            cx.notify();
        });
        let asked = cx.subscribe_in(&dock, window, |this, _, ShowRelease { namespace, name }, window, cx| {
            this.wanted = Some(format!("{namespace}/{name}"));
            let selected = this.namespaces.read(cx).selected.clone();
            if !selected.is_empty() && !selected.contains(namespace) {
                this.namespaces.update(cx, |filter, cx| filter.select(vec![namespace.clone()], cx));
            }
            if this.page == RELEASES { this.show_wanted(window, cx) } else { this.navigate(RELEASES.into(), window, cx) }
        });
        self._dock = Some([changed, asked]);
        self.dock = Some(dock);
    }

    /// Opens a list and saves what the user changes in it.
    fn show_list(&mut self, list: Entity<ListView>, table: String, rows: Rows, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        self._list_events.push(cx.subscribe_in(&list, window, move |this, list, event, window, cx| this.on_list_event(&table, &rows, list, event, window, cx)));
        self.list = Some(list);
        cx.notify();
    }

    fn open_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.layout(forwards::TABLE, cx);
        let list = cx.new(|cx| ListView::new(FORWARDS_TITLE, forwards::columns(), layout, window, cx));
        self.show_list(list, forwards::TABLE.into(), Rows::Forwards, window, cx);
        self.show_forwards(cx);
    }

    fn open_releases(&mut self, cluster: &Cluster, window: &mut Window, cx: &mut Context<Self>) {
        let (layout, filter) = (self.layout(helm::TABLE, cx), self.namespaces.clone());
        let list = cx.new(|cx| {
            let mut list = ListView::new("Releases", helm::columns(), layout, window, cx);
            list.filters = Some(filter.into());
            list
        });
        self.show_list(list.clone(), helm::TABLE.into(), Rows::Releases, window, cx);
        // A release can have a megabyte.
        let query = Query { labels: RELEASE_LABELS.into(), page: 25, ..self.query(cluster, cx) };
        let kinds: Vec<_> = ["Secret", "ConfigMap"].into_iter().filter_map(|k| cluster.kind("", k).map(|kind| (k, kind.clone()))).collect();
        let hidden = (!kinds.iter().any(|(name, _)| *name == "Secret")).then_some("You may not list Secrets in this cluster. Helm keeps its releases there.");
        if let (true, Some(hidden)) = (kinds.is_empty(), hidden) {
            return list.update(cx, |list, cx| list.set_error(Some(hidden.into()), cx));
        }
        let lists: Vec<_> = kinds.into_iter().map(|(name, kind)| (name, watch::follow(cluster.client.clone(), kind, query.clone(), move |object| Release::read(name, object)))).collect();
        self._watch = cx.spawn_in(window, async move |this, cx| {
            // The first list has the default place of releases, so only its problems are shown.
            let mut lists: Vec<_> = lists.into_iter().map(|(_, list)| (list, Items::default(), false)).collect();
            loop {
                let next = lists.iter_mut().enumerate().map(|(ix, (list, ..))| Box::pin(async move { (ix, list.updates.next().await) }));
                let ((ix, update), ..) = futures::future::select_all(next).await;
                let (Some(update), Some((_, items, loaded))) = (update, lists.get_mut(ix)) else { return };
                let error = items.apply(update).err();
                *loaded = true;
                if ix > 0 && (error.is_some() || !lists.first().is_some_and(|l| l.2)) {
                    continue;
                }
                let all = latest(lists.iter().flat_map(|(_, items, _)| items.iter()));
                // An empty list of ConfigMaps does not mean that there are no releases.
                let error = error.or_else(|| hidden.filter(|_| all.is_empty()).map(str::to_owned));
                if this.update_in(cx, |this, window, cx| this.show_releases(all, error, window, cx)).is_err() {
                    return;
                }
            }
        });
    }

    fn show_releases(&mut self, all: Vec<Arc<Release>>, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = &self.list else { return };
        let rows: Vec<_> = all.iter().map(|r| helm::row(r)).collect();
        self.releases = rows.iter().map(|r| r.uid.clone()).zip(all).collect();
        list.update(cx, |list, cx| {
            list.update_rows(Update::Reset(None, rows), cx);
            list.set_error(error.map(Into::into), cx);
        });
        if let Some(drawer) = self.drawer.as_ref().and_then(|d| d.release.clone()) {
            let release = self.releases.get(&*helm::uid(drawer.read(cx).release())).cloned();
            drawer.update(cx, |drawer, cx| drawer.set_release(release, window, cx));
        }
        self.show_wanted(window, cx);
    }

    /// Opens the release that another part of the app asked for.
    fn show_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.wanted.as_deref().and_then(|uid| self.releases.get(uid)).map(|r| helm::row(r)) else { return };
        self.wanted = None;
        if let Some(list) = self.list.clone() {
            self.on_list_event(helm::TABLE, &Rows::Releases, &list, &ListEvent::Open(row), window, cx);
        }
    }

    fn open_charts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.layout(charts::TABLE, cx);
        let button = cx.new(|_| RepositoriesButton);
        let asked = cx.subscribe_in(&button, window, |_, _, OpenRepositories, window, cx| {
            let view = repositories::shared(window, cx);
            view.update(cx, |view, cx| view.open(window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.title("Helm Repositories").width(px(640.)).child(view.clone()));
        });
        let shared = repositories::shared(window, cx);
        let changed = cx.subscribe_in(&shared, window, |this, _, repositories::Changed, window, cx| this.load_charts(window, cx));
        let list = cx.new(|cx| {
            let mut list = ListView::new("Charts", charts::columns(), layout, window, cx);
            list.acts = false;
            let icons = cx.new(|cx| Icons::new(48, cx));
            cx.observe(&icons, |_, _, cx| cx.notify()).detach();
            list.icons = Some(icons);
            list.filters = Some(button.into());
            list.set_placeholder("Search Helm Charts...", window, cx);
            list
        });
        self.show_list(list, charts::TABLE.into(), Rows::Charts, window, cx);
        self._list_events.extend([asked, changed]);
        self.load_charts(window, cx);
    }

    /// Shows the charts of the files on this computer. Once in a run of the app the files are loaded again.
    fn load_charts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static UPDATED: AtomicBool = AtomicBool::new(false);
        let Some(dock) = self.dock.clone() else { return };
        self._watch = cx.spawn_in(window, async move |this, cx| {
            let updates = !UPDATED.swap(true, Ordering::Relaxed);
            for update in [false, true].into_iter().take(1 + usize::from(updates)) {
                let work = dock.update(cx, |dock, cx| {
                    dock.with_helm(
                        move |helm| async move {
                            // An old file is better than none, so the problem is only a note.
                            let problem = if update { helm.update().await.err() } else { None };
                            let (charts, mut problems) = helm.charts().await?;
                            problems.extend(problem.map(|e| e.to_string()));
                            Ok((charts, problems))
                        },
                        cx,
                    )
                });
                let result = work.await;
                if update && !result.as_ref().is_ok_and(|(_, problems)| problems.is_empty()) {
                    UPDATED.store(false, Ordering::Relaxed);
                }
                // The page can be closed before the answer comes.
                let shown = this.update_in(cx, |this, window, cx| this.show_charts(result, window, cx));
                if shown.is_err() {
                    return;
                }
            }
        });
    }

    fn show_charts(&mut self, result: Result<(Vec<Chart>, Vec<String>), String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = &self.list else { return };
        match result {
            Ok((all, problems)) => {
                let rows = all.iter().map(charts::row).collect();
                self.charts = charts::by_uid(all);
                list.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
                if !problems.is_empty() {
                    window.push_notification(Notification::warning(problems.join("\n")), cx);
                }
            }
            Err(error) => list.update(cx, |list, cx| list.set_error(Some(error.into()), cx)),
        }
    }

    fn show_forwards(&self, cx: &mut Context<Self>) {
        let (Some(list), Some(dock)) = (&self.list, &self.dock) else { return };
        let rows = dock.read(cx).forwards(cx).iter().map(|(f, active)| forwards::row(f, *active)).collect();
        list.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
    }

    fn show_menu(&mut self, menu: Entity<PopupMenu>, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&menu.focus_handle(cx), cx);
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, at, closed));
        cx.notify();
    }

    /// The menu depends on the state of the object, so the object is read first.
    fn ask_menu(&mut self, target: Target, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let work = run(async move { target.get().await });
        self._menu = cx.spawn_in(window, async move |this, cx| {
            let object = work.await;
            // The cluster can be disconnected before the answer comes.
            _ = this.update_in(cx, |this, window, cx| match (object, &this.dock) {
                (Ok(object), Some(dock)) => {
                    let menu = act::popup(dock, object, window, cx);
                    this.show_menu(menu, at, window, cx);
                }
                (Err(error), _) => window.push_notification(Notification::error(error.to_string()), cx),
                (_, None) => {}
            });
        });
    }

    fn target_of(&self, api: &ApiResource, row: &Row) -> Option<Target> {
        let Status::Ready(cluster) = &self.status else { return None };
        Some(Target { client: cluster.client.clone(), api: api.clone(), namespace: row.namespace.as_deref().map(Into::into), name: row.name.to_string(), uid: Some(row.uid.to_string()).filter(|uid| !uid.is_empty()) })
    }

    /// Ends all programs of the cluster, because the app quits.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, _| dock.stop());
        }
    }

    pub fn check_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = self.dock.clone() {
            if self.trouble.is_some() || self.checking {
                self.asked &= self.trouble.is_none();
                return;
            }
            // A forward often ends before k8r knows that the connection is lost. Then it starts again later.
            // Only a check that starts after the end can tell.
            self.asked = !self.asked && dock.update(cx, |dock, _| dock.has_ended_forwards());
            if self.asked {
                self.try_link(false, window, cx);
            } else {
                dock.update(cx, |dock, cx| dock.check_forwards(window, cx));
            }
        }
    }

    pub fn trouble(&self) -> Option<&Trouble> {
        self.trouble.as_ref()
    }

    /// Seconds until the next try to connect. `None` while a try runs.
    pub fn next_try(&self) -> Option<u64> {
        (!self.checking).then(|| self.wait().saturating_sub(self.checked.elapsed().as_secs()))
    }

    fn wait(&self) -> u64 {
        let wait = self.trouble.as_ref().map_or(CHECK, |t| DELAYS[t.tries.min(DELAYS.len() - 1)]);
        if self.seen.elapsed() < Duration::from_secs(3) { wait } else { wait.max(HIDDEN) }
    }

    /// Runs each second. After a sleep of the computer the old connection is dead, but the system does not say so.
    pub fn check_link(&mut self, awake: bool, window: &mut Window, cx: &mut Context<Self>) {
        match &self.status {
            Status::Ready(_) if awake || self.checked.elapsed().as_secs() >= self.wait() => self.try_link(awake, window, cx),
            // Perhaps there was no network before.
            Status::Failed(_) if awake => self.connect(window, cx),
            _ => {}
        }
    }

    /// Checks the connection, and makes a new one when it is broken or when `renew` asks for it.
    pub fn try_link(&mut self, renew: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        if self.checking && !renew {
            return;
        }
        let link = cluster.connection.clone();
        let is_broken = renew || self.trouble.is_some();
        self.checking = true;
        self._link = cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(());
            if !is_broken {
                let link = link.clone();
                result = run(async move { link.check().await }).await;
            }
            if is_broken || result.is_err() {
                link.close();
                let error = match &result {
                    Err(error) => Some(error.to_string()),
                    Ok(()) => renew.then(|| "The computer was asleep.".to_owned()),
                };
                if let Some(error) = error {
                    // The user sees this while k8r connects again.
                    _ = this.update(cx, |this, cx| {
                        let since = this.trouble.as_ref().map_or_else(now, |t| t.since);
                        this.trouble = Some(Trouble { since, error: error.into(), moved: false, tries: 0 });
                        cx.notify();
                    });
                }
                result = run(async move { link.restore().await }).await;
                if result.is_ok() {
                    // Their programs can wait for the old connection without an end.
                    _ = this.update_in(cx, |this, window, cx| {
                        if let Some(dock) = &this.dock {
                            dock.update(cx, |dock, cx| dock.renew_forwards(window, cx));
                        }
                    });
                }
            }
            // The pane can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                (this.checking, this.checked) = (false, Instant::now());
                let old = this.trouble.take();
                let changed = old.is_some() || result.is_err();
                this.trouble = result.err().map(|error| Trouble { since: old.as_ref().map_or_else(now, |t| t.since), moved: matches!(error, k8r_core::Error::Moved(_)), error: error.to_string().into(), tries: old.map_or(0, |t| t.tries + 1) });
                if changed {
                    cx.notify();
                }
            });
        });
    }

    /// Loads the page again, or connects again after a failure.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_ready() { self.reopen(window, cx) } else { self.connect(window, cx) }
    }

    /// Finds new kinds and new permissions while the cluster stays connected.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self._refresh = cx.spawn(async move |this, cx| {
            while Self::pause(&this, REFRESH, cx).await {
                let asked = this.update(cx, |this, cx| match &this.status {
                    Status::Ready(cluster) => Some((cluster.clone(), store(cx).read(cx).settings(&this.entry.id))),
                    _ => None,
                });
                let Ok(Some((cluster, settings))) = asked else { return };
                // The next try can be better. Until then the old list stays.
                let Ok(cluster) = run(async move { cluster.refresh(&settings).await }).await else { continue };
                let cluster = Arc::new(cluster);
                _ = this.update(cx, |this, cx| {
                    if let Some(dock) = &this.dock {
                        dock.update(cx, |dock, _| dock.link.iter_mut().for_each(|link| link.cluster = cluster.clone()));
                    }
                    this.status = Status::Ready(cluster);
                    this.customs.clear();
                    cx.notify();
                });
            }
        });
    }

    pub fn open_shell(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, cx| dock.open_shell(window, cx));
        }
    }

    /// The version and the distribution of the open cluster.
    pub fn about(&self) -> Option<(String, &'static str)> {
        let Status::Ready(cluster) = &self.status else { return None };
        Some((cluster.version.clone(), k8r_core::cluster::distribution(&cluster.version, &self.entry.server)))
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page(self.page.clone(), window, cx);
    }

    pub fn page(&self) -> &str {
        &self.page
    }

    /// Opens a page because the user asks for it, so `Back` can return to the page before it.
    pub fn navigate(&mut self, page: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page {
            cx.emit(PageLeft(self.page.clone()));
        }
        self.open_page(page, window, cx);
    }

    /// The ages on the screen run also when the cluster sends no change.
    pub fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seen = Instant::now();
        // The user changed how the cluster finds its metrics.
        if self.source.as_ref().is_some_and(|s| !s.is_for(&store(cx).read(cx).settings(&self.entry.id).preferences)) {
            self.source = None;
            self.close_drawer(cx);
            self.open_page(self.page.clone(), window, cx);
        }
        match &self.overview {
            Some(Overview::Cluster(page)) => page.update(cx, |page, cx| page.tick(cx)),
            Some(Overview::Workloads(page)) => page.update(cx, |page, cx| page.tick(cx)),
            None => {}
        }
        if let Some(list) = &self.list {
            list.update(cx, |_, cx| cx.notify());
        }
        match &self.drawer {
            Some(Panel { object: Some(drawer), .. }) => drawer.update(cx, |drawer, cx| drawer.tick(cx)),
            Some(panel) => App::notify(cx, panel.view.entity_id()),
            None => {}
        }
    }

    /// Opens an overview, or the list of a built-in or a custom kind.
    pub fn open_page(&mut self, page: String, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let cluster = cluster.clone();
        let (group, name) = page.split_once('/').unwrap_or(("", &page));
        if page == favorites::PAGE {
            self.close_list(cx);
        } else if page == FORWARDS {
            self.open_forwards(window, cx);
        } else if page == RELEASES {
            self.open_releases(&cluster, window, cx);
        } else if page == CHARTS {
            self.open_charts(window, cx);
        } else if page == WORKLOADS {
            self.open_workloads(cluster, window, cx);
        } else if page == CLUSTER && cluster.kind("", "Node").is_some() {
            self.open_cluster(cluster, window, cx);
        } else if page == CLUSTER {
            // A user who may not see the nodes starts with the workloads.
            return self.open_page(WORKLOADS.into(), window, cx);
        } else if let Some(kind) = cluster.kind(group, name).cloned() {
            self.open_kind(&cluster, kind, window, cx);
        } else if let Some(kind) = self.customs.get(&page).cloned() {
            self.open_kind(&cluster, kind, window, cx);
        } else if let Some(custom) = cluster.custom.iter().find(|c| c.api.group == group && c.api.kind == name).cloned() {
            self._watch = cx.spawn_in(window, async move |this, cx| {
                let work = RUNTIME.spawn({
                    let cluster = cluster.clone();
                    async move { cluster.custom_kind(&custom).await }
                });
                let kind = work.await.map_err(|e| e.to_string()).and_then(|k| k.map_err(|e| e.to_string()));
                _ = this.update_in(cx, |this, window, cx| match kind {
                    Ok(kind) => {
                        let kind = Arc::new(kind);
                        this.customs.insert(this.page.clone(), kind.clone());
                        this.open_kind(&cluster, kind, window, cx);
                    }
                    Err(error) => {
                        this.close_list(cx);
                        this.log = vec![error.into()];
                        cx.notify();
                    }
                });
            });
        } else if let Some(first) = cluster.kinds.first().map(|k| key(&k.api.group, &k.api.kind)).filter(|first| *first != page) {
            // The saved page is of a kind that this cluster does not have now.
            return self.open_page(first, window, cx);
        }
        if self.page != page {
            self.drawer = None;
            store(cx).update(cx, |store, cx| store.change_view(&self.entry.id, cx, |view| view.last_page.clone_from(&page)));
            self.page = page;
        }
        cx.notify();
    }

    /// Ends all that the open page asks the cluster for.
    fn close_list(&mut self, cx: &App) {
        if let (Some(list), Some((table, namespaces))) = (self.list.take(), self.keeps.take())
            && let Some(rows) = list.read(cx).loaded_rows()
        {
            self.kept.put(table, namespaces, rows);
        }
        self.overview = None;
        self.releases.clear();
        self.charts.clear();
        self._watch = Task::ready(());
        self._extra.clear();
        self._list_events.clear();
    }

    /// The metrics with the settings of now.
    fn source(&mut self, cluster: &Cluster, cx: &App) -> Arc<Prometheus> {
        let settings = store(cx).read(cx).settings(&self.entry.id).preferences;
        match &self.source {
            Some(source) if source.is_for(&settings) => source.clone(),
            _ => self.source.insert(Arc::new(Prometheus::new(cluster.client.clone(), settings))).clone(),
        }
    }

    fn open_cluster(&mut self, cluster: Arc<Cluster>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let source = self.source(&cluster, cx);
        let entry = self.entry.clone();
        let page = cx.new(|cx| ClusterOverview::new(cluster, entry, source, window, cx));
        self._list_events = vec![
            cx.subscribe_in(&page, window, |this, _, event: &ListEvent, window, cx| this.on_link(event, window, cx)),
            cx.subscribe(&page, |_, _, _: &OpenSettings, cx| cx.emit(OpenSettings)),
        ];
        self.overview = Some(Overview::Cluster(page));
    }

    fn open_workloads(&mut self, cluster: Arc<Cluster>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let (query, chosen) = (self.query(&cluster, cx), self.namespaces.read(cx).selected.len());
        let filter = self.namespaces.clone();
        let page = cx.new(|cx| WorkloadsOverview::new(cluster, filter, query, chosen, window, cx));
        self._list_events = vec![cx.subscribe_in(&page, window, |this, _, event: &ListEvent, window, cx| this.on_link(event, window, cx))];
        self.overview = Some(Overview::Workloads(page));
    }

    /// The namespaces that the user chose.
    fn query(&self, cluster: &Cluster, cx: &App) -> Query {
        let selected = self.namespaces.read(cx).selected.clone();
        Query {
            // Without the right to list namespaces, `all` means the ones that are known.
            namespaces: if selected.is_empty() && cluster.namespaces_are_fixed { cluster.namespaces.clone() } else { selected },
            fallback: cluster.namespaces.clone(),
            ..Default::default()
        }
    }

    /// Waits before the next question. A cluster that is not on the screen asks nothing. `false` means that the pane is closed.
    async fn pause(this: &WeakEntity<Self>, seconds: u64, cx: &mut AsyncApp) -> bool {
        cx.background_executor().timer(Duration::from_secs(seconds)).await;
        loop {
            match this.update(cx, |this, _| this.seen.elapsed() < Duration::from_secs(3)) {
                Ok(true) => return true,
                Ok(false) => cx.background_executor().timer(Duration::from_secs(1)).await,
                Err(_) => return false,
            }
        }
    }

    /// The CPU and the memory of the pods, from metrics-server.
    fn follow_pods(&self, cluster: &Cluster, query: &Query, kind: &Kind, list: &Entity<ListView>, cx: &mut Context<Self>) -> Option<Task<()>> {
        let (cpu, memory) = (kind.column("cpuUsage")?, kind.column("memoryUsage")?);
        let (client, query, list) = (cluster.client.clone(), query.clone(), list.downgrade());
        Some(cx.spawn(async move |this, cx| {
            loop {
                let (client, query) = (client.clone(), query.clone());
                // Without metrics-server the cells say that there is no number.
                let usages = run(async move { usage::pods(&client, &query.namespaces, &query.fallback).await }).await.unwrap_or_default();
                let filled = list.update(cx, |list, cx| list.set_fill(move |row| fill_pod(row, cpu, memory, &usages), cx));
                if filled.is_err() || !Self::pause(&this, 10, cx).await {
                    return;
                }
            }
        }))
    }

    /// What the nodes have in use, and what their pods ask for.
    fn follow_nodes(&mut self, cluster: &Cluster, list: &Entity<ListView>, cx: &mut Context<Self>) -> Vec<Task<()>> {
        const NAMES: [&str; 8] = ["memoryUsage", "workloadMemoryUsage", "memoryCapacity", "memoryAllocatableCapacity", "cpuUsage", "cpuCapacity", "fsUsage", "fsSize"];
        type Numbers = Rc<RefCell<(Rc<(Usages, Answer)>, Option<Rc<HashMap<Box<str>, Requests>>>)>>;
        fn fill(numbers: &Numbers, list: &WeakEntity<ListView>, cx: &mut AsyncApp) -> bool {
            let (used, asked) = numbers.borrow().clone();
            list.update(cx, |list, cx| list.set_fill(move |row| fill_node(row, &used.0, &used.1, asked.as_deref()), cx)).is_ok()
        }
        let numbers = Numbers::default();
        let source = self.source(cluster, cx);
        let poll = cx.spawn({
            let (numbers, list, client) = (numbers.clone(), list.downgrade(), cluster.client.clone());
            async move |this, cx| {
                loop {
                    let (client, source) = (client.clone(), source.clone());
                    let work = run(async move {
                        let times = Range::Last(300).window(now());
                        // Each of them can be missing in a cluster.
                        let (usages, answer) = futures::join!(usage::nodes(&client), source.ask(&Scope::Nodes, &NAMES, times));
                        Ok((usages.unwrap_or_default(), answer.unwrap_or_default()))
                    });
                    numbers.borrow_mut().0 = Rc::new(work.await.unwrap_or_default());
                    if !fill(&numbers, &list, cx) || !Self::pause(&this, 30, cx).await {
                        return;
                    }
                }
            }
        });
        let Some(pods) = cluster.kind("", "Pod").cloned() else { return vec![poll] };
        let mut updates = watch::follow(cluster.client.clone(), pods, Query { fallback: cluster.namespaces.clone(), ..Query::default() }, Pod::read);
        let list = list.downgrade();
        let watch = cx.spawn(async move |_, cx| {
            let mut pods = Items::default();
            while let Some(update) = updates.updates.next().await {
                // After a failure the numbers stay as they were.
                if pods.apply(update).is_err() {
                    continue;
                }
                numbers.borrow_mut().1 = Some(Rc::new(requests(&pods)));
                if !fill(&numbers, &list, cx) {
                    return;
                }
            }
        });
        vec![poll, watch]
    }

    /// A click on something that leads to another place.
    fn on_link(&mut self, event: &ListEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ListEvent::Follow(target) => self.follow(target, window, cx),
            ListEvent::Namespace(name) => {
                self.namespaces.update(cx, |filter, cx| filter.select(vec![name.to_string()], cx));
            }
            ListEvent::EditBinding(binding) => {
                if let Some(target) = self.dock.as_ref().and_then(|d| d.read(cx).target(binding)) {
                    self.create(target.api, Some(binding.clone()), window, cx);
                }
            }
            _ => {}
        }
    }

    /// How the user arranged the list with this id.
    fn layout(&self, table: &str, cx: &App) -> Layout {
        let store = store(cx).read(cx);
        let view = store.view(&self.entry.id);
        let toggled = store.state.preferences.hidden_table_columns.iter().find(|(t, _)| t == table).map(|(_, c)| c.clone());
        Layout { sort: view.sort.get(table).cloned(), widths: view.widths.get(table).cloned().unwrap_or_default(), toggled: toggled.unwrap_or_default() }
    }

    /// Reads the usual lists before the user opens them.
    fn preload(&mut self, cx: &mut Context<Self>) {
        const KINDS: [(&str, &str); 9] = [("", "Pod"), ("apps", "Deployment"), ("apps", "StatefulSet"), ("apps", "DaemonSet"), ("", "Service"), ("networking.k8s.io", "Ingress"), ("", "Node"), ("batch", "Job"), ("batch", "CronJob")];
        self._preload = cx.spawn(async move |this, cx| {
            // The page on the screen comes first.
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let one = |(group, name): (&'static str, &'static str)| {
                let (this, mut cx) = (this.clone(), cx.clone());
                async move {
                    let asked = this.update(&mut cx, |this, cx| {
                        let Status::Ready(cluster) = &this.status else { return None };
                        let kind = cluster.kind(group, name)?.clone();
                        let is_open = this.keeps.as_ref().is_some_and(|(table, _)| *table == *kind.table);
                        (!is_open && !this.kept.has(&kind.table)).then(|| (cluster.client.clone(), kind, this.query(cluster, cx)))
                    });
                    let Ok(Some((client, kind, query))) = asked else { return };
                    let namespaces = if kind.namespaced { query.namespaces.clone() } else { Vec::new() };
                    let table = kind.table.to_string();
                    // A list that fails here shows its error when the user opens it.
                    let Ok(Some(rows)) = RUNTIME.spawn(watch::rows(client, kind, query)).await else { return };
                    _ = this.update(&mut cx, |this, _| {
                        // The user can be faster, and then has newer rows.
                        if !this.kept.has(&table) {
                            this.kept.put(table, namespaces, rows);
                        }
                    });
                }
            };
            futures::stream::iter(KINDS).for_each_concurrent(3, one).await;
        });
    }

    fn open_kind(&mut self, cluster: &Cluster, kind: Arc<Kind>, window: &mut Window, cx: &mut Context<Self>) {
        let table = kind.table.to_string();
        let layout = self.layout(&table, cx);
        let filters = kind.namespaced.then(|| self.namespaces.clone().into());
        let list = cx.new(|cx| {
            let mut list = ListView::new(kind.title.to_string(), kind.columns.to_vec().into(), layout, window, cx);
            list.filters = filters;
            list.add = create::is_known(&kind.api.kind).then(|| format!("Create {}", kind.api.kind).into());
            list
        });
        self.show_list(list.clone(), table.clone(), Rows::Kind(kind.api.clone()), window, cx);
        let query = self.query(cluster, cx);
        let namespaces = if kind.namespaced { query.namespaces.clone() } else { Vec::new() };
        // The columns of a custom resource can change.
        if let Some(rows) = self.kept.get(&table, &namespaces).filter(|rows| rows.iter().all(|r| r.cells.len() == kind.columns.len())) {
            list.update(cx, |list, cx| list.update_rows(Update::Change(rows, Vec::new()), cx));
        }
        self.keeps = Some((table.clone(), namespaces));
        self._extra = match &*table {
            "storage_volume_claims" => vec![self.follow_claims(cluster, query.clone(), &list, cx)],
            "workloads_pods" => self.follow_pods(cluster, &query, &kind, &list, cx).into_iter().collect(),
            "nodes" => self.follow_nodes(cluster, &list, cx),
            _ => Vec::new(),
        };
        let mut rows = watch::list_by_page(cluster.client.clone(), kind, query);
        self._watch = cx.spawn({
            let list = list.downgrade();
            async move |_, cx| {
                while let Some(update) = rows.updates.next().await {
                    if list.update(cx, |list, cx| list.update_rows(update, cx)).is_err() {
                        return;
                    }
                }
            }
        });
    }

    /// The pods of each claim, for the list of claims. The API does not have them in the claim.
    fn follow_claims(&self, cluster: &Cluster, query: Query, list: &Entity<ListView>, cx: &mut Context<Self>) -> Task<()> {
        let (Some(pods), Some(claims)) = (cluster.kind("", "Pod").cloned(), cluster.kind("", "PersistentVolumeClaim")) else { return Task::ready(()) };
        let Some(column) = claims.column("pods") else { return Task::ready(()) };
        let mut updates = watch::list(cluster.client.clone(), pods, query);
        let list = list.downgrade();
        cx.spawn(async move |_, cx| {
            let mut pods = Items::default();
            while let Some(update) = updates.updates.next().await {
                // After a failure the column stays as it was. The list of claims shows an error of its own.
                if pods.apply(update).is_err() {
                    continue;
                }
                let mut names = BTreeMap::<_, Vec<_>>::new();
                for pod in pods.iter() {
                    for claim in &pod.claims {
                        names.entry((pod.namespace.clone(), claim.clone())).or_default().push(pod.name.clone());
                    }
                }
                names.values_mut().for_each(|pods| pods.sort());
                let fill = move |row: &mut Row| {
                    if let Some(cell) = row.cells.get_mut(column) {
                        let pods = names.get(&(row.namespace.clone(), row.name.clone()));
                        *cell = Cell::text(pods.map(|p| p.join(", ")).unwrap_or_default());
                    }
                };
                if list.update(cx, |list, cx| list.set_fill(fill, cx)).is_err() {
                    return;
                }
            }
        })
    }

    fn on_list_event(&mut self, table: &str, rows: &Rows, list: &Entity<ListView>, event: &ListEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ListEvent::Menu(row, at) => {
                let Some(dock) = self.dock.clone() else { return };
                let menu = match rows {
                    Rows::Kind(api) => {
                        if let Some(target) = self.target_of(api, row) {
                            self.ask_menu(target, *at, window, cx);
                        }
                        None
                    }
                    Rows::Forwards => forwards::popup(&dock, &row.uid, window, cx),
                    Rows::Releases => self.releases.get(&row.uid).map(|release| helm::popup(&dock, release, window, cx)),
                    Rows::Charts => None,
                };
                if let Some(menu) = menu {
                    self.show_menu(menu, *at, window, cx);
                }
            }
            ListEvent::Add => {
                if let Rows::Kind(api) = rows {
                    self.create(api.clone(), None, window, cx);
                }
            }
            ListEvent::EditBinding(_) => {}
            ListEvent::Remove(marked) => {
                let Some(dock) = self.dock.clone() else { return };
                match rows {
                    Rows::Kind(api) => {
                        let targets = marked.iter().filter_map(|row| self.target_of(api, row)).collect();
                        dock.update(cx, |dock, cx| dock.remove_all(targets, window, cx));
                    }
                    Rows::Forwards => {
                        let keys = marked.iter().map(|r| r.uid.to_string()).collect();
                        dock.update(cx, |dock, cx| dock.remove_forwards(keys, window, cx));
                    }
                    Rows::Releases => {
                        let releases = marked.iter().filter_map(|r| self.releases.get(&r.uid).cloned()).collect();
                        dock.update(cx, |dock, cx| dock.uninstall(releases, window, cx));
                    }
                    Rows::Charts => {}
                }
            }
            ListEvent::Open(row) => {
                list.update(cx, |list, cx| list.set_open(Some(row.uid.clone()), cx));
                match rows {
                    Rows::Kind(api) => {
                        let target = ObjectRef {
                            api_version: api.api_version.as_str().into(),
                            kind: api.kind.as_str().into(),
                            namespace: row.namespace.clone(),
                            name: row.name.clone(),
                        };
                        self.follow(&target, window, cx);
                    }
                    // A forward has no details of its own, so its object opens.
                    Rows::Forwards => {
                        let forward = self.dock.as_ref().and_then(|dock| dock.read(cx).forward(&row.uid, cx));
                        if let Some((forward, _)) = forward {
                            self.follow(&forwards::target(&forward), window, cx);
                        }
                    }
                    Rows::Releases => {
                        let (Status::Ready(cluster), Some(dock), Some(release)) = (&self.status, &self.dock, self.releases.get(&row.uid)) else { return };
                        let (cluster, dock, release) = (cluster.clone(), dock.clone(), release.clone());
                        let view = cx.new(|cx| ReleaseDrawer::new(dock, cluster, release, window, cx));
                        self.show_panel(&view, window, cx);
                        if let Some(panel) = &mut self.drawer {
                            panel.release = Some(view);
                        }
                    }
                    Rows::Charts => {
                        let (Some(dock), Some(chart)) = (self.dock.clone(), self.charts.get(&row.uid)) else { return };
                        let view = cx.new(|cx| ChartDrawer::new(dock, chart, window, cx));
                        self.show_panel(&view, window, cx);
                    }
                }
            }
            ListEvent::Close => self.close_drawer(cx),
            ListEvent::Follow(target) => self.follow(target, window, cx),
            ListEvent::Namespace(name) => {
                self.namespaces.update(cx, |filter, cx| filter.select(vec![name.to_string()], cx));
            }
            ListEvent::Layout => {
                let layout = list.read(cx).layout.clone();
                store(cx).update(cx, |store, cx| {
                    store.change(cx, |state| {
                        let view = state.views.entry(self.entry.id.clone()).or_default();
                        if let Some(sort) = layout.sort {
                            view.sort.insert(table.to_owned(), sort);
                        }
                        view.widths.insert(table.to_owned(), layout.widths);
                        let hidden = &mut state.preferences.hidden_table_columns;
                        hidden.retain(|(t, _)| t != table);
                        if !layout.toggled.is_empty() {
                            hidden.push((table.to_owned(), layout.toggled));
                        }
                    });
                });
            }
        }
    }

    /// Opens the details of an object, or the list of a kind when the target has no name.
    fn follow(&mut self, target: &ObjectRef, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let group = group_of(&target.api_version);
        if target.name.is_empty() {
            return self.navigate(key(group, &target.kind), window, cx);
        }
        let (Some(api), Some(dock)) = (cluster.api(&target.api_version, &target.kind).cloned(), self.dock.clone()) else {
            return window.push_notification(Notification::error(format!("You may not list {} in this cluster, or it does not have this kind.", target.kind)), cx);
        };
        let cluster = cluster.clone();
        let source = self.source(&cluster, cx);
        let drawer = cx.new(|cx| Drawer::new(dock, (cluster, source), target.clone(), api, window, cx));
        self.show_panel(&drawer, window, cx);
        if let Some(panel) = &mut self.drawer {
            panel.object = Some(drawer);
        }
    }

    fn show_panel<V: Render + EventEmitter<ListEvent>>(&mut self, view: &Entity<V>, window: &mut Window, cx: &mut Context<Self>) {
        let _events = cx.subscribe_in(view, window, |this, _, event, window, cx| match event {
            ListEvent::Close => this.close_drawer(cx),
            _ => this.on_link(event, window, cx),
        });
        self.drawer = Some(Panel { view: view.clone().into(), object: None, release: None, _events });
        cx.notify();
    }

    pub fn close_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer = None;
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_open(None, cx));
        }
        cx.notify();
    }

    fn toggle_group(&mut self, id: &str, cx: &mut Context<Self>) {
        let open = !self.expanded.get(id).copied().unwrap_or_default();
        self.expanded.insert(id.to_owned(), open);
        let expanded = self.expanded.clone();
        store(cx).update(cx, |store, cx| store.change_view(&self.entry.id, cx, |view| view.expanded = expanded));
        cx.notify();
    }

    fn render_sidebar(&self, cluster: &Cluster, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let settings = store(cx).read(cx).settings(&self.entry.id).preferences;
        let name = display_name(&settings.cluster_name, &self.entry);
        let of = |menu: Menu| -> Vec<Child> {
            let kinds = cluster.kinds.iter().filter(|k| k.menu == menu);
            kinds.map(|k| Child::page(key(&k.api.group, &k.api.kind), k.title.to_string())).collect()
        };
        let (blue, primary) = (p.blue, p.primary);
        let mut items: Vec<(&'static str, SharedString, AnyElement)> = Vec::new();
        let favorites = self.favorites(cluster, cx);
        let starred: Vec<_> = favorites.iter().filter_map(|(_, child)| Some(child.as_ref()?.id.clone())).collect();
        let favorites = [Child::page(favorites::PAGE.into(), "Overview")].into_iter().chain(favorites.into_iter().filter_map(|(_, child)| child)).collect();
        {
            let icon = ui::material("star", ui::ICON_SMALL).into_any_element();
            items.push((FAVORITES, "Favorites".into(), self.render_item(FAVORITES.into(), icon, "Favorites".into(), favorites, &starred, cx)));
        }
        if cluster.kind("", "Node").is_some() {
            let icon = ui::svg_icon("kube", ui::ICON_SMALL).text_color(if self.page == CLUSTER { p.sidebar_active_color } else { p.text_color_secondary });
            items.push(("sidebar-item-cluster-overview", "Cluster".into(), self.render_item(CLUSTER.into(), icon.into_any_element(), "Cluster".into(), Vec::new(), &starred, cx)));
        }
        for Child { id: page, title, .. } in of(Menu::Top) {
            let (id, icon) = match &*title {
                "Nodes" => ("sidebar-item-nodes", ui::svg_icon("nodes", ui::ICON_SMALL).text_color(if page == self.page { p.sidebar_active_color } else { p.text_color_secondary }).into_any_element()),
                "Namespaces" => ("sidebar-item-namespaces", ui::material("layers", ui::ICON_SMALL).into_any_element()),
                _ => ("sidebar-item-events", ui::material("access_time", ui::ICON_SMALL).into_any_element()),
            };
            items.push((id, title.clone(), self.render_item(page, icon, title, Vec::new(), &starred, cx)));
        }
        for (menu, id, title, icon) in GROUPS {
            let mut children = of(menu);
            let own = own_pages(menu).iter().map(|(page, title)| Child::page((*page).into(), *title));
            match menu {
                Menu::Workloads if children.is_empty() => {}
                Menu::Workloads => drop(children.splice(0..0, own)),
                _ => children.extend(own),
            }
            if menu == Menu::Custom {
                let mut last = "";
                for custom in &cluster.custom {
                    let group = custom.api.group.as_str();
                    let id = format!("group:{group}");
                    let page = key(group, &custom.api.kind);
                    // A closed group that has the open page would hide where the user is.
                    let open = self.expanded.get(&id).copied().unwrap_or_else(|| self.page.starts_with(&format!("{group}/")));
                    if group != last {
                        children.push(Child { id, title: group.to_owned().into(), is_group: true, deep: false });
                        last = group;
                    }
                    if open || page == self.page {
                        children.push(Child { deep: true, ..Child::page(page, custom.api.kind.clone()) });
                    }
                }
            }
            if children.is_empty() {
                continue;
            }
            let icon = if matches!(menu, Menu::Workloads | Menu::Helm) {
                ui::svg_icon(icon, ui::ICON_SMALL).text_color(if children.iter().any(|c| c.id == self.page) { p.sidebar_active_color } else { p.text_color_secondary }).into_any_element()
            } else {
                ui::material(icon, ui::ICON_SMALL).into_any_element()
            };
            items.push((id, title.into(), self.render_item(id.into(), icon, title.into(), children, &starred, cx)));
        }
        let order = store(cx).read(cx).state.preferences.menu_order(&ORDER);
        items.sort_by_key(|(id, ..)| order.iter().position(|o| o == id));
        let items = items.into_iter().map(|(id, title, element)| {
            div()
                .id(SharedString::from(format!("move:{id}")))
                .border_t_1()
                .border_color(transparent_black())
                .on_drag(DragItem(id), move |_, _, _, cx| cx.new(|_| DragName(title.clone())))
                .drag_over::<DragItem>(move |s, _, _, _| s.border_color(primary))
                .on_drop(move |from: &DragItem, _, cx| store(cx).update(cx, |store, cx| store.change(cx, |state| state.preferences.move_menu(&ORDER, from.0, id))))
                .child(element)
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(p.sidebar_background)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .p(px(9.6))
                    .child(ui::avatar(&name, &settings, 40.))
                    .child(div().flex_1().truncate().font_weight(FontWeight::BOLD).text_color(p.text_color_accent).child(name)),
            )
            .child(
                div()
                    .id("sidebar-search")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .mx(px(9.6))
                    .mb(px(8.))
                    .px(px(8.))
                    .py(px(4.))
                    .border_1()
                    .border_color(p.half_gray)
                    .rounded(px(3.))
                    .text_color(p.text_color_secondary)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(primary))
                    .role(Role::Button)
                    .aria_label("Search")
                    .tooltip(|window, cx| Tooltip::new("Open the command palette").build(window, cx))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenPalette), cx))
                    .child(ui::material("search", ui::ICON_SMALL))
                    .child(div().flex_1().truncate().child("Search"))
                    .child(div().text_size(px(12.)).text_color(p.text_color_tertiary).child(if cfg!(target_os = "macos") { "⇧⌘P" } else { "Ctrl+Shift+P" }))
                    .test_support(),
            )
            .child(div().id("menu").flex_1().min_h_0().overflow_y_scroll().pb(px(24.)).children(items))
            .child(
                div()
                    .id("sidebar-edge")
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(4.))
                    .cursor_col_resize()
                    .hover(move |s| s.bg(blue))
                    .on_drag(ResizeSidebar, |_, _, _, cx| cx.new(|_| Empty)),
            )
            .border_color(primary)
    }

    /// The kinds of the open group, above the list. A page without a group has no tabs.
    fn render_tabs(&self, cluster: &Cluster, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let page_of = |k: &Arc<Kind>| key(&k.api.group, &k.api.kind);
        let own = [Menu::Workloads, Menu::Network, Menu::Helm].into_iter().find(|menu| own_pages(*menu).iter().any(|(page, _)| *page == self.page));
        let menu = own.or_else(|| cluster.kinds.iter().find(|k| page_of(k) == self.page).map(|k| k.menu))?;
        if matches!(menu, Menu::Top | Menu::Custom) {
            return None;
        }
        let p = pal(cx);
        let (active, line) = (p.layout_tabs_active_color, p.primary);
        let kinds = cluster.kinds.iter().filter(|k| k.menu == menu).map(|kind| (page_of(kind), SharedString::from(kind.title.to_string())));
        let mut pages: Vec<(String, SharedString)> = own_pages(menu).iter().map(|(page, title)| ((*page).into(), (*title).into())).collect();
        if menu == Menu::Workloads { pages.extend(kinds) } else { drop(pages.splice(0..0, kinds)) }
        let tabs: Vec<_> = pages
            .into_iter()
            .map(|(page, title)| {
                let current = page == self.page;
                div()
                    .id(SharedString::from(format!("tab:{page}")))
                    .flex_none()
                    .px(px(16.))
                    .py(px(5.))
                    .border_b_3()
                    .border_color(if current { line } else { transparent_black() })
                    .cursor_pointer()
                    .role(Role::Tab)
                    .aria_label(title.clone())
                    .when(current, |el| el.text_color(active))
                    .hover(move |s| s.text_color(active).border_color(line))
                    .on_click(cx.listener(move |this, _, window, cx| this.navigate(page.clone(), window, cx)))
                    .child(title)
                    .test_support()
            })
            .collect();
        Some(div().id("tabs").flex().flex_none().h(px(34.)).overflow_x_scroll().bg(p.layout_tabs_background).children(tabs))
    }

    fn render_item(
        &self,
        id: String,
        icon: AnyElement,
        title: SharedString,
        children: Vec<Child>,
        starred: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let is_favorites = id == FAVORITES;
        // An item without lines under it is a page.
        let page = children.is_empty().then(|| id.clone());
        // A page has two places when it is a favorite. The one in its own group is the active one.
        let active = page.as_ref() == Some(&self.page) || is_favorites == (self.page == favorites::PAGE) && children.iter().any(|c| c.id == self.page);
        let open = self.expanded.get(&id).copied().unwrap_or_default();
        let (primary, bright) = (p.primary, p.sidebar_active_color);
        let has_children = !children.is_empty();
        let target = page.clone();
        let head = div()
            .id(SharedString::from(id.clone()))
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(px(10.))
            .pr(px(8.))
            .py(px(6.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .when(active, |el| el.bg(primary).text_color(bright))
            .hover(move |s| s.bg(primary).text_color(bright))
            .on_click(cx.listener(move |this, _, window, cx| match &target {
                Some(page) => this.navigate(page.clone(), window, cx),
                None => this.toggle_group(&id, cx),
            }))
            .child(icon)
            .child(div().flex_1().truncate().child(title))
            .when(has_children, |el| el.child(ui::material(if open { "keyboard_arrow_up" } else { "keyboard_arrow_down" }, ui::ICON_SMALL)))
            .test_support();
        let list = (open && has_children).then(|| {
            let lines: Vec<_> = children.into_iter().map(|child| self.render_child(child, is_favorites, starred, cx)).collect();
            div().border_l_4().border_color(if active { primary } else { transparent_black() }).children(lines)
        });
        div().text_color(p.text_color_secondary).child(head).children(list).into_any_element()
    }

    fn render_child(&self, child: Child, in_favorites: bool, starred: &[String], cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let bright = p.sidebar_submenu_active_color;
        let Child { id, title, is_group, deep } = child;
        let (target, own) = (id.clone(), id.clone());
        let is_favorite = starred.contains(&id);
        let place = if in_favorites { format!("favorite:{id}") } else { id.clone() };
        div()
            .id(SharedString::from(place.clone()))
            .group(SharedString::from(place.clone()))
            .flex()
            .items_center()
            .pl(px(if deep { 37. } else { 25. }))
            .pr(px(8.))
            .py(px(4.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(title.clone())
            .when(id == self.page, |el| el.text_color(bright))
            .hover(move |s| s.text_color(bright))
            .on_click(cx.listener(move |this, _, window, cx| {
                if is_group { this.toggle_group(&target, cx) } else { this.navigate(target.clone(), window, cx) }
            }))
            .child(div().flex_1().min_w_0().child(title.clone()))
            .when(!is_group && id != favorites::PAGE, |el| {
                let tip = if is_favorite { "Remove from Favorites" } else { "Add to Favorites" };
                el.child(
                    ui::icon_button("star", if is_favorite { "star" } else { "star_border" }, tip, ui::ICON_SMALLEST, cx)
                        .invisible()
                        .group_hover(SharedString::from(place), |s| s.visible())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_favorite(&own, cx);
                        }))
                        .test_support(),
                )
            })
            .test_support()
            .into_any_element()
    }

    fn render_status(&self, error: Option<&SharedString>, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.))
            .child(match error {
                Some(_) => div().text_color(p.color_error).child(ui::material("cloud_off", 70.)).into_any_element(),
                None => Spinner::new().into_any_element(),
            })
            .child(div().text_size(px(16.)).text_color(p.text_color_accent).child(SharedString::from(self.entry.context.clone())))
            .child(div().flex().flex_col().items_center().text_color(p.text_color_secondary).children(self.log.iter().cloned()))
            .children(error.map(|e| div().max_w(px(700.)).text_color(p.color_error).child(e.clone())))
            .when(error.is_some(), |el| {
                el.child(Button::new("reconnect").primary().label("Reconnect").on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))))
            })
    }
}

/// The name the user gave to the cluster, or its context.
pub fn display_name(own: &str, entry: &Entry) -> String {
    if own.is_empty() { entry.context.clone() } else { own.to_owned() }
}

struct StopOnDrop(tokio::task::AbortHandle);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Render for ClusterPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = pal(cx).main_background;
        let content = match &self.status {
            Status::Connecting => self.render_status(None, cx).into_any_element(),
            Status::Failed(error) => self.render_status(Some(error), cx).into_any_element(),
            Status::Ready(cluster) => {
                let cluster = cluster.clone();
                let blue = pal(cx).blue;
                let drawer = self.drawer.as_ref().map(|Panel { view: drawer, .. }| {
                    div().absolute().top_0().right_0().h_full().max_w(relative(0.95)).w(px(self.drawer_width)).child(drawer.clone()).child(
                        div()
                            .id("drawer-edge")
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(px(4.))
                            .cursor_col_resize()
                            .hover(move |s| s.bg(blue))
                            .on_drag(ResizeDrawer, |_, _, _, cx| cx.new(|_| Empty)),
                    )
                });
                div()
                    .size_full()
                    .relative()
                    .flex()
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeDrawer>, _, cx| {
                        this.drawer_width = ui::unzoomed(event.bounds.right() - event.event.position.x).max(300.);
                        cx.notify();
                    }))
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeSidebar>, _, cx| {
                        this.sidebar_width = ui::unzoomed(event.event.position.x - event.bounds.left()).clamp(120., 600.);
                        cx.notify();
                    }))
                    .on_drop(cx.listener(|this, _: &ResizeSidebar, _, cx| {
                        let width = this.sidebar_width;
                        store(cx).update(cx, |store, cx| store.change_view(&this.entry.id, cx, |view| view.sidebar_width = width));
                    }))
                    .child(self.render_sidebar(&cluster, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .when(!self.dock.as_ref().is_some_and(|d| d.read(cx).is_full()), |el| {
                                el.children(self.render_tabs(&cluster, cx)).child(match (&self.list, &self.overview) {
                                    _ if self.page == favorites::PAGE => self.render_favorites(&cluster, cx).into_any_element(),
                                    (Some(list), _) => div().flex_1().min_h_0().p(px(16.)).child(list.clone()).into_any_element(),
                                    (None, Some(Overview::Cluster(page))) => div().flex_1().min_h_0().child(page.clone()).into_any_element(),
                                    (None, Some(Overview::Workloads(page))) => div().flex_1().min_h_0().child(page.clone()).into_any_element(),
                                    (None, None) => div().flex_1().p(px(16.)).children(self.log.last().cloned()).into_any_element(),
                                })
                            })
                            .children(self.dock.clone()),
                    )
                    .children(drawer)
                    .children(self.menu.as_ref().map(|(menu, at, _)| {
                        deferred(anchored().position(*at).snap_to_window_with_margin(px(8.)).child(menu.clone())).with_priority(1)
                    }))
                    .into_any_element()
            }
        };
        div().size_full().bg(main).child(content)
    }
}

/// The namespaces all lists of a cluster show. An empty selection shows all.
pub struct NamespaceFilter {
    all: Vec<String>,
    selected: Vec<String>,
    menu: Entity<NamespaceMenu>,
}

pub struct NamespacesChanged;

impl EventEmitter<NamespacesChanged> for NamespaceFilter {}

impl NamespaceFilter {
    fn new(selected: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.entity();
        let menu = cx.new(|cx| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search namespaces...").clean_on_escape());
            let _subscriptions = vec![cx.observe(&search, |_, _, cx| cx.notify()), cx.observe(&filter, |_, _, cx| cx.notify())];
            NamespaceMenu { filter: filter.downgrade(), search, _subscriptions }
        });
        Self { all: Vec::new(), selected, menu }
    }

    fn select(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        self.selected = names;
        cx.emit(NamespacesChanged);
        cx.notify();
    }

    fn toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        let mut names = self.selected.clone();
        names.retain(|n| n != name);
        if names.len() == self.selected.len() {
            names.push(name.to_owned());
            names.sort();
        }
        self.select(names, cx);
    }
}

impl Render for NamespaceFilter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = if self.selected.is_empty() { "All namespaces".into() } else { format!("Namespaces: {}", self.selected.join(", ")) };
        let menu = self.menu.clone();
        div()
            .max_w(px(300.))
            .child(Popover::new("namespace-filter").trigger(Button::new("namespaces").outline().label(label).dropdown_caret(true)).content(move |_, _, _| menu.clone()))
    }
}

/// The open list of the filter. It is a view of its own, because the popover draws it while the filter is drawn.
struct NamespaceMenu {
    filter: WeakEntity<NamespaceFilter>,
    search: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Render for NamespaceMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(filter) = self.filter.upgrade() else { return div() };
        let p = pal(cx);
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let (names, selected) = {
            let filter = filter.read(cx);
            // A selected namespace can be deleted. It stays in the list, so the user can clear it.
            let mut names: Vec<_> = filter.selected.iter().filter(|n| !filter.all.contains(n)).chain(&filter.all).cloned().collect();
            names.retain(|n| n.contains(&needle));
            (names, filter.selected.clone())
        };
        let hover = p.table_bgc_selected;
        let line = |id: SharedString, title: String, icon: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .cursor_pointer()
                .role(Role::Button)
                .aria_label(SharedString::from(title.clone()))
                .hover(move |s| s.bg(hover))
                .child(ui::material(icon, ui::ICON_SMALLEST))
                .child(div().flex_1().truncate().child(title))
        };
        let all = filter.clone();
        div()
            .w(px(280.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(Input::new(&self.search).cleanable(true))
            .child(
                line("all".into(), "All Namespaces".into(), if selected.is_empty() { "check" } else { "layers" })
                    .on_click(move |_, _, cx| all.update(cx, |filter, cx| filter.select(Vec::new(), cx)))
                    .test_support(),
            )
            .child(div().id("names").max_h(px(320.)).overflow_y_scroll().children(names.into_iter().map(|name| {
                let (filter, own) = (filter.clone(), name.clone());
                let icon = if selected.contains(&name) { "check_box" } else { "check_box_outline_blank" };
                line(format!("namespace:{name}").into(), name, icon).on_click(move |_, _, cx| filter.update(cx, |filter, cx| filter.toggle(&own, cx))).test_support()
            })))
    }
}
