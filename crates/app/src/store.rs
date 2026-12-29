//! What all windows share: the saved state, the clusters of the kubeconfig files and the environment of the shell.

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{FutureExt as _, StreamExt as _};
use futures::future::{Either, Shared, select};
use gpui_kit::*;
use rens_core::cluster::RUNTIME;
use rens_core::format::set_zone;
use rens_core::http::{self, Net};
use rens_core::kubeconfig::{self, Entry};
use rens_core::programs::{self, Loaded};
use rens_core::shell_env::{self, Env};
use rens_core::state::{self, ClusterSettings, ClusterView, State, Token, WindowPlace};
use rens_core::theme::{self, Themes};
use rens_core::{Error, Result, files, update};
use tracing::warn;

/// Ready when the login shell has finished. Every connection waits for it.
pub type ShellEnv = Shared<Task<std::result::Result<Arc<Env>, Arc<str>>>>;

pub struct Store {
    pub state: State,
    path: PathBuf,
    /// The contexts of all kubeconfig files, in the order of the files.
    found: Vec<Entry>,
    /// The same without the clusters that the user deleted from the catalog.
    pub entries: Vec<Entry>,
    /// What went wrong at start or in a kubeconfig file. The catalog shows it.
    pub notes: Vec<String>,
    /// Why the login shell gave no environment. The catalog shows it too, and a scan of the files does not remove it.
    pub shell_note: Option<String>,
    env: ShellEnv,
    themes: Rc<Themes>,
    /// There are changes that the file does not have.
    save: Option<Task<()>>,
    /// Why a token did not come from the keychain. The catalog shows it.
    pub token_note: Option<String>,
    /// The names of the tokens that the keychain of the system can have.
    kept_tokens: HashSet<String>,
    /// The keychain did not take a token in this run of the app, so Rens does not ask it again.
    no_keychain: bool,
    /// Keeps a second copy of the app away from the file.
    _lock: Option<File>,
    pub update: Update,
    /// The clusters of all files are known, also those of `KUBECONFIG`.
    pub is_read: bool,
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
    let mut state = State::load(&path).unwrap();
    state.first_start = false;
    state.preferences.sync_kubeconfig_entries.clear();
    let handle = cx.new(|_| Store {
        state,
        themes: Rc::new(Themes::read(&themes_beside(&path))),
        path,
        found: Vec::new(),
        entries: Vec::new(),
        notes: Vec::new(),
        shell_note: None,
        env: Task::ready(Ok(Arc::new(Env::new()))).shared(),
        save: None,
        token_note: None,
        kept_tokens: HashSet::new(),
        no_keychain: false,
        _lock: None,
        update: Update::Unknown,
        is_read: true,
        _sync: Task::ready(()),
    });
    cx.set_global(Handle(handle));
}

/// A window with one view and an empty profile in the folder.
#[cfg(test)]
pub fn test_window<V: Render>(profile: &Path, cx: &mut TestAppContext, build: impl FnOnce(&mut Window, &mut Context<V>) -> V) -> (Entity<V>, WindowHandle<gpui_kit::base::Root>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        init_test_profile(profile, cx);
        crate::theme::load(&store(cx).read(cx).state.preferences.clone(), "", cx).unwrap();
    });
    let mut made = None;
    let window = cx.open_window(size(px(1440.), px(900.)), |window, cx| {
        let view = cx.new(|cx| build(window, cx));
        made = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    (made.unwrap(), window)
}

/// The state of the user. On Linux the folder of Rens was `Rens` until 0.1.6, and it moves to the new one here.
fn own_state() -> PathBuf {
    let new = state::own_folder();
    if cfg!(target_os = "linux") {
        let old = state::app_folder("Rens");
        if let Err(error) = state::move_folder(&old, &new) {
            // The settings of the user are more important than the name of the folder.
            warn!(from = %old.display(), to = %new.display(), %error, "cannot move the folder");
            return old.join("state.json");
        }
    }
    new.join("state.json")
}

/// Reads the saved state. An error means that the file is damaged or that another copy uses it, and the app must not write over it.
pub fn init(cx: &mut App) -> Result<()> {
    let path = std::env::var_os("RENS_STATE").map_or_else(own_state, PathBuf::from);
    let lock = files::lock(&path.with_extension("lock"))?;
    let mut state = State::load(&path)?;
    if cfg!(target_os = "linux") && path.starts_with(state::own_folder()) {
        state = state.moved(&state::app_folder("Rens"), &state::own_folder())?;
    }
    #[cfg(target_os = "linux")]
    rens_core::cli::clean();
    set_zone(&state.preferences.locale_timezone);
    let store = cx.new(|cx| Store::new(state, path, lock, cx));
    store.update(cx, |store, cx| store.read_tokens(cx));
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
        move |cx| store.update(cx, Store::save_at_end)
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

/// The environment of the login shell, or the one of Rens with a note in the store. `own` is the shell from the settings.
fn load_env(own: &str, cx: &mut Context<Store>) -> ShellEnv {
    let shell = Some(own.to_owned()).filter(|s| !s.is_empty());
    let (say, said) = futures::channel::oneshot::channel();
    let work = cx.background_spawn(async move {
        let load = RUNTIME.spawn(async move { shell_env::load_or_own(shell.as_deref()).await });
        match load.await {
            Ok((env, error)) => {
                if let Some(error) = error {
                    let note = format!("The login shell gave no environment, so Rens uses its own and may not find programs such as aws. {error}");
                    warn!("{note}");
                    // Without the store the app has ended.
                    _ = say.send(note);
                }
                Ok(Arc::new(env))
            }
            Err(e) => Err(e.to_string().into()),
        }
    });
    cx.spawn(async move |this, cx| {
        // A shell that works says nothing.
        let Ok(note) = said.await else { return };
        _ = this.update(cx, |this, cx| {
            this.shell_note = Some(note);
            cx.notify();
        });
    })
    .detach();
    work.shared()
}

impl Store {
    fn new(state: State, path: PathBuf, lock: Option<File>, cx: &mut Context<Self>) -> Self {
        let env = load_env(&state.preferences.shell, cx);
        let themes = Rc::new(Themes::read(&themes_beside(&path)));
        let _sync = Self::follow_files(cx);
        Self { state, path, found: Vec::new(), entries: Vec::new(), notes: Vec::new(), shell_note: None, env, themes, save: None, token_note: None, kept_tokens: HashSet::new(), no_keychain: false, _lock: lock, update: Update::Unknown, is_read: false, _sync }
    }

    /// Reads the kubeconfigs and the themes again when they change.
    fn follow_files(cx: &mut Context<Self>) -> Task<()> {
        // shortcut: the files are checked every 3 s, use FSEvents if this shows up in a power report.
        cx.spawn(async move |this, cx| {
            let (mut last, mut last_themes, mut is_first) = (Vec::new(), Vec::new(), true);
            loop {
                let Ok((sources, old, themes, has_env)) = this.read_with(cx, |this, _| (this.sources(), this.found.clone(), this.theme_folder(), this.env_now().is_some())) else { return };
                let asked = sources.clone();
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
                let is_new = if let Some((entries, problems)) = found {
                    let updated = this.update(cx, |this, cx| {
                        // The user added or deleted a cluster in the meantime, so this answer is too old.
                        if this.sources() != asked {
                            return false;
                        }
                        if this.found != entries || this.notes != problems {
                            this.notes = problems;
                            this.set_found(entries, cx);
                        }
                        true
                    });
                    let Ok(is_new) = updated else { return };
                    is_new
                } else {
                    true
                };
                if !is_new {
                    last.clear();
                } else if has_env {
                    // Often the answer of the shell adds no files, and then nothing else tells that the clusters are complete.
                    _ = this.update(cx, |this, cx| {
                        if !std::mem::replace(&mut this.is_read, true) {
                            cx.notify();
                        }
                    });
                }
                let pause = cx.background_executor().timer(Duration::from_secs(3));
                // The clusters of `KUBECONFIG` come as soon as the login shell answers.
                match this.read_with(cx, |this, _| this.env()) {
                    Ok(env) if std::mem::take(&mut is_first) => _ = select(env, pause).await,
                    _ => pause.await,
                }
            }
        })
    }

    /// Takes the choice of the page `ImportPage`.
    pub fn import(&mut self, kubeconfig: bool, apps: Vec<State>, cx: &mut Context<Self>) {
        let shell = self.state.preferences.shell.clone();
        self.change(cx, |state| state.import(kubeconfig, apps));
        let now = &self.state.preferences;
        set_zone(&now.locale_timezone);
        if now.shell != shell {
            self.env = load_env(&now.shell.clone(), cx);
        }
        // The next check of the files can take 3 s.
        self._sync = Self::follow_files(cx);
    }

    fn set_found(&mut self, found: Vec<Entry>, cx: &mut Context<Self>) {
        self.entries = found.iter().filter(|e| !self.state.is_removed(&e.id)).cloned().collect();
        self.found = found;
        cx.notify();
    }

    /// Puts the clusters of a pasted kubeconfig into the catalog. The next check of the files finds them too, but that can take 3 s.
    pub fn add_clusters(&mut self, entries: Vec<Entry>, cx: &mut Context<Self>) {
        self.change(cx, |state| {
            for entry in &entries {
                state.removed_clusters.retain(|r| r.id != entry.id);
                if state.settings(&entry.id).is_none() {
                    state.clusters.push(settings_of(entry));
                }
            }
        });
        let mut found = std::mem::take(&mut self.found);
        found.extend(entries.into_iter().filter(|e| !found.iter().any(|f| f.id == e.id)).collect::<Vec<_>>());
        self.set_found(found, cx);
    }

    /// Whether Rens made the file of this cluster, and no other cluster of the catalog uses it.
    pub fn owns_file_of(&self, entry: &Entry) -> bool {
        self.state.owns_file_of(entry, &self.entries, &self.kubeconfig_folder())
    }

    /// Deletes a cluster from the catalog. The file goes too when it is a pasted one that nothing else uses.
    pub fn remove_cluster(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        let (all, own) = (self.entries.clone(), self.kubeconfig_folder());
        let mut file = None;
        self.change(cx, |state| file = state.remove_cluster(entry, &all, &own));
        let mut found = std::mem::take(&mut self.found);
        if let Some(file) = file {
            found.retain(|e| e.path != file);
            if let Err(error) = std::fs::remove_file(&file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                cx.emit(Notice(format!("The cluster is not in the catalog now, but its kubeconfig stays. Cannot delete {}: {error}", file.display()), true));
            }
        }
        self.set_found(found, cx);
    }

    pub fn restore_cluster(&mut self, id: &str, cx: &mut Context<Self>) {
        self.change(cx, |state| state.restore_cluster(id));
        self.set_found(self.found.clone(), cx);
    }

    pub fn theme_folder(&self) -> PathBuf {
        themes_beside(&self.path)
    }

    /// Keep pasted kubeconfigs next to the selected state file, including when `RENS_STATE` points to an existing profile.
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
                Ok(net) => rens_core::actions::ask(async move { update::newer(env!("CARGO_PKG_VERSION"), &net).await }).await.map_err(|e| e.to_string()),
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

    fn sources(&self) -> Vec<PathBuf> {
        // The login shell can still be on its way. Then the next check of the files finds it.
        let env = self.env_now().and_then(std::result::Result::ok);
        sources(&self.state, &self.kubeconfig_folder(), env.as_deref())
    }

    /// `None` while the shell runs. Without a reader the answer stays unseen, so this asks for it.
    fn env_now(&self) -> Option<std::result::Result<Arc<Env>, Arc<str>>> {
        self.env.clone().now_or_never()
    }

    pub fn env(&self) -> ShellEnv {
        self.env.clone()
    }

    /// Asks the login shell again if it failed. The reason can be gone now.
    pub fn retry_env(&mut self, cx: &mut Context<Self>) {
        if self.shell_note.take().is_some() || matches!(self.env_now(), Some(Err(_))) {
            self.env = load_env(&self.state.preferences.shell.clone(), cx);
            cx.notify();
        }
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

    /// Changes the state and writes it soon.
    pub fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut State)) {
        change(&mut self.state);
        cx.notify();
        self.save_soon(cx);
    }

    /// The window moves many times in a second, and no view shows its place. So nobody has to draw for this change.
    pub fn keep_window(&mut self, place: WindowPlace, cx: &mut Context<Self>) {
        if self.state.window.as_ref() != Some(&place) {
            self.state.window = Some(place);
            self.save_soon(cx);
        }
    }

    /// Several changes in a short time make one write.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            Self::keep_tokens(&this, cx).await;
            let Ok((state, path)) = this.read_with(cx, |this, _| (this.state.clone(), this.path.clone())) else { return };
            let used: HashSet<_> = state.token_ids().map(str::to_owned).collect();
            let saved = cx.background_spawn(async move { state.save(&path) }).await;
            // Without the store the app has ended.
            _ = this.update(cx, |this, cx| match saved {
                Ok(()) => {
                    this.save = None;
                    this.forget_tokens(&used, cx);
                }
                // `save` stays, so the end of the app tries again.
                Err(error) => cx.emit(Notice(format!("Your settings are not saved: {error}"), true)),
            });
        }));
    }

    /// Gives new tokens to the keychain of the system. A token that it does not take stays in the settings file, so it is not lost.
    async fn keep_tokens(this: &WeakEntity<Self>, cx: &mut AsyncApp) {
        let Ok(new) = this.read_with(cx, |this, _| if this.no_keychain { Vec::new() } else { this.state.new_tokens() }) else { return };
        for (cluster, token) in new {
            let id = token_id(&cluster);
            let write = this.update(cx, |this, cx| {
                this.kept_tokens.insert(id.clone());
                cx.write_credentials(&id, "rens", token.0.as_bytes())
            });
            let Ok(write) = write else { return };
            // The system can ask the user for a password, and the other settings must not wait for that without an end.
            let written = match select(write, cx.background_executor().timer(Duration::from_secs(30))).await {
                Either::Left((written, _)) => written.map_err(|e| e.to_string()),
                Either::Right(_) => Err("it did not answer in 30 s".to_owned()),
            };
            // Without the store the app has ended.
            _ = this.update(cx, |this, cx| match written {
                Ok(()) => {
                    this.state.keep_token(&cluster, &token, &id);
                    this.token_note = None;
                }
                Err(error) => {
                    if !std::mem::replace(&mut this.no_keychain, true) {
                        cx.emit(Notice(format!("The keychain of the system did not take the Prometheus token, so the token is in the settings file of Rens: {error}"), true));
                    }
                }
            });
        }
    }

    /// Writes the changes that still wait. The app ends in 200 ms, and until then nothing else can use the store.
    fn save_at_end(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        // Nobody can see a message now.
        let save = |state: &State, path: &Path| {
            if let Err(error) = state.save(path) {
                warn!(%error, "cannot save the settings");
            }
        };
        let mut writes = Vec::new();
        if self.save.take().is_some() {
            // A new token is in this file only until the keychain has it. If the time is too short, the next start moves the token.
            // shortcut: the token is on the disk for a moment, give each token to the keychain when the user types it if it must never be there.
            save(&self.state, &self.path);
            let new = if self.no_keychain { Vec::new() } else { self.state.new_tokens() };
            writes.extend(new.into_iter().map(|(cluster, token)| {
                let id = token_id(&cluster);
                let write = cx.write_credentials(&id, "rens", token.0.as_bytes());
                (cluster, token, id, write)
            }));
        }
        let (mut state, path) = (self.state.clone(), self.path.clone());
        async move {
            for (cluster, token, id, write) in writes {
                match write.await {
                    Ok(()) => {
                        state.keep_token(&cluster, &token, &id);
                        save(&state, &path);
                    }
                    Err(error) => warn!(%error, "the keychain did not take a Prometheus token, so the token is in the settings file"),
                }
            }
        }
    }

    /// Deletes the tokens that the saved file does not name any more.
    fn forget_tokens(&mut self, used: &HashSet<String>, cx: &mut Context<Self>) {
        let (kept, old) = std::mem::take(&mut self.kept_tokens).into_iter().partition(|id| used.contains(id));
        self.kept_tokens = kept;
        for id in old {
            let deleted = cx.delete_credentials(&id);
            cx.background_spawn(async move {
                if let Err(error) = deleted.await {
                    warn!(id, %error, "perhaps an old Prometheus token is still in the keychain");
                }
            })
            .detach();
        }
    }

    /// Reads the tokens from the keychain of the system. A token that is still in the file moves to the keychain.
    fn read_tokens(&mut self, cx: &mut Context<Self>) {
        self.kept_tokens = self.state.token_ids().map(str::to_owned).collect();
        for id in self.kept_tokens.clone() {
            let read = cx.read_credentials(&id);
            cx.spawn(async move |this, cx| {
                let problem = match read.await {
                    Ok(Some((_, token))) => {
                        let token = Token(String::from_utf8_lossy(&token).into_owned());
                        // Without the store the app has ended.
                        _ = this.update(cx, |this, cx| {
                            this.state.set_kept_token(&id, &token);
                            cx.notify();
                        });
                        return;
                    }
                    Ok(None) => "it is not there".to_owned(),
                    Err(error) => error.to_string(),
                };
                let text = format!("Rens cannot read a Prometheus token from the keychain of the system: {problem}. Type the token again in the settings of the cluster.");
                warn!("{text}");
                // There can be no window yet, so a message would get lost.
                _ = this.update(cx, |this, cx| {
                    this.token_note = Some(text);
                    cx.notify();
                });
            })
            .detach();
        }
        if !self.state.new_tokens().is_empty() {
            self.change(cx, |_| ());
        }
    }

    pub fn change_view(&mut self, id: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut ClusterView)) {
        self.change(cx, |state| change(state.views.entry(id.to_owned()).or_default()));
    }
}

/// Each token has a name of its own. The file with the old name then works until the new file is there.
fn token_id(cluster: &str) -> String {
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("rens://prometheus/{cluster}/{time}")
}

pub fn settings_of(entry: &Entry) -> ClusterSettings {
    ClusterSettings { id: entry.id.clone(), kube_config_path: entry.path.clone(), context_name: entry.context.clone(), ..Default::default() }
}

fn themes_beside(state: &Path) -> PathBuf {
    state.with_file_name("themes")
}

/// The apps whose settings Rens can import.
pub const APPS: [&str; 2] = ["Freelens", "OpenLens"];

/// The synced files and folders, then the files that were added by hand in Rens or another app, and those of `KUBECONFIG`.
pub fn sources(state: &State, own: &Path, env: Option<&Env>) -> Vec<PathBuf> {
    let folders = APPS.map(|app| state::app_folder(app).join("kubeconfigs"));
    let added = state.clusters.iter().map(|c| c.kube_config_path.clone()).filter(|p| p.starts_with(own) || folders.iter().any(|folder| p.starts_with(folder)));
    let env = env.filter(|_| state.preferences.sync_kubeconfig_env).and_then(|env| env.get("KUBECONFIG")).map(PathBuf::from);
    let env = env.filter(|p| std::env::split_paths(p).all(|p| p.is_absolute() || p.as_os_str().is_empty()) && !p.as_os_str().is_empty());
    let mut seen = HashSet::new();
    state.preferences.paths().into_iter().chain(added).chain(env).filter(|p| seen.insert(p.clone())).collect()
}

/// A file that cannot be read now, for example because another program writes it, keeps its `old` entries.
pub fn scan(sources: &[PathBuf], old: &[Entry]) -> (Vec<Entry>, Vec<String>) {
    let (mut entries, mut problems, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for source in sources {
        match kubeconfig::scan(source) {
            Ok(found) => entries.extend(found.into_iter().filter(|e| seen.insert(e.id.clone()))),
            Err(error) => {
                // A context of a list has the path of the list or of its own file. A single file that is deleted has no clusters any more.
                let files = kubeconfig::files(source);
                if source.is_file() || files.len() > 1 {
                    entries.extend(old.iter().filter(|e| (e.path == *source || files.contains(&e.path)) && seen.insert(e.id.clone())).cloned());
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

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;
    use futures::FutureExt as _;
    use gpui_kit::{AppContext as _, Task, TestAppContext};
    use rens_core::shell_env::Env;
    use super::{Notice, Store, init_test_profile, scan, store};

    #[gpui_kit::test]
    fn a_failed_save_is_told_and_tried_again(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        cx.update(|cx| init_test_profile(profile.path(), cx));
        let store = cx.update(|cx| store(cx));
        // A folder in the place of the file.
        let path = profile.path().join("state.json");
        std::fs::create_dir(&path).unwrap();
        let told = Rc::new(std::cell::Cell::new(0));
        let count = told.clone();
        cx.update(|cx| cx.subscribe(&store, move |_, Notice(_, is_problem), _| count.set(count.get() + i32::from(*is_problem))).detach());
        let save = |zoom| {
            cx.update(|cx| store.update(cx, |store, cx| store.change(cx, |state| state.preferences.zoom = zoom)));
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|cx| store.read(cx).save.is_some())
        };
        assert!(save(110));
        assert_eq!(told.get(), 1);
        std::fs::remove_dir(&path).unwrap();
        assert!(!save(125));
        assert_eq!((told.get(), path.is_file()), (1, true));
    }

    #[gpui_kit::test]
    fn the_clusters_of_the_shell_are_known(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        cx.update(|cx| init_test_profile(profile.path(), cx));
        let files = std::env::join_paths([profile.path().join("one"), profile.path().join("two")]).unwrap().into_string().unwrap();
        let sources = |list: &str| {
            let env = Env::from([("KUBECONFIG".to_owned(), list.to_owned())]);
            cx.update(|cx| store(cx).update(cx, |store, _| {
                // Nobody has asked for this answer yet.
                store.env = Task::ready(Ok(Arc::new(env))).shared();
                store.sources()
            }))
        };
        assert!(!sources(&files).contains(&files.clone().into()));
        cx.update(|cx| store(cx).update(cx, |store, _| store.state.preferences.sync_kubeconfig_env = true));
        assert!(sources(&files).contains(&files.clone().into()));
        // The folder of the app is not the one of the shell, so such a path has no meaning here.
        assert!(!sources("config").contains(&"config".into()));
    }

    #[gpui_kit::test]
    fn the_clusters_are_complete_when_the_shell_answered(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(profile.path().join("config"), "contexts: [{name: a, context: {cluster: c, user: ''}}]\nclusters: [{name: c, cluster: {server: 'https://c'}}]\n").unwrap();
        cx.update(|cx| init_test_profile(profile.path(), cx));
        let store = cx.update(|cx| store(cx));
        let (say, said) = futures::channel::oneshot::channel::<()>();
        cx.update(|cx| store.update(cx, |store, cx| {
            store.state.preferences.sync(&[profile.path().join("config")]);
            store.is_read = false;
            store.env = cx.background_spawn(async move {
                _ = said.await;
                Ok(Arc::new(Env::new()))
            }).shared();
            store._sync = Store::follow_files(cx);
        }));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!((store.read(cx).entries.len(), store.read(cx).is_read), (1, false)));
        say.send(()).unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert!(store.read(cx).is_read));
    }

    #[test]
    fn a_broken_file_keeps_its_clusters_and_a_deleted_one_does_not() {
        let folder = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| folder.path().join(name));
        std::fs::write(&one, "contexts: [{name: whole, context: {cluster: c, user: ''}}, {name: split, context: {cluster: d, user: ''}}]\nclusters: [{name: c, cluster: {server: 'https://c'}}]\n").unwrap();
        std::fs::write(&two, "clusters: [{name: d, cluster: {server: 'https://d'}}]\n").unwrap();
        let list = [std::path::PathBuf::from(std::env::join_paths([&one, &two]).unwrap())];
        let (known, problems) = scan(&list, &[]);
        assert_eq!((known.len(), problems.len()), (2, 0));
        std::fs::write(&two, "a: [").unwrap();
        let (now, problems) = scan(&list, &known);
        assert_eq!((now, problems.len()), (known, 1));
        let (known, _) = scan(std::slice::from_ref(&one), &[]);
        assert_eq!(known.len(), 1);
        std::fs::remove_file(&one).unwrap();
        assert!(scan(&[one], &known).0.is_empty());
    }

    #[gpui_kit::test]
    fn a_token_moves_from_the_file_to_the_keychain(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("state.json");
        std::fs::write(&path, r#"{"clusters": [{"id": "c", "preferences": {"prometheus": {"bearerToken": "s3cret"}}}]}"#).unwrap();
        cx.update(|cx| init_test_profile(profile.path(), cx));
        let store = cx.update(|cx| store(cx));
        let settle = || {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            std::fs::read_to_string(&path).unwrap()
        };
        cx.update(|cx| store.update(cx, |store, cx| store.read_tokens(cx)));
        let text = settle();
        assert!(!text.contains("s3cret") && text.contains("rens://prometheus/c/"), "{text}");
        let service = |cx: &gpui_kit::App| store.read(cx).settings("c").preferences.prometheus.unwrap();
        // The app still has it, and one name in the keychain.
        cx.update(|cx| assert_eq!((service(cx).bearer_token.0.as_str(), store.read(cx).kept_tokens.len()), ("s3cret", 1)));
        // The keychain of a test is always empty. The name stays, because the token can come back.
        cx.update(|cx| store.update(cx, |store, cx| store.read_tokens(cx)));
        assert!(settle().contains("rens://prometheus/c/"));
        cx.update(|cx| assert!(store.read(cx).token_note.is_some()));
        cx.update(|cx| store.update(cx, |store, cx| store.change(cx, |state| state.clusters.clear())));
        assert!(!settle().contains("rens://"));
        cx.update(|cx| assert!(store.read(cx).kept_tokens.is_empty()));
    }

    #[gpui_kit::test]
    fn a_token_goes_to_the_keychain_when_the_app_ends_at_once(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("state.json");
        std::fs::write(&path, r#"{"clusters": [{"id": "c", "preferences": {"prometheus": {"bearerToken": "s3cret"}}}]}"#).unwrap();
        cx.update(|cx| init_test_profile(profile.path(), cx));
        let store = cx.update(|cx| store(cx));
        // The usual save waits for 500 ms, and the app ends before that.
        let end = cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.change(cx, |_| ());
                store.save_at_end(cx)
            })
        });
        cx.executor().spawn(end).detach();
        cx.run_until_parked();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("s3cret") && text.contains("rens://prometheus/c/"), "{text}");
    }
}
