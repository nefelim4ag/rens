//! The connection of a cluster: the first one, the checks and the return after a loss.

use super::*;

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

/// What Rens knows about the connection.
pub(super) struct Health {
    trouble: Option<Trouble>,
    /// The last time that the connection was checked.
    checked: Instant,
    checking: bool,
    /// The last check started because a forward ended.
    asked: bool,
}

impl Default for Health {
    fn default() -> Self {
        Self { trouble: None, checked: Instant::now(), checking: false, asked: false }
    }
}

/// What to do about a forward that ended.
#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// The connection can be lost.
    Check,
    /// The connection works, so the forward ended for another reason.
    Report,
}

impl Health {
    /// Seconds until the next check.
    fn left(&self, is_seen: bool) -> u64 {
        let wait = self.trouble.as_ref().map_or(CHECK, |t| DELAYS[t.tries.min(DELAYS.len() - 1)]);
        let wait = if is_seen { wait } else { wait.max(HIDDEN) };
        wait.saturating_sub(self.checked.elapsed().as_secs())
    }

    /// The connection is broken, and a new one is on its way.
    fn lose(&mut self, error: String) {
        let since = self.trouble.as_ref().map_or_else(now, |t| t.since);
        self.trouble = Some(Trouble { since, error: error.into(), moved: false, tries: 0 });
    }

    /// Notes the result of a check or of a try to connect. `true` when the user must see it.
    fn end(&mut self, result: rens_core::Result<()>) -> bool {
        (self.checking, self.checked) = (false, Instant::now());
        let old = self.trouble.take();
        let changed = old.is_some() || result.is_err();
        self.trouble = result.err().map(|error| Trouble {
            since: old.as_ref().map_or_else(now, |t| t.since),
            moved: matches!(error, rens_core::Error::Moved(_)),
            error: error.to_string().into(),
            tries: old.map_or(0, |t| t.tries + 1),
        });
        changed
    }

    /// A forward often ends before Rens knows that the connection is lost. Then it starts again later.
    /// Only a check that starts after the end can tell.
    fn next_step(&mut self, has_ended: impl FnOnce() -> bool) -> Step {
        if self.trouble.is_some() || self.checking {
            self.asked &= self.trouble.is_none();
            return Step::Wait;
        }
        self.asked = !self.asked && has_ended();
        if self.asked { Step::Check } else { Step::Report }
    }
}

/// The settings that say what Rens asks the cluster for.
fn place(settings: &ClusterSettings) -> (Vec<String>, bool) {
    (settings.accessible_namespaces.clone(), settings.preferences.skip_namespace_authorization_check)
}

impl ClusterPane {
    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        self._refresh = Task::ready(());
        self._link = Task::ready(());
        self.health = Health::default();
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
        store(cx).update(cx, |store, cx| store.retry_env(cx));
        let store = store(cx).read(cx);
        // The address in the kubeconfig can be another one now.
        if let Some(entry) = store.entries.iter().find(|e| e.id == self.entry.id) {
            self.entry = entry.clone();
        }
        let (settings, env, entry) = (store.settings(&self.entry.id), store.env(), self.entry.clone());
        self.checked = place(&settings);
        let (progress, mut texts) = mpsc::unbounded::<String>();
        self._connect = cx.spawn_in(window, async move |this, cx| {
            let work = async move {
                let env = env.await.map_err(|e| e.to_string())?;
                let connected = ask(async move {
                    connect(&entry.path, &entry.context, &settings, &env, |text| {
                        // The screen can be closed before the connection is ready.
                        _ = progress.unbounded_send(text.to_owned());
                    })
                    .await
                });
                connected.await.map_err(|e| e.to_string())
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
                        this.follow_names(&cluster, cx);
                        let cluster = Arc::new(cluster);
                        this.open_dock(Link { cluster: cluster.clone(), entry: this.entry.clone() }, window, cx);
                        this.status = Status::Ready(cluster);
                        this.refresh(false, window, cx);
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
    pub(super) fn follow_names(&mut self, cluster: &Cluster, cx: &mut Context<Self>) {
        self.namespaces.update(cx, |filter, cx| {
            filter.all.clone_from(&cluster.namespaces);
            cx.notify();
        });
        self._names = Task::ready(());
        let Some(kind) = cluster.kind("", "Namespace").filter(|_| !cluster.namespaces_are_fixed).cloned() else { return };
        let mut updates = cluster.list(kind, Query::default());
        self._names = cx.spawn(async move |this, cx| {
            let mut rows = Items::default();
            loop {
                // After a failure the names stay as they were.
                if rows.apply(updates.next().await).is_err() {
                    continue;
                }
                let mut names: Vec<_> = rows.iter().map(|row| row.name.to_string()).collect();
                names.sort_unstable();
                let shown = this.update(cx, |this, cx| {
                    if let Status::Ready(cluster) = &this.status {
                        names.retain(|name| cluster.shows(name));
                    }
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

    pub(super) fn open_dock(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Ends all programs of the cluster, because the app quits.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(dock) = &self.dock {
            dock.update(cx, |dock, _| dock.stop());
        }
    }

    pub fn check_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = self.dock.clone() {
            match self.health.next_step(|| dock.update(cx, |dock, _| dock.has_ended_forwards())) {
                Step::Wait => {}
                Step::Check => self.try_link(false, window, cx),
                Step::Report => dock.update(cx, |dock, cx| dock.check_forwards(window, cx)),
            }
        }
    }

    pub fn trouble(&self) -> Option<&Trouble> {
        self.health.trouble.as_ref()
    }

    /// Seconds until the next try to connect. `None` while a try runs.
    pub fn next_try(&self) -> Option<u64> {
        (!self.health.checking).then(|| self.health.left(self.is_seen()))
    }

    fn is_seen(&self) -> bool {
        self.seen.elapsed() < Duration::from_secs(3)
    }

    /// Runs each second. After a sleep of the computer the old connection is dead, but the system does not say so.
    pub fn check_link(&mut self, awake: bool, window: &mut Window, cx: &mut Context<Self>) {
        match &self.status {
            Status::Ready(_) if awake || self.health.left(self.is_seen()) == 0 => self.try_link(awake, window, cx),
            // Perhaps there was no network before.
            Status::Failed(_) if awake => self.connect(window, cx),
            _ => {}
        }
    }

    /// Checks the connection, and makes a new one when it is broken or when `renew` asks for it.
    pub fn try_link(&mut self, renew: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        if self.health.checking && !renew {
            return;
        }
        let link = cluster.connection.clone();
        let is_broken = renew || self.health.trouble.is_some();
        self.health.checking = true;
        self._link = cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(());
            if !is_broken {
                let link = link.clone();
                result = ask(async move { link.check().await }).await;
            }
            if is_broken || result.is_err() {
                link.close();
                let error = match &result {
                    Err(error) => Some(error.to_string()),
                    Ok(()) => renew.then(|| "The computer was asleep.".to_owned()),
                };
                if let Some(error) = error {
                    // The user sees this while Rens connects again.
                    _ = this.update(cx, |this, cx| {
                        this.health.lose(error);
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
                if this.health.end(result) {
                    cx.notify();
                }
            });
        });
    }

    /// The user changed where Rens looks for objects. The connection and all tabs stay.
    pub(super) fn check_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = place(&store(cx).read(cx).settings(&self.entry.id));
        if self.is_ready() && now != self.checked {
            self.checked = now;
            self.refresh(true, window, cx);
        }
    }

    /// Finds new kinds and new permissions while the cluster stays connected. With `at_once` the first time is now, and then the page opens again.
    pub(super) fn refresh(&mut self, at_once: bool, window: &mut Window, cx: &mut Context<Self>) {
        self._refresh = cx.spawn_in(window, async move |this, cx| {
            let mut at_once = at_once;
            while at_once || Self::pause(&this, REFRESH, cx).await {
                let reopens = std::mem::take(&mut at_once);
                let asked = this.update(cx, |this, cx| match &this.status {
                    Status::Ready(cluster) => Some((cluster.clone(), store(cx).read(cx).settings(&this.entry.id))),
                    _ => None,
                });
                let Ok(Some((cluster, settings))) = asked else { return };
                let cluster = match ask(async move { cluster.refresh(&settings).await }).await {
                    Ok(cluster) => Arc::new(cluster),
                    // The next try can be better. Until then the old list stays.
                    Err(error) => {
                        if reopens {
                            // The user waits for the new settings.
                            _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(format!("Rens could not check your permissions with the new settings: {error}")), cx));
                        }
                        continue;
                    }
                };
                _ = this.update_in(cx, |this, window, cx| {
                    if let Some(dock) = &this.dock {
                        dock.update(cx, |dock, cx| {
                            dock.link.iter_mut().for_each(|link| link.cluster = cluster.clone());
                            // An open panel asks again what the user may do.
                            cx.notify();
                        });
                    }
                    this.follow_names(&cluster, cx);
                    this.status = Status::Ready(cluster);
                    this.customs.clear();
                    if reopens {
                        this.reopen(window, cx);
                    }
                    cx.notify();
                });
            }
        });
    }

    /// Waits before the next question. A cluster that is not on the screen asks nothing. `false` means that the pane is closed.
    pub(super) async fn pause(this: &WeakEntity<Self>, seconds: u64, cx: &mut AsyncApp) -> bool {
        cx.background_executor().timer(Duration::from_secs(seconds)).await;
        loop {
            match this.update(cx, |this, _| this.seen.elapsed() < Duration::from_secs(3)) {
                Ok(true) => return true,
                Ok(false) => cx.background_executor().timer(Duration::from_secs(1)).await,
                Err(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rens_core::Error;

    use super::{Health, Step};

    #[test]
    fn tries_become_rare_and_the_start_of_the_loss_stays() {
        let mut health = Health::default();
        assert_eq!((health.left(true), health.left(false)), (10, 60));
        assert!(!health.end(Ok(())));
        health.lose("lost".into());
        health.trouble.as_mut().unwrap().since = 5;
        let waits: Vec<_> = (0..6)
            .map(|_| {
                assert!(health.end(Err(Error::Command("no".into()))));
                health.left(true)
            })
            .collect();
        assert_eq!(waits, [5, 10, 20, 30, 30, 30]);
        assert!(health.end(Err(Error::Moved("other".into()))));
        assert!(health.trouble.as_ref().is_some_and(|t| t.moved && t.since == 5));
        assert!(health.end(Ok(())) && health.trouble.is_none());
    }

    #[test]
    fn an_ended_forward_asks_for_one_check() {
        let mut health = Health::default();
        assert_eq!(health.next_step(|| false), Step::Report);
        assert_eq!(health.next_step(|| true), Step::Check);
        health.checking = true;
        assert_eq!(health.next_step(|| true), Step::Wait);
        // The connection works.
        health.end(Ok(()));
        assert_eq!(health.next_step(|| true), Step::Report);
        // The connection is lost: the next end needs a new check.
        assert_eq!(health.next_step(|| true), Step::Check);
        health.end(Err(Error::Command("no".into())));
        assert_eq!(health.next_step(|| true), Step::Wait);
        health.end(Ok(()));
        assert_eq!(health.next_step(|| true), Step::Check);
    }
}
