//! What all windows share: the saved state, the clusters of the kubeconfig files and the environment of the shell.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _};
use futures::future::Shared;
use gpui_kit::*;
use rens_core::cluster::RUNTIME;
use rens_core::format::set_zone;
use rens_core::http::{self, Net};
use rens_core::kubeconfig::{self, Entry};
use rens_core::programs::{self, Loaded};
use rens_core::shell_env::{self, Env};
use rens_core::state::{self, ClusterSettings, ClusterView, State};
use rens_core::theme::{self, Themes};
use rens_core::{Error, Result, files, update};

/// Ready when the login shell has finished. Every connection waits for it.
pub type ShellEnv = Shared<Task<std::result::Result<Arc<Env>, Arc<str>>>>;

pub struct Store {
    pub state: State,
    path: PathBuf,
    /// The contexts of all kubeconfig files, in the order of the files.
    pub entries: Vec<Entry>,
    /// What went wrong at start or in a kubeconfig file. The catalog shows it.
    pub notes: Vec<String>,
    env: ShellEnv,
    themes: Rc<Themes>,
    save: Option<Task<()>>,
    pub update: Update,
    _sync: Task<()>,
}

/// What is known about a newer version of Rens.
#[derive(Clone, PartialEq)]
pub enum Update {
    Unknown,
    Checking,
    None,
    Newer(String),
    Failed(String),
}

/// What the user must know now, and if it is a problem.
pub struct Notice(pub String, pub bool);

impl EventEmitter<Notice> for Store {}

struct Handle(Entity<Store>);

impl Global for Handle {}

pub fn store(cx: &App) -> Entity<Store> {
    cx.global::<Handle>().0.clone()
}

/// Render the real views without starting a login shell or scanning the user's kubeconfigs.
#[cfg(test)]
pub fn init_test_profile(folder: &Path, cx: &mut App) {
    let path = folder.join("state.json");
    let (mut state, _) = State::load(&path, &folder.join("empty")).unwrap();
    state.preferences.sync_kubeconfig_entries.clear();
    let handle = cx.new(|_| Store {
        state,
        themes: Rc::new(Themes::read(&themes_beside(&path))),
        path,
        entries: Vec::new(),
        notes: Vec::new(),
        env: Task::ready(Ok(Arc::new(Env::new()))).shared(),
        save: None,
        update: Update::Unknown,
        _sync: Task::ready(()),
    });
    cx.set_global(Handle(handle));
}

/// Reads the saved state. An error means that the file is damaged, and the app must not write over it.
pub fn init(cx: &mut App) -> Result<()> {
    let path = std::env::var_os("RENS_STATE").map_or_else(|| state::app_folder("Rens").join("state.json"), PathBuf::from);
    let (state, notes) = State::load(&path, &state::app_folder("Freelens"))?;
    set_zone(&state.preferences.locale_timezone);
    let store = cx.new(|cx| Store::new(state, path, notes, cx));
    let asked = store.downgrade();
    cx.spawn(async move |cx| {
        // The start of the app has more important work.
        cx.background_executor().timer(Duration::from_secs(10)).await;
        loop {
            let checked = asked.update(cx, |store, cx| {
                if store.state.preferences.check_for_updates {
                    store.check_update(cx);
                }
            });
            if checked.is_err() {
                return;
            }
            cx.background_executor().timer(Duration::from_hours(6)).await;
        }
    })
    .detach();
    cx.on_app_quit({
        let store = store.clone();
        move |cx| {
            store.update(cx, |store, _| {
                if store.save.take().is_some() {
                    report(store.state.save(&store.path));
                }
            });
            async {}
        }
    })
    .detach();
    cx.set_global(Handle(store));
    Ok(())
}

/// Loads the programs that are missing. `version` is the one of the cluster, `own` its kubectl from the settings.
pub fn programs(version: Option<String>, own: String, cx: &App) -> Task<std::result::Result<Loaded, String>> {
    let entity = store(cx);
    let store = entity.read(cx);
    let (net, env, preferences) = (store.net(cx), store.env(), store.state.preferences.clone());
    let folder = store.path.parent().map(Path::to_path_buf).unwrap_or_default();
    cx.spawn(async move |cx| {
        let (net, env) = (net.await?, env.await.map_err(|e| e.to_string())?);
        let (say, mut said) = futures::channel::mpsc::unbounded();
        let work = RUNTIME.spawn(async move { programs::load(version.as_deref(), &own, &preferences, &env, &net, &folder, &say).await });
        while let Some((text, is_problem)) = said.next().await {
            entity.update(cx, |_, cx| cx.emit(Notice(text, is_problem)));
        }
        work.await.map_err(|e| e.to_string())
    })
}

fn report(result: Result<()>) {
    if let Err(error) = result {
        eprintln!("rens: {error}");
    }
}

impl Store {
    fn new(state: State, path: PathBuf, notes: Vec<String>, cx: &mut Context<Self>) -> Self {
        let shell = Some(state.preferences.shell.clone()).filter(|s| !s.is_empty());
        let env = cx
            .background_spawn(async move {
                let load = RUNTIME.spawn(async move { shell_env::load(shell.as_deref()).await });
                match load.await {
                    Ok(env) => env.map(Arc::new).map_err(|e| e.to_string().into()),
                    Err(e) => Err(e.to_string().into()),
                }
            })
            .shared();
        // shortcut: the files are checked every 3 s, use FSEvents if this shows up in a power report.
        let _sync = cx.spawn(async move |this, cx| {
            let (mut last, mut last_themes) = (Vec::new(), Vec::new());
            loop {
                let Ok((sources, old, themes)) = this.read_with(cx, |this, _| (this.sources(), this.entries.clone(), this.theme_folder())) else { return };
                let (stamps, found, theme_stamps) = cx
                    .background_spawn(async move {
                        let stamps: Vec<_> = sources.iter().flat_map(|s| kubeconfig::stamp(s)).collect();
                        let found = (stamps != last || last.is_empty()).then(|| scan(&sources, &old));
                        (stamps, found, kubeconfig::stamp(&themes))
                    })
                    .await;
                last = stamps;
                // The start of the app read them already.
                if theme_stamps != last_themes && !std::mem::replace(&mut last_themes, theme_stamps).is_empty() {
                    let read = this.update(cx, |this, cx| {
                        this.read_themes();
                        cx.notify();
                    });
                    if read.is_err() {
                        return;
                    }
                }
                if let Some((entries, problems)) = found {
                    let updated = this.update(cx, |this, cx| {
                        if this.entries != entries || this.notes != problems {
                            this.entries = entries;
                            this.notes = problems;
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(Duration::from_secs(3)).await;
            }
        });
        for note in &notes {
            eprintln!("rens: import: {note}");
        }
        let themes = Rc::new(Themes::read(&themes_beside(&path)));
        Self { state, path, entries: Vec::new(), notes, env, themes, save: None, update: Update::Unknown, _sync }
    }

    pub fn theme_folder(&self) -> PathBuf {
        themes_beside(&self.path)
    }

    /// Keep pasted kubeconfigs next to the selected state file, including when RENS_STATE points to an existing profile.
    pub fn kubeconfig_folder(&self) -> PathBuf {
        self.path.with_file_name("kubeconfigs")
    }

    pub fn themes(&self) -> Rc<Themes> {
        self.themes.clone()
    }

    pub fn read_themes(&mut self) {
        self.themes = Rc::new(Themes::read(&self.theme_folder()));
    }

    /// Keeps a theme of the user. A file with another name can have the old one.
    pub fn write_theme(&mut self, name: &str, text: &str, cx: &mut Context<Self>) -> Result<()> {
        let old = self.themes.all.iter().find(|(t, _)| t.name == name).and_then(|(_, file)| file.clone());
        files::write_private(&old.unwrap_or_else(|| theme::file_of(&self.theme_folder(), name)), text.as_bytes())?;
        self.read_themes();
        cx.notify();
        Ok(())
    }

    /// The way to the internet that the settings describe now.
    pub fn net(&self, cx: &App) -> Task<std::result::Result<Net, String>> {
        let (env, proxy, any_certificate) = (self.env(), self.state.preferences.https_proxy.clone(), self.state.preferences.allow_untrusted_cas);
        cx.background_spawn(async move {
            let mut env = Env::clone(&*env.await.map_err(|e| e.to_string())?);
            http::set_proxy(&mut env, &proxy, None);
            Ok(Net { env: Arc::new(env), any_certificate })
        })
    }

    /// Asks for a newer version. One that is known already stays, because it does not go away.
    pub fn check_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update, Update::Checking | Update::Newer(_)) {
            return;
        }
        self.update = Update::Checking;
        cx.notify();
        let net = self.net(cx);
        cx.spawn(async move |this, cx| {
            let found = match net.await {
                Ok(net) => rens_core::actions::run(async move { update::newer(env!("CARGO_PKG_VERSION"), &net).await }).await.map_err(|e| e.to_string()),
                Err(error) => Err(error),
            };
            // Without the store the app has ended.
            _ = this.update(cx, |this, cx| {
                this.update = match found {
                    Ok(Some(version)) => Update::Newer(version),
                    Ok(None) => Update::None,
                    Err(error) => Update::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// The synced files and folders, then the files that were added by hand.
    fn sources(&self) -> Vec<PathBuf> {
        let synced = self.state.preferences.sync_kubeconfig_entries.iter().map(|e| files::expand(&e.file_path));
        let folders = [self.kubeconfig_folder(), state::app_folder("Freelens").join("kubeconfigs")];
        let own = self.state.clusters.iter().map(|c| c.kube_config_path.clone()).filter(|p| folders.iter().any(|folder| p.starts_with(folder)));
        let mut seen = HashSet::new();
        synced.chain(own).filter(|p| seen.insert(p.clone())).collect()
    }

    pub fn env(&self) -> ShellEnv {
        self.env.clone()
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn settings(&self, id: &str) -> ClusterSettings {
        self.state.settings(id).cloned().unwrap_or_default()
    }

    pub fn view(&self, id: &str) -> ClusterView {
        self.state.views.get(id).cloned().unwrap_or_default()
    }

    /// Changes the state and writes it soon. Several changes in a short time make one write.
    pub fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut State)) {
        change(&mut self.state);
        cx.notify();
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let Ok((state, path)) = this.read_with(cx, |this, _| (this.state.clone(), this.path.clone())) else { return };
            report(cx.background_spawn(async move { state.save(&path) }).await);
            _ = this.update(cx, |this, _| this.save = None);
        }));
    }

    pub fn change_view(&mut self, id: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut ClusterView)) {
        self.change(cx, |state| change(state.views.entry(id.to_owned()).or_default()));
    }
}

fn themes_beside(state: &Path) -> PathBuf {
    state.with_file_name("themes")
}

/// A file that cannot be read now, for example because another program writes it, keeps its `old` entries.
fn scan(sources: &[PathBuf], old: &[Entry]) -> (Vec<Entry>, Vec<String>) {
    let (mut entries, mut problems, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for source in sources {
        match kubeconfig::scan(source) {
            Ok(found) => entries.extend(found.into_iter().filter(|e| seen.insert(e.id.clone()))),
            Err(error) => {
                if source.is_file() {
                    entries.extend(old.iter().filter(|e| e.path == *source && seen.insert(e.id.clone())).cloned());
                }
                problems.push(match error {
                    Error::Invalid(text) => text,
                    other => format!("{}: {other}", source.display()),
                });
            }
        }
    }
    (entries, problems)
}
