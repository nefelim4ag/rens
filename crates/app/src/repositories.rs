//! The repositories that Helm knows: their list, the public ones and the form for another one.

use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::{Select, SelectEvent};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{ask, run};
use rens_core::cli::Cli;
use rens_core::helm::{self, Helm, NewRepository, Repository};

use crate::charts::{Choice, Choices, choices, fill};
use crate::store::store;
use crate::theme::pal;
use crate::ui::{self, px};

/// The list is another one now, so the charts are too.
pub struct Changed;

/// The fields of a new repository, in the order of the form.
const FIELDS: [(&str, &str); 7] = [
    ("Helm repo name", ""),
    ("URL", ""),
    ("Key file", "Security settings"),
    ("Ca file", ""),
    ("Certificate file", ""),
    ("Username", "Chart Repository Credentials"),
    ("Password", ""),
];
/// The fields that the button `More` shows.
const MORE: usize = 2;
const FILES: std::ops::Range<usize> = 2..5;

struct Form {
    fields: Vec<Entity<InputState>>,
    skip_tls: bool,
    more: bool,
}

pub struct Repositories {
    /// `None` while they load.
    active: Option<Vec<Repository>>,
    public: Vec<Repository>,
    choices: Entity<Choices>,
    form: Option<Form>,
    busy: bool,
    error: Option<SharedString>,
    _load: Task<()>,
    _public: Task<()>,
    _work: Task<()>,
    _choice: Subscription,
}

impl EventEmitter<Changed> for Repositories {}

struct Shared(Entity<Repositories>);

impl Global for Shared {}

/// A new window needs a new view, because the messages of the old one go to the old window.
pub fn forget(cx: &mut App) {
    if cx.has_global::<Shared>() {
        cx.remove_global::<Shared>();
    }
}

/// The one view of the repositories. It stays when its place is closed, so the end of a change is seen in any case.
pub fn shared(window: &mut Window, cx: &mut App) -> Entity<Repositories> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let view = cx.new(|cx| Repositories::new(window, cx));
    cx.set_global(Shared(view.clone()));
    view
}

impl Repositories {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let choices = choices(window, cx);
        let _choice = cx.subscribe_in(&choices, window, |this, _, SelectEvent::Confirm(name), window, cx| {
            let Some(chosen) = name.as_ref().and_then(|n| this.public.iter().find(|r| r.name == **n)).cloned() else { return };
            // As in Freelens, the choice of a repository with a check mark removes it.
            if this.active.iter().flatten().any(|r| r.name == chosen.name) {
                return this.remove(chosen.name, window, cx);
            }
            this.add(NewRepository { name: chosen.name, url: chosen.url, ..NewRepository::default() }, window, cx);
        });
        Self {
            active: None,
            public: Vec::new(),
            choices,
            form: None,
            busy: false,
            error: None,
            _load: Task::ready(()),
            _public: Task::ready(()),
            _work: Task::ready(()),
            _choice,
        }
    }

    /// Starts again from the list. The public repositories stay for the next time.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.form, self.error) = (None, None);
        self.load(window, cx);
        if !self.public.is_empty() {
            return;
        }
        let net = store(cx).read(cx).net(cx);
        self._public = cx.spawn_in(window, async move |this, cx| {
            let Ok(net) = net.await else { return };
            let result = ask(async move { helm::public_repositories(&net).await }).await;
            // The window can be closed before the answer comes.
            _ = this.update_in(cx, |this: &mut Self, window, cx| {
                match result {
                    Ok(all) => this.public = all,
                    Err(error) => this.error = Some(format!("The public repositories cannot be loaded: {error}").into()),
                }
                this.show_public(window, cx);
            });
        });
    }

    fn with_helm<T: Send + 'static, F: Future<Output = rens_core::Result<T>> + Send + 'static>(&self, work: impl FnOnce(Helm) -> F + Send + 'static, cx: &mut Context<Self>) -> Task<Result<T, String>> {
        store(cx).update(cx, |store, cx| store.retry_env(cx));
        let store = store(cx).read(cx);
        let (env, preferences) = (store.env(), store.state.preferences.clone());
        let loaded = crate::store::programs(None, String::new(), cx);
        cx.background_spawn(async move {
            let (env, loaded) = (env.await.map_err(|e| e.to_string())?, loaded.await?);
            let cli = Cli::without_cluster(&preferences, &env, &loaded).map_err(|e| e.to_string())?;
            run(async move { work(Helm::new(Arc::new(cli), preferences.helm_server_side)?).await }).await.map_err(|e| e.to_string())
        })
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.with_helm(|helm| async move { helm.repositories().await }, cx);
        self._load = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The window can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(all) => this.active = Some(all),
                    Err(error) => (this.active, this.error) = (Some(this.active.take().unwrap_or_default()), Some(error.into())),
                }
                this.show_public(window, cx);
            });
        });
    }

    fn show_public(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has = |name: &str| self.active.iter().flatten().any(|r| r.name == name);
        let items = self.public.iter().map(|r| Choice { title: r.name.clone().into(), checked: has(&r.name), ..Choice::default() }).collect();
        fill(&self.choices, items, None, window, cx);
        cx.notify();
    }

    fn change<F: Future<Output = rens_core::Result<()>> + Send + 'static>(&mut self, done: String, work: impl FnOnce(Helm) -> F + Send + 'static, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let work = self.with_helm(work, cx);
        (self.busy, self.error) = (true, None);
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The window can be closed. Helm finishes its work, and the next look at the list shows it.
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.form = None;
                        window.push_notification(Notification::success(done), cx);
                        cx.emit(Changed);
                    }
                    Err(error) => {
                        // The dialog can be closed, and then only the message tells the end.
                        window.push_notification(Notification::error(error.clone()), cx);
                        this.error = Some(error.into());
                    }
                }
                this.load(window, cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn add(&mut self, new: NewRepository, window: &mut Window, cx: &mut Context<Self>) {
        self.change(format!("Repository {} added.", new.name), move |helm| async move { helm.add_repository(new).await }, window, cx);
    }

    fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.change(format!("Repository {name} removed."), move |helm| async move { helm.remove_repository(&name).await }, window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let mut values = form.fields.iter().map(|f| f.read(cx).value().to_string());
        let mut next = || values.next().unwrap_or_default();
        let new = NewRepository { name: next().trim().to_owned(), url: next().trim().to_owned(), key_file: next(), ca_file: next(), cert_file: next(), username: next(), password: next(), skip_tls: form.skip_tls };
        let wrong = if !helm::is_repository_name(&new.name) {
            Some("The name has letters, digits, hyphens, dots and underscores, and starts with a letter or a digit.")
        } else if !["https://", "http://"].iter().any(|s| new.url.starts_with(s)) {
            Some("The URL starts with https:// or http://.")
        } else {
            None
        };
        if let Some(wrong) = wrong {
            self.error = Some(wrong.into());
            return cx.notify();
        }
        self.add(new, window, cx);
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = FIELDS.len() - 1;
        let fields: Vec<_> = FIELDS.iter().enumerate().map(|(ix, (name, _))| cx.new(|cx| InputState::new(window, cx).placeholder(*name).masked(ix == last))).collect();
        if let Some(first) = fields.first() {
            first.update(cx, |field, cx| field.focus(window, cx));
        }
        self.form = Some(Form { fields, skip_tls: false, more: false });
        self.error = None;
        cx.notify();
    }

    fn choose_file(field: Entity<InputState>, window: &mut Window, cx: &mut App) {
        let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        window
            .spawn(cx, async move |cx| {
                // Without a file, or without the window, nothing changes.
                if let Ok(Ok(Some(paths))) = answer.await
                    && let Some(path) = paths.first()
                {
                    let path = path.display().to_string();
                    _ = cx.update(|window, cx| field.update(cx, |field, cx| field.set_value(path, window, cx)));
                }
            })
            .detach();
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let (more, skip) = (form.more, form.skip_tls);
        let shown = if more { FIELDS.len() } else { MORE };
        let mut lines = Vec::new();
        for (ix, (field, (name, title))) in form.fields.iter().zip(FIELDS).enumerate().take(shown) {
            if ix == MORE {
                lines.push(div().flex().child(self.render_more(true, cx)));
            }
            if !title.is_empty() {
                lines.push(div().pt(px(8.)).text_color(p.text_color_accent).child(title));
            }
            if ix == MORE {
                let check = ui::check("skip-tls", "Skip TLS certificate checks for the repository", skip, cx).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.form {
                        form.skip_tls = !skip;
                    }
                    cx.notify();
                }));
                lines.push(div().child(check.test_support()));
            }
            let input = Input::new(field).aria_label(name);
            lines.push(if FILES.contains(&ix) {
                let target = field.clone();
                let button = ui::icon_button(("choose-file", ix), "folder", "Choose file", ui::ICON_SMALL, cx).on_click(move |_, window, cx| Self::choose_file(target.clone(), window, cx));
                div().flex().items_center().gap(px(8.)).child(div().flex_1().child(input)).child(button)
            } else {
                div().child(input)
            });
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().font_weight(FontWeight::BOLD).child("Add custom Helm Repo"))
            .children(lines)
            .when(!more, |el| el.child(div().flex().child(self.render_more(false, cx))))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(Button::new("cancel-repository").outline().label("Cancel").on_click(cx.listener(|this, _, _, cx| {
                        (this.form, this.error) = (None, None);
                        cx.notify();
                    })))
                    .child(Button::new("add-repository").primary().label("Add").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))),
            )
    }

    fn render_more(&self, more: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        Button::new("more").ghost().compact().accessibility_label("More").child(div().flex().items_center().gap(px(4.)).child("More").child(ui::material(if more { "remove" } else { "add" }, ui::ICON_SMALLEST))).on_click(cx.listener(
            move |this, _, _, cx| {
                if let Some(form) = &mut this.form {
                    form.more = !more;
                }
                cx.notify();
            },
        ))
    }
}

impl Render for Repositories {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let error = self.error.clone().map(|e| div().text_color(p.color_error).child(e));
        let busy = self.busy.then(|| div().flex().items_center().gap(px(8.)).text_color(p.text_color_secondary).child(ui::spinner(cx).text_color(p.text_color_secondary)).child("Helm is working ..."));
        let content = if let Some(form) = &self.form {
            self.render_form(form, cx)
        } else {
            let select = Select::new(&self.choices).id("public-repositories").accessibility_label("Repositories").placeholder("Repositories").menu_max_h(px(320.)).disabled(self.public.is_empty() || self.busy);
            let head = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().flex_1().min_w_0().child(select))
                .child(Button::new("custom-repository").primary().label("Add Custom Helm Repo").disabled(self.busy).on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx))));
            let list = match &self.active {
                None => div().flex().justify_center().p(px(16.)).child(ui::spinner(cx)),
                Some(all) if all.is_empty() && self.error.is_none() => div().text_color(p.text_color_secondary).child("Helm has no repositories yet."),
                Some(all) => div().flex().flex_col().gap(px(8.)).children(all.iter().map(|repository| {
                    let name = repository.name.clone();
                    let remove = ui::icon_button(SharedString::from(format!("remove-{name}")), "delete", "Remove", ui::ICON_SMALL, cx).aria_label(SharedString::from(format!("Remove {name}")));
                    let line = div().flex().items_center().gap(px(8.)).px(px(12.)).py(px(8.)).rounded(px(3.)).bg(p.main_background);
                    line.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_color(p.text_color_accent).child(repository.name.clone()))
                            .child(div().truncate().text_size(px(12.)).text_color(p.text_color_secondary).child(repository.url.clone())),
                    )
                    .child(
                        remove
                            .on_click(cx.listener(move |this, _, window, cx| this.remove(name.clone(), window, cx)))
                            .test_support(),
                    )
                })),
            };
            div().flex().flex_col().gap(px(16.)).child(head).child(div().id("repositories").max_h(px(420.)).overflow_y_scroll().child(list))
        };
        content.children(busy).children(error)
    }
}
