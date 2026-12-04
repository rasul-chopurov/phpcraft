//! Main window: project tree, editor tabs and status bar.

mod git_panel;
mod terminal_panel;
mod layout;
mod context_menu;
mod agent_panel;
mod db_panel;
mod remote_panel;
mod http_panel;
mod http_response;
mod sql_panel;
mod tree_search;
mod git_menu;
mod laravel_panel;
mod panes;
mod git_window;
mod tabs;
mod session;
mod external;
mod refactor;
mod problems;
mod tests_view;
mod composer;
mod debug_panel;
mod services_panel;
mod git_compare;
mod git_rebase;
mod git_shelf;
pub use git_panel::ShowCommit;
pub(crate) use db_panel::RunSql;

/// Requests to the window that hosts this workspace (project tabs).
pub enum WorkspaceEvent {
    /// Open another project as a tab in this window.
    OpenTab(PathBuf),
    /// Replace this project with another one.
    Replace(PathBuf),
    /// Close this project.
    Close,
}

impl gpui::EventEmitter<WorkspaceEvent> for Workspace {}
pub(crate) use agent_panel::{load_config as load_agent_config, save_config as save_agent_config};
pub use tools::{OpenKeymap, OpenLaravelSettings, OpenMake, SyncPull, SyncPush};
mod navigation;
mod tools;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use editor::Buffer;
use gpui::{
    Context, Entity, FocusHandle, Focusable, MouseButton, SharedString, Window, actions, div,
    prelude::*, px,
};
use project::{Project, Row};

use crate::editor_view::EditorView;
use crate::intel::Intel;
use crate::theme;
use php_index::Location;

actions!(workspace, [
    CloseTab,
    NextTab,
    PrevTab,
    NavigateBack,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize
]);

pub struct Workspace {
    project: Project,
    rows: Vec<Row>,
    tabs: Vec<Entity<EditorView>>,
    active: usize,
    selected_path: Option<PathBuf>,
    focus_handle: FocusHandle,
    intel: Arc<Intel>,
    /// Positions to return to with ⌘[ (file, caret char index).
    history: Vec<(PathBuf, usize)>,
    modal: Option<gpui::AnyView>,
    modal_subscription: Option<gpui::Subscription>,
    /// Left offset of a title bar dropdown; `None` centres the modal.
    modal_anchor: Option<f32>,
    /// Anchor the dropdown above the status bar instead of below the title bar.
    modal_at_bottom: bool,
    terminals: terminal_panel::TerminalState,
    agent: agent_panel::AgentState,
    db: db_panel::DbState,
    remote: remote_panel::RemoteState,
    tree_nav: tree_search::TreeNav,
    /// The chosen HTTP Client environment.
    http_env: Option<String>,
    laravel: laravel_panel::LaravelState,
    /// Split editor panes; the focused one's tabs live in `tabs`/`active`.
    panes: Vec<Option<panes::Pane>>,
    /// Files of closed tabs, newest last (Reopen Closed Tab).
    closed_tabs: Vec<PathBuf>,
    /// Docker containers, images and volumes (Services tool window).
    services: services_panel::ServicesState,
    /// The Xdebug session, while listening.
    debug: Option<debug_panel::DebugState>,
    /// Results of the last test run (JUnit report).
    test_results: Vec<crate::test_results::TestCase>,
    /// Pinned tabs (kept by Close Others / Close All but Pinned).
    pinned: std::collections::HashSet<PathBuf>,
    focused_pane: usize,
    /// Database table editors shown as tabs; `Some` while one is the active tab.
    tables: Vec<Entity<crate::table_view::TableView>>,
    table_active: Option<usize>,
    output: Option<tools::Output>,
    /// The answer of the last `.http` request, shown above the status bar until it is closed.
    http_view: Option<http_response::HttpView>,
    artisan_commands: tools::CommandCache,
    laravel_menu_open: bool,
    prefs_menu_open: bool,
    layout: layout::Layout,
    context_menu: Option<context_menu::ContextMenu>,
    /// Outline of the active file for (path, buffer version).
    structure: std::cell::RefCell<Option<(PathBuf, u64, std::rc::Rc<Vec<crate::structure::StructItem>>)>>,
    /// The diff tab (one at a time) and whether it is shown.
    diff: Option<Entity<crate::diff_view::DiffView>>,
    diff_active: bool,
    _diff_subscription: Option<gpui::Subscription>,
    git: git_panel::GitState,
    _git_poll: Option<gpui::Task<()>>,
    /// Whether the window is the active one (background windows don't poll git).
    window_active: bool,
    /// Running background work shown in the status bar: (id, label).
    tasks: Vec<(u64, String)>,
    next_task: u64,
    recent: Vec<PathBuf>,
    files_cache: Option<Arc<Vec<crate::dialogs::NavItem>>>,
    shift_clean: bool,
    last_shift_tap: Option<std::time::Instant>,
    /// ⌃⌃ opens Run Anything, the same way ⇧⇧ opens Search Everywhere.
    ctrl_clean: bool,
    last_ctrl_tap: Option<std::time::Instant>,
    /// True while the saved session is being reopened (no saving back).
    restoring_session: bool,
    /// File stamps of the open tabs, to notice edits made outside PhpCraft.
    disk: external::Disk,
    /// Questions about files changed or deleted on disk, asked one at a time.
    disk_asks: Vec<external::Ask>,
    /// Paths already asked about, so a pending question is not queued twice.
    disk_asked: std::collections::HashSet<std::path::PathBuf>,
    /// The question on screen, put back if it is cancelled.
    disk_current: Option<external::Ask>,
    /// Platform file watcher over the folders of the open tabs.
    file_watcher: Option<notify::RecommendedWatcher>,
    /// Folders currently handed to the watcher.
    watched_dirs: std::collections::HashSet<std::path::PathBuf>,
    _file_watch: Option<gpui::Task<()>>,
    /// When the index was last rebuilt after an external change.
    last_disk_scan: Option<std::time::Instant>,
}

/// A tab dragged inside the tab bar: the index it had when the drag started.
#[derive(Clone)]
pub(super) struct DraggedTab(pub(super) usize);

/// What follows the cursor while a tab is dragged.
struct TabDrag(SharedString);

impl gpui::Render for TabDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .h(px(22.))
            .flex()
            .items_center()
            .rounded_md()
            .bg(theme::tab_active())
            .border_1()
            .border_color(theme::accent())
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

impl Workspace {
    pub fn new(project: Project, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Opens the project folder (`.phpcraft`) with its own `.gitignore`, so settings the
        // libraries write later — laravel.json, datasources.json, the dictionary — stay out
        // of the user's repository even if they create the folder themselves.
        crate::config::project_dir(project.root());
        let rows = project.rows();
        let intel = Intel::new(project.root());
        let scanning = intel.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move { scanning.scan() })
                .await;
            this.update(cx, |this, cx| this.end_task(0, cx)).ok();
        })
        .detach();
        // Save everything when the window loses focus ("save on frame deactivation").
        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            // Git status is polled only while the window is active; catch up on return.
            if this.window_active {
                this.refresh_git(cx);
                // Anything that changed while the window was away is looked at on return.
                this.check_disk(cx);
                this.show_disk_ask(window, cx);
            }
            if !window.is_window_active()
                && crate::config::Settings::load_cached().auto_save != crate::config::AutoSave::Off
            {
                this.save_all(cx);
            }
            if !window.is_window_active() {
                this.save_session(cx);
            }
        })
        .detach();
        Self {
            layout: layout::Layout::load(),
            context_menu: None,
            structure: Default::default(),
            diff: None,
            diff_active: false,
            _diff_subscription: None,
            git: {
                let mut git = git_panel::GitState::new(intel.clone(), cx);
                git.watch_filters(cx);
                git
            },
            _git_poll: None,
            window_active: true,
            tasks: vec![(0, "Indexing…".into())],
            next_task: 1,
            intel,
            history: Vec::new(),
            modal: None,
            modal_subscription: None,
            modal_anchor: None,
            modal_at_bottom: false,
            terminals: Default::default(),
            agent: Default::default(),
            db: Default::default(),
            remote: Default::default(),
            tree_nav: tree_search::TreeNav::new(cx),
            http_env: None,
            laravel: Default::default(),
            panes: vec![None],
            closed_tabs: Vec::new(),
            test_results: Vec::new(),
            debug: None,
            services: Default::default(),
            pinned: Default::default(),
            focused_pane: 0,
            tables: Vec::new(),
            table_active: None,
            output: None,
            http_view: None,
            artisan_commands: None,
            laravel_menu_open: false,
            prefs_menu_open: false,
            recent: Vec::new(),
            files_cache: None,
            shift_clean: false,
            last_shift_tap: None,
            ctrl_clean: false,
            last_ctrl_tap: None,
            restoring_session: false,
            disk: Default::default(),
            disk_asks: Vec::new(),
            disk_asked: Default::default(),
            disk_current: None,
            file_watcher: None,
            watched_dirs: Default::default(),
            _file_watch: None,
            last_disk_scan: None,
            project,
            rows,
            tabs: Vec::new(),
            active: 0,
            selected_path: None,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn title(&self) -> String {
        format!("{} – PhpCraft", self.project.name())
    }

    fn click_row(&mut self, ix: usize, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        let path = row.entry.path.clone();
        self.selected_path = Some(path.clone());
        if row.entry.is_dir {
            if clicks == 1 {
                self.project.toggle(&path);
                self.rows = self.project.rows();
            }
        } else if clicks >= 2 || crate::config::Settings::load_cached().open_on_single_click {
            self.open_file(&path, window, cx);
        }
        cx.notify();
    }

    pub fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_recent(path);
        // A file lives in one pane: jump there if it's open anywhere.
        if let Some((pane, ix)) = self.pane_with(path, cx) {
            self.focus_pane(pane, window, cx);
            self.activate(ix, window, cx);
            return;
        }
        let buffer = match Buffer::open(path) {
            Ok(buffer) => {
                crate::local_history::record(path, &buffer.text(), "Opened");
                buffer
            }
            Err(err) => {
                eprintln!("cannot open {}: {err:#}", path.display());
                return;
            }
        };
        let intel = self.intel.clone();
        let workspace = cx.weak_entity();
        let mut buffer = buffer;
        match crate::project_info::editorconfig_indent(self.project.root(), path).as_deref() {
            Some("Tab") => buffer.set_indent("\t"),
            Some(spaces) => {
                if let Some(n) = spaces.strip_suffix(" spaces").and_then(|n| n.parse::<usize>().ok()) {
                    buffer.set_indent(&" ".repeat(n.clamp(1, 8)));
                }
            }
            None => {}
        }
        let editor = cx.new(|cx| {
            let mut editor = EditorView::new(buffer, intel, workspace, cx);
            editor.refresh_git_base(cx);
            editor
        });
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        self.tabs.push(editor);
        // A tab in a folder nobody watched yet: the watcher takes the folder with it.
        self.watch_tab_dirs(cx);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Opens `location` (a byte range), remembering `from` for ⌘[.
    pub fn open_location(
        &mut self,
        location: &Location,
        from: Option<(PathBuf, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(from) = from {
            self.history.push(from);
        }
        self.open_file(&location.path, window, cx);
        let start = location.range.start;
        if let Some(tab) = self.active_tab_for(&location.path, cx) {
            tab.update(cx, |editor, cx| editor.reveal_byte(start, cx));
        }
        self.selected_path = Some(location.path.clone());
    }

    fn active_tab_for(&self, path: &Path, cx: &gpui::App) -> Option<Entity<EditorView>> {
        self.tabs
            .iter()
            .find(|tab| tab.read(cx).buffer.path() == Some(path))
            .cloned()
    }

    fn navigate_back(&mut self, _: &NavigateBack, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, char_ix)) = self.history.pop() else {
            return;
        };
        self.open_file(&path, window, cx);
        if let Some(tab) = self.active_tab_for(&path, cx) {
            tab.update(cx, |editor, cx| editor.reveal_char(char_ix, cx));
        }
    }

    /// Focuses this workspace's active editor (after switching project tabs).
    pub fn focus_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_active(window, cx);
    }

    fn drop_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let mut outside = Vec::new();
        for path in paths {
            if path.is_file() && path.starts_with(self.project.root()) {
                self.open_file(path, window, cx);
            } else {
                outside.push(path.clone());
            }
        }
        if !outside.is_empty() {
            // After this update: opening may need to update this window too.
            cx.defer(move |cx| crate::open_paths::open(outside, cx));
        }
    }

    pub fn project_root(&self) -> &Path {
        self.project.root()
    }

    pub fn project_name(&self) -> String {
        self.project.name()
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active) {
            Some(tab) => window.focus(&tab.focus_handle(cx)),
            None => window.focus(&self.focus_handle),
        }
    }

    pub(crate) fn begin_task(&mut self, label: impl Into<String>, cx: &mut Context<Self>) -> u64 {
        let id = self.next_task;
        self.next_task += 1;
        self.tasks.push((id, label.into()));
        cx.notify();
        id
    }

    pub(crate) fn end_task(&mut self, id: u64, cx: &mut Context<Self>) {
        self.tasks.retain(|(t, _)| *t != id);
        cx.notify();
    }

    pub(crate) fn save_all(&mut self, cx: &mut Context<Self>) {
        for tab in self.tabs.clone() {
            tab.update(cx, |editor, cx| editor.save_now(cx));
        }
    }

    fn render_diff_tab(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let diff = self.diff.as_ref()?;
        let title = diff.read(cx).tab_title();
        let active = self.diff_active;
        Some(
            div()
                .id("diff-tab")
                .flex()
                .items_center()
                .gap_1p5()
                .pl_3()
                .pr_1p5()
                .h_full()
                .border_r_1()
                .border_color(theme::border())
                .when(active, |d| d.bg(theme::tab_active()).text_color(theme::accent()))
                .when(!active, |d| d.text_color(theme::muted()).hover(|d| d.bg(theme::hover())))
                .child("⇄")
                .child(title)
                .child(
                    div()
                        .id("diff-tab-close")
                        .px_1()
                        .rounded_sm()
                        .text_color(theme::muted())
                        .hover(|d| d.bg(theme::hover()))
                        .child("×")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.diff = None;
                            this.diff_active = false;
                            this.focus_active(window, cx);
                            cx.notify();
                        })),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.diff_active = true;
                    if let Some(diff) = &this.diff {
                        window.focus(&diff.focus_handle(cx));
                    }
                    cx.notify();
                })),
        )
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.diff_active = false;
        self.table_active = None;
        if ix != self.active
            && crate::config::Settings::load_cached().auto_save != crate::config::AutoSave::Off
            && let Some(previous) = self.tabs.get(self.active).cloned()
        {
            previous.update(cx, |editor, cx| editor.save_now(cx));
        }
        self.active = ix;
        if let Some(tab) = self.tabs.get(ix) {
            window.focus(&tab.focus_handle(cx));
            // Follow the active editor in the project tree.
            if crate::config::Settings::load_cached().select_opened_file
                && let Some(path) = tab.read(cx).buffer.path().map(|p| p.to_path_buf())
            {
                self.project.reveal(&path);
                self.rows = self.project.rows();
                self.selected_path = Some(path);
            }
        }
        self.save_session(cx);
        cx.notify();
    }

    fn close_tab_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.remember_closed(ix, cx);
        self.tabs.remove(ix);
        let next = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() && self.pane_count() > 1 {
            self.drop_empty_pane(window, cx);
        } else if self.tabs.is_empty() {
            window.focus(&self.focus_handle);
            cx.notify();
        } else {
            self.activate(next, window, cx);
        }
        self.save_session(cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_at(self.active, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + 1) % self.tabs.len(), window, cx);
        }
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let len = self.tabs.len();
            self.activate((self.active + len - 1) % len, window, cx);
        }
    }

    /// Only the visible rows are built (a fully expanded vendor/ has thousands).
    fn render_project_tree(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .key_context("ProjectTree")
            .track_focus(&self.tree_nav.focus)
            .on_key_down(cx.listener(Self::tree_key_down))
            .on_action(cx.listener(Self::tree_up))
            .on_action(cx.listener(Self::tree_down))
            .on_action(cx.listener(Self::tree_open))
            .on_action(cx.listener(Self::tree_reveal))
            .on_action(cx.listener(Self::tree_close))
            .on_action(cx.listener(Self::tree_collapse))
            .on_action(cx.listener(Self::tree_expand))
            .on_action(cx.listener(Self::tree_search))
            .on_action(cx.listener(Self::tree_cancel))
            // A remote file dropped on the tree is downloaded to its mapped local path.
            .drag_over::<remote_panel::DraggedRemote>(|d, _, _, _| d.bg(theme::selection()))
            .on_drop(cx.listener(|this, dragged: &remote_panel::DraggedRemote, window, cx| {
                this.download_dropped(dragged.clone(), window, cx)
            }))
            .children(self.render_tree_search(cx))
            .child(
                gpui::uniform_list(
                    "project-tree",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        // The open file is the same for every row of this batch, so it is read
                        // once here instead of once per row per frame.
                        let current = this.tab_path(this.active, cx);
                        range.filter_map(|ix| this.tree_row(ix, current.as_deref(), cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(self.tree_nav.scroll.clone())
                .flex_1()
                .pb_2(),
            )
    }

    fn tree_row(
        &self,
        ix: usize,
        current: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let row = self.rows.get(ix)?;
        let selected = self.selected_path.as_deref() == Some(row.entry.path.as_path());
        let icon = file_icon(&row.entry.name, row.entry.is_dir, row.expanded);
        let matching = self.tree_row_matches(ix, cx);
        // The file in the editor keeps a mark of its own, so the tree says where you are
        // even after the selection moved to another row.
        let current = current.is_some_and(|path| path == row.entry.path);
        Some(div()
            .id(ix)
            .mx_1()
            .pl(px(6. + 12. * row.depth as f32))
            .pr_2()
            .h(px(24.))
            .flex()
            .items_center()
            .gap_1p5()
            .rounded_md()
            .text_color(theme::ui_text())
            .when(current, |d| d.border_l_2().border_color(theme::accent()))
            .when(selected, |d| d.bg(theme::active_row()))
            .when(!selected, |d| d.hover(|d| d.bg(theme::hover())))
            .child(div().w(px(12.)).flex_none().flex().justify_center().when(row.entry.is_dir, |d| {
                d.child(crate::icons::icon(
                    if row.expanded { crate::icons::Icon::chevron_down } else { crate::icons::Icon::chevron_right },
                    11.,
                    theme::muted(),
                ))
            }))
            .child(div().w(px(16.)).flex_none().flex().justify_center().child(icon))
            .child(div().overflow_hidden().whitespace_nowrap().child(SharedString::from(row.entry.name.clone())))
            .when(matching, |d| d.text_color(theme::accent()))
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                window.focus(&this.tree_nav.focus);
                this.click_row(ix, event.click_count(), window, cx)
            }))
            .on_mouse_down(MouseButton::Right, {
                let path = row.entry.path.clone();
                let is_dir = row.entry.is_dir;
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    this.selected_path = Some(path.clone());
                    this.open_tree_menu(path.clone(), is_dir, event.position, cx);
                })
            })
            // Drag a row (or a folder) onto the Remote panel to upload it.
            .on_drag(remote_panel::DraggedPaths(vec![row.entry.path.clone()]), {
                let name = row.entry.name.clone();
                move |_, _, _, cx| cx.new(|_| remote_panel::PathDrag(name.clone()))
            })
        )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let buffer = &tab.read(cx).buffer;
            let title: SharedString = buffer.title().into();
            let drag_title = title.clone();
            let dirty = buffer.is_dirty();
            let icon = file_icon(&buffer.title(), false, false);
            let active = ix == self.active;
            let pinned = buffer.path().is_some_and(|p| self.pinned.contains(p));
            div()
                .id(("tab", ix))
                .group("tab")
                .flex()
                .items_center()
                .gap_1p5()
                .pl_3()
                .pr_1p5()
                .h_full()
                .border_r_1()
                .border_color(theme::border())
                .when(active, |d| d.bg(theme::tab_active()).text_color(theme::ui_text()))
                .when(!active, |d| d.text_color(theme::muted()).hover(|d| d.bg(theme::hover())))
                .when(pinned, |d| d.child(div().text_size(px(9.)).text_color(theme::accent()).child("◆")))
                .child(icon)
                .child(title)
                .child(
                    div()
                        .id(("close", ix))
                        .w(px(16.))
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .text_color(theme::muted())
                        .hover(|d| d.bg(theme::hover()).text_color(theme::ui_text()))
                        // A dot for unsaved changes; the close button shows on hover.
                        .when(dirty, |d| d.child(div().group_hover("tab", |d| d.hidden()).child("●")))
                        .child(
                            div()
                                .when(dirty, |d| d.hidden().group_hover("tab", |d| d.block()))
                                .when(!dirty && !active, |d| d.invisible().group_hover("tab", |d| d.visible()))
                                .child("×"),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| this.close_tab_at(ix, window, cx))),
                )
                // Drag a tab onto another one to put it there; the drop target shows the gap.
                .on_drag(DraggedTab(ix), move |_, _, _, cx| cx.new(|_| TabDrag(drag_title.clone())))
                .drag_over::<DraggedTab>(|style, _, _, _| style.bg(theme::selection()))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| this.move_tab(dragged.0, ix, cx)))
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                // Middle click closes, the way every browser and editor does it.
                .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| this.close_tab_at(ix, window, cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| this.open_tab_menu(ix, event.position, cx)))
        });
        div()
            .flex()
            .flex_none()
            .h(px(32.))
            .w_full()
            .items_center()
            .bg(theme::panel_bg())
            .border_b_1()
            .border_color(theme::border())
            .text_size(px(13.))
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_x_scroll()
                    .children(tabs)
                    .children(self.render_diff_tab(cx))
                    .children(self.render_table_tabs(cx)),
            )
            // The SFTP chip rides at the right of the tab bar while an SFTP file is open.
            .when_some(self.render_remote_chip(cx), |d, chip| d.child(div().flex_none().pr_2().child(chip)))
    }

    /// The status bar's line-ending cell: rewrite the buffer with the other ending, the way
    /// an editor's separator menu does. The buffer stays modified until the file is saved.
    fn toggle_line_endings(&mut self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).cloned() else { return };
        let text = tab.read(cx).buffer.text();
        let target = if tab.read(cx).buffer.line_ending() == "CRLF" {
            text.replace("\r\n", "\n")
        } else {
            text.replace('\n', "\r\n")
        };
        tab.update(cx, |view, cx| view.replace_all_text(&target, cx));
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let info: SharedString = match self.tabs.get(self.active) {
            Some(tab) => {
                let buffer = &tab.read(cx).buffer;
                let (line, col) = buffer.char_to_line_col(buffer.selection.head);
                let lang = buffer.lang().name();
                let indent = match buffer.indent_unit() {
                    "\t" => crate::i18n::tr("Tab").to_string(),
                    unit => crate::i18n::trf("Spaces: {}", &[&unit.chars().count().to_string()]),
                };
                format!("{}:{}    {indent}    UTF-8    {lang}", line + 1, col + 1).into()
            }
            None => "".into(),
        };
        // The line ending the file will be written with, and the one a click switches to.
        let eol = self
            .tabs
            .get(self.active)
            .map(|tab| tab.read(cx).buffer.line_ending())
            .map(|eol| (eol, if eol == "CRLF" { "LF" } else { "CRLF" }));
        div()
            .flex()
            .flex_none()
            .justify_between()
            .items_center()
            .px_3()
            .h(px(26.))
            .bg(theme::panel_bg())
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(12.))
            .text_color(theme::muted())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .children(self.render_branch_widget(cx))
                    .child(SharedString::from(self.breadcrumb(cx).unwrap_or_else(|| self.project.name())))
                    .child(
                        div()
                            .id("status-terminal")
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|d| d.bg(theme::hover()).text_color(theme::ui_text()))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(crate::icons::icon(crate::icons::Icon::terminal, 12., theme::muted()))
                            .child("Terminal")
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal(&terminal_panel::ToggleTerminal, window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .children(self.tasks.first().map(|(_, label)| {
                        let more = if self.tasks.len() > 1 {
                            format!(" (+{})", self.tasks.len() - 1)
                        } else {
                            String::new()
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_color(theme::accent())
                            .child(crate::icons::icon(crate::icons::Icon::refresh, 12., theme::accent()))
                            .child(format!("{label}{more}"))
                    }))
                    .when(self.tasks.is_empty(), |d| {
                        d.child(SharedString::from(self.index_status()))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when_some(eol, |d, (current, other)| {
                        d.child(
                            div()
                                .id("status-eol")
                                .px_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|d| d.bg(theme::hover()).text_color(theme::ui_text()))
                                .tooltip(layout::tooltip(crate::i18n::trf("Switch to {} line endings", &[other])))
                                .child(current)
                                .on_click(cx.listener(Self::toggle_line_endings)),
                        )
                    })
                    .child(info)
                    .children(self.project_facts(cx).into_iter().map(|fact| div().child(fact)))
                    .child(
                        div()
                            .id("reindex")
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|d| d.bg(theme::hover()).text_color(theme::ui_text()))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(crate::icons::icon(crate::icons::Icon::refresh, 12., theme::muted()))
                            .child("Reindex")
                            .on_click(cx.listener(|this, _, _, cx| {
                                // Rebuild the code index and the cached file list.
                                this.files_cache = None;
                                this.rescan(cx);
                            })),
                    ),
            )
    }
}

/// The icon element for a file or folder, coloured by file type.
pub(crate) fn file_icon(name: &str, is_dir: bool, expanded: bool) -> gpui::Svg {
    use crate::icons::{Icon, icon};
    if is_dir {
        return icon(if expanded { Icon::folder_open } else { Icon::folder }, 15., theme::muted());
    }
    let (kind, color) = crate::icons::for_file(name);
    let color = if kind == Icon::file { theme::muted() } else { color };
    icon(kind, 15., color)
}

impl Workspace {
    fn index_status(&self) -> String {
        let framework = if self.intel.is_laravel() {
            "Laravel · "
        } else {
            ""
        };
        if self.intel.is_ready() {
            format!("{framework}{} classes indexed", self.intel.class_count())
        } else {
            format!("{framework}Indexing…")
        }
    }

    /// Font size is a settings value, so every zoom step is persisted and the settings dialog and
    /// the welcome screen show the new size.
    pub(crate) fn change_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = size.clamp(8., 32.);
        let mut settings = crate::config::Settings::load();
        if (size - settings.editor_font_size).abs() < f32::EPSILON {
            return;
        }
        settings.editor_font_size = size;
        settings.save();
        theme::set_editor_font_size(size, cx);
    }

    fn increase_font_size(&mut self, _: &IncreaseFontSize, _: &mut Window, cx: &mut Context<Self>) {
        let size = crate::config::Settings::load().editor_font_size + 1.;
        self.change_font_size(size, cx);
    }

    fn decrease_font_size(&mut self, _: &DecreaseFontSize, _: &mut Window, cx: &mut Context<Self>) {
        let size = crate::config::Settings::load().editor_font_size - 1.;
        self.change_font_size(size, cx);
    }

    fn reset_font_size(&mut self, _: &ResetFontSize, _: &mut Window, cx: &mut Context<Self>) {
        self.change_font_size(crate::config::Settings::default().editor_font_size, cx);
    }
}

impl Workspace {
    /// Structure of the active PHP file, cached per buffer version.
    fn active_structure(&self, cx: &gpui::App) -> Option<std::rc::Rc<Vec<crate::structure::StructItem>>> {
        let buffer = &self.tabs.get(self.active)?.read(cx).buffer;
        let path = buffer.path()?.to_path_buf();
        if !path.to_string_lossy().ends_with(".php") || path.to_string_lossy().ends_with(".blade.php") {
            return None;
        }
        let version = buffer.version();
        if let Some((p, v, items)) = self.structure.borrow().as_ref()
            && *p == path
            && *v == version
        {
            return Some(items.clone());
        }
        let items = std::rc::Rc::new(crate::structure::outline(&buffer.text()));
        *self.structure.borrow_mut() = Some((path, version, items.clone()));
        Some(items)
    }

    fn render_structure(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items = self.active_structure(cx).unwrap_or_default();
        let caret = self.tabs.get(self.active).map(|t| {
            let buffer = &t.read(cx).buffer;
            buffer.char_to_byte(buffer.selection.head)
        });
        // The innermost item at or before the caret is highlighted.
        let current = caret.and_then(|c| items.iter().rposition(|i| i.range.start <= c));
        let empty = items.is_empty();
        let rows = items.iter().enumerate().map(|(ix, item)| {
            let start = item.range.start;
            div()
                .id(("structure", ix))
                .mx_1()
                .pl(px(8. + 14. * item.depth as f32))
                .pr_2()
                .h(px(24.))
                .flex()
                .items_center()
                .gap_1p5()
                .rounded_md()
                .cursor_pointer()
                .text_color(theme::ui_text())
                .when(Some(ix) == current, |d| d.bg(theme::active_row()))
                .hover(|d| d.bg(theme::hover()))
                .child(div().w(px(16.)).flex_none().text_color(theme::syntax(php_syntax::Highlight::Keyword)).child(item.icon))
                .child(div().overflow_hidden().whitespace_nowrap().child(SharedString::from(item.name.clone())))
                .child(div().flex_1())
                .child(div().text_size(px(11.)).text_color(theme::muted()).child(SharedString::from(item.detail.clone())))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(tab) = this.tabs.get(this.active).cloned() {
                        tab.update(cx, |editor, cx| editor.reveal_byte(start, cx));
                        window.focus(&tab.focus_handle(cx));
                    }
                }))
        });
        div()
            .id("structure-list")
            .flex_1()
            .overflow_y_scroll()
            .pb_2()
            .text_size(px(13.))
            .when(empty, |d| d.child(div().p_3().text_color(theme::muted()).child("Open a PHP file to see its structure.")))
            .children(rows.collect::<Vec<_>>())
    }

    fn render_modules(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let root = self.project.root().to_path_buf();
        let modules = crate::modules::list(&root);
        let empty = modules.is_empty();
        let rows = modules.into_iter().enumerate().map(|(ix, module)| {
            let (dot, label) = match module.enabled {
                Some(true) => (theme::success(), "Enabled"),
                Some(false) => (theme::error(), "Disabled"),
                None => (theme::muted(), "Not set"),
            };
            let name = module.name.clone();
            let path = module.path.clone();
            let enabled = module.enabled == Some(true);
            let root = root.clone();
            div()
                .id(("module", ix))
                .mx_1()
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .hover(|d| d.bg(theme::hover()))
                .child(div().size(px(8.)).flex_none().rounded_full().bg(dot))
                .child(
                    div()
                        .id(("module-name", ix))
                        .flex_1()
                        .min_w(px(0.))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .child(div().text_color(theme::ui_text()).child(SharedString::from(module.name.clone())))
                        .when(!module.description.is_empty(), |d| {
                            d.child(div().text_size(px(11.)).text_color(theme::muted()).overflow_hidden().whitespace_nowrap().child(SharedString::from(module.description.clone())))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // Show the module in the project tree.
                            this.project.reveal(&path.join("module.json"));
                            if !this.project.is_expanded(&path) {
                                this.project.toggle(&path);
                            }
                            this.rows = this.project.rows();
                            this.selected_path = Some(path.clone());
                            this.layout.show(layout::ToolWindow::Project);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id(("module-toggle", ix))
                        .px_2()
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .rounded_md()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(gpui::white())
                        .bg(dot)
                        .child(label)
                        .tooltip(layout::tooltip(if enabled { "Click to disable (module:disable)" } else { "Click to enable (module:enable)" }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(err) = crate::modules::set_enabled(&root, &name, !enabled) {
                                this.output = Some(tools::Output { title: "Modules".into(), text: err.to_string(), running: false, ok: false });
                            }
                            cx.notify();
                        })),
                )
        });
        div()
            .id("modules-panel")
            .flex_1()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .pt_2()
                    .child(
                        div()
                            .id("modules-new")
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .h(px(22.))
                            .rounded_md()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(theme::link())
                            .hover(|d| d.bg(theme::hover()))
                            .child("+")
                            .child(crate::i18n::tr("New Module…"))
                            .on_click(cx.listener(|this, _, window, cx| this.new_module(&tools::NewModule, window, cx))),
                    )
                    .child(div().flex_1()),
            )
            .child(
                div()
                    .id("modules-list")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .py_1()
                    .text_size(px(13.))
                    .when(empty, |d| {
                        d.child(div().p_3().text_color(theme::muted()).child(crate::i18n::tr("No modules in Modules/ yet — create one with New Module…")))
                    })
                    .children(rows.collect::<Vec<_>>()),
            )
    }

    /// Opens (or focuses) a database table editor tab.
    pub(crate) fn open_table_tab(&mut self, source: laravel::datasource::DataSource, password: String, table: String, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.tables.iter().position(|t| {
            let t = t.read(cx);
            !t.is_console() && t.table == table && t.source_name() == source.name
        });
        let ix = match existing {
            Some(ix) => ix,
            None => {
                let root = self.project.root().to_path_buf();
                let view = cx.new(|cx| crate::table_view::TableView::new(root, source, password, table, cx));
                self.tables.push(view);
                self.tables.len() - 1
            }
        };
        self.diff_active = false;
        self.table_active = Some(ix);
        if let Some(view) = self.tables.get(ix) {
            let focus = view.read(cx).focus_target(cx);
            window.focus(&focus);
        }
        cx.notify();
    }

    /// Opens a SQL console on `source` as an editor tab.
    pub(crate) fn open_console_tab(&mut self, source: laravel::datasource::DataSource, password: String, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.project.root().to_path_buf();
        let intel = self.intel.clone();
        let workspace = cx.entity().downgrade();
        let view = cx.new(|cx| crate::table_view::TableView::console(root, source, password, intel, workspace, cx));
        self.tables.push(view.clone());
        self.diff_active = false;
        self.table_active = Some(self.tables.len() - 1);
        let focus = view.read(cx).focus_target(cx);
        window.focus(&focus);
        cx.notify();
    }

    fn render_table_tabs(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        self.tables
            .iter()
            .enumerate()
            .map(|(ix, view)| {
                let active = self.table_active == Some(ix);
                div()
                    .id(("table-tab", ix))
                    .group("table-tab")
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .pl_3()
                    .pr_1p5()
                    .h_full()
                    .border_r_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme::tab_active()).text_color(theme::ui_text()))
                    .when(!active, |d| d.text_color(theme::muted()).hover(|d| d.bg(theme::hover())))
                    .child(if view.read(cx).is_console() {
                        crate::icons::icon(crate::icons::Icon::terminal, 14., theme::syntax(php_syntax::Highlight::Keyword))
                    } else {
                        crate::icons::icon(crate::icons::Icon::database, 14., theme::syntax(php_syntax::Highlight::Type))
                    })
                    .child(SharedString::from(view.read(cx).title()))
                    .child(
                        div()
                            .id(("table-tab-close", ix))
                            .px_1()
                            .rounded_sm()
                            .text_color(theme::muted())
                            .hover(|d| d.bg(theme::hover()).text_color(theme::ui_text()))
                            .child("×")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.tables.remove(ix);
                                this.table_active = match this.table_active {
                                    Some(a) if a == ix => None,
                                    Some(a) if a > ix => Some(a - 1),
                                    other => other,
                                };
                                if this.table_active.is_none() {
                                    this.focus_active(window, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.diff_active = false;
                        this.table_active = Some(ix);
                        if let Some(view) = this.tables.get(ix) {
                            let focus = view.read(cx).focus_target(cx);
                            window.focus(&focus);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// `Laravel 11.31.0`, `PHP 8.4.1`, `4 spaces` for the status bar.
    fn project_facts(&self, cx: &gpui::App) -> Vec<String> {
        let root = self.project.root();
        let mut facts = Vec::new();
        if self.intel.is_laravel()
            && let Some(version) = crate::project_info::laravel_version(root)
        {
            facts.push(format!("Laravel {version}"));
        }
        if let Some(version) = crate::project_info::php_version() {
            facts.push(format!("PHP {version}"));
        }
        if let Some(path) = self.tabs.get(self.active).and_then(|t| t.read(cx).buffer.path().map(|p| p.to_path_buf()))
            && let Some(indent) = crate::project_info::editorconfig_indent(root, &path)
        {
            facts.push(format!("EditorConfig: {indent}"));
        }
        facts
    }

    /// `app › Models › User.php › User › posts()` for the status bar.
    fn breadcrumb(&self, cx: &gpui::App) -> Option<String> {
        let buffer = &self.tabs.get(self.active)?.read(cx).buffer;
        let path = buffer.path()?;
        let relative = path.strip_prefix(self.project.root()).unwrap_or(path);
        let mut parts: Vec<String> = relative.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        if buffer.is_php() {
            let offset = buffer.char_to_byte(buffer.selection.head);
            parts.extend(crate::structure::scope_at(&buffer.text(), offset));
        }
        Some(parts.join(" › "))
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.table_active.and_then(|ix| self.tables.get(ix)).cloned();
        let editor = match (self.diff.as_ref().filter(|_| self.diff_active), self.tabs.get(self.active)) {
            _ if table.is_some() => div().flex_1().overflow_hidden().children(table),
            (Some(diff), _) => div().flex_1().overflow_hidden().child(diff.clone()),
            (None, Some(tab)) => div().flex_1().overflow_hidden().child(tab.clone()),
            (None, None) => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .bg(theme::editor_bg())
                .text_color(theme::muted())
                .child(crate::i18n::tr("Open a file in the project tree"))
                .child(crate::i18n::tr("⌘W close the tab · ⌃Tab next tab · ⌘S save")),
        };
        div()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            // The window default text colour is black; every panel that does not set its own
            // takes this one instead.
            .text_color(theme::ui_text())
            // Files dropped from Finder / Explorer open in the editor; folders open as projects.
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| this.drop_paths(paths.paths(), window, cx)))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::increase_font_size))
            .on_action(cx.listener(Self::decrease_font_size))
            .on_action(cx.listener(Self::reset_font_size))
            .on_action(cx.listener(Self::reopen_closed_tab))
            .on_action(cx.listener(Self::toggle_pin_tab))
            .on_action(cx.listener(Self::close_tabs_left))
            .on_action(cx.listener(Self::close_tabs_right))
            .on_action(cx.listener(Self::close_unmodified_tabs))
            .on_action(cx.listener(Self::close_all_but_pinned))
            .on_action(cx.listener(Self::close_other_tabs))
            .on_action(cx.listener(Self::close_all_tabs))
            .on_action(cx.listener(Self::show_bookmarks))
            .on_action(cx.listener(Self::show_problems))
            .on_action(cx.listener(Self::inspect_code))
            .on_action(cx.listener(Self::show_todo))
            .on_action(cx.listener(Self::compare_with_revision))
            .on_action(cx.listener(Self::compare_with_clipboard))
            .on_action(cx.listener(Self::compare_branches_prompt))
            .on_action(cx.listener(Self::resolve_conflicts))
            .on_action(cx.listener(Self::mark_resolved))
            .on_action(cx.listener(Self::git_interactive_rebase))
            .on_action(cx.listener(Self::git_cherry_pick))
            .on_action(cx.listener(Self::git_revert_commit))
            .on_action(cx.listener(Self::git_undo_commit))
            .on_action(cx.listener(Self::git_rebase_continue))
            .on_action(cx.listener(Self::git_rebase_skip))
            .on_action(cx.listener(Self::git_rebase_abort))
            .on_action(cx.listener(Self::git_shelve))
            .on_action(cx.listener(Self::git_shelf))
            .on_action(cx.listener(Self::convert_curl_to_http))
            .on_action(cx.listener(Self::copy_as_curl))
            .on_action(cx.listener(Self::import_postman))
            .on_action(cx.listener(Self::import_openapi))
            .on_action(cx.listener(Self::show_http_history))
            .on_action(cx.listener(Self::show_test_results))
            .on_action(cx.listener(Self::rerun_failed_tests))
            .on_action(cx.listener(Self::run_with_coverage))
            .on_action(cx.listener(Self::hide_coverage))
            .on_action(cx.listener(Self::composer_install))
            .on_action(cx.listener(Self::composer_update))
            .on_action(cx.listener(Self::composer_require))
            .on_action(cx.listener(Self::composer_remove))
            .on_action(cx.listener(Self::composer_dump_autoload))
            .on_action(cx.listener(Self::composer_validate))
            .on_action(cx.listener(Self::composer_outdated))
            .on_action(cx.listener(Self::composer_dependencies))
            .on_action(cx.listener(Self::php_interpreter))
            .on_action(cx.listener(Self::toggle_auto_upload))
            .on_action(cx.listener(Self::toggle_debug_listen))
            .on_action(cx.listener(Self::debug_resume))
            .on_action(cx.listener(Self::debug_step_over))
            .on_action(cx.listener(Self::debug_step_into))
            .on_action(cx.listener(Self::debug_step_out))
            .on_action(cx.listener(Self::debug_stop))
            .on_action(cx.listener(Self::debug_evaluate))
            .on_action(cx.listener(Self::debug_watch_add))
            .on_action(cx.listener(Self::debug_context))
            .on_action(cx.listener(Self::go_to_bookmark_0))
            .on_action(cx.listener(Self::go_to_bookmark_1))
            .on_action(cx.listener(Self::go_to_bookmark_2))
            .on_action(cx.listener(Self::go_to_bookmark_3))
            .on_action(cx.listener(Self::go_to_bookmark_4))
            .on_action(cx.listener(Self::go_to_bookmark_5))
            .on_action(cx.listener(Self::go_to_bookmark_6))
            .on_action(cx.listener(Self::go_to_bookmark_7))
            .on_action(cx.listener(Self::go_to_bookmark_8))
            .on_action(cx.listener(Self::go_to_bookmark_9))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::navigate_back))
            .on_action(cx.listener(Self::open_make))
            .on_action(cx.listener(Self::open_artisan))
            .on_action(cx.listener(Self::open_route_search))
            .on_action(cx.listener(Self::new_model))
            .on_action(cx.listener(Self::new_pivot_table))
            .on_action(cx.listener(Self::new_module))
            .on_action(cx.listener(Self::open_crash_log))
            .on_action(cx.listener(Self::toggle_laravel_menu))
            .on_action(cx.listener(Self::open_laravel_settings))
            .on_action(cx.listener(Self::generate_helper_code))
            .on_action(cx.listener(Self::remove_model_phpdocs))
            .on_action(cx.listener(Self::model_from_table))
            .on_action(cx.listener(Self::find_unused_views))
            .on_action(cx.listener(Self::open_keymap))
            .on_action(cx.listener(Self::open_themes))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::show_project))
            .on_action(cx.listener(Self::show_local_history))
            .on_action(cx.listener(Self::sync_push))
            .on_action(cx.listener(Self::sync_pull))
            .on_action(cx.listener(Self::show_commit))
            .on_action(cx.listener(Self::toggle_git_log))
            .on_action(cx.listener(Self::open_branches))
            .on_action(cx.listener(Self::open_projects))
            .on_action(cx.listener(Self::about))
            .on_action(cx.listener(Self::new_project))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(Self::close_project))
            .on_action(cx.listener(Self::reload_all))
            .on_action(cx.listener(Self::reindex))
            .on_action(cx.listener(Self::save_all_action))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::toggle_agent))
            .on_action(cx.listener(Self::toggle_structure))
            .on_action(cx.listener(Self::window_layouts))
            .on_action(cx.listener(Self::split_right))
            .on_action(cx.listener(Self::unsplit_pane))
            .on_action(cx.listener(Self::focus_next_pane))
            .on_action(cx.listener(Self::run_sql))
            .on_action(cx.listener(Self::upload_to_server))
            .on_action(cx.listener(Self::upload_pick))
            .on_action(cx.listener(Self::download_pick))
            .on_action(cx.listener(Self::download_selected_action))
            .on_action(cx.listener(Self::rename_selected_action))
            .on_action(cx.listener(Self::delete_selected_action))
            .on_action(cx.listener(Self::compare_selected_action))
            .on_action(cx.listener(Self::run_http_request))
            .on_action(cx.listener(Self::new_http_request))
            .on_action(cx.listener(Self::run_sql_file))
            .on_action(cx.listener(Self::explain_sql))
            .on_action(cx.listener(Self::git_fetch))
            .on_action(cx.listener(Self::git_merge))
            .on_action(cx.listener(Self::git_rebase))
            .on_action(cx.listener(Self::git_new_branch))
            .on_action(cx.listener(Self::git_new_tag))
            .on_action(cx.listener(Self::git_reset_head))
            .on_action(cx.listener(Self::git_new_worktree))
            .on_action(cx.listener(Self::git_worktrees))
            .on_action(cx.listener(Self::git_stash))
            .on_action(cx.listener(Self::git_unstash))
            .on_action(cx.listener(Self::git_create_patch))
            .on_action(cx.listener(Self::git_apply_patch))
            .on_action(cx.listener(Self::git_manage_remotes))
            .on_action(cx.listener(Self::git_add_remote))
            .on_action(cx.listener(Self::git_open_on_github))
            .on_action(cx.listener(Self::git_create_pull_request))
            .on_action(cx.listener(Self::git_pull_requests))
            .on_action(cx.listener(Self::git_open_on_gitlab))
            .on_action(cx.listener(Self::git_clone))
            .on_action(cx.listener(Self::vcs_operations))
            .on_action(cx.listener(Self::download_from_server))
            .on_action(cx.listener(Self::new_agent_chat))
            .on_action(cx.listener(Self::new_terminal))
            .on_action(cx.listener(Self::close_terminal))
            .on_action(cx.listener(Self::run_popup))
            .on_action(cx.listener(Self::run_anything))
            .on_action(cx.listener(Self::run_last))
            .on_action(cx.listener(Self::run_context))
            .on_action(cx.listener(Self::stop_run))
            .on_action(cx.listener(Self::edit_run_configurations))
            .on_action(cx.listener(Self::commit_changes))
            .on_action(cx.listener(Self::commit_and_push))
            .on_action(cx.listener(Self::git_pull))
            .on_action(cx.listener(Self::git_push))
            .on_action(cx.listener(Self::toggle_prefs_menu))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::replace_in_files))
            .on_action(cx.listener(Self::structural_search))
            .on_action(cx.listener(Self::search_everywhere))
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(Self::go_to_file))
            .on_action(cx.listener(Self::go_to_class))
            .on_action(cx.listener(Self::go_to_symbol))
            .on_action(cx.listener(Self::recent_files))
            .on_action(cx.listener(Self::go_to_line))
            .on_modifiers_changed(cx.listener(Self::on_modifiers))
            .capture_key_down(cx.listener(|this, _: &gpui::KeyDownEvent, _, _| this.on_any_key()))
            .on_action(cx.listener(Self::close_output))
            .on_drag_move(cx.listener(Self::on_resize))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(theme::ui_font())
            .bg(theme::editor_bg())
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_stripe(layout::Side::Left, cx))
                    .children(self.render_side(layout::Side::Left, cx))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child({
                                // Split editor: the focused pane plus the others, left to right.
                                let focused = self.focused_pane;
                                let focused_pane = div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .when(focused > 0, |d| d.border_l_1().border_color(theme::border_strong()))
                                    .child(self.render_tabs(cx))
                                    .children(self.render_http_bar(cx))
                                    .children(self.render_sql_bar(cx))
                                    .child(editor)
                                    .into_any_element();
                                let mut row: Vec<gpui::AnyElement> = (0..self.pane_count()).filter(|i| *i != focused).map(|i| (i, self.render_other_pane(i, cx))).collect::<Vec<_>>().into_iter().map(|(_, e)| e).collect();
                                row.insert(focused, focused_pane);
                                div().flex_1().min_h(px(0.)).flex().children(row)
                            })
                            .children(self.render_http_response(cx))
                            .children(self.render_output(cx))
                            .child(
                                div()
                                    .flex()
                                    .w_full()
                                    .flex_none()
                                    .children(self.render_side(layout::Side::Bottom, cx))
                                    .children(self.render_side(layout::Side::BottomRight, cx)),
                            ),
                    )
                    .children(self.render_side(layout::Side::Right, cx))
                    .child(self.render_stripe(layout::Side::Right, cx)),
            )
            .child(self.render_status(cx))
            .children(self.render_context_menu(cx))
            .children(self.render_modal(cx))
    }
}
