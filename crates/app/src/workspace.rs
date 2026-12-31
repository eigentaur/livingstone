//! A connection window: header, table sidebar, tabs (tables and SQL editors).

use std::collections::HashMap;

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, ResizableState, Selectable as _, Sizable as _, h_flex, h_resizable, resizable_panel, v_flex, v_resizable};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

use crate::links::{FkLink, FollowLink};
use crate::query_tab::QueryTab;
use crate::table_tab::{self, DetailLoaded, NeedsAttention, OpenStructure, TableTab};
use crate::ui;
use crate::history::History;
use crate::palette::{Entry, Palette, PaletteEvent, Pick};
use gpui_kit::component::input::{MoveDown, MoveUp};
use crate::{DeleteSaved, DuplicateSaved, OpenSaved, RenameSaved, SaveQuery};
use gpui_kit::component::WindowExt as _;
use crate::mac_menu::{MacContextMenu as _, Menu};
use crate::{FocusTables, FocusQueries, FocusTab, FocusRecord};
use crate::{CloseTab, Disconnect, GoBack, GoForward, NextTab, PrevTab, SidebarDown, SidebarOpen, SidebarUp, StrayDown, StrayUp, NextField, PrevField, NewQuery, OpenPalette, ShowConnections, ShowContent, ShowDdl, ShowStructure, ToggleFullScreen, ToggleSidebar};

#[derive(Clone, Copy)]
enum Section {
    Tables,
    Queries,
}

impl Section {
    fn pref_key(self) -> &'static str {
        match self {
            Section::Tables => "sidebar_tables_open",
            Section::Queries => "sidebar_queries_open",
        }
    }
}

/// A sidebar section's header: a chevron and title that open or close it, its count,
/// and one action at the right (refresh, new).
fn sidebar_header(
    id: &'static str,
    // The title and the shortcut that jumps there (its hint badge).
    (title, hint): (&'static str, &'static str),
    count: usize,
    open: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    actions: impl IntoIterator<Item = Button>,
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let chevron = if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" };
    h_flex()
        .flex_none()
        .h(px(30.))
        .pl_2()
        .pr_1p5()
        .gap_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(muted)
        .child(
            h_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .gap_1()
                .cursor_pointer()
                .child(Icon::empty().path(chevron).size_3())
                .child(title)
                .when(count > 0, |h| h.child(div().font_weight(FontWeight::NORMAL).child(count.to_string())))
                .children(ui::hint(hint, cx))
                .on_click(toggle),
        )
        // Buttons default to an arrow; these icon buttons read as links, so point.
        .children(actions.into_iter().map(|b| b.cursor_pointer()))
}

#[derive(Clone)]
enum TabItem {
    Table(Entity<TableTab>),
    Query(Entity<QueryTab>),
}

impl TabItem {
    fn title(&self, cx: &App) -> SharedString {
        match self {
            TabItem::Table(t) => {
                let t = t.read(cx);
                let pending = t.pending_count(cx);
                if pending > 0 { format!("{} •", t.title()).into() } else { t.title() }
            }
            TabItem::Query(q) => {
                let q = q.read(cx);
                if q.is_dirty(cx) { format!("{} •", q.title).into() } else { q.title.clone() }
            }
        }
    }

    fn view(&self) -> AnyView {
        match self {
            TabItem::Table(t) => t.clone().into(),
            TabItem::Query(q) => q.clone().into(),
        }
    }

    fn id(&self) -> EntityId {
        match self {
            TabItem::Table(t) => t.entity_id(),
            TabItem::Query(q) => q.entity_id(),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            TabItem::Table(t) => t.read(cx).focus_handle(cx).focus(window, cx),
            TabItem::Query(q) => q.read(cx).focus_handle(cx).focus(window, cx),
        }
    }
}

/// Where a pane is, seen from the one with the keyboard.
#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

pub struct Workspace {
    session: Session,
    profile: ConnectionProfile,
    catalog: Vec<SchemaSummary>,
    catalog_error: Option<DbError>,
    /// Details of tables opened before, so reopening one shows it at once.
    details: HashMap<TableRef, std::sync::Arc<TableDetail>>,
    loading: bool,
    /// Working out the table sizes; dropping it stops that.
    sizes: Option<Task<()>>,
    filter: Entity<InputState>,
    tabs: Vec<TabItem>,
    active: usize,
    queries: usize,
    sidebar_visible: bool,
    /// Sidebar | content split; kept so the sidebar's width survives hiding it.
    split: Entity<ResizableState>,
    /// Tabs | record view. Rebuilt when the shared record width ([`ui::record_width`])
    /// differs from `record_width`, the width it was built at.
    record_split: Entity<ResizableState>,
    record_width: Pixels,
    _record_sub: Option<Subscription>,
    /// The ⌘K palette while it is open, with its subscription.
    palette: Option<(Entity<Palette>, Subscription)>,
    /// Tabs in the order they were visited; ⌘[ / ⌘] step through it.
    history: History<EntityId>,
    /// Sidebar keyboard: the list's focus, the highlighted table, and its scroll.
    sidebar_focus: FocusHandle,
    /// Everything in the sidebar (table list, filter, queries), to tell whether
    /// it has the keyboard.
    sidebar_area: FocusHandle,
    /// The window's own focus, so shortcuts (⌘B, ⌘T, …) still arrive when
    /// nothing else has the keyboard.
    focus: FocusHandle,
    cursor: Option<TableRef>,
    sidebar_scroll: ScrollHandle,
    /// The saved-queries list's keyboard focus and highlighted query.
    queries_focus: FocusHandle,
    /// The sidebar section ⌥⌘→ left (0 Tables, 1 Queries): ⌥⌘← goes back to it.
    last_side: usize,
    query_cursor: Option<SavedQueryId>,
    /// Saved queries (all connections; this window shows its own), their file, the
    /// tables | saved-queries split, the query a right-click menu is for, and the
    /// inline rename in progress.
    saved: SavedQueries,
    saved_store: SavedQueryStore,
    side_split: Entity<ResizableState>,
    /// Sidebar sections shown open (each folds down to its header).
    tables_open: bool,
    queries_open: bool,
    menu_query: Option<SavedQueryId>,
    /// Tabs closed in this window, the last one last (⇧⌘T).
    closed: Vec<ClosedTab>,
    /// Writes the open queries once typing pauses.
    keep_task: Option<Task<()>>,
    renaming: Option<(Rename, Entity<InputState>, Subscription)>,
    /// Query folders shown folded (by name; all start open).
    closed_folders: std::collections::HashSet<String>,
    /// Agents' read-only connection (src/agent.rs), opened on their first query.
    #[cfg(not(target_family = "wasm"))]
    agent_console: Option<db::Console>,
    _subs: Vec<Subscription>,
}

/// The smallest a database window gets.
const MIN_W: f32 = 1080.;
const MIN_H: f32 = 600.;
/// The narrowest a tab gets beside its record.
const MIN_TAB_W: f32 = 480.;

/// What ⇧⌘T needs to open a closed tab again.
enum ClosedTab {
    Query(db::OpenQuery),
    /// The table, and the filter it came with when a link opened it.
    Table(TableRef, Option<String>),
}

/// The open workspaces, for ⌘Q to ask about.
#[derive(Default)]
struct Workspaces(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);
impl Global for Workspaces {}

/// ⌘Q. Asks first when something would be lost, in the (first) window that has it.
pub fn quit(cx: &mut App) {
    // The key that asked is still being handled in its window.
    cx.defer(|cx| {
        let open: Vec<_> = cx.default_global::<Workspaces>().0.iter().filter_map(|(h, w)| Some((*h, w.upgrade()?))).collect();
        let mut lost = Vec::new();
        let mut unsaved = Vec::new();
        let mut ask_in = None;
        for (handle, w) in open {
            let Ok(mine) = handle.update(cx, |_, window, cx| w.update(cx, |w, cx| w.unsaved(window, cx))) else { continue };
            if !mine.is_empty() {
                ask_in.get_or_insert(handle);
                lost.extend(mine);
                unsaved.extend(w.read(cx).unsaved_tabs(cx).into_iter().map(|t| (handle, t)));
            }
        }
        let Some(handle) = ask_in else { return cx.quit() };
        let asked = handle.update(cx, |_, window, cx| {
            if !ui::background() {
                window.activate_window();
            }
            ask_save("Save changes before quitting?", Lost { lines: lost, ..Default::default() }, unsaved, "Quit Anyway", window, cx, |_, cx| cx.quit());
        });
        if asked.is_err() {
            cx.quit();
        }
    });
}

/// What isn't saved yet: "2 cells edited", the first of them, and how many more.
#[derive(Default)]
struct Lost {
    summary: Option<String>,
    lines: Vec<ui::AskLine>,
    more: usize,
}

/// The line about a query tab whose transaction is open.
fn rolled_back(what: String) -> ui::AskLine {
    ui::AskLine { mark: None, what, was: None, now: "open transaction, will be rolled back".into() }
}

/// "This would be lost: …", with Cancel as the default (Return and Esc).
fn ask_discard(title: &'static str, lost: Vec<ui::AskLine>, go_ahead: &'static str, window: &mut Window, cx: &mut App, then: impl Fn(&mut Window, &mut App) + 'static) {
    // Asked again (⌘Q twice): the first one is still up.
    if window.has_active_dialog(cx) {
        return;
    }
    let then = std::rc::Rc::new(then);
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let then = then.clone();
        ui::dialog_style(alert, cx).title(title).description(ui::ask_lines(&lost, 0, cx)).footer(
            // Go Back first, so it has the keyboard, yet at the right, where a Mac has it.
            // Not "Cancel": that could be the transaction.
            ui::dialog_buttons(cx)
                .child(ui::dialog_button("go-back", "Go Back").primary().on_click(|_, window, cx| window.close_dialog(cx)))
                .child(ui::dialog_button("discard", go_ahead).outline().on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    then(window, cx);
                })),
        )
    });
}

/// "Save changes?", with Save as the default (Return), Discard and Keep Editing (Esc).
/// `then` goes ahead, after everything in `unsaved` is saved or right away. Without
/// changes to save, only an open transaction can be lost: [`ask_discard`].
fn ask_save(
    title: impl Into<SharedString>,
    lost: Lost,
    unsaved: Vec<(AnyWindowHandle, Entity<TableTab>)>,
    go_ahead: &'static str,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&mut Window, &mut App) + 'static,
) {
    if unsaved.is_empty() {
        return ask_discard("An open transaction will be lost", lost.lines, go_ahead, window, cx, then);
    }
    // Asked again (⌘Q twice): the first one is still up.
    if window.has_active_dialog(cx) {
        return;
    }
    let (title, then) = (title.into(), std::rc::Rc::new(then));
    let save = {
        let then = then.clone();
        std::rc::Rc::new(move |_: &mut Window, cx: &mut App| {
            let left = std::rc::Rc::new(std::cell::Cell::new(unsaved.len()));
            for (handle, tab) in unsaved.clone() {
                let (left, then) = (left.clone(), then.clone());
                // Later: this window is being updated, and may be one of them.
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let done = move |window: &mut Window, cx: &mut App| {
                            left.set(left.get() - 1);
                            if left.get() == 0 {
                                then(window, cx);
                            }
                        };
                        tab.update(cx, |t, cx| t.save_then(Box::new(done), window, cx));
                    });
                });
            }
        })
    };
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let (then, save, on_return) = (then.clone(), save.clone(), save.clone());
        ui::dialog_style(alert, cx)
            .title(title.clone())
            .description(v_flex().gap_1().children(lost.summary.clone()).when(!lost.lines.is_empty(), |d| d.child(ui::ask_lines(&lost.lines, lost.more, cx))))
            .on_ok(move |_, window, cx| {
                on_return(window, cx);
                true
            })
            .footer(
                // Save first, so it has the keyboard, yet at the right, where a Mac has it.
                ui::dialog_buttons(cx)
                    .child(ui::dialog_button("save", "Save").primary().on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        save(window, cx);
                    }))
                    .child(ui::dialog_button("keep-editing", "Keep Editing").outline().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(ui::dialog_gap())
                    .child(ui::dialog_button("discard", "Discard").outline().on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        then(window, cx);
                    })),
            )
    });
}

/// What the sidebar's inline name field is renaming.
#[derive(Clone, PartialEq)]
enum Rename {
    Query(SavedQueryId),
    Folder(String),
}

/// A saved query being dragged onto a folder (or out of one).
#[derive(Clone)]
struct DraggedQuery {
    id: SavedQueryId,
    name: SharedString,
}

impl Render for DraggedQuery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(ui::RADIUS)
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .text_sm()
            .child(self.name.clone())
    }
}


pub fn open(session: Session, profile: ConnectionProfile, cx: &mut App) {
    let title = format!("Livingstone — {}", profile.name);
    let mut options = ui::window_options(title, 1280., 820., cx);
    // Below this the toolbars no longer fit.
    options.window_min_size = Some(size(px(MIN_W), px(MIN_H)));
    // Development aid: LIVINGSTONE_SIZE=900x600 opens that big.
    if let Some((w, h)) = crate::dev_var("LIVINGSTONE_SIZE").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))) {
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx)));
    }
    // As big, where, and full screen or not, as the last connection window was.
    if let Some(bounds) = ui::saved_workspace_bounds(cx) {
        options.window_bounds = Some(bounds);
    }
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| Workspace::new(session, profile, window, cx));
        ui::show_window(window);
        view
    });
    cx.spawn(async move |cx| {
        if let Ok((handle, _)) = opened.await {
            cx.update(|cx| ui::snap_when_ready(handle, "workspace", cx));
            // Development aid: LIVINGSTONE_DOUBLE_CLICK=x,y double-clicks there (window points).
            if let Some((x, y)) = crate::dev_var("LIVINGSTONE_DOUBLE_CLICK").ok().and_then(|v| {
                let (x, y) = v.split_once(',')?;
                Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
            }) {
                cx.background_executor().timer(std::time::Duration::from_millis(1200)).await;
                let _ = handle.update(cx, |_, window, cx| {
                    let position = point(px(x), px(y));
                    window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers: Modifiers::default() }), cx);
                    for click_count in [1, 2] {
                        let down = MouseDownEvent { button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count, first_mouse: false };
                        window.dispatch_event(PlatformInput::MouseDown(down), cx);
                        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count }), cx);
                    }
                });
            }
            // Development aid: LIVINGSTONE_TAPS="4000:900,620 500:640,300" clicks at those points
            // (window points), each that many ms after the one before (alongside LIVINGSTONE_KEYS).
            if let Ok(taps) = crate::dev_var("LIVINGSTONE_TAPS") {
                cx.spawn(async move |cx| {
                    for tap in taps.split_whitespace() {
                        let Some((ms, x, y)) = tap.split_once(':').and_then(|(ms, at)| {
                            let (x, y) = at.split_once(',')?;
                            Some((ms.parse::<u64>().ok()?, x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
                        }) else {
                            continue;
                        };
                        cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                        let _ = handle.update(cx, |_, window, cx| {
                            // A covered window hasn't drawn since the last change.
                            window.refresh();
                            window.draw(cx).clear(cx);
                            let (position, modifiers) = (point(px(x), px(y)), Modifiers::default());
                            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
                            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false }), cx);
                            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count: 1 }), cx);
                        });
                    }
                })
                .detach();
            }
            // Development aid: LIVINGSTONE_RIGHT_CLICK=x,y right-clicks there (window points).
            if let Some((x, y)) = crate::dev_var("LIVINGSTONE_RIGHT_CLICK").ok().and_then(|v| {
                let (x, y) = v.split_once(',')?;
                Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
            }) {
                cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
                let _ = handle.update(cx, |_, window, cx| {
                    let position = point(px(x), px(y));
                    let down = MouseDownEvent { button: MouseButton::Right, position, modifiers: Modifiers::default(), click_count: 1, first_mouse: false };
                    window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers: Modifiers::default() }), cx);
                    window.dispatch_event(PlatformInput::MouseDown(down), cx);
                    window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Right, position, modifiers: Modifiers::default(), click_count: 1 }), cx);
                });
            }
            // Development aid: LIVINGSTONE_KEYS="ctrl-cmd-f cmd-b" types these keystrokes
            // into the workspace window once it is up (traced with LIVINGSTONE_TRACE);
            // "+500" between them waits 500 ms.
            if let Ok(keys) = crate::dev_var("LIVINGSTONE_KEYS") {
                let keys: &'static str = Box::leak(keys.into_boxed_str());
                let delay = crate::dev_var("LIVINGSTONE_KEYS_DELAY").ok().and_then(|d| d.parse().ok()).unwrap_or(600);
                cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
                // "+500" waits that many ms before the next key.
                for key in keys.split_whitespace() {
                    if let Some(ms) = key.strip_prefix('+').and_then(|m| m.parse::<u64>().ok()) {
                        cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                        continue;
                    }
                    // "drag@420,150:420,190" presses at the first point and lets go at the other.
                    if let Some((a, b)) = key.strip_prefix("drag@").and_then(|p| {
                        let at = |p: &str| p.split_once(',').and_then(|(x, y)| Some(point(px(x.parse::<f32>().ok()?), px(y.parse::<f32>().ok()?))));
                        let (a, b) = p.split_once(':')?;
                        Some((at(a)?, at(b)?))
                    }) {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear(cx);
                            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: a, pressed_button: None, modifiers }), cx);
                            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button, position: a, modifiers, click_count: 1, first_mouse: false }), cx);
                            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position: b, pressed_button: Some(button), modifiers }), cx);
                            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position: b, modifiers, click_count: 1 }), cx);
                        });
                        continue;
                    }
                    // "click@420,150" is a left click there, through the same path as
                    // a real one, "double-click@420,150" two, and
                    // "shift-click@420,150" one with ⇧.
                    let (key, clicks) = match key.strip_prefix("double-") {
                        Some(click) => (click, 2),
                        None => (key, 1),
                    };
                    let (key, modifiers) = match key.strip_prefix("shift-") {
                        Some(click) if click.starts_with("click@") => (click, Modifiers::shift()),
                        _ => (key, Modifiers::default()),
                    };
                    if let Some((x, y)) = key.strip_prefix("click@").and_then(|p| p.split_once(',')).and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))) {
                        let _ = handle.update(cx, |_, window, cx| {
                            let position = point(px(x), px(y));
                            // A covered window hasn't drawn since the last change.
                            window.refresh();
                            window.draw(cx).clear(cx);
                            window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
                            for click_count in 1..=clicks {
                                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count, first_mouse: false }), cx);
                                window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count }), cx);
                            }
                            crate::trace(&format!("click {x},{y}"));
                        });
                        continue;
                    }
                    let _ = handle.update(cx, |_, window, cx| {
                        if let Ok(k) = gpui_kit::Keystroke::parse(key) {
                            let handled = window.dispatch_keystroke(k, cx);
                            crate::trace(&format!("key {key}: handled={handled}"));
                        }
                    });
                }
            }
        }
    })
    .detach();
}

/// Where a connection goes, in a few words.
fn place(target: &Target) -> String {
    match target {
        Target::Postgres(t) => format!("{}:{} / {}", t.host, t.port, t.database),
        Target::Sqlite(t) => crate::connections::file_location(t),
    }
}

impl Workspace {
    fn new(session: Session, profile: ConnectionProfile, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Appearance › System: follow the Mac when it turns dark or light.
        cx.observe_window_appearance(window, |_, _, cx| ui::follow_system_appearance(cx)).detach();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables…"));
        // Typing resets the highlight to the first match; Enter opens it.
        let sub = cx.subscribe_in(&filter, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.cursor = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.open_cursor(window, cx),
            _ => {}
        });
        let mut this = Self {
            session,
            profile,
            catalog: Vec::new(),
            catalog_error: None,
            details: Default::default(),
            loading: false,
            sizes: None,
            filter,
            tabs: Vec::new(),
            active: 0,
            queries: 0,
            // Development aid: LIVINGSTONE_SIDEBAR=hidden starts with the sidebar hidden.
            sidebar_visible: crate::dev_var("LIVINGSTONE_SIDEBAR").as_deref() != Ok("hidden"),
            split: cx.new(|_| ResizableState::default()),
            record_split: cx.new(|_| ResizableState::default()),
            record_width: px(0.),
            _record_sub: None,
            palette: None,
            history: History::new(),
            sidebar_focus: cx.focus_handle(),
            sidebar_area: cx.focus_handle(),
            focus: cx.focus_handle(),
            cursor: None,
            sidebar_scroll: ScrollHandle::new(),
            queries_focus: cx.focus_handle(),
            last_side: 0,
            query_cursor: None,
            saved: SavedQueries::default(),
            #[cfg(not(target_family = "wasm"))]
            saved_store: SavedQueryStore::beside(crate::connections::config_store().path()),
            #[cfg(target_family = "wasm")]
            saved_store: crate::web::saved_store(),
            side_split: cx.new(|_| ResizableState::default()),
            tables_open: ui::pref_bool(Section::Tables.pref_key()).unwrap_or(true),
            queries_open: ui::pref_bool(Section::Queries.pref_key()).unwrap_or(true),
            menu_query: None,
            closed: Vec::new(),
            keep_task: None,
            renaming: None,
            closed_folders: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            agent_console: None,
            _subs: vec![
                sub,
                // Remember the window's size, place and full-screen state for next time.
                cx.observe_window_bounds(window, |_, window, _| ui::save_workspace_bounds(window.window_bounds())),
            ],
        };
        this.load_catalog(cx);
        match this.saved_store.load() {
            Ok(s) => this.saved = s,
            Err(e) => ui::notify_error(&e, window, cx),
        }
        this.keep_open_queries(window, cx);
        // Development aid: LIVINGSTONE_OPEN="orders,schema.table,query,saved:Name,customers?id = 15" opens tabs on launch.
        if let Ok(spec) = crate::dev_var("LIVINGSTONE_OPEN") {
            for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if item == "query" {
                    this.new_query(window, cx);
                } else if let Some(name) = item.strip_prefix("saved:") {
                    let id = this.saved.for_connection(this.profile.id).into_iter().find(|q| q.name == name).map(|q| q.id);
                    if let Some(id) = id {
                        this.open_saved(id, window, cx);
                    }
                } else if let Some((table, where_sql)) = item.split_once('?') {
                    let table = match table.split_once('.') {
                        Some((schema, name)) => TableRef::new(Some(schema), name),
                        None => TableRef::new(None, table),
                    };
                    this.open_link(FkLink { table, where_sql: where_sql.to_owned() }, window, cx);
                } else {
                    let table = match item.split_once('.') {
                        Some((schema, name)) => TableRef::new(Some(schema), name),
                        None => TableRef::new(None, item),
                    };
                    this.open_table(table, None, window, cx);
                }
            }
        }
        // Development aid: LIVINGSTONE_PALETTE=<query> opens ⌘K once the table list is in.
        if let Ok(query) = crate::dev_var("LIVINGSTONE_PALETTE") {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(1200)).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.open_palette(window, cx);
                    if let Some((p, _)) = &this.palette {
                        p.update(cx, |p, cx| p.set_query(query, window, cx));
                    }
                });
            })
            .detach();
        }
        // The keyboard starts in the table list: ↑/↓ and Enter browse tables, ⌘R
        // refreshes them.
        this.sidebar_focus.focus(window, cx);
        #[cfg(not(target_family = "wasm"))]
        crate::agent::register(window.window_handle(), cx.entity().downgrade(), cx);
        this
    }

    /// Open the query tabs left open last time, and from now on keep what is open:
    /// as it is typed, when the window closes and when the app quits.
    fn keep_open_queries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match crate::open_queries::take(&self.saved_store, self.profile.id, cx.entity_id(), cx) {
            Ok(open) => {
                for q in open {
                    self.restore_query(q, window, cx);
                }
            }
            Err(e) => ui::notify_error(&e, window, cx),
        }
        let handle = window.window_handle();
        let weak = cx.entity().downgrade();
        let all = &mut cx.default_global::<Workspaces>().0;
        all.retain(|(_, w)| w.upgrade().is_some());
        all.push((handle, weak.clone()));
        // The red close button.
        window.on_window_should_close(cx, move |window, cx| {
            let Some(this) = weak.upgrade() else { return true };
            this.update(cx, |this, cx| {
                this.write_open_queries(cx);
                let lost = this.unsaved(window, cx);
                let nothing = lost.is_empty();
                if !nothing {
                    let handle = window.window_handle();
                    let unsaved = this.unsaved_tabs(cx).into_iter().map(|t| (handle, t)).collect();
                    ask_save("Save changes before closing?", Lost { lines: lost, ..Default::default() }, unsaved, "Close Anyway", window, cx, |window, _| window.remove_window());
                }
                nothing
            })
        });
        let id = cx.entity_id();
        self._subs.push(cx.on_release(move |_, cx| crate::open_queries::release(id, cx)));
        self._subs.push(cx.on_app_quit(|this, cx| {
            this.write_open_queries(cx);
            async {}
        }));
    }

    fn write_open_queries(&self, cx: &mut Context<Self>) {
        let open = self.tabs.iter().filter_map(|t| if let TabItem::Query(q) = t { q.read(cx).snapshot(self.profile.id, cx) } else { None }).collect();
        if let Err(e) = crate::open_queries::keep(&self.saved_store, cx.entity_id(), open, cx) {
            eprintln!("open queries: {e}");
        }
    }

    /// Soon, once typing pauses.
    fn keep_soon(&mut self, cx: &mut Context<Self>) {
        self.keep_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(700)).await;
            let _ = this.update(cx, |this, cx| this.write_open_queries(cx));
        }));
    }

    fn restore_query(&mut self, q: db::OpenQuery, window: &mut Window, cx: &mut Context<Self>) {
        // Its saved query is open already: that tab.
        if let Some((ix, _)) = q.saved.and_then(|id| self.tab_of_saved(id, cx)) {
            return self.activate(ix, window, cx);
        }
        let saved = q.saved.and_then(|id| self.saved.get(id)).map(|s| (s.name.clone(), s.sql.clone()));
        // "Query 3" is taken: the next new one is 4.
        let taken = q.title.strip_prefix("Query ").and_then(|n| n.parse().ok()).unwrap_or(0);
        self.new_query(window, cx);
        self.queries = (self.queries - 1).max(taken);
        if let Some(TabItem::Query(tab)) = self.tabs.last() {
            tab.update(cx, |t, cx| t.restore(q, saved, window, cx));
        }
    }

    /// ⇧⌘T: the last closed tab again.
    fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.closed.pop() {
            Some(ClosedTab::Query(q)) => self.restore_query(q, window, cx),
            Some(ClosedTab::Table(table, None)) => self.open_table(table, None, window, cx),
            Some(ClosedTab::Table(table, filter)) => self.add_table_tab(table, None, filter, window, cx),
            None => {}
        }
    }

    /// What closing this window would lose, a line each. (Queries aren't: they are
    /// there again next time.)
    fn unsaved(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<ui::AskLine> {
        for t in &self.tabs {
            if let TabItem::Table(t) = t {
                t.update(cx, |t, cx| t.settle_edit(window, cx));
            }
        }
        self.tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Table(t) => {
                    let t = t.read(cx);
                    t.changes_summary(cx).map(|now| ui::AskLine { mark: None, what: t.table.name.clone(), was: None, now })
                }
                TabItem::Query(q) => {
                    let q = q.read(cx);
                    q.in_transaction().then(|| rolled_back(q.title.to_string()))
                }
            })
            .collect()
    }

    /// The table tabs with changes to save.
    fn unsaved_tabs(&self, cx: &App) -> Vec<Entity<TableTab>> {
        self.tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Table(t) => t.read(cx).changes_summary(cx).map(|_| t.clone()),
                TabItem::Query(_) => None,
            })
            .collect()
    }

    fn load_catalog(&mut self, cx: &mut Context<Self>) {
        crate::trace("load catalog");
        self.loading = true;
        let reply = self.session.catalog();
        cx.spawn(async move |this, cx| {
            let r = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match r {
                    Ok(c) => {
                        crate::trace_once("catalog loaded");
                        let old = std::mem::replace(&mut this.catalog, c);
                        this.catalog_error = None;
                        this.details.clear();
                        // SQLite's sizes come later: until then, the ones shown before.
                        let old: HashMap<TableRef, u64> = old.into_iter().flat_map(|s| s.relations).filter_map(|r| Some((r.table, r.size_bytes?))).collect();
                        for r in this.catalog.iter_mut().flat_map(|s| &mut s.relations) {
                            r.size_bytes = r.size_bytes.or_else(|| old.get(&r.table).copied());
                        }
                        this.load_sizes(cx);
                    }
                    Err(e) => this.catalog_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Table sizes that take a while to work out (SQLite reads the whole file), filled
    /// in behind the list. Best effort: without them the list just shows no size.
    fn load_sizes(&mut self, cx: &mut Context<Self>) {
        self.sizes = self.session.table_sizes().map(|sizes| {
            cx.spawn(async move |this, cx| {
                let Ok(sizes) = sizes.await else { return };
                let _ = this.update(cx, |this, cx| {
                    crate::trace_once("sizes loaded");
                    let sizes: HashMap<TableRef, u64> = sizes.into_iter().collect();
                    for r in this.catalog.iter_mut().flat_map(|s| &mut s.relations) {
                        r.size_bytes = sizes.get(&r.table).copied();
                    }
                    cx.notify();
                });
            })
        });
    }

    fn open_table(&mut self, table: TableRef, estimate: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.tabs.iter().position(|t| matches!(t, TabItem::Table(e) if e.read(cx).table == table && !e.read(cx).is_linked()));
        match existing {
            Some(ix) => self.activate(ix, window, cx),
            None => self.add_table_tab(table, estimate, None, window, cx),
        }
    }

    /// Follow a foreign key: always a new tab, right after the current one.
    fn open_link(&mut self, link: FkLink, window: &mut Window, cx: &mut Context<Self>) {
        self.add_table_tab(link.table, None, Some(link.where_sql), window, cx);
    }

    fn add_table_tab(&mut self, table: TableRef, estimate: Option<u64>, initial_where: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let linked = initial_where.is_some();
        let cached = self.details.get(&table).cloned();
        let connection = self.profile.id;
        let tab = cx.new(|cx| TableTab::new(session, connection, table, estimate, initial_where, cached.is_some(), window, cx));
        if let Some(detail) = cached {
            tab.update(cx, |t, cx| t.set_detail(detail, window, cx));
        }
        self._subs.push(cx.subscribe(&tab, |this, _, ev: &DetailLoaded, _| {
            this.details.insert(ev.0.table.clone(), ev.0.clone());
        }));
        self._subs.push(cx.observe(&tab, |_, _, cx| cx.notify()));
        self._subs.push(cx.subscribe_in(&tab, window, |this, _, ev: &FollowLink, window, cx| this.open_link(ev.0.clone(), window, cx)));
        self._subs.push(cx.subscribe_in(&tab, window, |this, tab, _: &NeedsAttention, window, cx| {
            if let Some(ix) = this.tabs.iter().position(|t| t.id() == tab.entity_id()).filter(|&ix| ix != this.active) {
                this.activate(ix, window, cx);
            }
        }));
        self._subs.push(cx.subscribe_in(&tab, window, |this, _, ev: &OpenStructure, window, cx| {
            this.open_table(ev.0.clone(), None, window, cx);
            if let Some(TabItem::Table(t)) = this.tabs.get(this.active) {
                t.clone().update(cx, |t, cx| t.show_structure(window, cx));
            }
        }));
        let ix = if linked && !self.tabs.is_empty() { (self.active + 1).min(self.tabs.len()) } else { self.tabs.len() };
        self.tabs.insert(ix, TabItem::Table(tab));
        self.activate(ix, window, cx);
    }

    fn new_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queries += 1;
        let title: SharedString = format!("Query {}", self.queries).into();
        let session = self.session.clone();
        let tab = cx.new(|cx| QueryTab::new(&session, title, window, cx));
        // Its title shows "•" while a saved query has unsaved changes.
        self._subs.push(cx.observe(&tab, |this, _, cx| {
            this.keep_soon(cx);
            cx.notify();
        }));
        // Renamed there.
        self._subs.push(cx.subscribe_in(&tab, window, |this, tab, crate::query_tab::QueryRenamed(name): &crate::query_tab::QueryRenamed, window, cx| {
            this.rename_query_tab(tab, name.clone(), window, cx);
        }));
        self.tabs.push(TabItem::Query(tab));
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn persist_saved(&self, window: &mut Window, cx: &mut App) {
        if let Err(e) = self.saved_store.save(&self.saved) {
            ui::notify_error(&e, window, cx);
        }
    }

    /// The open query tab holding a saved query, if any.
    fn tab_of_saved(&self, id: SavedQueryId, cx: &App) -> Option<(usize, Entity<QueryTab>)> {
        self.tabs.iter().enumerate().find_map(|(ix, t)| match t {
            TabItem::Query(q) if q.read(cx).saved == Some(id) => Some((ix, q.clone())),
            _ => None,
        })
    }

    /// ⌘S / Save in a query tab. The first save adds it to Saved Queries (named after
    /// the tab) and starts renaming it there; later saves update its SQL.
    fn save_active_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabItem::Query(tab)) = self.tabs.get(self.active) else { return };
        let tab = tab.clone();
        let (sql, saved, title, named) = {
            let t = tab.read(cx);
            (t.sql(cx), t.saved.filter(|id| self.saved.get(*id).is_some()), t.title.to_string(), t.named)
        };
        match saved {
            Some(id) => {
                let name = match self.saved.get_mut(id) {
                    Some(q) => {
                        q.sql = sql.clone();
                        q.name.clone()
                    }
                    None => return,
                };
                self.persist_saved(window, cx);
                tab.update(cx, |t, cx| t.mark_saved(id, name.clone(), sql, cx));
                ui::notify_ok(format!("Saved “{name}”"), window, cx);
            }
            None => {
                let name = self.saved.unique_name(self.profile.id, &title);
                let id = SavedQueryId::new();
                self.saved.upsert(SavedQuery { id, connection: self.profile.id, name: name.clone(), sql: sql.clone(), folder: None });
                self.persist_saved(window, cx);
                tab.update(cx, |t, cx| t.mark_saved(id, name.clone(), sql, cx));
                // Already named in its toolbar: just saved. Otherwise name it in the list.
                if named {
                    ui::notify_ok(format!("Saved “{name}”"), window, cx);
                } else {
                    self.start_rename(id, window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Click in Saved Queries: switch to its tab, or open it in a new one.
    fn open_saved(&mut self, id: SavedQueryId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((ix, _)) = self.tab_of_saved(id, cx) {
            self.activate(ix, window, cx);
            return;
        }
        let Some(q) = self.saved.get(id).cloned() else { return };
        self.new_query(window, cx);
        if let Some(TabItem::Query(tab)) = self.tabs.last() {
            tab.update(cx, |t, cx| t.load_saved(id, q.name, q.sql, window, cx));
        }
    }

    fn start_rename(&mut self, id: SavedQueryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.saved.get(id).map(|q| q.name.clone()) else { return };
        self.begin_rename(Rename::Query(id), name, window, cx);
    }

    fn begin_rename(&mut self, target: Rename, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.queries_open = true;
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(window, cx);
            }
        });
        self.renaming = Some((target, input, sub));
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((target, input, _sub)) = self.renaming.take() else { return };
        let name = input.read(cx).value().trim().to_owned();
        let id = match target {
            Rename::Query(id) => id,
            Rename::Folder(old) => {
                // A blank or taken name leaves the folder as it was.
                if name != old && self.saved.rename_folder(self.profile.id, &old, &name) {
                    if self.closed_folders.remove(&old) {
                        self.closed_folders.insert(name);
                    }
                    self.persist_saved(window, cx);
                }
                cx.notify();
                return;
            }
        };
        self.rename_saved(id, name, window, cx);
        cx.notify();
    }

    /// Rename a saved query, and its open tab. A blank or unchanged name does nothing.
    fn rename_saved(&mut self, id: SavedQueryId, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if !name.is_empty()
            && let Some(q) = self.saved.get_mut(id)
            && q.name != name
        {
            q.name = name.clone();
            self.persist_saved(window, cx);
            if let Some((_, tab)) = self.tab_of_saved(id, cx) {
                tab.update(cx, |t, cx| {
                    t.title = name.into();
                    cx.notify();
                });
            }
        }
    }

    /// A query renamed in its toolbar: a saved one is renamed in Saved Queries too;
    /// an unsaved one keeps the name for when it's saved.
    fn rename_query_tab(&mut self, tab: &Entity<QueryTab>, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let saved = tab.read(cx).saved.filter(|id| self.saved.get(*id).is_some());
        tab.update(cx, |t, _| t.named = true);
        match saved {
            Some(id) => self.rename_saved(id, name, window, cx),
            None => tab.update(cx, |t, cx| {
                t.title = name.into();
                cx.notify();
            }),
        }
        cx.notify();
    }

    fn duplicate_saved(&mut self, id: SavedQueryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.saved.get(id).cloned() else { return };
        let name = self.saved.unique_name(self.profile.id, &format!("{} copy", q.name));
        let copy = SavedQueryId::new();
        self.saved.upsert(SavedQuery { id: copy, name, ..q });
        self.persist_saved(window, cx);
        self.start_rename(copy, window, cx);
    }

    /// A new, empty folder, named in place. With `query`, that query is filed in it.
    fn new_folder(&mut self, query: Option<SavedQueryId>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.saved.new_folder(self.profile.id, "New Folder");
        if let Some(id) = query {
            self.saved.move_query(id, Some(&name));
        }
        self.persist_saved(window, cx);
        self.begin_rename(Rename::Folder(name.clone()), name, window, cx);
    }

    fn move_saved(&mut self, id: SavedQueryId, folder: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.saved.get(id).is_some_and(|q| q.folder == folder) {
            return;
        }
        if let Some(f) = &folder {
            self.closed_folders.remove(f);
        }
        self.saved.move_query(id, folder.as_deref());
        self.persist_saved(window, cx);
        cx.notify();
    }

    /// No need to ask: its queries move to the top level, nothing is lost.
    fn delete_folder(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.saved.remove_folder(self.profile.id, name);
        self.closed_folders.remove(name);
        self.persist_saved(window, cx);
        cx.notify();
    }

    fn toggle_folder(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.closed_folders.remove(name) {
            self.closed_folders.insert(name.to_owned());
        }
        cx.notify();
    }

    /// Asks first. An open tab of it keeps its text, now as an unsaved query.
    fn confirm_delete_saved(&mut self, id: SavedQueryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.saved.get(id).map(|q| q.name.clone()) else { return };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let this = this.clone();
            let delete = std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.saved.remove(id);
                    this.persist_saved(window, cx);
                    if let Some((_, tab)) = this.tab_of_saved(id, cx) {
                        tab.update(cx, |t, cx| {
                            t.saved = None;
                            cx.notify();
                        });
                    }
                    cx.notify();
                });
            });
            let on_return = delete.clone();
            ui::dialog_style(alert, cx)
                .title(format!("Delete “{name}”?"))
                .description("It is removed from Saved Queries. A tab that has it open keeps its text.")
                .on_ok(move |_, window, cx| {
                    on_return(window, cx);
                    true
                })
                .footer(
                    ui::dialog_buttons(cx)
                        .child(ui::dialog_button("delete", "Delete").primary().on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            delete(window, cx);
                        }))
                        .child(ui::dialog_button("cancel", "Cancel").outline().on_click(|_, window, cx| window.close_dialog(cx))),
                )
        });
    }

    /// The bottom pane of the sidebar: this connection's saved queries, in
    /// folders (one level, folders first) then loose.
    fn render_saved(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let drop_bg: Hsla = crate::ui::picked_color(cx);
        let conn = self.profile.id;
        let open = match self.tabs.get(self.active) {
            Some(TabItem::Query(q)) => q.read(cx).saved,
            _ => None,
        };
        // With the keyboard in the list, the highlight is its cursor, as in Tables.
        let open = if self.queries_focus.is_focused(window) { self.query_cursor } else { open };
        let folders = self.saved.folders_for(conn);
        let count = self.saved.for_connection(conn).len();
        let mut rows: Vec<AnyElement> = Vec::new();
        for f in &folders {
            let queries = self.saved.in_folder(conn, Some(f));
            let shut = self.closed_folders.contains(f);
            rows.push(self.render_folder_row(f, queries.len(), shut, cx));
            if !shut {
                rows.extend(queries.into_iter().map(|q| self.render_query_row(q, true, open, &folders, cx)));
            }
        }
        rows.extend(self.saved.in_folder(conn, None).into_iter().map(|q| self.render_query_row(q, false, open, &folders, cx)));
        let ws = cx.entity().downgrade();
        v_flex()
            .size_full()
            .border_t_1()
            .border_color(border)
            .child(sidebar_header(
                "queries-header",
                ("QUERIES", "⌘2"),
                count,
                self.queries_open,
                cx.listener(|this, _, _, cx| this.toggle_section(Section::Queries, cx)),
                [
                    Button::new("new-folder")
                        .xsmall()
                        .ghost()
                        .icon(Icon::empty().path(crate::assets::FOLDER_PLUS_ICON))
                        .tooltip("New folder")
                        .on_click(cx.listener(|this, _, window, cx| this.new_folder(None, window, cx))),
                    Button::new("new-query")
                        .xsmall()
                        .ghost()
                        .icon(Icon::empty().path("icons/plus.svg"))
                        .tooltip_with_action("New query", &NewQuery, Some("Workspace"))
                        .on_click(cx.listener(|this, _, window, cx| this.new_query(window, cx))),
                ],
                cx,
            ))
            .when(self.queries_open, |v| v.child(
                v_flex()
                    .id("saved-queries")
                    .track_focus(&self.queries_focus)
                    .key_context("QueryList")
                    .on_action(cx.listener(|this, _: &SidebarUp, _, cx| this.move_query_cursor(-1, cx)))
                    .on_action(cx.listener(|this, _: &SidebarDown, _, cx| this.move_query_cursor(1, cx)))
                    .on_action(cx.listener(|this, _: &SidebarOpen, window, cx| {
                        if let Some(id) = this.query_cursor {
                            this.open_saved(id, window, cx);
                        }
                    }))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_1p5()
                    .pb_2()
                    .gap_px()
                    // Dropping on the list (not on a folder) files it at the top level.
                    .drag_over::<DraggedQuery>(move |s, _, _, _| s.bg(drop_bg.opacity(0.35)))
                    .on_drop(cx.listener(|this, d: &DraggedQuery, window, cx| this.move_saved(d.id, None, window, cx)))
                    .mac_menu(move |_, _| {
                        let ws = ws.clone();
                        Menu::new().item("New Folder", move |window, cx| {
                            let _ = ws.update(cx, |this, cx| this.new_folder(None, window, cx));
                        })
                    })
                    .children(rows)
                    .when(count == 0 && folders.is_empty(), |v| v.child(div().px_1p5().pt_1().text_xs().text_color(muted).child("None yet. In a query tab, press ⌘S to save it here."))),
            ))
    }

    fn render_folder_row(&self, name: &str, count: usize, shut: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some((_, input, _)) = self.renaming.as_ref().filter(|(r, _, _)| *r == Rename::Folder(name.to_owned())) {
            return div().px_1().child(Input::new(input).small()).into_any_element();
        }
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.sidebar_accent);
        let drop_bg: Hsla = crate::ui::picked_color(cx);
        let chevron = if shut { "icons/chevron-right.svg" } else { "icons/chevron-down.svg" };
        let ws = cx.entity().downgrade();
        let (n1, n2, n3) = (name.to_owned(), name.to_owned(), name.to_owned());
        h_flex()
            .id(SharedString::from(format!("folder-{name}")))
            .px_1()
            .h(px(26.))
            .gap_1()
            .rounded(ui::RADIUS)
            .cursor_pointer()
            .hover(|s| s.bg(hover))
            .child(Icon::empty().path(chevron).size_3().text_color(muted))
            .child(Icon::empty().path(crate::assets::FOLDER_ICON).size_3p5().text_color(muted))
            .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
            .when(shut && count > 0, |d| d.child(div().text_xs().text_color(muted).child(count.to_string())))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&n1, cx)))
            .drag_over::<DraggedQuery>(move |s, _, _, _| s.bg(drop_bg))
            .on_drop(cx.listener(move |this, d: &DraggedQuery, window, cx| this.move_saved(d.id, Some(n2.clone()), window, cx)))
            .mac_menu(move |_, _| {
                let (rename, delete) = (ws.clone(), ws.clone());
                let (r, d) = (n3.clone(), n3.clone());
                Menu::new()
                    .item("Rename", move |window, cx| {
                        let _ = rename.update(cx, |this, cx| this.begin_rename(Rename::Folder(r.clone()), r.clone(), window, cx));
                    })
                    .separator()
                    .item("Delete Folder", move |window, cx| {
                        let _ = delete.update(cx, |this, cx| this.delete_folder(&d, window, cx));
                    })
            })
            .into_any_element()
    }

    fn render_query_row(
        &self,
        q: &SavedQuery,
        indented: bool,
        open: Option<SavedQueryId>,
        folders: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = q.id;
        if let Some((_, input, _)) = self.renaming.as_ref().filter(|(r, _, _)| *r == Rename::Query(id)) {
            return div().px_1().when(indented, |d| d.pl(px(34.))).child(Input::new(input).small()).into_any_element();
        }
        let hover = cx.theme().sidebar_accent;
        let (accent, accent_fg): (Hsla, Hsla) = (cx.theme().primary, cx.theme().primary_foreground);
        let is_open = open == Some(id);
        let current = q.folder.clone();
        let elsewhere: Vec<String> = folders.iter().filter(|f| current.as_ref() != Some(*f)).cloned().collect();
        let ws = cx.entity().downgrade();
        let dragged = DraggedQuery { id, name: q.name.clone().into() };
        h_flex()
            .id(SharedString::from(format!("saved-{}", id.0)))
            .px_2()
            .when(indented, |d| d.pl(px(38.)))
            .h(px(26.))
            .rounded(ui::RADIUS)
            .cursor_pointer()
            .when(is_open, |d| d.bg(accent).text_color(accent_fg))
            .when(!is_open, |d| d.hover(|s| s.bg(hover)))
            .child(div().flex_1().truncate().child(q.name.clone()))
            .on_click(cx.listener(move |this, _, window, cx| this.open_saved(id, window, cx)))
            .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, _| this.menu_query = Some(id)))
            .mac_menu(move |_, _| {
                let mut menu = Menu::new()
                    .action("Open", OpenSaved)
                    .action("Rename", RenameSaved)
                    .action("Duplicate", DuplicateSaved)
                    .separator()
                    .label("Move to");
                let places = elsewhere.iter().cloned().map(Some).chain(current.is_some().then_some(None));
                for place in places {
                    let ws = ws.clone();
                    let label = place.clone().unwrap_or_else(|| "Top Level".into());
                    menu = menu.item(label, move |window, cx| {
                        let _ = ws.update(cx, |this, cx| this.move_saved(id, place.clone(), window, cx));
                    });
                }
                let ws = ws.clone();
                menu.item("New Folder…", move |window, cx| {
                    let _ = ws.update(cx, |this, cx| this.new_folder(Some(id), window, cx));
                })
                .separator()
                .action("Delete…", DeleteSaved)
            })
            .into_any_element()
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(ix, window, cx);
        if let Some(id) = self.tabs.get(self.active).map(TabItem::id) {
            self.history.visit(id);
        }
    }

    /// Next (+1) or previous (-1) tab in the tab bar, wrapping around at the ends.
    fn cycle_tab(&mut self, dir: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len() as isize;
        if n > 1 {
            self.activate((self.active as isize + dir).rem_euclid(n) as usize, window, cx);
        }
    }

    /// Switch tabs without touching the history (back/forward use this).
    fn show_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        if let Some(t) = self.tabs.get(self.active) {
            t.focus(window, cx);
        }
        cx.notify();
    }

    /// Back (-1) or forward (+1) to the nearest visited tab that is still open.
    fn navigate(&mut self, dir: isize, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.tabs.get(self.active).map(TabItem::id);
        let open: Vec<EntityId> = self.tabs.iter().map(TabItem::id).collect();
        let Some(id) = self.history.step(dir, current, |id| open.contains(&id)) else { return };
        if let Some(ix) = self.tabs.iter().position(|t| t.id() == id) {
            self.show_tab(ix, window, cx);
        }
    }

    /// Close this window and go back to Connections. Asks first when something would
    /// be lost.
    fn disconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.write_open_queries(cx);
        let lost = self.unsaved(window, cx);
        if lost.is_empty() {
            return Self::leave(window, cx);
        }
        let handle = window.window_handle();
        let unsaved = self.unsaved_tabs(cx).into_iter().map(|t| (handle, t)).collect();
        ask_save("Save changes before disconnecting?", Lost { lines: lost, ..Default::default() }, unsaved, "Disconnect Anyway", window, cx, Self::leave);
    }

    #[cfg_attr(target_family = "wasm", allow(unused_variables))]
    fn leave(window: &mut Window, cx: &mut App) {
        // The browser has no Connections window to go back to: close the demo.
        #[cfg(target_family = "wasm")]
        return crate::web::quit();
        #[cfg(not(target_family = "wasm"))]
        {
            // Another connection that is still open is the one to come back to.
            let this = window.window_handle();
            let others: Vec<_> = cx.default_global::<Workspaces>().0.iter().filter(|(h, _)| *h != this).filter_map(|(_, w)| w.upgrade()).collect();
            let next = others.last().map_or(String::new(), |w| w.read(cx).profile.id.0.to_string());
            ui::set_pref_text(crate::connections::REOPEN, next, cx);
            crate::connections::open(cx);
            window.remove_window();
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let (id, this) = (self.tabs[ix].id(), cx.entity().downgrade());
        let close = move |window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                if let Some(ix) = this.tabs.iter().position(|t| t.id() == id) {
                    this.remove_tab(ix, window, cx);
                }
            });
        };
        match self.tabs[ix].clone() {
            TabItem::Table(t) => {
                t.update(cx, |t, cx| t.settle_edit(window, cx));
                if let Some(what) = t.read(cx).changes_summary(cx) {
                    let title = format!("Save changes to {}?", t.read(cx).table.name);
                    let (lines, more) = t.read(cx).changes_lines(cx);
                    let lost = Lost { summary: Some(format!("{what}.")), lines, more };
                    let unsaved = vec![(window.window_handle(), t)];
                    return ask_save(title, lost, unsaved, "Close Anyway", window, cx, close);
                }
            }
            TabItem::Query(q) if q.read(cx).in_transaction() => {
                let lost = vec![rolled_back(q.read(cx).title.to_string())];
                return ask_discard("Close without committing?", lost, "Close Anyway", window, cx, close);
            }
            TabItem::Query(_) => {}
        }
        self.remove_tab(ix, window, cx);
    }

    /// Close a tab, whatever is in it. ⇧⌘T opens it again.
    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.remove(ix) {
            TabItem::Query(q) => self.closed.extend(q.read(cx).snapshot(self.profile.id, cx).map(ClosedTab::Query)),
            TabItem::Table(t) => {
                let t = t.read(cx);
                self.closed.push(ClosedTab::Table(t.table.clone(), t.link_filter()));
            }
        }
        self.keep_soon(cx);
        if self.active >= self.tabs.len() || self.active > ix {
            self.active = self.active.saturating_sub(1);
        }
        let active = self.active;
        self.show_tab(active, window, cx);
        // The last one: the keyboard to the table list, so no key goes dead.
        if self.tabs.is_empty() {
            let to = if self.sidebar_visible { &self.sidebar_focus } else { &self.focus };
            to.focus(window, cx);
        }
    }

    fn active_table(&self, cx: &App) -> Option<TableRef> {
        match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => Some(t.read(cx).table.clone()),
            _ => None,
        }
    }

    /// Everything ⌘K can reach, in the order shown for an empty query.
    fn palette_entries(&self, cx: &App) -> Vec<Entry> {
        let mut out = Vec::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            if ix != self.active {
                let icon = if matches!(tab, TabItem::Table(_)) { crate::assets::TABLE_ICON } else { "icons/square-terminal.svg" };
                out.push(Entry { section: "Open tabs", kind: "Tab", icon, title: tab.title(cx).to_string(), detail: String::new(), pick: Pick::Tab(ix) });
            }
        }
        let multi_schema = self.catalog.len() > 1;
        for schema in &self.catalog {
            for r in &schema.relations {
                let kind = match r.kind {
                    RelationKind::Table => "Table",
                    RelationKind::View => "View",
                    RelationKind::MaterializedView => "Materialized view",
                };
                let mut detail = Vec::new();
                if multi_schema {
                    detail.push(schema.name.clone());
                }
                if let Some(n) = r.row_estimate {
                    detail.push(format!("~{n} rows"));
                }
                if let Some(b) = r.size_bytes {
                    detail.push(ui::human_bytes(b));
                }
                let icon = if r.kind == RelationKind::Table { crate::assets::TABLE_ICON } else { "icons/eye.svg" };
                out.push(Entry { section: "Tables", kind, icon, title: r.table.name.clone(), detail: detail.join(" · "), pick: Pick::Table(r.table.clone()) });
            }
        }
        for q in self.saved.for_connection(self.profile.id) {
            out.push(Entry { section: "Queries", kind: "Query", icon: "icons/square-terminal.svg", title: q.name.clone(), detail: q.folder.clone().unwrap_or_default(), pick: Pick::Saved(q.id) });
        }
        if let Ok(config) = crate::connections::config_store().load() {
            for c in config.connections_by_recent() {
                if c.id == self.profile.id {
                    continue;
                }
                let detail = place(&c.target);
                out.push(Entry { section: "Connections", kind: "Connection", icon: crate::assets::DATABASE_ICON, title: c.name.clone(), detail, pick: Pick::Connect(c.id) });
            }
        }
        let cmd = |title: &str, action: Box<dyn Action>| Entry { section: "Commands", kind: "Command", icon: crate::assets::COMMAND_ICON, title: title.into(), detail: String::new(), pick: Pick::Action(action) };
        out.push(cmd("New query", Box::new(NewQuery)));
        if self.active_table(cx).is_some() {
            out.push(cmd("Rows", Box::new(ShowContent)));
            out.push(cmd("Schema", Box::new(ShowStructure)));
            out.push(cmd("Definition", Box::new(ShowDdl)));
            out.push(cmd("Reload table", Box::new(crate::Reload)));
        }
        out.push(cmd(if self.sidebar_visible { "Hide sidebar" } else { "Show sidebar" }, Box::new(ToggleSidebar)));
        out.push(cmd("Toggle full screen", Box::new(ToggleFullScreen)));
        if crate::WEB {
            out.push(cmd("Close the demo", Box::new(Disconnect)));
        } else {
            out.push(cmd("Connections…", Box::new(ShowConnections)));
            out.push(cmd("Disconnect", Box::new(Disconnect)));
            out.push(cmd("Report a bug…", Box::new(crate::ReportBug)));
            out.push(cmd("Suggest an improvement…", Box::new(crate::SuggestImprovement)));
        }
        out.push(cmd("Star Livingstone on GitHub", Box::new(crate::StarOnGitHub)));
        out.push(cmd("Open source licenses", Box::new(crate::OpenLicenses)));
        if !self.tabs.is_empty() {
            out.push(cmd("Close tab", Box::new(CloseTab)));
        }
        out
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            return;
        }
        let entries = self.palette_entries(cx);
        let palette = cx.new(|cx| Palette::new(entries, window, cx));
        let sub = cx.subscribe_in(&palette, window, |this, _, ev: &PaletteEvent, window, cx| {
            let pick = match ev {
                PaletteEvent::Picked(p) => Some(p),
                PaletteEvent::Dismissed => None,
            };
            let pick = pick.map(|p| match p {
                Pick::Table(t) => Pick::Table(t.clone()),
                Pick::Tab(i) => Pick::Tab(*i),
                Pick::Saved(id) => Pick::Saved(*id),
                Pick::Connect(id) => Pick::Connect(*id),
                Pick::Action(a) => Pick::Action(a.boxed_clone()),
            });
            this.close_palette(window, cx);
            match pick {
                None => {}
                Some(Pick::Table(t)) => this.open_table(t, None, window, cx),
                Some(Pick::Tab(ix)) => this.activate(ix, window, cx),
                Some(Pick::Saved(id)) => this.open_saved(id, window, cx),
                Some(Pick::Connect(id)) => crate::connections::open_and_connect(id, cx),
                // After focus is back in the active tab, so tab-level commands reach it.
                Some(Pick::Action(a)) => window.defer(cx, move |window, cx| window.dispatch_action(a, cx)),
            }
        });
        self.palette = Some((palette, sub));
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        let active = self.active;
        self.show_tab(active, window, cx);
    }

    /// The robot button: agents may use this connection while it's open, or not. Kept
    /// with the saved connection.
    fn toggle_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.profile.agents = !self.profile.agents;
        let store = crate::connections::config_store();
        let id = self.profile.id;
        let on = self.profile.agents;
        let saved = store.load().and_then(|mut config| {
            if let Some(p) = config.connections.iter_mut().find(|p| p.id == id) {
                p.agents = on;
            }
            store.save(&config)
        });
        match saved {
            Err(e) => ui::notify_error(&e, window, cx),
            Ok(()) if on => ui::notify_ok(format!("Agents can use “{}” while it's open", self.profile.name), window, cx),
            Ok(()) => ui::notify_ok(format!("Agents can no longer use “{}”", self.profile.name), window, cx),
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        // Hiding the sidebar while it has the keyboard: hand it to the open tab
        // (or the window), or the keyboard would be nowhere and ⌘B couldn't
        // bring the sidebar back.
        if !self.sidebar_visible && self.sidebar_area.contains_focused(window, cx) {
            match self.tabs.get(self.active) {
                Some(tab) => tab.focus(window, cx),
                None => self.focus.focus(window, cx),
            }
        }
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let record = match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => t.read(cx).record_toggle(cx),
            Some(TabItem::Query(q)) => q.read(cx).record_toggle(),
            None => None,
        };
        let theme = cx.theme();
        let info = self.session.info();
        h_flex()
            .h(px(38.))
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(ui::with_hint(
                Button::new("toggle-sidebar")
                    .small()
                    .ghost()
                    .icon(if self.sidebar_visible { Icon::empty().path(crate::assets::PANEL_LEFT_OPEN_ICON) } else { Icon::new(gpui_kit::assets::IconName::PanelLeft) })
                    .tooltip_with_action(if self.sidebar_visible { "Hide sidebar" } else { "Show sidebar" }, &ToggleSidebar, None)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
                "⌘B",
                cx,
            ))
            .child({
                let (version, place) = (info.server.version.clone(), place(&self.profile.target));
                div().id("connection").font_weight(FontWeight::SEMIBOLD).child(self.profile.name.clone()).tooltip(move |window, cx| {
                    let (version, place) = (version.clone(), place.clone());
                    gpui_kit::component::tooltip::Tooltip::element(move |_, _| v_flex().text_xs().child(version.clone()).child(div().opacity(0.75).child(place.clone()))).build(window, cx)
                })
            })
            .when(self.profile.read_only, |h| {
                let lock = Icon::empty().path(crate::assets::LOCK_ICON).size_3p5().text_color(theme.muted_foreground);
                h.child(div().id("read-only").child(lock).tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Read-only").build(window, cx)))
            })
            .child(
                Button::new("disconnect")
                    .xsmall()
                    .ghost()
                    .icon(Icon::empty().path(crate::assets::EJECT_ICON))
                    .tooltip_with_action(if crate::WEB { "Close the demo" } else { "Disconnect" }, &Disconnect, None)
                    .on_click(cx.listener(|this, _, window, cx| this.disconnect(window, cx))),
            )
            .child(div().flex_1())
            .when(!crate::WEB, |h| {
                let on = self.profile.agents;
                h.child(
                    Button::new("agents")
                        .small()
                        .ghost()
                        .selected(on)
                        .icon(Icon::empty().path(if on { "icons/bot.svg" } else { "icons/bot-off.svg" }))
                        .tooltip(if on { "Agents can use this connection. Click to stop them" } else { "Let agents use this connection (livingstone mcp)" })
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_agents(window, cx))),
                )
            })
            .children(web_buttons(cx))
            .child(ui::appearance_button(cx))
            // Over the record, as the sidebar's button is over the sidebar.
            .child(ui::with_hint(
                Button::new("toggle-record")
                    .small()
                    .ghost()
                    .disabled(record.is_none())
                    .icon(if record == Some(true) { Icon::empty().path(crate::assets::PANEL_RIGHT_OPEN_ICON) } else { Icon::new(gpui_kit::assets::IconName::PanelRight) })
                    .tooltip_with_action(if record == Some(true) { "Hide the record" } else { "Show the record" }, &crate::ToggleRecord, None)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let json = match this.tabs.get(this.active) {
                            Some(TabItem::Table(t)) => t.read(cx).record_json(),
                            Some(TabItem::Query(q)) => q.read(cx).record_json(),
                            None => return,
                        };
                        this.toggle_record(json, window, cx);
                    })),
                "⌘I",
                cx,
            ))

    }

    /// Tables the sidebar shows under the current filter: (table, row estimate, index
    /// of its row among the list's children, schema headings included).
    /// Tables the sidebar shows under the current filter: (table, row estimate, index
    /// of its row among the list's children, schema headings included).
    fn visible_tables(&self, cx: &App) -> Vec<(TableRef, Option<u64>, usize)> {
        let needle = self.filter.read(cx).value().to_lowercase();
        let multi_schema = self.catalog.len() > 1;
        let mut out = Vec::new();
        let mut child = 0;
        for schema in &self.catalog {
            let rels: Vec<_> = schema.relations.iter().filter(|r| needle.is_empty() || r.table.name.to_lowercase().contains(&needle)).collect();
            if rels.is_empty() && !needle.is_empty() {
                continue;
            }
            if multi_schema || schema.name != "main" {
                child += 1;
            }
            for r in rels {
                out.push((r.table.clone(), r.row_estimate, child));
                child += 1;
            }
        }
        out
    }

    /// ↑/↓ in the sidebar (or its filter): move the highlight. Starts from the open
    /// table when nothing is highlighted yet.
    /// ↑/↓ with the keyboard somewhere that has no use for them: give it to the
    /// table list (from the sidebar, or with no tab open) or to the open tab, and
    /// move there, so the keys never go dead.
    fn stray_arrow(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.get(self.active).cloned();
        if self.sidebar_visible && (tab.is_none() || self.sidebar_area.contains_focused(window, cx)) {
            self.sidebar_focus.focus(window, cx);
            self.move_cursor(delta, cx);
            return;
        }
        let Some(tab) = tab else { return };
        tab.focus(window, cx);
        if let TabItem::Table(_) = tab {
            let step: Box<dyn gpui_kit::Action> = if delta < 0 { Box::new(gpui_kit::base::actions::SelectUp) } else { Box::new(gpui_kit::base::actions::SelectDown) };
            window.dispatch_action(step, cx);
        }
    }

    /// Tab / ⇧Tab in the record: the next or previous field. Elsewhere they do nothing.
    fn step_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active).cloned() {
            Some(TabItem::Table(t)) => t.update(cx, |t, cx| t.step_field(delta, window, cx)),
            Some(TabItem::Query(q)) => q.update(cx, |q, cx| q.step_field(delta, window, cx)),
            None => {}
        }
    }

    /// ⌥⌘ and an arrow: the keyboard to the pane on that side. The sidebar has Tables
    /// over Queries, a query tab its SQL over the results, and a record is on the right
    /// of its rows. Nothing there, or nothing shown there: the keyboard stays.
    fn pane_toward(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let (shown, current) = self.panes(window, cx);
        let query = match self.tabs.get(self.active) {
            Some(TabItem::Query(q)) => Some(q.clone()),
            _ => None,
        };
        let to = match (current, side) {
            (0, Side::Bottom) => 1,
            (1, Side::Top) => 0,
            (0 | 1, Side::Right) => {
                self.last_side = current;
                2
            }
            // Back to the section it came from.
            (2, Side::Left) => if shown[self.last_side] { self.last_side } else { 1 - self.last_side },
            // The record is beside the results, not beside the SQL.
            (2, Side::Right) if !query.as_ref().is_some_and(|q| q.read(cx).editor_focused(window, cx)) => 3,
            (2 | 3, Side::Top) => {
                if let Some(q) = query {
                    q.update(cx, |q, cx| q.focus_sql(window, cx));
                }
                return;
            }
            (2, Side::Bottom) => {
                if let Some(q) = query {
                    q.update(cx, |q, cx| q.focus_results(window, cx));
                }
                return;
            }
            (3, Side::Left) => {
                if let Some(q) = query {
                    q.update(cx, |q, cx| q.focus_results(window, cx));
                    return;
                }
                2
            }
            _ => return,
        };
        if shown[to] {
            self.focus_pane(to, window, cx);
            cx.notify();
        }
    }

    /// Which panes are shown, and the one with the keyboard.
    fn panes(&self, window: &Window, cx: &App) -> ([bool; 4], usize) {
        // 0 Tables, 1 Queries, 2 the open tab, 3 its record (when one is open).
        let has_queries = !self.visible_queries().is_empty();
        let table = match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => Some(t.clone()),
            _ => None,
        };
        let query = match self.tabs.get(self.active) {
            Some(TabItem::Query(q)) => Some(q.clone()),
            _ => None,
        };
        let record_open = table.as_ref().is_some_and(|t| t.read(cx).record_open(cx)) || query.as_ref().is_some_and(|q| q.read(cx).record_open(cx));
        let shown = [self.sidebar_visible && self.tables_open, self.sidebar_visible && self.queries_open && has_queries, !self.tabs.is_empty(), record_open];
        let current = if table.as_ref().is_some_and(|t| t.read(cx).record_focused(window, cx)) || query.as_ref().is_some_and(|q| q.read(cx).record_focused(window, cx)) {
            3
        } else if self.sidebar_focus.is_focused(window) || self.filter.read(cx).focus_handle(cx).is_focused(window) {
            0
        } else if self.queries_focus.is_focused(window) {
            1
        } else if self.sidebar_area.contains_focused(window, cx) {
            // Somewhere else in the sidebar (a header, a button): as if in Tables.
            0
        } else {
            2
        };
        (shown, current)
    }

    /// ⌥⌘1–3 with the keyboard outside the tab (the sidebar): the open table's view.
    fn show_view(&mut self, view: table_tab::View, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabItem::Table(t)) = self.tabs.get(self.active).cloned() {
            t.update(cx, |t, cx| t.set_view(view, window, cx));
        }
    }

    /// The open tab's record shown (as fields or `json`) or hidden, where it has one.
    fn toggle_record(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => t.update(cx, |t, cx| t.toggle_record(json, window, cx)),
            Some(TabItem::Query(q)) => q.update(cx, |q, cx| q.toggle_record(json, window, cx)),
            None => return,
        }
        cx.notify();
    }

    /// Development aid: the open tab's state, or the sidebar's when it has the keyboard.
    #[cfg(feature = "shots")]
    fn dev_state(&self, window: &Window, cx: &App) -> String {
        let side = if self.sidebar_focus.contains_focused(window, cx) {
            Some("tables")
        } else if self.queries_focus.contains_focused(window, cx) {
            Some("queries")
        } else {
            None
        };
        let tab = match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => t.read(cx).dev_state(window, cx),
            Some(TabItem::Query(q)) => q.read(cx).dev_state(window, cx),
            _ => "tab=none focus=elsewhere".into(),
        };
        let tab = format!("{tab} tabs={}", self.tabs.len());
        match side {
            Some(s) => tab.replace("focus=elsewhere", &format!("focus={s}")),
            None if window.focused(cx).is_none() => tab.replace("focus=elsewhere", "focus=none"),
            None => tab,
        }
    }

    /// ⌘1 Tables, ⌘2 Queries, ⌘3 the open tab, ⌘4 its record: the keyboard there,
    /// opening the sidebar, its section or the record first when they're closed.
    fn jump_to_pane(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        match pane {
            0 => {
                self.sidebar_visible = true;
                self.tables_open = true;
            }
            1 => {
                self.sidebar_visible = true;
                self.queries_open = true;
            }
            // ⌘3 again inside a query tab: between its SQL and its results.
            2 => {
                if let Some(TabItem::Query(q)) = self.tabs.get(self.active).cloned()
                    && q.read(cx).has_keyboard(window, cx)
                {
                    q.update(cx, |q, cx| q.switch_editor_results(window, cx));
                    return cx.notify();
                }
            }
            3 => {
                match self.tabs.get(self.active).cloned() {
                    Some(TabItem::Table(t)) => {
                        if !t.read(cx).record_focused(window, cx) {
                            t.update(cx, |t, cx| t.open_record(window, cx));
                        }
                    }
                    Some(TabItem::Query(q)) => q.update(cx, |q, cx| q.focus_record(window, cx)),
                    _ => {}
                }
                return cx.notify();
            }
            _ => {}
        }
        self.focus_pane(pane, window, cx);
        cx.notify();
    }

    /// The keyboard to a pane (0 Tables, 1 Queries, 2 the open tab, 3 its record).
    fn focus_pane(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let table = match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => Some(t.clone()),
            _ => None,
        };
        match pane {
            0 => {
                self.sidebar_focus.focus(window, cx);
                if self.cursor.is_none() {
                    self.cursor = self.effective_cursor(cx);
                }
            }
            1 => {
                self.queries_focus.focus(window, cx);
                let open = match self.tabs.get(self.active) {
                    Some(TabItem::Query(q)) => q.read(cx).saved,
                    _ => None,
                };
                let visible = self.visible_queries();
                if !self.query_cursor.is_some_and(|c| visible.contains(&c)) {
                    self.query_cursor = open.filter(|o| visible.contains(o)).or_else(|| visible.first().copied());
                }
            }
            2 => {
                if let Some(tab) = self.tabs.get(self.active).cloned() {
                    tab.focus(window, cx);
                }
            }
            3 => {
                if let Some(t) = table {
                    t.update(cx, |t, cx| t.focus_record(window, cx));
                } else if let Some(TabItem::Query(q)) = self.tabs.get(self.active) {
                    q.clone().update(cx, |q, cx| q.focus_record(window, cx));
                }
            }
            _ => {}
        }
    }

    /// The saved queries as the sidebar lists them (folded folders left out).
    fn visible_queries(&self) -> Vec<SavedQueryId> {
        let conn = self.profile.id;
        let mut ids = Vec::new();
        for f in self.saved.folders_for(conn) {
            if !self.closed_folders.contains(&f) {
                ids.extend(self.saved.in_folder(conn, Some(&f)).into_iter().map(|q| q.id));
            }
        }
        ids.extend(self.saved.in_folder(conn, None).into_iter().map(|q| q.id));
        ids
    }

    fn move_query_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.visible_queries();
        if visible.is_empty() {
            return;
        }
        let next = match self.query_cursor.and_then(|c| visible.iter().position(|&v| v == c)) {
            Some(p) => (p as isize + delta).clamp(0, visible.len() as isize - 1) as usize,
            None => 0,
        };
        self.query_cursor = Some(visible[next]);
        cx.notify();
    }

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let tables = self.visible_tables(cx);
        if tables.is_empty() {
            return;
        }
        let from = self.cursor.clone().or_else(|| self.active_table(cx));
        let next = match from.and_then(|t| tables.iter().position(|(r, _, _)| *r == t)) {
            Some(i) => (i as isize + delta).clamp(0, tables.len() as isize - 1) as usize,
            None if delta < 0 => tables.len() - 1,
            None => 0,
        };
        self.cursor = Some(tables[next].0.clone());
        self.sidebar_scroll.scroll_to_item(tables[next].2);
        cx.notify();
    }

    /// Enter: open the highlighted table (or the first match) and move into its grid.
    fn open_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.effective_cursor(cx) else { return };
        let estimate = self.visible_tables(cx).into_iter().find(|(t, _, _)| *t == table).and_then(|(_, e, _)| e);
        self.open_table(table, estimate, window, cx);
    }

    /// The highlighted table; while filtering with nothing highlighted, the first match.
    fn effective_cursor(&self, cx: &App) -> Option<TableRef> {
        let tables = self.visible_tables(cx);
        match &self.cursor {
            Some(c) => tables.into_iter().map(|(t, _, _)| t).find(|t| t == c),
            None if !self.filter.read(cx).value().is_empty() => tables.into_iter().next().map(|(t, _, _)| t),
            None => None,
        }
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.sidebar_accent);
        let (accent, accent_fg): (Hsla, Hsla) = (cx.theme().primary, cx.theme().primary_foreground);
        let needle = self.filter.read(cx).value().to_lowercase();
        let active = self.active_table(cx);
        let multi_schema = self.catalog.len() > 1;
        let keyboard = self.sidebar_focus.is_focused(window) || self.filter.read(cx).focus_handle(cx).is_focused(window);
        let highlighted = if keyboard { self.effective_cursor(cx) } else { None };
        let mut list = v_flex()
            .id("tables")
            .track_focus(&self.sidebar_focus)
            .key_context("TableList")
            .on_action(cx.listener(|this, _: &SidebarUp, _, cx| this.move_cursor(-1, cx)))
            .on_action(cx.listener(|this, _: &SidebarDown, _, cx| this.move_cursor(1, cx)))
            .on_action(cx.listener(|this, _: &SidebarOpen, window, cx| this.open_cursor(window, cx)))
            .track_scroll(&self.sidebar_scroll)
            .size_full()
            .overflow_y_scroll()
            .px_1p5()
            .pb_2()
            .gap_px();
        for schema in &self.catalog {
            let rels: Vec<_> = schema.relations.iter().filter(|r| needle.is_empty() || r.table.name.to_lowercase().contains(&needle)).collect();
            if rels.is_empty() && !needle.is_empty() {
                continue;
            }
            if multi_schema || schema.name != "main" {
                list = list.child(div().px_2().pt_3().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(schema.name.to_uppercase()));
            }
            for r in rels {
                let is_active = active.as_ref() == Some(&r.table);
                let is_cursor = highlighted.as_ref() == Some(&r.table);
                let table = r.table.clone();
                let estimate = r.row_estimate;
                let kind = match r.kind {
                    RelationKind::Table => "",
                    RelationKind::View => "view",
                    RelationKind::MaterializedView => "matview",
                };
                let meta = match (r.kind, r.row_estimate, r.size_bytes) {
                    (RelationKind::Table, Some(n), _) => ui::human_count(n),
                    (RelationKind::Table, None, Some(b)) => ui::human_bytes(b),
                    _ => kind.to_owned(),
                };
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("rel-{}-{}", schema.name, r.table.name)))
                        .px_2()
                        .h(px(26.))
                        .rounded(ui::RADIUS)
                        .border_1()
                        .border_color(if is_cursor { accent } else { transparent_black() })
                        .gap_2()
                        .cursor_pointer()
                        .when(is_active, |d| d.bg(accent).text_color(accent_fg))
                        .when(!is_active, |d| d.hover(|s| s.bg(hover)))
                        .child(div().flex_1().truncate().child(r.table.name.clone()))
                        .child(div().text_xs().when(!is_active, |d| d.text_color(muted)).child(meta))
                        // A click opens the table but leaves the keyboard in the sidebar,
                        // so ↑/↓ carry on from here (Enter moves into the grid).
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.cursor = Some(table.clone());
                            this.open_table(table.clone(), estimate, window, cx);
                            this.sidebar_focus.focus(window, cx);
                        })),
                );
            }
        }
        if !needle.is_empty() && !self.catalog.iter().flat_map(|s| &s.relations).any(|r| r.table.name.to_lowercase().contains(&needle)) {
            list = list.child(div().px_2().py_1().text_sm().text_color(muted).child(format!("No tables match “{}”", self.filter.read(cx).value())));
        }
        let (sidebar_bg, danger) = (theme.sidebar, theme.danger);
        let table_count: usize = self.catalog.iter().map(|s| s.relations.len()).sum();
        let tables_header = sidebar_header(
            "tables-header",
            ("TABLES", "⌘1"),
            table_count,
            self.tables_open,
            cx.listener(|this, _, _, cx| this.toggle_section(Section::Tables, cx)),
            Some(
                Button::new("refresh")
                    .xsmall()
                    .ghost()
                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                    .tooltip_with_action("Refresh tables", &crate::RefreshTables, Some("Sidebar"))
                    .on_click(cx.listener(|this, _, _, cx| this.load_catalog(cx))),
            ),
            cx,
        );
        let tables = v_flex()
            .size_full()
            .overflow_hidden()
            .child(tables_header)
            .when(self.tables_open, |v| {
                v.child(
                    // ↑/↓ while filtering move the highlight instead of the text cursor.
                    div()
                        .px_2()
                        .pb_2()
                        .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                            this.move_cursor(-1, cx);
                            cx.stop_propagation();
                        }))
                        .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                            this.move_cursor(1, cx);
                            cx.stop_propagation();
                        }))
                        .child(Input::new(&self.filter).small().cleanable(true)),
                )
                .when(self.loading && self.catalog.is_empty(), |s| s.child(div().px_3().text_xs().text_color(muted).child("Loading…")))
                .children(self.catalog_error.as_ref().map(|e| div().px_3().text_xs().text_color(danger).child(e.message.clone())))
                .child(div().flex_1().min_h_0().overflow_hidden().child(list))
            });
        let queries = div().size_full().overflow_hidden().child(self.render_saved(window, cx));
        // Both open: tables above, queries below, the divider can be dragged. Each panel
        // is pinned to the sidebar's width and clips, so long names and sizes can't
        // spill over the content area (the panels otherwise size to their content).
        // A closed section shrinks to its header.
        let body = match (self.tables_open, self.queries_open) {
            (true, true) => v_resizable("sidebar-split")
                .with_state(&self.side_split)
                .child(resizable_panel().child(tables))
                .child(resizable_panel().size(px(190.)).size_range(px(70.)..px(800.)).child(queries))
                .into_any_element(),
            (true, false) => v_flex().size_full().child(div().flex_1().min_h_0().child(tables)).child(div().flex_none().child(queries)).into_any_element(),
            (false, true) => v_flex().size_full().child(div().flex_none().child(tables)).child(div().flex_1().min_h_0().child(queries)).into_any_element(),
            (false, false) => v_flex().size_full().child(tables).child(queries).into_any_element(),
        };
        v_flex()
            .key_context("Sidebar")
            .size_full()
            .overflow_hidden()
            .bg(sidebar_bg)
            .child(div().flex_1().min_h_0().w_full().overflow_hidden().child(body))
    }

    /// Open or close a sidebar section; remembered for next time.
    fn toggle_section(&mut self, section: Section, cx: &mut Context<Self>) {
        let open = match section {
            Section::Tables => &mut self.tables_open,
            Section::Queries => &mut self.queries_open,
        };
        *open = !*open;
        ui::set_pref_bool(section.pref_key(), *open);
        cx.notify();
    }

    /// The open tabs and, beside them, the active table tab's record view: sidebar,
    /// tabs and record are three columns of the window.
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let record = match self.tabs.get(self.active) {
            Some(TabItem::Table(t)) => t.update(cx, |t, cx| t.record_panel(window, cx)),
            _ => None,
        };
        let tabs = self.render_tabs(cx);
        match record {
            None => tabs,
            Some(record) => {
                self.sync_record_split(cx);
                let range = ui::RECORD_WIDTH_RANGE;
                h_resizable("record-split")
                    .with_state(&self.record_split)
                    .child(resizable_panel().size_range(px(MIN_TAB_W)..Pixels::MAX).child(tabs))
                    .child(resizable_panel().size(self.record_width).size_range(px(range.start)..px(range.end)).fixed().child(record))
                    .into_any_element()
            }
        }
    }

    /// Build the record split afresh when the shared record width moved (dragged in
    /// another window, or first use), and report drags here back to it.
    fn sync_record_split(&mut self, cx: &mut Context<Self>) {
        let width = ui::record_width(cx);
        if width == self.record_width {
            return;
        }
        self.record_width = width;
        self.record_split = cx.new(|_| ResizableState::default());
        self._record_sub = Some(cx.subscribe(&self.record_split, |this, split, _: &gpui_kit::component::ResizablePanelEvent, cx| {
            if let Some(&w) = split.read(cx).sizes().get(1) {
                // Recorded as this split's own width too, so it isn't rebuilt.
                this.record_width = px(f32::from(w).round().clamp(ui::RECORD_WIDTH_RANGE.start, ui::RECORD_WIDTH_RANGE.end));
                ui::set_record_width(w, cx);
            }
        }));
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if self.tabs.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(theme.muted_foreground)
                .child(if self.sidebar_visible { "Open a table from the sidebar" } else { "Press ⌘B to show the tables" })
                .child(div().text_xs().child("or press ⌘T for a SQL editor"))
                .into_any_element();
        }
        // The close × shows on the active tab; on the others it appears when the
        // pointer reaches it, so a row of tabs doesn't read as a row of ×s.
        let active = self.active;
        let tabs = self.tabs.iter().enumerate().map(|(ix, t)| {
            let query = match t {
                TabItem::Query(q) => Some(q.clone()),
                TabItem::Table(_) => None,
            };
            let tab = Tab::new().label(t.title(cx)).when_some(query, |t, q| {
                t.tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Double-click to rename").build(window, cx)).on_mouse_up(
                    MouseButton::Left,
                    move |ev, window, cx| {
                        if ev.click_count == 2 {
                            let q = q.clone();
                            // After the click itself, which gives the tab's SQL the keyboard.
                            window.defer(cx, move |window, cx| q.update(cx, |q, cx| q.edit_title(window, cx)));
                        }
                    },
                )
            });
            tab.suffix(
                h_flex().gap_1().children(ui::hint("⌘3", cx).filter(|_| ix == active)).child(div().when(ix != active, |d| d.opacity(0.).hover(|s| s.opacity(1.))).child(
                    Button::new(("close-tab", ix))
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(gpui_kit::assets::IconName::Close))
                        .tooltip_with_action("Close tab", &CloseTab, None)
                        .on_click(cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx))),
                )),
            )
        });
        v_flex()
            .size_full()
            .child(
                TabBar::new("tabs")
                    .selected_index(self.active)
                    .children(tabs)
                    .on_click(cx.listener(|this, ix: &usize, window, cx| this.activate(*ix, window, cx))),
            )
            .child(div().flex_1().min_h_0().child(self.tabs[self.active].view()))
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::trace_once("workspace window: first render");
        #[cfg(feature = "shots")]
        {
            let state = format!("{} dialog={}", self.dev_state(window, cx), window.has_active_dialog(cx));
            cx.set_global(crate::ui::DevState(state));
        }
        // A safety net: whatever had the keyboard is gone (a rebuilt field, a closed
        // panel) and nothing has it now. The open tab takes it, so keys never go dead.
        if window.focused(cx).is_none() && window.is_window_active() {
            crate::trace("focus lost: back to the open tab");
            cx.defer_in(window, |this, window, cx| {
                if window.focused(cx).is_none() {
                    match this.tabs.get(this.active).cloned() {
                        Some(tab) => tab.focus(window, cx),
                        None => this.focus.focus(window, cx),
                    }
                }
            });
        }
        v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .on_action(cx.listener(|this, _: &Disconnect, window, cx| this.disconnect(window, cx)))
            .key_context("Workspace")
            .track_focus(&self.focus)
            // Hold ⌘ for the shortcut hints; any key hides them.
            .on_modifiers_changed(ui::hints_on_modifiers)
            .capture_key_down(|_, _, cx| ui::hide_hints(cx))
            .on_action(cx.listener(|this, _: &NewQuery, window, cx| this.new_query(window, cx)))
            .on_action(cx.listener(|this, _: &StrayUp, window, cx| this.stray_arrow(-1, window, cx)))
            .on_action(cx.listener(|this, _: &NextField, window, cx| this.step_field(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::PaneLeft, window, cx| this.pane_toward(Side::Left, window, cx)))
            .on_action(cx.listener(|this, _: &crate::PaneRight, window, cx| this.pane_toward(Side::Right, window, cx)))
            .on_action(cx.listener(|this, _: &crate::PaneUp, window, cx| this.pane_toward(Side::Top, window, cx)))
            .on_action(cx.listener(|this, _: &crate::PaneDown, window, cx| this.pane_toward(Side::Bottom, window, cx)))
            .on_action(cx.listener(|this, _: &FocusTables, window, cx| this.jump_to_pane(0, window, cx)))
            .on_action(cx.listener(|this, _: &FocusQueries, window, cx| this.jump_to_pane(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusTab, window, cx| this.jump_to_pane(2, window, cx)))
            .on_action(cx.listener(|this, _: &FocusRecord, window, cx| this.jump_to_pane(3, window, cx)))
            .on_action(cx.listener(|this, _: &PrevField, window, cx| this.step_field(-1, window, cx)))
            .on_action(cx.listener(|this, _: &StrayDown, window, cx| this.stray_arrow(1, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)))
            // ⌘I / ⌘⇧I with the keyboard outside the tab (the sidebar): the open table's record.
            .on_action(cx.listener(|this, _: &crate::ToggleRecord, window, cx| this.toggle_record(false, window, cx)))
            .on_action(cx.listener(|this, _: &ShowContent, window, cx| this.show_view(table_tab::View::Content, window, cx)))
            .on_action(cx.listener(|this, _: &ShowStructure, window, cx| this.show_view(table_tab::View::Structure, window, cx)))
            .on_action(cx.listener(|this, _: &ShowDdl, window, cx| this.show_view(table_tab::View::Ddl, window, cx)))
            .on_action(cx.listener(|_, _: &crate::ShowShortcuts, window, cx| crate::shortcuts::open(window, cx)))
            .on_action(cx.listener(|this, _: &crate::ToggleRecordJson, window, cx| this.toggle_record(true, window, cx)))
            .on_action(cx.listener(|this, _: &crate::RefreshTables, _, cx| this.load_catalog(cx)))
            // ⌘R that no table tab took: refresh the tables, and the open one too (the
            // keyboard was in the sidebar).
            .on_action(cx.listener(|this, _: &crate::Reload, window, cx| {
                this.load_catalog(cx);
                if let Some(TabItem::Table(t)) = this.tabs.get(this.active) {
                    t.clone().update(cx, |t, cx| t.reload(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| this.open_palette(window, cx)))
            .on_action(cx.listener(|this, _: &SaveQuery, window, cx| this.save_active_query(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSaved, window, cx| {
                if let Some(id) = this.menu_query {
                    this.open_saved(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RenameSaved, window, cx| {
                if let Some(id) = this.menu_query {
                    this.start_rename(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DuplicateSaved, window, cx| {
                if let Some(id) = this.menu_query {
                    this.duplicate_saved(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteSaved, window, cx| {
                if let Some(id) = this.menu_query {
                    this.confirm_delete_saved(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle_tab(-1, window, cx)))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.navigate(-1, window, cx)))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| this.navigate(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ReopenTab, window, cx| this.reopen_tab(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                // No tab left: the window, as in Safari. (The demo has only the one.)
                if this.tabs.is_empty() && !crate::WEB {
                    return this.disconnect(window, cx);
                }
                let ix = this.active;
                this.close_tab(ix, window, cx)
            }))
            .child(self.render_header(cx))
            .child(
                div().flex_1().min_h_0().child(if self.sidebar_visible {
                    h_resizable("workspace")
                        .with_state(&self.split)
                        .child(
                            resizable_panel()
                                .size(px(250.))
                                .size_range(px(160.)..px(520.))
                                .child(div().size_full().track_focus(&self.sidebar_area).child(self.render_sidebar(window, cx))),
                        )
                        .child(resizable_panel().child(self.render_content(window, cx)))
                        .into_any_element()
                } else {
                    self.render_content(window, cx)
                }),
            )
            .when_some(self.palette.as_ref(), |v, (p, _)| v.child(p.clone()))
            .children(crate::mac_menu::overlay(window, cx))
    }
}

/// Full screen and key capture in the browser's header. The Mac app has its own.
#[cfg(target_arch = "wasm32")]
fn web_buttons(cx: &Context<Workspace>) -> Option<impl IntoElement> {
    Some(crate::web::header_buttons(cx))
}

#[cfg(not(target_arch = "wasm32"))]
fn web_buttons(_: &Context<Workspace>) -> Option<Div> {
    None
}

/// Agents (src/agent.rs): what they may see and do in this window.
#[cfg(not(target_family = "wasm"))]
impl Workspace {
    pub(crate) fn profile(&self) -> &ConnectionProfile {
        &self.profile
    }

    pub(crate) fn agent_summary(&self, in_front: bool) -> serde_json::Value {
        let engine = match self.profile.target {
            Target::Postgres(_) => "postgres",
            Target::Sqlite(_) => "sqlite",
        };
        serde_json::json!({
            "name": self.profile.name,
            "engine": engine,
            "server": self.session.info().server.version,
            "read_only": self.profile.read_only,
            "agents_allowed": self.profile.agents,
            "in_front": in_front,
        })
    }

    pub(crate) fn agent_context(&self, cx: &App) -> serde_json::Value {
        let tabs: Vec<serde_json::Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let mut v = match t {
                    TabItem::Table(t) => t.read(cx).agent_view(cx),
                    TabItem::Query(q) => q.read(cx).agent_view(cx),
                };
                v["active"] = (ix == self.active).into();
                v
            })
            .collect();
        serde_json::json!({ "connection": self.agent_summary(true), "tabs": tabs })
    }

    pub(crate) fn agent_tables(&self) -> serde_json::Value {
        let list: Vec<serde_json::Value> = self
            .catalog
            .iter()
            .flat_map(|s| &s.relations)
            .map(|r| {
                serde_json::json!({
                    "table": table_name(&r.table),
                    "kind": if r.kind == db::RelationKind::View { "view" } else { "table" },
                    "rows_estimate": r.row_estimate,
                    "size_bytes": r.size_bytes,
                })
            })
            .collect();
        serde_json::Value::Array(list)
    }

    /// A table by `name` or `schema.name`, as the catalog has it.
    fn find_table(&self, name: &str) -> std::result::Result<(TableRef, Option<u64>), String> {
        let hit = self.catalog.iter().flat_map(|s| &s.relations).find(|r| table_name(&r.table).eq_ignore_ascii_case(name) || r.table.name.eq_ignore_ascii_case(name));
        hit.map(|r| (r.table.clone(), r.row_estimate)).ok_or_else(|| format!("No table called {name}. Use list_tables."))
    }

    pub(crate) fn agent_describe(&mut self, name: &str, cx: &mut Context<Self>) -> Task<std::result::Result<serde_json::Value, String>> {
        let table = match self.find_table(name) {
            Ok((t, _)) => t,
            Err(e) => return Task::ready(Err(e)),
        };
        let ddl = self.session.ddl(table);
        cx.spawn(async move |_, _| ddl.await.map(serde_json::Value::String).map_err(|e| e.message))
    }

    pub(crate) fn agent_query(&mut self, sql: String, limit: usize, cx: &mut Context<Self>) -> Task<std::result::Result<serde_json::Value, String>> {
        let dialect = self.session.info().dialect;
        if let Err(e) = db::agent_may_run(dialect, &sql) {
            return Task::ready(Err(e.into()));
        }
        // Postgres: the read-only setting is put back before each query (see
        // `agent_may_run`); its output is left out of the answer.
        let reset = dialect == db::Dialect::Postgres;
        let sql = if reset { format!("SET default_transaction_read_only = on;\n{sql}") } else { sql };
        let console = self.agent_console.clone();
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let console = match console {
                Some(c) => c,
                None => {
                    let c = session.agent_console().await.map_err(|e| e.message)?;
                    let _ = this.update(cx, |w, _| w.agent_console = Some(c.clone()));
                    c
                }
            };
            let mut out = console.run(sql, db::ExecOptions { max_rows: limit, cell_limit: 2000 }).await.map_err(|e| e.message)?;
            if reset && !out.statements.is_empty() {
                let set = out.statements.remove(0);
                if let Err(e) = set.result {
                    return Err(e.message);
                }
            }
            // One statement (`agent_may_run`): its error is the call's.
            if let Some(Err(e)) = out.statements.first().map(|s| &s.result) {
                return Err(e.message.clone());
            }
            Ok(script_json(&out))
        })
    }

    pub(crate) fn agent_open_table(&mut self, name: &str, filter: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> std::result::Result<serde_json::Value, String> {
        let (table, estimate) = self.find_table(name)?;
        let shown = table_name(&table);
        match filter.clone() {
            Some(w) => self.add_table_tab(table, estimate, Some(w), window, cx),
            None => self.open_table(table, estimate, window, cx),
        }
        ui::notify_ok(format!("Agent opened {shown}"), window, cx);
        Ok(serde_json::json!({ "opened": shown, "where": filter }))
    }

    pub(crate) fn agent_open_query(&mut self, sql: String, run: bool, window: &mut Window, cx: &mut Context<Self>) -> std::result::Result<serde_json::Value, String> {
        let run = run && db::agent_may_run(self.session.info().dialect, &sql).is_ok();
        self.new_query(window, cx);
        let Some(TabItem::Query(tab)) = self.tabs.last() else { return Err("Couldn't open a query tab.".into()) };
        let title = tab.read(cx).title.to_string();
        tab.update(cx, |t, cx| t.fill(sql, run, window, cx));
        ui::notify_ok(if run { "Agent ran a query" } else { "Agent wrote a query for you to check" }, window, cx);
        Ok(serde_json::json!({ "tab": title, "ran": run }))
    }

    pub(crate) fn agent_save_query(&mut self, name: String, sql: String, folder: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> std::result::Result<serde_json::Value, String> {
        let name = self.saved.unique_name(self.profile.id, &name);
        self.saved.upsert(SavedQuery { id: SavedQueryId::new(), connection: self.profile.id, name: name.clone(), sql, folder: folder.clone() });
        self.persist_saved(window, cx);
        self.sidebar_visible = true;
        self.queries_open = true;
        ui::notify_ok(format!("Agent saved “{name}”"), window, cx);
        cx.notify();
        Ok(serde_json::json!({ "saved": name, "folder": folder }))
    }
}

#[cfg(not(target_family = "wasm"))]
fn table_name(t: &TableRef) -> String {
    match &t.schema {
        Some(s) => format!("{s}.{}", t.name),
        None => t.name.clone(),
    }
}

/// A script's results for an agent: rows as JSON values, one entry per statement.
#[cfg(not(target_family = "wasm"))]
fn script_json(out: &db::ScriptOutput) -> serde_json::Value {
    use db::{StatementResult, Value};
    let cell = |v: &Value| match v {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => (*b).into(),
        Value::Int(i) => (*i).into(),
        Value::Float(f) | Value::Real(f) => serde_json::Number::from_f64(*f).map(serde_json::Value::Number).unwrap_or_else(|| f.to_string().into()),
        v => v.to_text().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null),
    };
    let statements: Vec<serde_json::Value> = out
        .statements
        .iter()
        .map(|s| match &s.result {
            Ok(StatementResult::Rows { rows, more_available }) => serde_json::json!({
                "columns": rows.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                "rows": rows.rows.iter().map(|r| r.iter().map(cell).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "more_rows": more_available,
                "ms": s.elapsed.as_millis() as u64,
            }),
            Ok(StatementResult::Affected { rows }) => serde_json::json!({ "affected": rows }),
            Err(e) => serde_json::json!({ "error": e.message }),
        })
        .collect();
    if statements.len() == 1 { statements.into_iter().next().unwrap_or_default() } else { serde_json::Value::Array(statements) }
}
