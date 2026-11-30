//! The commits a branch has over its upstream (to push) or the other way round (to pull):
//! a list that names each commit, so a click can open its diff.

use gpui::{App, Context, EventEmitter, FocusHandle, Focusable, SharedString, Window, div, prelude::*, px};

use super::{Cancel, Confirm, DialogEvent, button, card};
use crate::i18n::tr;
use crate::theme;

pub struct BranchCommitsDialog {
    title: String,
    subtitle: String,
    commits: Vec<git::Commit>,
    selected: usize,
    focus_handle: FocusHandle,
}

impl BranchCommitsDialog {
    pub fn new(title: String, subtitle: String, commits: Vec<git::Commit>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = Self { title, subtitle, commits, selected: 0, focus_handle: cx.focus_handle() };
        window.focus(&this.focus_handle);
        this
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(commit) = self.commits.get(self.selected) {
            cx.emit(DialogEvent::ShowCommit(commit.hash.clone()));
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DialogEvent::Dismiss);
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.commits.is_empty() {
            return;
        }
        let len = self.commits.len() as isize;
        self.selected = (((self.selected as isize + delta) % len + len) % len) as usize;
        cx.notify();
    }
}

impl Focusable for BranchCommitsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DialogEvent> for BranchCommitsDialog {}

impl gpui::Render for BranchCommitsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<gpui::AnyElement> = self
            .commits
            .iter()
            .enumerate()
            .map(|(ix, commit)| {
                div()
                    .id(("commit", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(26.))
                    .rounded_md()
                    .cursor_pointer()
                    .when(ix == self.selected, |d| d.bg(theme::selection()))
                    .hover(|d| d.bg(theme::hover()))
                    .child(div().w(px(64.)).flex_none().text_size(px(11.5)).text_color(theme::muted()).child(SharedString::from(commit.short.clone())))
                    .child(div().flex_1().min_w(px(0.)).truncate().child(SharedString::from(commit.subject.clone())))
                    .child(div().flex_none().text_size(px(11.)).text_color(theme::muted()).child(SharedString::from(format!("{} · {}", commit.author, commit.date))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = ix;
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        card(760.)
            .key_context("Dialog BranchCommits")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &super::SelectPrev, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &super::SelectNext, _, cx| this.step(1, cx)))
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(14.)).child(SharedString::from(self.title.clone())))
                    .child(div().text_size(px(11.5)).text_color(theme::muted()).child(SharedString::from(self.subtitle.clone()))),
            )
            .child(
                div()
                    .id("branch-commits")
                    .flex_1()
                    .min_h(px(0.))
                    .max_h(px(380.))
                    .overflow_y_scroll()
                    .px_1()
                    .py_1()
                    .when(self.commits.is_empty(), |d| d.child(div().px_3().py_2().text_color(theme::muted()).child(tr("No commits."))))
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(div().flex_1())
                    .child(button("commits-cancel", "Close", false).on_click(cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Dismiss))))
                    .child(button("commits-show", "Show Commit", true).on_click(cx.listener(|this, _, window, cx| this.confirm(&Confirm, window, cx)))),
            )
    }
}
