//! livingstone: a small, fast Postgres/SQLite browser. GPUI only; all database work
//! happens behind the `db` crate.

#[cfg(not(target_family = "wasm"))]
mod agent;
#[cfg(not(target_family = "wasm"))]
mod askpass;
mod assets;
mod column_list;
mod column_picker;
mod completion;
mod connections;
mod filter_bar;
mod feedback;
mod grid;
mod history;
mod json_edit;
mod links;
mod mac_menu;
mod open_queries;
mod palette;
mod query_tab;
mod save_export;
mod shared;
mod shortcuts;
mod table_tab;
mod ui;
mod undo;
#[cfg(target_family = "wasm")]
mod web;
mod workspace;

use gpui_kit::component::input;
use gpui_kit::component::Theme;
use gpui_kit::*;

/// Startup tracing: with LIVINGSTONE_TRACE=1, milestones print to stderr as
/// `[startup] <ms since main> <label>`.
/// A development aid's setting (LIVINGSTONE_…): from the environment, or in the browser
/// build from the page's URL (`?LIVINGSTONE_OPEN=orders`).
pub fn dev_var(name: &str) -> Result<String, std::env::VarError> {
    #[cfg(not(target_family = "wasm"))]
    return std::env::var(name);
    #[cfg(target_family = "wasm")]
    web::url_param(name).ok_or(std::env::VarError::NotPresent)
}

/// The browser build (tools/web.sh): the demo, in a page.
pub const WEB: bool = cfg!(target_family = "wasm");

pub fn dev_var_os(name: &str) -> Option<std::ffi::OsString> {
    dev_var(name).ok().map(Into::into)
}

pub fn trace(label: &str) {
    static T0: std::sync::OnceLock<db::time::Instant> = std::sync::OnceLock::new();
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let t0 = *T0.get_or_init(db::time::Instant::now);
    if *ON.get_or_init(|| crate::dev_var_os("LIVINGSTONE_TRACE").is_some()) {
        let line = format!("[startup] {:.1} {label}", t0.elapsed().as_secs_f64() * 1000.);
        #[cfg(target_family = "wasm")]
        web::log(&line);
        #[cfg(not(target_family = "wasm"))]
        eprintln!("{line}");
    }
}

/// Like [`trace`], but only the first time `key` is seen.
pub fn trace_once(key: &'static str) {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&key) {
        seen.push(key);
        trace(key);
    }
}

actions!(livingstone, [Run, CancelQuery, Commit, Reload, NewQuery, CloseTab, ReopenTab, Find, ExportCsv, ExportJson, ShowConnections, ToggleSidebar, ToggleFullScreen, SelectPrevConnection, SelectNextConnection, ConnectSelected, OpenPalette, ShowContent, ShowStructure, ShowDdl, GoBack, GoForward, NextTab, PrevTab, FocusFilter, About, SidebarUp, SidebarDown, SidebarOpen, EditCell, ToggleRecord, ToggleRecordJson, ViewRecord, ViewRecordJson, UndoEdit, RedoEdit, OpenLink, StrayUp, StrayDown, NextField, PrevField, CopyValue, FilterToValue, FilterOutValue, CopyRow, PasteHere, NewRow, DuplicateRow, DuplicateSelectedRows, DeleteRow, DeleteSelectedRows, SelectAllRows, HideColumn, PinColumn, HideCurrentColumn, ShowAllColumns, RefreshTables, SaveQuery, OpenSaved, RenameSaved, DuplicateSaved, DeleteSaved, NewConnection, TestConnection, DeleteConnection, Disconnect, AppearanceLight, AppearanceDark, AppearanceSystem, CellLeft, CellRight, ExtendUp, ExtendDown, FirstRow, LastRow, FirstColumn, LastColumn, ClearCells, TextBigger, TextSmaller, TextActualSize, Minimize, Zoom, HideApp, HideOthers, ShowAllApps, FocusTables, FocusQueries, FocusTab, FocusRecord, PaneUp, PaneDown, PaneLeft, PaneRight, LeaveResults, NextPage, PrevPage, ShowShortcuts, ReportBug, SuggestImprovement, StarOnGitHub, OpenLicenses, Quit]);

fn main() {
    trace("main");
    // `livingstone mcp`: the MCP server an agent app starts (src/agent.rs). Never returns.
    #[cfg(not(target_family = "wasm"))]
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        agent::relay();
    }
    // Started by an `ssh` of ours, to ask something (src/askpass.rs). Never returns.
    #[cfg(not(target_family = "wasm"))]
    if let Some(socket) = std::env::var_os(db::ASKPASS_SOCKET) {
        askpass::helper(&socket);
    }
    #[cfg(not(target_family = "wasm"))]
    let mut app = gpui_kit::application().with_assets(assets::Assets);
    #[cfg(target_family = "wasm")]
    let mut app = web::application().with_assets(assets::Assets);
    if ui::background() {
        // macOS: start as an accessory app (no Dock icon, never activated on launch).
        app = app.with_windowing(WindowingRequest::Headless);
    }
    app.run(|cx| {
        trace("app running");
        // GPUI makes the app a regular (Dock) app just before this runs, and the Dock
        // sets up its tile afterwards, replacing an icon set now with the generic
        // "exec" one. So set it now and again once the Dock has caught up.
        ui::set_app_icon();
        cx.spawn(async move |cx| {
            for ms in [250u64, 1000, 3000] {
                cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                cx.update(|_| ui::set_app_icon());
            }
        })
        .detach();
        gpui_kit::init(cx);
        #[cfg(target_family = "wasm")]
        {
            web::add_fonts(cx);
            web::add_sql_highlighting();
        }
        mac_menu::init(cx);
        ui::place_notifications(cx);
        // Light, dark, or as the Mac is (Settings › Appearance).
        ui::apply_appearance(cx);
        // Development aid: LIVINGSTONE_THEME=warm tries the landing page's colours (cream,
        // ink, rust). A mockup: colours hard-coded outside the theme stay as they are.
        if crate::dev_var("LIVINGSTONE_THEME").ok().as_deref() == Some("warm") {
            Theme::update(cx, |t| {
                let c = &mut t.colors;
                let cream: Hsla = rgb(0xfaf7f1).into();
                let paper: Hsla = rgb(0xfffdf9).into();
                let sand: Hsla = rgb(0xf2ede3).into();
                let line: Hsla = rgb(0xe6dfd1).into();
                let ink: Hsla = rgb(0x1d1b18).into();
                let muted: Hsla = rgb(0x6f6a62).into();
                let rust: Hsla = rgb(0xa0522d).into();
                let rust_hover: Hsla = rgb(0x8c4626).into();
                let tint: Hsla = rgb(0xf3e3d5).into();
                c.background = cream;
                c.foreground = ink;
                c.border = line;
                c.input = line;
                c.muted = sand;
                c.muted_foreground = muted;
                c.accent = rgb(0xefe6d8).into();
                c.accent_foreground = ink;
                c.secondary = sand;
                c.secondary_hover = rgb(0xebe4d7).into();
                c.secondary_active = rgb(0xe4dccd).into();
                c.secondary_foreground = ink;
                c.popover = paper;
                c.popover_foreground = ink;
                c.sidebar = sand;
                c.sidebar_border = line;
                c.sidebar_foreground = ink;
                c.sidebar_accent = tint;
                c.sidebar_accent_foreground = ink;
                c.sidebar_primary = rust;
                c.sidebar_primary_foreground = paper;
                c.title_bar = sand;
                c.title_bar_border = line;
                c.tab_bar = sand;
                c.tab = sand;
                c.tab_active = cream;
                c.tab_foreground = muted;
                c.tab_active_foreground = ink;
                c.table = cream;
                c.table_even = cream;
                c.table_head = cream;
                c.table_head_foreground = muted;
                c.table_hover = rgb(0xf5efe5).into();
                c.table_row_border = rgb(0xeee8dc).into();
                c.table_active = tint;
                c.table_active_border = rust;
                c.list = cream;
                c.list_even = cream;
                c.list_head = sand;
                c.list_hover = rgb(0xf0e9dd).into();
                c.list_active = tint;
                c.list_active_border = rust;
                c.status_bar = sand;
                c.status_bar_border = line;
                c.selection = rgb(0xf0d9c4).into();
                c.caret = rust;
                c.ring = rust;
                c.link = rust;
                c.link_hover = rust_hover;
                c.primary = rust;
                c.primary_hover = rust_hover;
                c.primary_active = rgb(0x7a3d21).into();
                c.primary_foreground = paper;
                c.button_primary = rust;
                c.button_primary_hover = rust_hover;
                c.button_primary_active = rgb(0x7a3d21).into();
                c.button_primary_foreground = paper;
                c.scrollbar = cream;
            });
        }
        cx.bind_keys([
            KeyBinding::new("cmd-enter", Run, None),
            KeyBinding::new("cmd-.", CancelQuery, None),
            KeyBinding::new("cmd-s", Commit, None),
            KeyBinding::new("cmd-r", Reload, None),
            // With the sidebar focused, ⌘R refreshes the table list instead.
            KeyBinding::new("cmd-r", RefreshTables, Some("Sidebar")),
            // ⌘T, a new tab: a query, in a database window. Tied to that window, so the
            // Connections window keeps ⌘T for Test (and ⌘N for a new connection).
            // Not ⌘N as well: on the Mac that is a new window.
            KeyBinding::new("cmd-t", NewQuery, Some("Workspace")),
            KeyBinding::new("cmd-w", CloseTab, None),
            KeyBinding::new("cmd-shift-t", ReopenTab, Some("Workspace")),
            KeyBinding::new("cmd-shift-o", ShowConnections, None),
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-k", OpenPalette, None),
            // ⌘P, "Open Quickly": the palette, which finds tables and saved queries.
            KeyBinding::new("cmd-p", OpenPalette, None),
            KeyBinding::new("cmd-m", Minimize, None),
            KeyBinding::new("cmd-h", HideApp, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            // ⌘+ (with or without ⇧), ⌘−, ⌘0: the text size, in every window.
            KeyBinding::new("cmd-=", TextBigger, None),
            KeyBinding::new("cmd-+", TextBigger, None),
            KeyBinding::new("cmd--", TextSmaller, None),
            KeyBinding::new("cmd-0", TextActualSize, None),
            // In a query tab ⌘S saves the query (elsewhere it commits staged edits).
            KeyBinding::new("cmd-s", SaveQuery, Some("QueryTab")),
            KeyBinding::new("cmd-[", GoBack, None),
            KeyBinding::new("cmd-]", GoForward, None),
            // In a table tab only: a context-free binding would outrank an editor's own
            // cmd-f (GPUI ranks those as deepest), so JSON/DDL/SQL search would never run.
            KeyBinding::new("cmd-f", FocusFilter, Some("TableTab")),
            // In a query's results. The SQL editor has its own, for the SQL.
            KeyBinding::new("cmd-f", Find, Some("QueryTab")),
            KeyBinding::new("ctrl-tab", NextTab, None),
            KeyBinding::new("ctrl-shift-tab", PrevTab, None),
            KeyBinding::new("cmd-}", NextTab, None),
            KeyBinding::new("cmd-{", PrevTab, None),
            // ⌘1–4 jump to a pane, as Xcode's do: Tables, Queries, the open tab, its
            // record. A table tab's Rows, Schema and SQL are ⌥⌘1–3.
            KeyBinding::new("cmd-1", FocusTables, None),
            KeyBinding::new("cmd-2", FocusQueries, None),
            KeyBinding::new("cmd-3", FocusTab, None),
            KeyBinding::new("cmd-4", FocusRecord, None),
            // ⌥⌘ and an arrow: the keyboard to the pane on that side, as they sit.
            KeyBinding::new("alt-cmd-left", PaneLeft, Some("Workspace")),
            KeyBinding::new("alt-cmd-right", PaneRight, Some("Workspace")),
            KeyBinding::new("alt-cmd-up", PaneUp, Some("Workspace")),
            KeyBinding::new("alt-cmd-down", PaneDown, Some("Workspace")),
            // The editor has these two for one more cursor above or below: that stays on
            // ⌃⌥↑ / ⌃⌥↓.
            KeyBinding::new("alt-cmd-up", PaneUp, Some("Workspace > Input")),
            KeyBinding::new("alt-cmd-down", PaneDown, Some("Workspace > Input")),
            // Esc goes between a query's SQL and its results too (the editor's own Esc
            // closes its menus first).
            KeyBinding::new("escape", LeaveResults, Some("QueryTab > DataTable")),
            KeyBinding::new("alt-cmd-1", ShowContent, None),
            KeyBinding::new("alt-cmd-2", ShowStructure, None),
            KeyBinding::new("alt-cmd-3", ShowDdl, None),
            // A table shown a page at a time (the bottom bar's limit).
            KeyBinding::new("ctrl-cmd-right", NextPage, Some("TableTab")),
            KeyBinding::new("ctrl-cmd-left", PrevPage, Some("TableTab")),
            KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
            KeyBinding::new("up", SelectPrevConnection, Some("ConnectionList")),
            KeyBinding::new("down", SelectNextConnection, Some("ConnectionList")),
            KeyBinding::new("enter", ConnectSelected, Some("ConnectionList")),
            KeyBinding::new("cmd-backspace", DeleteConnection, Some("ConnectionList")),
            KeyBinding::new("cmd-n", NewConnection, Some("Connections")),
            KeyBinding::new("cmd-t", TestConnection, Some("Connections")),
            KeyBinding::new("up", SidebarUp, Some("TableList")),
            KeyBinding::new("down", SidebarDown, Some("TableList")),
            KeyBinding::new("enter", SidebarOpen, Some("TableList")),
            // Return edits the current cell in place. Query results are read-only: there
            // it goes to the record. The record beside the grid: ⌘I as fields, ⌘⇧I as JSON.
            KeyBinding::new("enter", EditCell, Some("DataTable")),
            KeyBinding::new("cmd-i", ToggleRecord, None),
            KeyBinding::new("cmd-shift-i", ToggleRecordJson, None),
            KeyBinding::new("cmd-d", DuplicateSelectedRows, Some("DataTable")),
            // Unsaved changes (a text box with the keyboard keeps its own ⌘Z). The
            // text box's own actions, so Edit › Undo and Redo work in both.
            KeyBinding::new("cmd-z", input::Undo, Some("TableTab")),
            KeyBinding::new("cmd-shift-z", input::Redo, Some("TableTab")),
            // ↑/↓ that nothing deeper took (the keyboard on a tab's background, the
            // record's, the sidebar's): back to the table list or the grid, and move.
            KeyBinding::new("up", StrayUp, Some("Workspace")),
            // Tab / ⇧Tab: the next field of the record. Bound in the whole window, or the kit
            // would take the keyboard to the next button.
            // Text fields and the SQL editor keep Tab for themselves (deeper contexts).
            KeyBinding::new("tab", NextField, Some("Workspace")),
            KeyBinding::new("shift-tab", PrevField, Some("Workspace")),
            KeyBinding::new("up", SidebarUp, Some("QueryList")),
            KeyBinding::new("down", SidebarDown, Some("QueryList")),
            KeyBinding::new("enter", SidebarOpen, Some("QueryList")),
            KeyBinding::new("down", StrayDown, Some("Workspace")),
            // ⌘O follows the current cell's foreign key, as the ↗ beside it does.
            KeyBinding::new("cmd-o", OpenLink, Some("DataTable")),
            // ←/→ move the current cell along the row (↑/↓ still move rows). The
            // table's own left/right would switch it to selecting columns.
            KeyBinding::new("left", CellLeft, Some("DataTable")),
            KeyBinding::new("right", CellRight, Some("DataTable")),
            // ⇧↑/⇧↓ pick the row above/below too, as in Finder.
            KeyBinding::new("shift-up", ExtendUp, Some("DataTable")),
            KeyBinding::new("shift-down", ExtendDown, Some("DataTable")),
            // ⌘↑/⌘↓ the first and last row, ⌘←/⌘→ the first and last column, as in
            // Numbers. (Back and forward are ⌘[ and ⌘].)
            KeyBinding::new("cmd-up", FirstRow, Some("DataTable")),
            KeyBinding::new("cmd-down", LastRow, Some("DataTable")),
            KeyBinding::new("cmd-left", FirstColumn, Some("DataTable")),
            KeyBinding::new("cmd-right", LastColumn, Some("DataTable")),
            // Hide the column of the last clicked cell.
            KeyBinding::new("cmd-shift-h", HideCurrentColumn, Some("TableTab")),
            // In a grid the Edit menu's actions, as a text box has them: ⌘C copies the
            // cell (or the picked rows), ⌘X cuts, ⌘V pastes, ⌘A picks every loaded row.
            KeyBinding::new("cmd-c", input::Copy, Some("DataTable")),
            KeyBinding::new("cmd-x", input::Cut, Some("DataTable")),
            KeyBinding::new("cmd-v", input::Paste, Some("DataTable")),
            KeyBinding::new("cmd-a", input::SelectAll, Some("DataTable")),
            // ⌫ clears the cell (NULL), as in Numbers; ⌘⌫ deletes the rows.
            KeyBinding::new("backspace", ClearCells, Some("DataTable")),
            KeyBinding::new("delete", ClearCells, Some("DataTable")),
            KeyBinding::new("cmd-backspace", DeleteSelectedRows, Some("DataTable")),
            KeyBinding::new("ctrl-space", gpui_kit::component::input::ShowCompletions, Some("Input")),
            // Help › Keyboard Shortcuts. ? too, but not while typing (no Input in focus).
            KeyBinding::new("cmd-/", ShowShortcuts, None),
            KeyBinding::new("shift-/", ShowShortcuts, Some("Workspace && !Input")),
        ]);
        // The browser demo is its one window, with no Connections or Settings window
        // to open (a second window would cover it). Quitting closes the demo.
        if WEB {
            #[cfg(target_family = "wasm")]
            cx.on_action(|_: &Quit, _| web::quit());
        } else {
            cx.on_action(|_: &Quit, cx| workspace::quit(cx));
            cx.on_action(|_: &ShowConnections, cx| connections::open(cx));
            cx.on_action(|_: &Disconnect, cx| connections::open(cx));
        }
        cx.on_action(|_: &AppearanceLight, cx| ui::set_appearance(0, cx));
        cx.on_action(|_: &AppearanceDark, cx| ui::set_appearance(1, cx));
        cx.on_action(|_: &AppearanceSystem, cx| ui::set_appearance(2, cx));
        cx.on_action(|_: &ReportBug, cx| feedback::report_bug(cx));
        cx.on_action(|_: &SuggestImprovement, cx| feedback::suggest(cx));
        cx.on_action(|_: &StarOnGitHub, cx| feedback::star(cx));
        cx.on_action(|_: &OpenLicenses, cx| feedback::licenses(cx));
        cx.on_action(|_: &About, cx| {
            cx.activate(true);
            ui::show_about();
        });
        // Development aid: LIVINGSTONE_ABOUT=1 opens the About panel on launch.
        if crate::dev_var_os("LIVINGSTONE_ABOUT").is_some() {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
                cx.update(|_| ui::show_about());
            })
            .detach();
        }
        // ⌃⌘F / View › Toggle Full Screen: whichever window is in front. Deferred: a
        // keystroke's action runs while GPUI is updating that very window, and updating
        // it again from inside fails (silently), so toggle once the keystroke is done.
        cx.on_action(|_: &ToggleFullScreen, cx| {
            // Development aid: LIVINGSTONE_NO_FULLSCREEN traces whether the window could be
            // reached right away and once deferred, without going full screen.
            if crate::dev_var_os("LIVINGSTONE_NO_FULLSCREEN").is_some() {
                let Some(window) = cx.active_window().or_else(|| cx.windows().last().copied()) else { return };
                let now = window.update(cx, |_, _, _| ()).is_ok();
                cx.defer(move |cx| {
                    let later = window.update(cx, |_, _, _| ()).is_ok();
                    trace(&format!("ToggleFullScreen: window reachable now={now} deferred={later}"));
                });
                return;
            }
            if let Some(window) = cx.active_window() {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.toggle_fullscreen());
                });
            }
        });
        set_menus(cx);
        // Hide, Minimize and Zoom: the app, and whichever window is in front.
        cx.on_action(|_: &HideApp, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
        cx.on_action(|_: &Minimize, cx| {
            if let Some(window) = cx.active_window() {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.minimize_window());
                });
            }
        });
        cx.on_action(|_: &Zoom, cx| {
            if let Some(window) = cx.active_window() {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.zoom_window());
                });
            }
        });
        // ⌘+ / ⌘− / ⌘0: the text size, kept in the prefs.
        ui::apply_text_size(cx);
        cx.on_action(|_: &TextBigger, cx| ui::step_text_size(1, cx));
        cx.on_action(|_: &TextSmaller, cx| ui::step_text_size(-1, cx));
        cx.on_action(|_: &TextActualSize, cx| ui::step_text_size(0, cx));
        if !ui::background() && !ui::behind() {
            cx.activate(true);
        }
        // Agents find Livingstone through a socket (src/agent.rs). Not for snapshot runs
        // unless LIVINGSTONE_AGENTS asks (testing the agent tools).
        #[cfg(not(target_family = "wasm"))]
        askpass::start(cx);
        #[cfg(not(target_family = "wasm"))]
        if crate::dev_var_os("LIVINGSTONE_SNAP").is_none() || crate::dev_var_os("LIVINGSTONE_AGENTS").is_some() {
            agent::start(cx);
        }
        #[cfg(not(target_family = "wasm"))]
        connections::open_at_launch(cx);
        #[cfg(target_family = "wasm")]
        web::open_demo(cx);
    });
}

/// The menu bar. Again when Appearance changes, for its ✓.
pub fn set_menus(cx: &mut App) {
    let appearance = ui::appearance(cx);
    cx.set_menus(vec![
        Menu {
            name: "Livingstone".into(),
            items: vec![
                MenuItem::action("About Livingstone", About),
                MenuItem::separator(),
                MenuItem::action("Connections…", ShowConnections),
                MenuItem::action("Disconnect", Disconnect),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Livingstone", HideApp),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAllApps),
                MenuItem::separator(),
                MenuItem::action("Quit Livingstone", Quit),
            ],
            disabled: false,
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Query", NewQuery),
                MenuItem::action("Open Quickly…", OpenPalette),
                MenuItem::separator(),
                MenuItem::action("Close Tab", CloseTab),
                MenuItem::action("Reopen Closed Tab", ReopenTab),
                MenuItem::separator(),
                MenuItem::action("Save Query", SaveQuery),
                MenuItem::action("Save Changes", Commit),
                MenuItem::separator(),
                MenuItem::action("Export as CSV…", ExportCsv),
                MenuItem::action("Export as JSON…", ExportJson),
            ],
            disabled: false,
        },
        // The text box's own actions: a grid handles them too (cells and rows).
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
                MenuItem::action("New Row", NewRow),
                MenuItem::action("Duplicate", DuplicateSelectedRows),
                MenuItem::action("Delete Rows", DeleteSelectedRows),
                MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Filter Rows", FocusFilter),
                MenuItem::action("Find in Results", Find),
            ],
            disabled: false,
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Refresh Tables", RefreshTables),
                MenuItem::separator(),
                MenuItem::action("Go to Tables", FocusTables),
                MenuItem::action("Go to Queries", FocusQueries),
                MenuItem::action("Go to Open Tab", FocusTab),
                MenuItem::action("Go to Record", FocusRecord),
                MenuItem::separator(),
                MenuItem::action("Pane on the Left", PaneLeft),
                MenuItem::action("Pane on the Right", PaneRight),
                MenuItem::action("Pane Above", PaneUp),
                MenuItem::action("Pane Below", PaneDown),
                MenuItem::separator(),
                MenuItem::action("Back", GoBack),
                MenuItem::action("Forward", GoForward),
                MenuItem::separator(),
                MenuItem::action("Rows", ShowContent),
                MenuItem::action("Schema", ShowStructure),
                MenuItem::action("Definition", ShowDdl),
                MenuItem::separator(),
                MenuItem::action("Record", ToggleRecord),
                MenuItem::action("Record as JSON", ToggleRecordJson),
                MenuItem::separator(),
                MenuItem::action("Hide Column", HideCurrentColumn),
                MenuItem::action("Show All Columns", ShowAllColumns),
                MenuItem::separator(),
                MenuItem::action("Next Page", NextPage),
                MenuItem::action("Previous Page", PrevPage),
                MenuItem::separator(),
                MenuItem::submenu(Menu {
                    name: "Appearance".into(),
                    items: vec![
                        MenuItem::action("Light", AppearanceLight).checked(appearance == 0),
                        MenuItem::action("Dark", AppearanceDark).checked(appearance == 1),
                        MenuItem::action("System", AppearanceSystem).checked(appearance == 2),
                    ],
                    disabled: false,
                }),
                MenuItem::action("Make Text Bigger", TextBigger),
                MenuItem::action("Make Text Smaller", TextSmaller),
                MenuItem::action("Actual Size", TextActualSize),
                MenuItem::separator(),
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Toggle Full Screen", ToggleFullScreen),
            ],
            disabled: false,
        },
        Menu {
            name: "Query".into(),
            items: vec![MenuItem::action("Run", Run), MenuItem::action("Cancel", CancelQuery), MenuItem::separator(), MenuItem::action("Reload", Reload)],
            disabled: false,
        },
        Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
                MenuItem::separator(),
                MenuItem::action("Show Next Tab", NextTab),
                MenuItem::action("Show Previous Tab", PrevTab),
            ],
            disabled: false,
        },
        Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Keyboard Shortcuts", ShowShortcuts),
                MenuItem::separator(),
                MenuItem::action("Report a Bug…", ReportBug),
                MenuItem::action("Suggest an Improvement…", SuggestImprovement),
                MenuItem::action("Star Livingstone on GitHub", StarOnGitHub),
                MenuItem::separator(),
                MenuItem::action("Open Source Licenses", OpenLicenses),
            ],
            disabled: false,
        },
    ]);
}
