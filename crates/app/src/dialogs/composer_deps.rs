//! Tools ▸ Composer ▸ Dependencies…: the packages `composer.json` asks for, the versions the
//! lock file pinned, and a way to update one of them without typing into a terminal.

use gpui::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Window, div, prelude::*, px};

use super::{Cancel, Confirm, DialogEvent, button, card};
use crate::composer_deps::Package;
use crate::i18n::{tr, trf};
use crate::text_field::TextField;
use crate::theme;

pub struct ComposerDepsDialog {
    packages: Vec<Package>,
    query: Entity<TextField>,
    /// Index into the packages `query` currently lets through.
    selected: usize,
    focus_handle: FocusHandle,
    _query_changed: gpui::Subscription,
}

impl EventEmitter<DialogEvent> for ComposerDepsDialog {}

impl ComposerDepsDialog {
    pub fn new(packages: Vec<Package>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| TextField::new(tr("Search packages"), cx));
        let _query_changed = cx.observe(&query, |this, _, cx| {
            this.selected = 0;
            cx.notify();
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        Self { packages, query, selected: 0, focus_handle, _query_changed }
    }

    fn matches(&self, cx: &App) -> Vec<usize> {
        let needle = self.query.read(cx).text().trim().to_lowercase();
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, package)| needle.is_empty() || package.name.to_lowercase().contains(&needle))
            .map(|(ix, _)| ix)
            .collect()
    }

    fn selected_package(&self, cx: &App) -> Option<&Package> {
        self.matches(cx).get(self.selected).and_then(|ix| self.packages.get(*ix))
    }

    /// Enter: update the package under the cursor.
    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(package) = self.selected_package(cx) {
            cx.emit(DialogEvent::ComposerUpdate(package.name.clone()));
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DialogEvent::Dismiss);
    }
}

impl Focusable for ComposerDepsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui::Render for ComposerDepsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.matches(cx);
        let dev = self.packages.iter().filter(|p| p.dev).count();
        let missing = self.packages.iter().filter(|p| p.installed.is_none()).count();
        let selected = self.selected;

        let list: Vec<gpui::AnyElement> = rows.iter().map(|&ix| {
            let package = &self.packages[ix];
            let active = ix == selected;
            let version = match &package.installed {
                Some(version) => SharedString::from(format!("v{version}")),
                None => tr("not installed"),
            };
            div()
                .id(("dep", ix))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(24.))
                .text_size(px(12.))
                .cursor_pointer()
                .when(active, |d| d.bg(theme::active_row()))
                .hover(|d| d.bg(theme::hover()))
                .child(
                    div()
                        .flex_1()
                        .text_color(if package.installed.is_some() { theme::ui_text() } else { theme::muted() })
                        .child(SharedString::from(package.name.clone())),
                )
                .child(div().text_color(theme::muted()).child(SharedString::from(package.constraint.clone())))
                .when(package.dev, |d| d.child(div().text_color(theme::muted()).child(tr("dev"))))
                .child(div().text_color(if package.installed.is_some() { theme::success() } else { theme::muted() }).child(version))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = ix;
                    cx.notify();
                }))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, _| {})
                .into_any_element()
        }).collect();

        card(640.)
            .key_context("Dialog ComposerDeps")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_size(px(13.)).child(tr("Composer Dependencies")))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(trf("{} packages · {} dev · {} not installed", &[
                                &self.packages.len().to_string(),
                                &dev.to_string(),
                                &missing.to_string(),
                            ])),
                    ),
            )
            .child(self.query.clone())
            .child(
                div()
                    .id("composer-deps")
                    .flex()
                    .flex_col()
                    .max_h(px(340.))
                    .min_h(px(120.))
                    .overflow_y_scroll()
                    .children(list),
            )
            .when(rows.is_empty(), |d| {
                d.child(div().p_3().text_size(px(12.)).text_color(theme::muted()).child(tr("No packages match.")))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1())
                    .child(button("deps-update-all", "Update All", false).on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(DialogEvent::ComposerUpdateAll);
                    })))
                    .child(button("deps-cancel", "Close", false).on_click(cx.listener(|this, _, window, cx| {
                        this.cancel(&Cancel, window, cx);
                    })))
                    .child(button("deps-update", "Update", true).on_click(cx.listener(|this, _, window, cx| {
                        this.confirm(&Confirm, window, cx);
                    }))),
            )
    }
}
