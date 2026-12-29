//! The choice of namespaces over a list.

use super::*;

/// The namespaces all lists of a cluster show. An empty selection shows all.
pub struct NamespaceFilter {
    pub(super) all: Vec<String>,
    pub(super) selected: Vec<String>,
    /// How many namespaces are checked, and how many there are. `None` when `all` is complete.
    pub(super) checked: Option<(usize, usize)>,
    menu: Entity<NamespaceMenu>,
}

pub struct NamespacesChanged;

impl EventEmitter<NamespacesChanged> for NamespaceFilter {}

impl NamespaceFilter {
    pub(super) fn new(selected: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.entity();
        let menu = cx.new(|cx| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search namespaces...").clean_on_escape());
            let _subscriptions = vec![cx.observe(&search, |_, _, cx| cx.notify()), cx.observe(&filter, |_, _, cx| cx.notify())];
            NamespaceMenu { filter: filter.downgrade(), search, _subscriptions }
        });
        Self { all: Vec::new(), selected, checked: None, menu }
    }

    pub(super) fn select(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.checked {
            Some((checked, all)) if self.selected.is_empty() => format!("All namespaces ({checked} of {all} checked)"),
            _ if self.selected.is_empty() => "All namespaces".into(),
            _ => format!("Namespaces: {}", self.selected.join(", ")),
        };
        let menu = self.menu.clone();
        let search = menu.read(cx).search.focus_handle(cx);
        div()
            .max_w(px(300.))
            .child(Popover::new("namespace-filter").trigger(Button::new("namespaces").outline().label(label).dropdown_caret(true)).track_focus(&search).content(move |_, _, _| menu.clone()))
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
        let (names, selected, checked) = {
            let filter = filter.read(cx);
            // A selected namespace can be deleted. It stays in the list, so the user can clear it.
            let mut names: Vec<_> = filter.selected.iter().filter(|n| !filter.all.contains(n)).chain(&filter.all).cloned().collect();
            names.retain(|n| n.contains(&needle));
            (names, filter.selected.clone(), filter.checked)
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
            .children(checked.map(|(checked, all)| {
                let text = SharedString::from(format!("{checked} of {all} namespaces are checked. More can come."));
                div().id("checked").px(px(8.)).text_color(p.text_color_secondary).aria_label(text.clone()).child(text).test_support()
            }))
            .child(div().id("names").max_h(px(320.)).overflow_y_scroll().children(names.into_iter().map(|name| {
                let (filter, own) = (filter.clone(), name.clone());
                let icon = if selected.contains(&name) { "check_box" } else { "check_box_outline_blank" };
                line(format!("namespace:{name}").into(), name, icon).on_click(move |_, _, cx| filter.update(cx, |filter, cx| filter.toggle(&own, cx))).test_support()
            })))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext, TestAppContext, test::TestWindowExt};
    use super::NamespaceFilter;

    #[gpui_kit::test]
    fn the_search_has_the_focus_when_the_list_opens(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (filter, window) = crate::store::test_window(profile.path(), cx, |window, cx| NamespaceFilter::new(Vec::new(), window, cx));
        for text in ["de", "mo"] {
            for step in 0..3 {
                cx.update_window(window.into(), |_, window, cx| {
                    window.render_frame(cx);
                    match step {
                        1 => window.input(text, cx),
                        _ => window.click("namespaces", cx),
                    }
                }).unwrap();
                cx.run_until_parked();
            }
        }
        // The second opening gave the focus back to the search.
        cx.update(|cx| assert_eq!(filter.read(cx).menu.read(cx).search.read(cx).value(), "demo"));
    }
}
