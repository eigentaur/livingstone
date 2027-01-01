//! One open table: Content (grid + row inspector), Structure, DDL.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, IndexPath};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

use crate::column_picker::{ColumnPicker, ColumnsChanged};
use crate::filter_bar::{ApplyFilter, FilterBar};
use crate::grid::GridDelegate;
use crate::links::{self, FkLink, FollowLink};
use crate::save_export::group_thousands;
use crate::shared::{Cell, Shared, shared};
use crate::ui;
use gpui_kit::component::input;
use crate::{Commit, FocusFilter, CopyRow, CopyValue, FilterOutValue, FilterToValue, DeleteRow, DeleteSelectedRows, DuplicateRow, HideColumn, HideCurrentColumn, ShowAllColumns, PasteHere, PinColumn, SelectAllRows, OpenLink, Reload, ShowContent, ShowDdl, ShowStructure};
use gpui_kit::base::actions::Cancel;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Content,
    Structure,
    Ddl,
}

struct Field {
    col: ColumnIdx,
    input: Entity<TextareaState>,
    /// The fetched value as text; `None` for NULL.
    original: Option<String>,
    editable: bool,
    /// A long text of this many bytes, of which only the start is here (see
    /// [`TableTab::load_long`]).
    cut: Option<u64>,
    /// Set for booleans and enums, which get a dropdown instead of the text input.
    choice: Option<ChoiceField>,
    /// Set in the record of several rows.
    many: Option<ManyField>,
    _sub: Subscription,
}

/// A field that stands for a column of several rows ([`TableTab::many`]).
struct ManyField {
    /// Shown when they don't share a value: "3 values".
    hint: SharedString,
    /// The text it started with. Back to that, and each row gets back what it had.
    shown: String,
    /// What was staged in each row then.
    before: Vec<Option<CellInput>>,
    /// In how many rows it is edited.
    edited: usize,
}

struct ChoiceField {
    select: Entity<SelectState<Vec<String>>>,
    choices: Vec<Choice>,
    /// Index of the fetched value; `None` when it isn't one of the choices.
    original: Option<usize>,
    _sub: Subscription,
}

/// One dropdown entry and the edit it stages.
#[derive(Clone, Debug, PartialEq)]
struct Choice {
    label: String,
    input: CellInput,
}

/// The record edits this many selected rows at a time, at most.
const MANY_MAX: usize = 1000;

/// Long texts up to this many bytes are read in full as soon as a row stays in the
/// record, up to the second on request (a text box gets slow with more).
const LONG_AUTO: u64 = 100_000;
const LONG_MAX: u64 = 1_000_000;

pub type AfterSave = Box<dyn FnOnce(&mut Window, &mut App)>;

/// The panel of changes.
const PANEL_W: f32 = 520.;
const PANEL_H: f32 = 340.;
/// The history's first state after Discard (see [`TableTab::discard`]).
const BEFORE_DISCARD: &str = "Before discard";

/// "#5", or "New row".
fn ref_label(row: &RowRef) -> String {
    match row {
        RowRef::New(_) => "New row".into(),
        RowRef::Existing(k) => format!("#{}", k.0.iter().filter_map(|v| v.to_text()).collect::<Vec<_>>().join(", ")),
    }
}

/// The database kept a row from going because others point to it.
fn points_elsewhere(e: &DbError) -> bool {
    e.code.as_deref() == Some("23503") || e.message.contains("FOREIGN KEY")
}

/// What a cell is set to, on one line.
fn input_text(input: &CellInput, max: usize) -> String {
    match input {
        CellInput::Null => "NULL".into(),
        CellInput::Default => "DEFAULT".into(),
        CellInput::Text(t) if t.is_empty() => "empty text".into(),
        CellInput::Text(t) => ui::one_line(t, max),
    }
}

/// Edited, deleted and added, as small squares: the grid's colours for them, stronger.
fn change_colors(cx: &App) -> [Hsla; 3] {
    [pending_amber().1, cx.theme().danger.opacity(0.6), cx.theme().success.opacity(0.6)]
}

/// Where the cursor goes when a cell edit starts.
#[derive(Clone)]
enum EditStart {
    /// The whole value selected (Return, a double-click, Tab).
    Select,
    /// Typing started it: the value replaced by what was typed.
    Typed(String),
}

/// A move in the undo tree.
#[derive(Clone, Copy)]
enum Step {
    Undo,
    Redo,
    /// A click in the history.
    To(usize),
}

/// A grid cell being edited in place (Return, a double-click or typing).
struct CellEdit {
    /// Display row and real column.
    row: usize,
    col: usize,
    input: Entity<InputState>,
    /// The fetched value as text; `None` for NULL (or a new row's DEFAULT).
    original: Option<String>,
    _sub: Subscription,
}

/// Dropdown choices for a boolean or enum column, and which one the fetched value is.
/// `None` for other columns (they keep the text input).
///
/// * booleans: TRUE, FALSE (SQLite: `1`, `0`)
/// * enums: their values, in defined order
/// * plus NULL when the column is nullable, and DEFAULT when it has a default (pg only:
///   SQLite has no `SET col = DEFAULT`)
fn choices_for(dialect: Dialect, column: &Column, value: &Value) -> Option<(Vec<Choice>, Option<usize>)> {
    let text = |t: &str| CellInput::Text(t.to_owned());
    let (mut choices, mut original) = if column.class == TypeClass::Bool {
        // SQLite's TRUE and FALSE are the numbers 1 and 0, and that is what it stores.
        // Anything else in such a column is a value like any other.
        let (fetched, t, f) = match (dialect, value) {
            (Dialect::Postgres, v) => (parse_bool(v).ok()?, ("TRUE", "true"), ("FALSE", "false")),
            (Dialect::Sqlite, Value::Null) => (None, ("1", "1"), ("0", "0")),
            (Dialect::Sqlite, Value::Int(n @ (0 | 1))) => (Some(*n == 1), ("1", "1"), ("0", "0")),
            _ => return None,
        };
        let choices = [t, f].map(|(label, input)| Choice { label: label.into(), input: text(input) }).to_vec();
        (choices, fetched.map(|b| if b { 0 } else { 1 }))
    } else if !column.enum_values.is_empty() {
        let fetched = match value {
            Value::Null => None,
            Value::Text(_) | Value::Int(_) | Value::Float(_) | Value::Real(_) => value.to_text(),
            _ => return None,
        };
        let choices: Vec<Choice> = column.enum_values.iter().map(|v| Choice { label: v.clone(), input: text(v) }).collect();
        let original = fetched.and_then(|f| column.enum_values.iter().position(|v| *v == f));
        (choices, original)
    } else {
        return None;
    };
    if column.nullable {
        if value.is_null() {
            original = Some(choices.len());
        }
        choices.push(Choice { label: "NULL".into(), input: CellInput::Null });
    }
    if let (Dialect::Postgres, Some(default)) = (dialect, &column.default)
        && !default.starts_with("generated ")
    {
        let short: String = default.chars().take(24).collect();
        let more = if default.chars().count() > 24 { "…" } else { "" };
        choices.push(Choice { label: format!("DEFAULT ({short}{more})"), input: CellInput::Default });
    }
    Some((choices, original))
}

/// A boolean as Postgres renders it, `true` or `t`. `Err` when the
/// value isn't recognisably boolean (then the field stays a text input).
fn parse_bool(v: &Value) -> std::result::Result<Option<bool>, ()> {
    match v {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(*b)),
        Value::Text(t) => parse_bool_text(t).map(Some),
        _ => Err(()),
    }
}

fn parse_bool_text(t: &str) -> std::result::Result<bool, ()> {
    match t.trim().to_ascii_lowercase().as_str() {
        "t" | "true" | "1" | "yes" | "y" | "on" => Ok(true),
        "f" | "false" | "0" | "no" | "n" | "off" => Ok(false),
        _ => Err(()),
    }
}

pub struct TableTab {
    /// Rows a page at a time (the bottom bar), or all (`None`). Kept across rebuilds.
    row_limit: Option<u64>,
    /// When the tab was created (loading indicators wait `grid::QUIET`).
    opened: db::time::Instant,
    session: Session,
    pub table: TableRef,
    estimate: Option<u64>,
    detail: Option<Arc<TableDetail>>,
    grid: Option<Entity<TableState<GridDelegate>>>,
    view: View,
    /// The filter rows / SQL above the grid (once the table's details are in).
    filter: Option<Entity<FilterBar>>,
    ddl: Entity<EditorState>,
    /// The DDL's search bar (⌘F) is open: the floating Copy moves below it.
    ddl_searching: bool,
    /// Newer details than the grid was built from, for Structure (see `refresh_schema`).
    structure: Option<Arc<TableDetail>>,
    structure_scroll: ScrollHandle,
    count: Option<u64>,
    counting: Option<CancelHandle>,
    selected: Option<usize>,
    fields: Vec<Field>,
    /// The selected rows the fields stand for, when there are several (without those
    /// marked for deletion), and the selection they were made for.
    many: Vec<(usize, RowRef)>,
    many_picks: Vec<usize>,
    committing: bool,
    /// Several cells staged as one change (`3x`, `x` on picked rows): one undo step.
    batching: bool,

    /// What to do once everything here is saved (`:wq`, "Save" on closing). Dropped
    /// when the save doesn't go through.
    after_save: Option<AfterSave>,
    /// Why the last save didn't go through, and at which row, until something changes.
    save_error: Option<(String, Option<RowRef>)>,
    /// The panel of changes: open, its tab (Changes, SQL, History), and the SQL as it
    /// was at an editor generation.
    changes_open: bool,
    changes_tab: usize,
    changes_sql: Option<(u64, Entity<EditorState>)>,
    error: Option<DbError>,
    /// The inspector's field list, so a clicked column can be scrolled into view.
    inspector_scroll: ScrollHandle,
    /// The record-view field of the last clicked grid column (real column index).
    marked_field: Option<usize>,
    /// The column whose entry the JSON view last selected, so a click marks it once
    /// (and the selection is then the user's to change).
    json_marked: Option<usize>,
    /// The highlight behind that entry (made on first use).
    json_mark: Option<gpui_kit::component::input::RangeDecorationCollection>,
    /// The record is hidden (⌘I). The row stays selected.
    record_hidden: bool,
    /// The record has shown a row, or was asked for (⌘I). Until then it stays away: a
    /// table just opened has no row to show. After that it stays, so that the grid
    /// doesn't change width between rows.
    record_started: bool,
    /// Record view shows JSON instead of fields.
    record_json: bool,
    /// Show the columns hidden in the grid in the record too (below the others).
    show_hidden_fields: bool,
    json_view: Entity<EditorState>,
    /// The JSON view's search bar (⌘F) is open: the floating Copy moves below it.
    json_searching: bool,
    /// The JSON text needs rebuilding (row or pending edits changed).
    json_dirty: bool,
    /// Why the typed JSON can't be staged (invalid, unknown column, …).
    json_error: Option<String>,
    /// The JSON was edited, so the Fields view must be rebuilt before it is shown.
    json_edited: bool,
    demo_clicked: bool,
    /// Columns listed A–Z (grid, record view, pickers) instead of in table order.
    abc: bool,
    /// The connection this tab belongs to: View settings are kept per connection.
    connection: ConnectionId,
    /// The View menu's other toggles (freeze, hide empty, wrap).
    grid_view: crate::grid::GridView,
    /// The View menu was opened by the LIVINGSTONE_VIEW_MENU dev hook.
    demo_view_menu: bool,
    /// The LIVINGSTONE_FIT dev hook has run.
    demo_fitted: bool,
    /// Structure: enum columns whose whole list of values is shown.
    enum_open: std::collections::HashSet<String>,
    /// Which columns the grid shows (the "Columns" popover).
    picker: Option<Entity<ColumnPicker>>,
    /// Set when the tab was opened by following a foreign key.
    initial_where: Option<String>,
    /// The filter in force, as the tab's title shows it (starts as the link's).
    filter_label: Option<String>,
    /// Select the first row once it arrives (after following a link).
    pending_select: bool,
    /// After a save or a reload: the row to select again once the rows are in, its
    /// place (for the one that follows it, if it's gone), and whether the keyboard was
    /// in its record.
    reselect: Option<(db::RowKey, usize, bool)>,
    /// Bumped each time the record's fields are made, so a long value read for older
    /// ones is ignored.
    fields_made: u64,
    /// The cell edited in place, if any.
    cell_edit: Option<CellEdit>,
    /// Every state of the unsaved edits, as a tree (undo, redo, branches).
    history: crate::undo::UndoTree<EditState>,
    /// The editor's generation last recorded in `history`.
    seen_generation: u64,
    /// What the next change is, for the history list, and what it merges with.
    next_label: Option<(String, Option<String>)>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl TableTab {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: Session,
        connection: ConnectionId,
        table: TableRef,
        estimate: Option<u64>,
        initial_where: Option<String>,
        cached: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_view = match crate::dev_var("LIVINGSTONE_VIEW_TOGGLES") {
            Ok(on) => (on.contains("abc"), crate::grid::GridView { freeze_key: on.contains("freeze"), hide_empty: on.contains("empty"), wrap: on.contains("wrap") }),
            Err(_) => ui::saved_grid_view(connection),
        };
        // cmd-f searches inside an editor that has the keyboard (the table's filter otherwise).
        let ddl = cx.new(|cx| EditorState::new(window, cx).language("sql").line_number(true).searchable(true));
        let json_view = cx.new(|cx| EditorState::new(window, cx).language("json").searchable(true));
        // Typing in the JSON view stages the changes as you go.
        let json_sub = cx.subscribe(&json_view, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.stage_json(cx);
            }
        });
        let json_search = ui::watch_search(&json_view, |this: &mut Self| &mut this.json_searching, cx);
        let ddl_search = ui::watch_search(&ddl, |this: &mut Self| &mut this.ddl_searching, cx);
        // Show "Loading…" only if the table's details take longer than the quiet period.
        if !cached {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(crate::grid::QUIET).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        // Always fetch, even when the workspace handed us cached details: if the
        // schema changed since, the grid is rebuilt; if not, nothing happens.
        let reply = session.table(table.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(detail) => {
                    if this.detail.as_deref() != Some(&*detail) {
                        this.set_detail(detail.clone(), window, cx);
                    }
                    cx.emit(DetailLoaded(detail));
                }
                Err(e) if this.detail.is_none() => {
                    this.error = Some(e);
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
        Self {
            opened: db::time::Instant::now(),
            session,
            table,
            estimate,
            detail: None,
            grid: None,
            view: View::Content,
            filter: None,
            ddl,
            ddl_searching: false,
            structure: None,
            structure_scroll: ScrollHandle::new(),
            count: None,
            counting: None,
            selected: None,
            fields: Vec::new(),
            many: Vec::new(),
            many_picks: Vec::new(),
            committing: false,
            batching: false,

            after_save: None,
            save_error: None,
            // Development aid: LIVINGSTONE_CHANGES=0, 1 or 2 opens the panel of changes on that tab.
            changes_open: crate::dev_var_os("LIVINGSTONE_CHANGES").is_some(),
            changes_tab: crate::dev_var("LIVINGSTONE_CHANGES").ok().and_then(|t| t.parse().ok()).unwrap_or(0),
            changes_sql: None,
            error: None,
            inspector_scroll: ScrollHandle::new(),
            marked_field: None,
            json_marked: None,
            json_mark: None,
            // The record sidebar, shown or hidden (⌘I) as it was last left.
            record_hidden: !ui::record_sidebar(),
            record_started: false,
            cell_edit: None,
            history: crate::undo::UndoTree::new(EditState::default()),
            seen_generation: 0,
            next_label: None,
            // Development aid: LIVINGSTONE_RECORD=json opens the record view as JSON.
            record_json: crate::dev_var("LIVINGSTONE_RECORD").as_deref() == Ok("json"),
            show_hidden_fields: false,
            json_view,
            json_dirty: true,
            json_error: None,
            json_edited: false,
            demo_clicked: false,
            picker: None,
            // The connection's View settings from last time.
            // Development aid: LIVINGSTONE_VIEW_TOGGLES=abc,freeze,empty,wrap starts with
            // those on instead (and saves nothing).
            abc: initial_view.0,
            row_limit: ui::default_row_limit(cx),
            grid_view: initial_view.1,
            connection,
            demo_view_menu: false,
            demo_fitted: false,
            enum_open: std::collections::HashSet::new(),
            pending_select: initial_where.is_some(),
            reselect: None,
            fields_made: 0,
            filter_label: initial_where.clone(),
            initial_where,
            focus: cx.focus_handle(),
            json_searching: false,
            _subs: vec![json_sub, json_search, ddl_search],
        }
    }

    pub fn title(&self) -> SharedString {
        match &self.filter_label {
            Some(w) => {
                let short: String = w.chars().take(28).collect();
                let more = if w.chars().count() > 28 { "…" } else { "" };
                format!("{} · {short}{more}", self.table.name).into()
            }
            None => self.table.name.clone().into(),
        }
    }

    /// Opened by following a foreign key (so the sidebar opens its own, unfiltered tab).
    #[cfg(not(target_family = "wasm"))]
    /// What an agent is told about this tab (src/agent.rs): the table, its filter and
    /// the selected row as the record view has it.
    pub fn agent_view(&self, cx: &App) -> serde_json::Value {
        let name = match &self.table.schema {
            Some(s) => format!("{s}.{}", self.table.name),
            None => self.table.name.clone(),
        };
        let row = self.detail.as_ref().filter(|_| self.selected.is_some()).map(|d| {
            let fields: serde_json::Map<String, serde_json::Value> =
                self.fields.iter().filter_map(|f| Some((d.columns().get(f.col.get())?.name.clone(), f.original.clone().or_else(|| f.cut.map(|_| f.input.read(cx).value().to_string())).map(Into::into).unwrap_or(serde_json::Value::Null)))).collect();
            serde_json::Value::Object(fields)
        });
        serde_json::json!({ "kind": "table", "table": name, "filter": self.filter_label, "row_count": self.count, "selected_row": row })
    }

    /// The filter a link opened this table with.
    pub fn link_filter(&self) -> Option<String> {
        self.initial_where.clone()
    }

    pub fn is_linked(&self) -> bool {
        self.initial_where.is_some()
    }

    pub fn pending_count(&self, cx: &App) -> usize {
        self.grid
            .as_ref()
            .and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| e.pending_count()))
            .unwrap_or(0)
    }

    pub fn set_detail(&mut self, detail: Arc<TableDetail>, window: &mut Window, cx: &mut Context<Self>) {
        // The development aids below that set something up do so once, not per rebuild.
        let first = self.detail.is_none();
        let mut delegate = GridDelegate::new(self.session.clone(), detail.clone()).with_limit(self.row_limit);
        let weak = cx.entity().downgrade();
        delegate.on_follow = Some(Rc::new(move |link: FkLink, _: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |_, cx| cx.emit(FollowLink(link)));
        }));
        let weak = cx.entity().downgrade();
        delegate.on_clear_filter = Some(Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| this.clear_filter(window, cx));
        }));
        let grid = cx.new(|cx| TableState::new(delegate, window, cx).sortable(true).col_resizable(true).row_selectable(true).loop_selection(false).select_on_modifier_click(false));
        let initial_where = self.initial_where.clone();
        grid.update(cx, |s, cx| match initial_where {
            Some(w) => {
                let q = s.delegate().query().clone().raw_where(Some(w));
                s.delegate_mut().set_query(q, cx);
            }
            None => s.delegate_mut().load_next(cx),
        });
        self._subs.push(ui::refit_columns(&grid, cx));
        let filter = cx.new(|cx| FilterBar::new(&self.session, detail.clone(), self.initial_where.clone(), window, cx));
        self._subs.push(cx.subscribe_in(&filter, window, |this, _, f: &ApplyFilter, window, cx| this.apply_filter(f, window, cx)));
        self.filter = Some(filter.clone());
        let sub = cx.subscribe_in(&grid, window, |this, _, ev: &TableEvent, window, cx| {
            // The rows draw themselves (`render_tr`) and can't ask the table which
            // one is selected while it renders them, so they get told.
            if let Some(g) = &this.grid {
                g.update(cx, |s, cx| {
                    let current = s.selected_row();
                    if s.delegate().current != current {
                        s.delegate_mut().current = current;
                        cx.notify();
                    }
                });
            }
            if let TableEvent::ClearSelection = ev {
                this.select_row(None, window, cx);
                cx.notify();
            }
            // Double-click, like Return: edit the clicked cell in place.
            if let TableEvent::DoubleClickedRow(_) = ev {
                this.start_cell_edit(EditStart::Select, window, cx);
            }
            if let TableEvent::SelectRow(ix) = ev {
                // ↑/↓, ⇧↑/⇧↓ and the page keys pass through a cell's text box, which has one
                // line. Like Return, they keep what was typed: no text box stays behind.
                if let (Some(edit), Some(g)) = (&this.cell_edit, &this.grid)
                    && g.read(cx).selected_row() != Some(edit.row)
                {
                    this.finish_cell_edit(true, 0, true, window, cx);
                }
                // One row selected (a click or ↑/↓) ends a multi-row pick. Events
                // arrive late: if the table no longer has this row selected, a pick
                // has replaced the selection since, so leave it.
                if let Some(g) = &this.grid
                    && g.read(cx).selected_row() == Some(*ix)
                {
                    g.update(cx, |s, _| {
                        s.delegate_mut().picks.multi.clear();
                        s.delegate_mut().picks.anchor = Some(*ix);
                    });
                }
                if this.multi_count(cx) > 0 {
                    return;
                }
                // A mouse click remembers its column; keyboard navigation doesn't.
                let clicked = this.grid.as_ref().and_then(|g| g.read(cx).delegate().clicked_col.take());
                this.select_row(Some(*ix), window, cx);
                // It becomes the current cell; the record view follows it without taking the keyboard.
                if let Some(col) = clicked {
                    this.set_cursor(col, cx);
                    this.mark_field(col, cx);
                } else if let Some(col) = this.grid.as_ref().and_then(|g| {
                    let d = g.read(cx).delegate();
                    d.shown_columns().first().copied().filter(|_| d.cursor_col.is_none())
                }) {
                    // A row always has a current cell, so the first → moves off it.
                    this.set_cursor(col, cx);
                }
            }
        });
        self._subs.push(sub);
        // Re-render the status bar as pages arrive.
        self._subs.push(cx.observe_in(&grid, window, |this, grid, window, cx| {
            this.record_history(cx);
            // Development aid: LIVINGSTONE_FIT=1,3 fits those columns (grid positions) to
            // their values once rows are in, as a double-click on their edges does.
            if !grid.read(cx).delegate().rows.is_empty()
                && !this.demo_fitted
                && let Ok(spec) = crate::dev_var("LIVINGSTONE_FIT")
            {
                this.demo_fitted = true;
                let grid = grid.clone();
                window.defer(cx, move |window, cx| {
                    grid.update(cx, |s, cx| {
                        for ix in spec.split(',').filter_map(|c| c.trim().parse::<usize>().ok()) {
                            s.fit_col(ix, window, cx);
                        }
                    });
                });
            }
            // Development aid: LIVINGSTONE_VIEW_MENU=x,y opens the View menu there (window
            // points) once rows are in.
            if !grid.read(cx).delegate().rows.is_empty()
                && !this.demo_view_menu
                && let Some((x, y)) = crate::dev_var("LIVINGSTONE_VIEW_MENU").ok().and_then(|v| {
                    let (x, y) = v.split_once(',')?;
                    Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))
                })
            {
                this.demo_view_menu = true;
                let menu = this.view_menu(cx);
                window.defer(cx, move |window, cx| crate::mac_menu::open(menu, point(px(x), px(y)), window, cx));
            }
            // Development aid: LIVINGSTONE_CLICK=row:col replays a mouse click on a cell
            // (column recorded, then the row selected) once the first page is in.
            if !grid.read(cx).delegate().rows.is_empty()
                && let Some((row, col)) = crate::dev_var("LIVINGSTONE_CLICK")
                    .ok()
                    .and_then(|v| v.split_once(':').and_then(|(r, c)| Some((r.parse::<usize>().ok()?, c.parse::<usize>().ok()?))))
                && !this.demo_clicked
            {
                this.demo_clicked = true;
                grid.read(cx).delegate().clicked_col.set(Some(col));
                grid.read(cx).delegate().menu_col.set(Some(col));
                grid.update(cx, |s, cx| s.set_selected_row(row, cx));
                // A real click puts the keyboard in the grid too.
                let focus = grid.read(cx).focus_handle(cx);
                focus.focus(window, cx);
                // Development aid: LIVINGSTONE_MENU=1 then opens that row's right-click menu
                // (LIVINGSTONE_MENU=2 also highlights its second item).
                if let Ok(menu) = crate::dev_var("LIVINGSTONE_MENU") {
                    let grid = grid.clone();
                    cx.spawn_in(window, async move |_, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                        let _ = cx.update(|window, cx| {
                            let handle = grid.read(cx).focus_handle(cx);
                            let m = grid.update(cx, |t, _| t.delegate_mut().row_menu(row)).target(handle);
                            crate::mac_menu::open(m, point(px(420.), px(150.)), window, cx);
                        });
                        if menu == "2" {
                            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                            let _ = cx.update(|window, cx| {
                                window.dispatch_action(Box::new(crate::mac_menu::MenuDown), cx);
                                window.dispatch_action(Box::new(crate::mac_menu::MenuDown), cx);
                            });
                        }
                    })
                    .detach();
                }
                // Development aid: LIVINGSTONE_JSON=<object> then types that into the JSON view
                // (LIVINGSTONE_JSON=focus only shows the JSON view and gives it the keyboard;
                // LIVINGSTONE_JSON=view only shows it).
                if let Ok(json) = crate::dev_var("LIVINGSTONE_JSON") {
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.record_json = true;
                            if json == "view" {
                                cx.notify();
                                return;
                            }
                            if json != "focus" {
                                this.json_view.update(cx, |s, cx| s.set_value(json, window, cx));
                                this.json_dirty = false;
                                this.stage_json(cx);
                            }
                            this.json_view.update(cx, |s, cx| s.focus(window, cx));
                        });
                    })
                    .detach();
                }
            }
            // Development aid: LIVINGSTONE_DUPLICATE=row runs right-click › Duplicate Row on
            // that row once the first page is in.
            if !grid.read(cx).delegate().rows.is_empty()
                && let Some(row) = crate::dev_var("LIVINGSTONE_DUPLICATE").ok().and_then(|r| r.parse::<usize>().ok())
                && !this.demo_clicked
            {
                this.demo_clicked = true;
                grid.update(cx, |s, _| s.delegate_mut().menu_target = Some((row, 0)));
                this.duplicate_row(window, cx);
            }
            // Development aid: LIVINGSTONE_PICK=1,3,5 ⌘-clicks those rows ("all" = ⌘A);
            // LIVINGSTONE_PICK_DELETE=1 then presses ⌫.
            if !grid.read(cx).delegate().rows.is_empty()
                && let Ok(spec) = crate::dev_var("LIVINGSTONE_PICK")
                && !this.demo_clicked
            {
                this.demo_clicked = true;
                grid.update(cx, |s, cx| {
                    if spec == "all" {
                        crate::grid::pick_all(s, cx);
                    }
                    for row in spec.split(',').filter_map(|r| r.trim().parse::<usize>().ok()) {
                        crate::grid::pick(s, row, crate::grid::Pick::Toggle, cx);
                    }
                });
                // LIVINGSTONE_EXPORT_PICKED=<path>: export the picked rows there as CSV.
                if let (Ok(path), Some((load, _))) = (crate::dev_var("LIVINGSTONE_EXPORT_PICKED"), this.picked_rows_loader(cx)) {
                    cx.spawn(async move |_, _| {
                        let ok = match load().await {
                            Ok(rows) => std::fs::write(&path, db::export(ExportFormat::Csv, &rows.columns, &rows.rows)).is_ok(),
                            Err(_) => false,
                        };
                        crate::trace(&format!("export picked to {path}: {ok}"));
                    })
                    .detach();
                }
                if crate::dev_var_os("LIVINGSTONE_PICK_DELETE").is_some() {
                    this.delete_row(window, cx);
                }
                crate::trace(&format!("picked {:?}", grid.read(cx).delegate().picks.multi));
            }
            if this.reselect.is_some() && !grid.read(cx).delegate().is_loading() {
                let again = this.reselect.take().and_then(|(key, at, in_record)| {
                    let d = grid.read(cx).delegate();
                    let n = d.new_ids().len() + d.rows.len();
                    let found = (0..n).find(|&ix| d.row_key(ix).as_ref() == Some(&key));
                    // Gone (deleted, or not in the filter anymore): the row now there.
                    Some((found.or((n > 0).then(|| at.min(n - 1)))?, in_record && found.is_some()))
                });
                if let Some((ix, in_record)) = again {
                    grid.update(cx, |s, cx| s.set_selected_row(ix, cx));
                    this.selected = Some(ix);
                    this.refresh_record(window, cx);
                    // The keyboard stays where it was: in the rows, or in the record.
                    if in_record {
                        this.focus_record(window, cx);
                    }
                }
            }
            if this.pending_select && !grid.read(cx).delegate().rows.is_empty() {
                this.pending_select = false;
                grid.update(cx, |s, cx| s.set_selected_row(0, cx));
                this.select_row(Some(0), window, cx);
                // Development aid: LIVINGSTONE_STAGE=col=value stages an edit on that row.
                if let Some((col, value)) = crate::dev_var("LIVINGSTONE_STAGE").ok().and_then(|v| v.split_once('=').map(|(c, v)| (c.to_owned(), v.to_owned())))
                    && let Some(c) = this.detail.as_ref().and_then(|d| d.column(&col))
                {
                    this.with_editor(cx, |ed, key| ed.set_cell(key.clone(), c, CellInput::Text(value)));
                    this.select_row(Some(0), window, cx);
                }
            }
            cx.notify();
        }));
        let view = self.grid_view;
        grid.update(cx, |s, cx| {
            s.delegate_mut().set_view(view);
            s.refresh(cx);
        });
        let columns = detail.columns().iter().map(|c| (c.name.clone(), c.type_name.clone())).collect();
        let picker = cx.new(|cx| ColumnPicker::new(columns, window, cx));
        let target = grid.clone();
        let (connection, table) = (self.connection, detail.table.clone());
        self._subs.push(cx.subscribe(&picker, move |_, picker, ColumnsChanged { visible, pinned }: &ColumnsChanged, cx| {
            target.update(cx, |s, cx| {
                s.delegate_mut().set_visible(visible, pinned);
                s.refresh(cx);
            });
            // Pins are kept per table, between sessions.
            ui::save_pins(connection, &table, &picker.read(cx).pinned_names());
            cx.notify();
        }));
        // Development aid: LIVINGSTONE_PIN=total,notes pins those instead.
        let pins = match crate::dev_var("LIVINGSTONE_PIN") {
            Ok(names) => names.split(',').map(|n| n.trim().to_string()).collect(),
            Err(_) => ui::saved_pins(self.connection, &detail.table),
        };
        if !pins.is_empty() {
            picker.update(cx, |p, cx| p.set_pinned(&pins, cx));
        }
        // Development aid: LIVINGSTONE_SORT=total:desc sorts by a column on open.
        if let Some(spec) = crate::dev_var("LIVINGSTONE_SORT").ok().filter(|_| first) {
            let (col, dir) = match spec.split_once(':') {
                Some((c, "desc")) => (c.to_owned(), SortDir::Desc),
                Some((c, _)) => (c.to_owned(), SortDir::Asc),
                None => (spec.clone(), SortDir::Asc),
            };
            grid.update(cx, |s, cx| s.delegate_mut().sort_by(&col, dir, cx));
        }
        // Development aid: LIVINGSTONE_HIDE=notes,created_at hides columns on open.
        if let Some(hide) = crate::dev_var("LIVINGSTONE_HIDE").ok().filter(|_| first) {
            let names: Vec<&str> = hide.split(',').map(str::trim).collect();
            picker.update(cx, |p, cx| p.hide(&names, cx));
        }
        self.picker = Some(picker);
        self.detail = Some(detail);
        self.structure = None;
        // If the tab already had the keyboard while loading, hand it to the grid.
        let had_focus = self.focus.is_focused(window);
        self.grid = Some(grid.clone());
        self.reset_history(cx);
        // Columns A–Z, as this connection's tabs were last left.
        if self.abc {
            self.apply_abc(cx);
        }
        if had_focus {
            grid.read(cx).focus_handle(cx).focus(window, cx);
        }
        // Development aids: LIVINGSTONE_FILTER rows apply at once; LIVINGSTONE_EXPORT=<path>
        // exports the (filtered) table there as CSV, skipping the save panel.
        if first && filter.update(cx, |f, cx| f.demo_rows(window, cx)) {
            let f = filter.read(cx).current(cx);
            self.apply_filter(&f, window, cx);
        }
        if let Ok(path) = crate::dev_var("LIVINGSTONE_EXPORT") {
            let fetch = grid.read(cx).delegate().exporter();
            cx.spawn(async move |_, _| {
                let ok = match fetch().await {
                    Ok(rows) => std::fs::write(&path, db::export(ExportFormat::Csv, &rows.columns, &rows.rows)).is_ok(),
                    Err(_) => false,
                };
                crate::trace(&format!("export to {path}: {ok}"));
            })
            .detach();
        }
        // Development aid: LIVINGSTONE_ABC=1 opens with columns A–Z.
        if crate::dev_var_os("LIVINGSTONE_ABC").is_some() {
            self.abc = true;
        }
        if self.abc {
            self.apply_abc(cx);
        }
        self.refresh_count(cx);
        // Development aid: LIVINGSTONE_VIEW=structure|ddl opens that view first.
        match crate::dev_var("LIVINGSTONE_VIEW").as_deref().ok().filter(|_| first) {
            Some("structure") => self.set_view(View::Structure, window, cx),
            Some("ddl") => self.set_view(View::Ddl, window, cx),
            _ => {}
        }
        // Development aid: LIVINGSTONE_STRUCTURE=bottom scrolls Structure to its end,
        // LIVINGSTONE_STRUCTURE=open:banks follows its link to that table.
        if let Some(spec) = crate::dev_var("LIVINGSTONE_STRUCTURE").ok().filter(|_| first) {
            if spec == "bottom" {
                self.structure_scroll.scroll_to_bottom();
            } else if let Some(fk) = self.detail.as_ref().and_then(|d| d.references.iter().find(|fk| spec.strip_prefix("open:") == Some(fk.to.name.as_str()))) {
                cx.emit(OpenStructure(fk.to.clone()));
            }
        }
        cx.notify();
    }

    fn refresh_count(&mut self, cx: &mut Context<Self>) {
        let Some(grid) = &self.grid else { return };
        if let Some(c) = self.counting.take() {
            c.cancel();
        }
        let reply = grid.read(cx).delegate().count();
        self.counting = Some(reply.cancel_handle());
        self.count = None;
        cx.spawn(async move |this, cx| {
            let n = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.counting = None;
                this.count = n.ok();
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_filter(&mut self, f: &ApplyFilter, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let unchanged = {
            let q = grid.read(cx).delegate().query();
            let same_filters = q.filters().len() == f.filters.len()
                && q.filters().iter().zip(&f.filters).all(|(a, (name, op))| q.detail().column_at(a.column).name == *name && a.op == *op);
            same_filters && q.matches_any() == f.any && q.raw_where_sql() == f.raw.as_deref()
        };
        if unchanged {
            return;
        }
        grid.update(cx, |s, cx| {
            let mut q = s.delegate().query().clone().clear_filters().match_any(f.any).raw_where(f.raw.clone());
            for (name, op) in &f.filters {
                if let Ok(next) = q.clone().filter(name, op.clone()) {
                    q = next;
                }
            }
            s.delegate_mut().set_query(q, cx);
        });
        // The tab's title follows the filter (a cleared one drops it).
        self.filter_label = filter_summary(&f.filters, f.any, f.raw.as_deref());
        self.select_row(None, window, cx);
        self.refresh_count(cx);
        cx.notify();
    }

    fn set_grid_view(&mut self, view: crate::grid::GridView, cx: &mut Context<Self>) {
        self.grid_view = view;
        ui::save_grid_view(self.connection, self.abc, view);
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, cx| {
                s.delegate_mut().set_view(view);
                s.refresh(cx);
            });
        }
        cx.notify();
    }

    /// The View menu: how the grid shows its columns and text.
    fn view_menu(&self, cx: &mut Context<Self>) -> crate::mac_menu::Menu {
        let v = self.grid_view;
        let has_key = self.grid.as_ref().is_some_and(|g| g.read(cx).delegate().detail().primary_key().is_some());
        let hidden = self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().hidden_empty());
        let tab = cx.entity().downgrade();
        let set = move |f: fn(&mut crate::grid::GridView)| {
            let tab = tab.clone();
            move |_: &mut Window, cx: &mut App| {
                let _ = tab.update(cx, |t, cx| {
                    let mut v = t.grid_view;
                    f(&mut v);
                    t.set_grid_view(v, cx);
                });
            }
        };
        let tab = cx.entity().downgrade();
        crate::mac_menu::Menu::new()
            .item("Columns A–Z", move |window, cx| {
                let _ = tab.update(cx, |t, cx| t.toggle_abc(window, cx));
            })
            .checked(self.abc)
            .item(if has_key { "Freeze ID Column" } else { "Freeze First Column" }, set(|v| v.freeze_key = !v.freeze_key))
            .checked(v.freeze_key)
            .separator()
            .item(if hidden > 0 { format!("Hide Empty Columns ({hidden})") } else { "Hide Empty Columns".into() }, set(|v| v.hide_empty = !v.hide_empty))
            .checked(v.hide_empty)
            .item("Wrap Long Text", set(|v| v.wrap = !v.wrap))
            .checked(v.wrap)
    }

    fn view_button(&self, cx: &mut Context<Self>) -> Button {
        let on = self.abc || self.grid_view != crate::grid::GridView::default();
        let tab = cx.entity().downgrade();
        Button::new("view-menu")
            .small()
            .ghost()
            .label("View")
            .dropdown_caret(true)
            .when(on, |b| gpui_kit::component::Selectable::selected(b, true))
            .on_click(move |ev: &ClickEvent, window, cx| {
                let Some(menu) = tab.update(cx, |t, cx| t.view_menu(cx)).ok() else { return };
                let at = ev.position();
                window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
            })
    }

    /// Columns A–Z everywhere in this tab, or back to table order.
    fn toggle_abc(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.abc = !self.abc;
        ui::save_grid_view(self.connection, self.abc, self.grid_view);
        self.apply_abc(cx);
        // Rebuild the record view in the new order (staged edits stay).
        self.select_row(self.selected, window, cx);
    }

    fn apply_abc(&mut self, cx: &mut Context<Self>) {
        let on = self.abc;
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, cx| {
                s.delegate_mut().set_alphabetical(on);
                s.refresh(cx);
            });
        }
        if let Some(p) = &self.picker {
            p.update(cx, |p, cx| p.set_alphabetical(on, cx));
        }
        if let Some(f) = &self.filter {
            f.update(cx, |f, cx| f.set_alphabetical(on, cx));
        }
        cx.notify();
    }

    /// What Export saves, for its menu.
    fn export_scope(&self, cx: &App) -> Vec<String> {
        let Some(grid) = &self.grid else { return Vec::new() };
        let d = grid.read(cx).delegate();
        let mut scope = Vec::new();
        if self.multi_count(cx) == 0 {
            let filtered = d.is_filtered();
            scope.push(match self.count {
                Some(n) => format!("{} {}{}", group_thousands(n as usize), if n == 1 { "row" } else { "rows" }, if filtered { " that match the filter" } else { "" }),
                None if filtered => "All rows that match the filter".into(),
                None => "All rows".into(),
            });
        }
        let hidden = d.detail().columns().len().saturating_sub(d.shown_columns().len());
        if hidden > 0 {
            scope.push(format!("Without {hidden} hidden {}", if hidden == 1 { "column" } else { "columns" }));
        }
        scope
    }

    fn export(&mut self, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = &self.grid else { return };
        let note = (self.pending_count(cx) > 0).then(|| "Unsaved edits are not included.".to_string());
        if self.multi_count(cx) > 0 {
            return self.export_picked(format, note, window, cx);
        }
        let fetch = grid.read(cx).delegate().exporter();
        crate::save_export::save(&self.table.name, format, fetch, note, window, cx);
    }

    /// Export the picked rows (⌘/⇧-click, ⌘A), shown columns only, as saved: from
    /// what's loaded, with values cut short for the grid fetched whole. New rows
    /// aren't saved yet, so they're left out.
    fn export_picked(&mut self, format: ExportFormat, note: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((load, new)) = self.picked_rows_loader(cx) else { return };
        let note = match (note, new) {
            (n, 0) => n,
            (n, new) => Some(format!("{}{new} new {} not included, they aren't saved yet.", n.map(|n| n + " ").unwrap_or_default(), if new == 1 { "row" } else { "rows" })),
        };
        crate::save_export::save(&self.table.name, format, load, note, window, cx);
    }

    /// The picked rows for an export, and how many new (unsaved) ones were left out.
    #[allow(clippy::type_complexity)]
    fn picked_rows_loader(&self, cx: &App) -> Option<(impl FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = db::Result<Rows>>>> + 'static, usize)> {
        let grid = self.grid.as_ref()?;
        let d = grid.read(cx).delegate();
        let detail = d.detail().clone();
        let indices: Vec<ColumnIdx> = detail.column_indices().collect();
        let shown = d.shown_columns().to_vec();
        let columns: Arc<[ColumnMeta]> = shown
            .iter()
            .filter_map(|&i| detail.columns().get(i))
            .map(|c| ColumnMeta { name: c.name.clone(), type_name: c.type_name.clone(), class: c.class })
            .collect();
        let mut picked = d.picks.multi.clone();
        picked.sort_unstable();
        let (mut rows, mut fetch, mut new) = (Vec::new(), Vec::new(), 0);
        for r in picked {
            if matches!(d.slot(r), Some(crate::grid::Slot::New(_))) {
                new += 1;
                continue;
            }
            let (Some(values), key) = (d.row_values(r), d.row_key(r)) else { continue };
            let mut out = Vec::with_capacity(shown.len());
            for (j, &i) in shown.iter().enumerate() {
                let v = values.get(i).cloned().unwrap_or(Value::Null);
                if let (Value::Truncated(_), Some(k), Some(&c)) = (&v, &key, indices.get(i)) {
                    fetch.push((rows.len(), j, self.session.cell(detail.clone(), k.clone(), c)));
                }
                out.push(v);
            }
            rows.push(out);
        }
        let load = move || -> std::pin::Pin<Box<dyn std::future::Future<Output = db::Result<Rows>>>> {
            Box::pin(async move {
                for (r, j, reply) in fetch {
                    rows[r][j] = reply.await?;
                }
                Ok(Rows { columns, rows })
            })
        };
        Some((load, new))
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(filter) = &self.filter {
            filter.update(cx, |f, cx| f.clear(window, cx));
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(grid) = self.grid.clone() {
            let row = self.selected.filter(|_| self.multi_count(cx) == 0);
            self.reselect = row.and_then(|r| Some((grid.read(cx).delegate().row_key(r)?, r, self.record_focused(window, cx))));
            grid.update(cx, |s, cx| s.delegate_mut().refetch(cx));
        }
        self.select_row(None, window, cx);
        self.refresh_count(cx);
        self.refresh_schema(true, window, cx);
        if self.view == View::Ddl {
            self.load_ddl(window, cx);
        }
    }

    /// Fetch the table's details again, in case its definition changed (an ALTER in a
    /// query tab). Structure shows the new ones at once. The grid is rebuilt from them
    /// only when `rebuild` (Reload), it would differ, and no edits are waiting in it.
    fn refresh_schema(&mut self, rebuild: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.is_none() {
            return; // still loading, or failed
        }
        let reply = self.session.table(self.table.clone());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(detail) = reply.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                let stale = this.detail.as_ref().is_some_and(|d| !same_grid(d, &detail));
                if rebuild && stale && this.pending_count(cx) == 0 {
                    this.rebuild(detail.clone(), window, cx);
                } else {
                    this.structure = Some(detail.clone());
                    cx.notify();
                }
                cx.emit(DetailLoaded(detail));
            });
        })
        .detach();
    }

    /// Build the grid again for changed columns, keeping the filter, the sort, the hidden
    /// columns and the keyboard's place.
    fn rebuild(&mut self, detail: Arc<TableDetail>, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.filter.as_ref().map(|f| f.read(cx).state(cx));
        let sort: Vec<(String, SortDir)> = self.grid.as_ref().map_or_else(Vec::new, |g| {
            let q = g.read(cx).delegate().query();
            q.sort_keys().iter().map(|k| (q.detail().column_at(k.column).name.clone(), k.dir)).collect()
        });
        let hidden = self.picker.as_ref().map_or_else(Vec::new, |p| p.read(cx).hidden_names());
        let focused = window.focused(cx);
        let in_tab = self.focus.contains_focused(window, cx);
        self.set_detail(detail, window, cx);
        if let (Some(state), Some(bar)) = (filter, self.filter.clone()) {
            bar.update(cx, |b, cx| b.restore(state, window, cx));
            let f = bar.read(cx).current(cx);
            self.apply_filter(&f, window, cx);
        }
        if let Some(grid) = self.grid.clone() {
            grid.update(cx, |s, cx| {
                let d = s.delegate_mut();
                let q = sort.iter().fold(d.query().clone(), |q, (name, dir)| q.clone().then_sort(name, *dir).unwrap_or(q));
                if !q.sort_keys().is_empty() {
                    d.set_query(q, cx);
                }
            });
        }
        if let Some(picker) = self.picker.clone().filter(|_| !hidden.is_empty()) {
            picker.update(cx, |p, cx| p.hide(&hidden.iter().map(String::as_str).collect::<Vec<_>>(), cx));
        }
        // The inputs that had the keyboard may be gone, and new filter rows take it.
        if in_tab {
            self.focus_handle(cx).focus(window, cx);
        } else if let Some(f) = focused {
            f.focus(window, cx);
        }
    }

    /// Build the inspector for a row: one input per column, showing staged edits.
    fn select_row(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.json_dirty = true;
        self.json_error = None;
        self.json_edited = false;
        self.fields_made += 1;
        self.selected = row;
        // The inputs are rebuilt (a reload after ⌘S does this too): the keyboard,
        // if it was in one, goes to the new field of the same column.
        let had_keyboard = self
            .fields
            .iter()
            .find(|f| f.input.read(cx).focus_handle(cx).contains_focused(window, cx) || f.choice.as_ref().is_some_and(|c| c.select.read(cx).focus_handle(cx).contains_focused(window, cx)))
            .map(|f| f.col.get());
        self.fields.clear();
        self.many.clear();
        self.many_picks.clear();
        if row.is_none() && self.multi_count(cx) > 0 {
            self.make_many_fields(window, cx);
            return self.restore_keyboard(had_keyboard, window, cx);
        }
        let (Some(row), Some(grid)) = (row, self.grid.clone()) else {
            if had_keyboard.is_some() {
                self.focus_handle(cx).focus(window, cx);
            }
            cx.notify();
            return;
        };
        let d = grid.read(cx).delegate();
        let Some(values) = d.row_values(row) else { return };
        let row_ref = d.row_ref(row);
        let is_new = matches!(row_ref, Some(RowRef::New(_)));
        // (A row marked for deletion takes no edits.)
        let editable_table = d.editor.is_some() && !d.is_deleted(row);
        let staged: Vec<Option<CellInput>> = d
            .detail()
            .column_indices()
            .map(|c| match (&d.editor, &row_ref) {
                (Some(ed), Some(r)) => ed.pending(r, c).cloned(),
                _ => None,
            })
            .collect();
        let cols: Vec<ColumnIdx> = d.detail().column_indices().collect();
        let columns: Vec<Column> = d.detail().columns().to_vec();
        let dialect = self.session.info().dialect;
        let mut order: Vec<usize> = (0..cols.len()).collect();
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        ui::order_columns(&mut order, &names, self.abc);
        for i in order {
            let col = cols[i];
            let value = &values[i];
            let original = value.to_text().filter(|_| !matches!(value, Value::Truncated(_)));
            let editable = editable_table && !columns[i].generated() && !matches!(value, Value::Truncated(_) | Value::Bytes(_));
            let shown = match &staged[i] {
                Some(CellInput::Text(t)) => t.clone(),
                Some(_) => String::new(),
                // A read-only boolean reads as the grid shows it (TRUE, not 1).
                None if columns[i].class == TypeClass::Bool => ui::bool_text(value)
                    .map(String::from)
                    .or_else(|| value.to_text())
                    .unwrap_or_default(),
                None => value.to_text().unwrap_or_default(),
            };
            let cut = match value {
                Value::Truncated(t) if matches!(t.preview, Preview::Text(_)) => Some(t.total_len),
                _ => None,
            };
            let is_null = matches!(staged[i], Some(CellInput::Null)) || (staged[i].is_none() && value.is_null());
            // A new row's untouched column takes its default on insert.
            let placeholder = if is_new && staged[i].is_none() { "DEFAULT" } else if is_null { "NULL" } else { "" };
            let choice = choices_for(dialect, &columns[i], value).map(|(choices, fetched)| {
                // The staged edit if there is one, else the fetched value.
                let current = match &staged[i] {
                    Some(input) => choices.iter().position(|c| c.input == *input),
                    None => fetched,
                };
                (choices, current, fetched)
            });
            self.push_field(Field { col, input: self.text_field(shown, placeholder.into(), window, cx), original, editable, cut, choice: None, many: None, _sub: Subscription::new(|| {}) }, choice, window, cx);
        }
        self.restore_keyboard(had_keyboard, window, cx);
        self.load_long(None, window, cx);
        cx.notify();
    }

    /// One line, wrapping and growing with a long value (up to 10 lines, then it
    /// scrolls), so it can be read whole. Enter keeps the value and goes back to the
    /// grid, ⇧Enter adds a line break.
    fn text_field(&self, shown: String, placeholder: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).submit_on_enter(true).default_value(shown).placeholder(placeholder))
    }

    /// Add a field to the record, with what typing and picking in it do. `choice`: the
    /// values to pick from, the one shown and the fetched one.
    fn push_field(&mut self, mut field: Field, choice: Option<(Vec<Choice>, Option<usize>, Option<usize>)>, window: &mut Window, cx: &mut Context<Self>) {
        let field_ix = self.fields.len();
        field._sub = cx.subscribe_in(&field.input, window, move |this, _, ev: &InputEvent, window, cx| {
            // Staged as you type (and on Enter or leaving the field). Only typing:
            // a value set from code (Set NULL) stages its own edit. (In the record of
            // several rows no value is.)
            let typing = matches!(ev, InputEvent::Change) && this.fields.get(field_ix).is_some_and(|f| f.many.is_some() || f.input.read(cx).focus_handle(cx).is_focused(window));
            if typing || (this.many.is_empty() && matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur)) {
                this.stage_field(field_ix, window, cx);
            }
            // The grid's current cell goes along, so that is where Enter returns to.
            if matches!(ev, InputEvent::Focus) {
                this.follow_field(field_ix, cx);
            }
            // Enter ends the editing, as in a cell. ⇧Enter is a line break.
            if matches!(ev, InputEvent::PressEnter { shift: false, .. }) {
                this.back_to_grid(window, cx);
            }
        });
        field.choice = choice.map(|(choices, current, original)| {
            let labels: Vec<String> = choices.iter().map(|c| c.label.clone()).collect();
            let searchable = labels.len() > 8;
            let select = cx.new(|cx| SelectState::new(labels, current.map(IndexPath::new), window, cx).searchable(searchable));
            let sub = cx.subscribe_in(&select, window, move |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                let SelectEvent::Confirm(Some(label)) = ev else { return };
                this.stage_choice(field_ix, label, cx);
                this.follow_field(field_ix, cx);
                // Picked: done, as with Enter in a text. (Once its list has closed.)
                cx.defer_in(window, |this, window, cx| this.back_to_grid(window, cx));
            });
            ChoiceField { select, choices, original, _sub: sub }
        });
        self.fields.push(field);
    }

    /// The fields were made again: the keyboard, if it was in one, goes to the new
    /// field of the same column.
    fn restore_keyboard(&mut self, col: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(col) = col {
            match self.fields.iter().find(|f| f.col.get() == col) {
                Some(Field { choice: Some(c), editable: true, .. }) => c.select.update(cx, |s, cx| s.focus(window, cx)),
                Some(f) => f.input.update(cx, |s, cx| s.focus(window, cx)),
                None => self.focus_handle(cx).focus(window, cx),
            }
        }
        cx.notify();
    }

    /// The record of several rows: a field per column, with the value they share or how
    /// many different ones there are.
    fn make_many_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let d = grid.read(cx).delegate();
        let picks = d.picks.multi.clone();
        let detail = d.detail().clone();
        let cols: Vec<ColumnIdx> = detail.column_indices().collect();
        // What is staged, by row. (Asking the editor cell by cell looks through all of
        // its rows each time.)
        let mut staged: HashMap<String, HashMap<ColumnIdx, CellInput>> = HashMap::new();
        for change in d.editor.as_ref().map(|e| e.changes()).unwrap_or_default() {
            if let ChangeKind::Edited { column, after, .. } = change.what {
                staged.entry(format!("{:?}", change.row)).or_default().insert(column, after);
            }
        }
        let refs: Vec<Option<RowRef>> = picks.iter().map(|&row| d.row_ref(row)).collect();
        let edits: Vec<Option<&HashMap<ColumnIdx, CellInput>>> = refs.iter().map(|r| if staged.is_empty() { None } else { staged.get(&format!("{:?}", r.as_ref()?)) }).collect();
        let pending = |at: usize, col: ColumnIdx| -> Option<CellInput> {
            match refs[at].as_ref()? {
                new @ RowRef::New(_) => d.editor.as_ref()?.pending(new, col).cloned(),
                RowRef::Existing(_) => edits[at]?.get(&col).cloned(),
            }
        };
        let many: Vec<(usize, usize, RowRef)> = if d.editor.is_some() && picks.len() <= MANY_MAX {
            picks.iter().enumerate().filter(|&(_, &row)| !d.is_deleted(row)).filter_map(|(at, &row)| Some((at, row, refs[at].clone()?))).collect()
        } else {
            Vec::new()
        };
        let dialect = self.session.info().dialect;
        let mut order: Vec<usize> = (0..cols.len()).collect();
        let names: Vec<&str> = detail.columns().iter().map(|c| c.name.as_str()).collect();
        ui::order_columns(&mut order, &names, self.abc);
        type Made = (ColumnIdx, String, SharedString, bool, Option<(Vec<Choice>, Option<usize>, Option<usize>)>, Vec<Option<CellInput>>);
        let made: Vec<Made> = order
            .into_iter()
            .map(|i| {
                let (col, column) = (cols[i], &detail.columns()[i]);
                let value = shared(picks.iter().enumerate().map(|(at, &row)| match (pending(at, col), d.fetched(row, i)) {
                    (Some(input), _) => Cell::staged(&input),
                    (None, Some(v)) => Cell::of(v),
                    (None, None) => Cell::Default,
                }));
                let (mut shown, hint) = value.show();
                let binary = picks.iter().any(|&row| matches!(d.fetched(row, i), Some(Value::Bytes(_)) | Some(Value::Truncated(db::Truncated { preview: Preview::Bytes(_), .. }))));
                // A key belongs to one row.
                let editable = !many.is_empty() && !binary && !column.generated() && detail.primary_key().is_none_or(|pk| !pk.contains(&col));
                let choice = choices_for(dialect, column, &Value::Null).map(|(choices, _)| {
                    let current = match (&value, pending(0, col), d.fetched(picks[0], i)) {
                        (Shared::Same(_), Some(input), _) => choices.iter().position(|c| c.input == input),
                        (Shared::Same(_), None, Some(v)) => choices_for(dialect, column, v).and_then(|(_, fetched)| fetched),
                        _ => None,
                    };
                    if let Some(ix) = current {
                        // A read-only boolean reads as the grid shows it (TRUE, not 1).
                        shown = if choices[ix].input == CellInput::Null { String::new() } else { choices[ix].label.clone() };
                    }
                    (choices, current, None)
                });
                let before = many.iter().map(|(at, ..)| pending(*at, col)).collect();
                (col, shown, hint.into(), editable, choice, before)
            })
            .collect();
        self.many = many.into_iter().map(|(_, row, r)| (row, r)).collect();
        self.many_picks = picks;
        for (col, shown, hint, editable, choice, before) in made {
            let input = self.text_field(shown.clone(), hint.clone(), window, cx);
            let edited = before.iter().flatten().count();
            let many = Some(ManyField { hint, shown, before, edited });
            self.push_field(Field { col, input, original: None, editable, cut: None, choice: None, many, _sub: Subscription::new(|| {}) }, choice, window, cx);
        }
    }

    /// Change one column of every row the record stands for, as one step in the history.
    /// `f` says what a row gets, from its place among them and its fetched value.
    fn edit_many(&mut self, ix: usize, label: &str, f: impl Fn(usize, Option<&Value>) -> Option<CellInput>, cx: &mut Context<Self>) {
        let (Some(grid), Some(col)) = (self.grid.clone(), self.fields.get(ix).map(|f| f.col)) else { return };
        let n = self.many.len();
        self.note(format!("{label} {} of {n} rows", self.column_name(col.get())), Some(format!("many {}", col.get())));
        self.json_dirty = true;
        let many = &self.many;
        let edited = grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let mut edited = 0;
            for (at, (row, row_ref)) in many.iter().enumerate() {
                // Still that row: others may have come or gone above it.
                if d.row_ref(*row).as_ref() != Some(row_ref) {
                    continue;
                }
                let input = f(at, d.fetched(*row, col.get()));
                let Some((ed, r)) = d.edit_row(*row) else { continue };
                match input {
                    Some(input) => {
                        ed.set_cell(r, col, input);
                        edited += 1;
                    }
                    None => ed.revert_cell(&r, col),
                }
            }
            cx.notify();
            edited
        });
        if let Some(many) = self.fields.get_mut(ix).and_then(|f| f.many.as_mut()) {
            many.edited = edited;
        }
        cx.notify();
    }

    /// Read the row's long texts, of which the grid has only the start, in full: the
    /// one in column `edit`, which then gets the keyboard, or all that aren't too long,
    /// once the row has been here for a moment (not each one ↓ passes).
    fn load_long(&mut self, edit: Option<ColumnIdx>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(grid), Some(row)) = (&self.grid, self.selected) else { return };
        let wanted: Vec<ColumnIdx> = self
            .fields
            .iter()
            .filter(|f| match edit {
                Some(col) => f.col == col && f.cut.is_some(),
                None => self.record_shown(cx) && f.cut.is_some_and(|n| n <= LONG_AUTO),
            })
            .map(|f| f.col)
            .collect();
        let d = grid.read(cx).delegate();
        let (Some(key), false) = (d.row_key(row), wanted.is_empty()) else { return };
        let (session, detail, made) = (self.session.clone(), d.detail().clone(), self.fields_made);
        cx.spawn_in(window, async move |this, cx| {
            if edit.is_none() {
                cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
            }
            for col in wanted {
                if !this.read_with(cx, |t, _| t.fields_made == made).unwrap_or(false) {
                    return;
                }
                let result = session.cell(detail.clone(), key.clone(), col).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.fields_made != made {
                        return;
                    }
                    match result {
                        Ok(value) => this.fill_long(&key, col, value, edit.is_some(), window, cx),
                        Err(e) if edit.is_some() => ui::notify_error(&e, window, cx),
                        // The start of it stays, marked as such.
                        Err(_) => {}
                    }
                });
            }
        })
        .detach();
    }

    /// A long text has been read in full: into the grid's row and its field.
    fn fill_long(&mut self, key: &db::RowKey, col: ColumnIdx, value: Value, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        // JSON being typed was made from the short one. It is read again another time.
        if self.record_json && (self.json_edited || self.json_view.read(cx).focus_handle(cx).is_focused(window)) {
            return;
        }
        let (Some(grid), Some(row), Some(text)) = (self.grid.clone(), self.selected, value.to_text()) else { return };
        if matches!(value, Value::Bytes(_)) || !grid.update(cx, |s, _| s.delegate_mut().fill(key, col, value)) {
            return;
        }
        let (editable, staged) = {
            let d = grid.read(cx).delegate();
            let staged = d.editor.as_ref().zip(d.row_ref(row)).is_some_and(|(ed, r)| ed.pending(&r, col).is_some());
            (d.editor.is_some() && !d.is_deleted(row), staged)
        };
        let Some(field) = self.fields.iter_mut().find(|f| f.col == col) else { return };
        (field.original, field.editable, field.cut) = (Some(text.clone()), editable, None);
        if !staged {
            field.input.clone().update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.json_dirty = true;
        if edit {
            self.focus_field(col.get(), window, cx);
        }
        cx.notify();
    }

    /// The keyboard went into a field of the record: its column is the current one in
    /// the grid too, scrolled into sight.
    fn follow_field(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(col) = self.fields.get(ix).map(|f| f.col.get()) else { return };
        self.marked_field = Some(col);
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, cx| {
                let at = s.delegate().shown_columns().iter().position(|c| *c == col);
                if let Some(at) = at.filter(|_| s.delegate().cursor_col != Some(col)) {
                    s.delegate_mut().cursor_col = Some(col);
                    s.scroll_to_col(at, cx);
                }
            });
        }
        cx.notify();
    }

    /// The field of table column `col` (real index): scrolled into view, marked, and
    /// given the keyboard. Enter and Esc give it back to the grid.
    fn focus_field(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.mark_field(col, cx) else { return };
        let field = &self.fields[ix];
        match &field.choice {
            // A value that can't be changed can still be selected and copied.
            _ if !field.editable => field.input.update(cx, |s, cx| s.focus(window, cx)),
            // Text: the keyboard, with the cursor after the value, to add to it.
            None => field.input.update(cx, |s, cx| {
                s.focus(window, cx);
                let end = s.value().len();
                s.set_selected_range(end..end, cx);
            }),
            // A boolean or enum: its dropdown, focused, so Enter (or Space) opens it.
            Some(choice) => choice.select.update(cx, |s, cx| s.focus(window, cx)),
        }
        cx.notify();
    }

    /// The record is showing, of one row or several.
    pub fn record_open(&self, cx: &App) -> bool {
        self.view == View::Content && self.grid.is_some() && self.error.is_none() && !self.record_hidden && (self.selected.is_some() || self.multi_count(cx) > 0)
    }

    /// Development aid (tools/keys-check.sh): where the keyboard is, the picked row,
    /// whether the record shows, the view and the page.
    #[cfg(feature = "shots")]
    pub fn dev_state(&self, window: &Window, cx: &App) -> String {
        let grid_focus = self.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window));
        let focus = if self.record_focused(window, cx) {
            "record"
        } else if grid_focus {
            "grid"
        } else if self.focus.is_focused(window) {
            "tab"
        } else if self.focus.contains_focused(window, cx) {
            // In the tab but not the grid: the filter (or a toolbar control).
            "filter"
        } else {
            "elsewhere"
        };
        let view = match self.view {
            View::Content => "rows",
            View::Structure => "schema",
            View::Ddl => "sql",
        };
        let row = self.selected.map_or("none".into(), |r| r.to_string());
        let record = if !self.record_shown(cx) { "hidden" } else if self.selected.is_some() || self.multi_count(cx) > 0 { "shown" } else { "empty" };
        let page = self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().offset());
        let edited = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| e.pending_kinds().0)).unwrap_or(0);
        let col = self.grid.as_ref().and_then(|g| g.read(cx).delegate().cursor_col).map_or("none".into(), |c| c.to_string());
        format!("tab=table:{} focus={focus} view={view} row={row} col={col} record={record} offset={page} picked={} edited={edited} added={} failed={}", self.table.name, self.multi_count(cx), self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().new_ids().len()), self.save_error.is_some())
    }

    /// The record is beside the grid, with or without a row in it.
    fn record_shown(&self, cx: &App) -> bool {
        !self.record_hidden && (self.record_started || self.selected.is_some() || self.multi_count(cx) > 0)
    }

    /// For the window's record button: whether the record shows, `None` where there
    /// can't be one (Schema, SQL, an error).
    pub fn record_toggle(&self, cx: &App) -> Option<bool> {
        (self.view == View::Content && self.grid.is_some() && self.error.is_none()).then(|| self.record_shown(cx))
    }

    pub fn record_json(&self) -> bool {
        self.record_json
    }

    /// The keyboard is in the record (a field, a dropdown, the JSON).
    pub fn record_focused(&self, window: &Window, cx: &App) -> bool {
        self.json_view.read(cx).focus_handle(cx).contains_focused(window, cx)
            || self.fields.iter().any(|f| {
                f.input.read(cx).focus_handle(cx).contains_focused(window, cx)
                    || f.choice.as_ref().is_some_and(|c| c.select.read(cx).focus_handle(cx).contains_focused(window, cx))
            })
    }

    /// The keyboard into the record: to the current cell's field (or the first
    /// shown one), read-only ones too, or to the JSON.
    pub fn focus_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.record_json && self.multi_count(cx) == 0 {
            self.json_view.update(cx, |s, cx| s.focus(window, cx));
            return cx.notify();
        }
        let (shown, _) = self.field_order(cx);
        let cursor = self.grid.as_ref().and_then(|g| g.read(cx).delegate().cursor_col).or(self.marked_field);
        let col = cursor.filter(|c| shown.iter().any(|&ix| self.fields[ix].col.get() == *c)).or_else(|| shown.first().map(|&ix| self.fields[ix].col.get()));
        if let Some(col) = col {
            self.focus_field(col, window, cx);
        }
    }

    /// Tab (1) or ⇧Tab (-1) in the record: the keyboard to the next or previous field,
    /// from the last on to the first, a text all selected as Tab does in any form.
    pub fn step_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(now) = self.fields.iter().position(|f| {
            f.input.read(cx).focus_handle(cx).contains_focused(window, cx) || f.choice.as_ref().is_some_and(|c| c.select.read(cx).focus_handle(cx).contains_focused(window, cx))
        }) else {
            return;
        };
        let (mut order, hidden) = self.field_order(cx);
        if self.show_hidden_fields {
            order.extend(hidden);
        }
        let Some(at) = order.iter().position(|&ix| ix == now) else { return };
        let ix = order[(at as isize + delta).rem_euclid(order.len() as isize) as usize];
        self.focus_field(self.fields[ix].col.get(), window, cx);
        self.fields[ix].input.update(cx, |s, cx| {
            let end = s.value().len();
            s.set_selected_range(0..end, cx);
        });
        self.follow_field(ix, cx);
    }

    /// ⌘4: the keyboard to the record, which is opened if it was hidden.
    pub fn open_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() && self.multi_count(cx) == 0 {
            return;
        }
        self.record_hidden = false;
        self.load_long(None, window, cx);
        self.focus_record(window, cx);
    }

    /// ⌘O: follow the current cell's foreign key, as its ↗ does.
    fn open_link(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected else { return };
        let link = self.grid.as_ref().and_then(|g| {
            let d = g.read(cx).delegate();
            d.link_at(row, d.cursor_col?)
        });
        if let Some(link) = link {
            cx.emit(FollowLink(link));
        }
    }

    /// Right-click › View Record (as JSON): shown in that form, even if it was.
    fn view_record(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (hidden, json) = ui::show_record(json);
        self.record_hidden = hidden;
        self.set_record_json(json, window, cx);
        self.load_long(None, window, cx);
        cx.notify();
    }

    /// ⌘I / ⌘⇧I or the window's record button: show the record beside the grid as fields
    /// or JSON, switch between them, or hide it (remembered).
    pub fn toggle_record(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (hidden, json) = ui::toggle_record(!self.record_shown(cx), self.record_json, json);
        self.record_hidden = hidden;
        self.record_started = true;
        self.set_record_json(json, window, cx);
        // Hidden with the keyboard in it: back to the grid.
        if hidden && self.record_focused(window, cx) {
            self.back_to_grid(window, cx);
        }
        self.load_long(None, window, cx);
        cx.notify();
    }

    fn set_record_json(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.record_json == json {
            return;
        }
        // The keyboard in the side being hidden: it goes to the other one.
        let had_keyboard = self.record_focused(window, cx);
        self.record_json = json;
        self.json_dirty = true;
        self.json_error = None;
        // Fields show edits made in the JSON.
        if !json && std::mem::take(&mut self.json_edited) {
            self.select_row(self.selected, window, cx);
        }
        if had_keyboard {
            self.focus_record(window, cx);
        }
        cx.notify();
    }

    fn cell_edit_focused(&self, window: &Window, cx: &App) -> bool {
        self.cell_edit.as_ref().is_some_and(|e| e.input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// A key typed in the grid (no ⌘, ⌃ or ⌥): edit the current cell, starting
    /// with that character, as in a spreadsheet.
    fn type_into_cell(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if m.platform || m.control || m.alt || m.function || self.cell_edit.is_some() {
            return;
        }
        // Space: Quick Look, as in Finder.
        if ev.keystroke.key == "space" && self.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window)) {
            self.quick_look(window, cx);
            return cx.stop_propagation();
        }
        let Some(ch) = ev.keystroke.key_char.as_ref().filter(|c| c.chars().all(|c| !c.is_control()) && c.as_str() != " ") else { return };
        let grid_focused = self.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window));
        if !grid_focused {
            return;
        }
        if self.start_cell_edit(EditStart::Typed(ch.clone()), window, cx) {
            cx.stop_propagation();
        }
    }

    /// Stage `input` in a cell (`None` puts back the fetched value).
    fn stage_cell(&mut self, row: usize, col: usize, input: Option<CellInput>, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let verb = match &input {
            None => "Revert",
            Some(CellInput::Null) => "NULL in",
            Some(_) => "Edit",
        };
        self.note(self.cell_label(verb, Some(row), col, cx), None);
        let undo = grid.update(cx, |s, cx| {
            let Some(c) = s.delegate().column_idx(col) else { return false };
            let Some((ed, r)) = s.delegate_mut().edit_row(row) else { return false };
            if ed.pending(&r, c) == input.as_ref() {
                return false;
            }
            match input.clone() {
                Some(i) => ed.set_cell(r.clone(), c, i),
                None => ed.revert_cell(&r, c),
            }
            cx.notify();
            true
        });
        if undo && !self.batching {
            self.record_history(cx);
        }
        self.json_dirty = true;
        cx.notify();
    }

    /// The record shows what is now staged (its fields are rebuilt).
    fn refresh_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let col = self.grid.as_ref().and_then(|g| g.read(cx).delegate().cursor_col);
        self.select_row(self.selected, window, cx);
        if let Some(col) = col {
            self.mark_field(col, cx);
        }
    }

    /// The current cell: display row and real column. None with several rows selected.
    fn current_cell(&self, cx: &App) -> Option<(usize, usize)> {
        Some((self.selected?, self.current_col(cx)?))
    }

    /// The current cell's column (real index), which stays while rows are added to it.
    fn current_col(&self, cx: &App) -> Option<usize> {
        let d = self.grid.as_ref()?.read(cx).delegate();
        d.cursor_col.or_else(|| d.shown_columns().first().copied())
    }

    /// Select display row `ix` (clamped), scrolled into view, the current column kept.
    fn goto_row(&mut self, ix: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let n = {
            let d = grid.read(cx).delegate();
            d.new_ids().len() + d.rows.len()
        };
        if n == 0 {
            return;
        }
        let ix = ix.clamp(0, n as isize - 1) as usize;
        grid.update(cx, |s, cx| {
            s.delegate_mut().picks.multi.clear();
            s.set_selected_row(ix, cx);
            s.scroll_to_row(ix, cx);
            cx.notify();
        });
        self.select_row(Some(ix), window, cx);
        if let Some(col) = grid.read(cx).delegate().cursor_col {
            self.mark_field(col, cx);
        }
    }

    /// The first or last shown column.
    fn set_column_at(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().shown_columns().len()) as isize;
        // move_cursor clamps: a jump past either end lands on it.
        self.move_cursor(if last { n } else { -n }, window, cx);
    }

    /// The context menu's actions (copy, delete) act on the menu's target: aim it
    /// at the current cell, or the picked rows.
    fn aim_menu(&mut self, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let target = {
            let d = grid.read(cx).delegate();
            let row = d.picks.multi.first().copied().or(self.selected);
            let col = d.cursor_col.or_else(|| d.shown_columns().first().copied());
            row.zip(col)
        };
        grid.update(cx, |s, _| s.delegate_mut().menu_target = target);
    }

    /// "#5" for a saved row (its primary key), "a new row" for one not saved yet.
    fn row_label(&self, row: Option<usize>, cx: &App) -> String {
        let Some(d) = row.and_then(|r| self.grid.as_ref().map(|g| (r, g.read(cx).delegate()))) else { return String::new() };
        match d.1.row_ref(d.0) {
            Some(RowRef::New(_)) => "a new row".into(),
            _ => d.1.row_key(d.0).map(|k| format!("#{}", k.0.iter().filter_map(|v| v.to_text()).collect::<Vec<_>>().join(", "))).unwrap_or_default(),
        }
    }

    /// "Edit name of #5".
    fn cell_label(&self, verb: &str, row: Option<usize>, col: usize, cx: &App) -> String {
        let at = self.row_label(row, cx);
        let name = self.column_name(col);
        if at.is_empty() { format!("{verb} {name}") } else { format!("{verb} {name} of {at}") }
    }

    fn column_name(&self, col: usize) -> String {
        self.detail.as_ref().and_then(|d| d.columns().get(col)).map(|c| c.name.clone()).unwrap_or_default()
    }

    /// Name the change about to be made (for the history list); `merge` joins it to
    /// the last step when that had the same key and was just made.
    fn note(&mut self, label: String, merge: Option<String>) {
        self.next_label = Some((label, merge));
    }

    /// Start the history afresh from the edits as they are (a new grid, a save).
    fn reset_history(&mut self, cx: &App) {
        let ed = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref());
        self.history = crate::undo::UndoTree::new(ed.map(|e| e.state()).unwrap_or_default());
        self.seen_generation = ed.map_or(0, |e| e.generation());
        self.next_label = None;
    }

    /// If the staged edits changed since last time, add the new state to the history.
    fn record_history(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref()) else { return };
        if ed.generation() == self.seen_generation {
            return;
        }
        self.seen_generation = ed.generation();
        let state = ed.state();
        self.save_error = None;
        self.changes_open &= state.count() > 0;
        let (label, merge) = self.next_label.take().unwrap_or_else(|| ("Change".into(), None));
        self.history.record(state, label, merge);
        cx.notify();
    }

    /// ⌘Z, ⌘⇧Z, or a click in the history.
    fn undo_step(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        // An open cell edit is staged first, so it can be undone like the rest.
        if self.cell_edit.is_some() {
            self.finish_cell_edit(true, 0, true, window, cx);
        }
        self.record_history(cx);
        let state = match step {
            Step::Undo => self.history.undo(),
            Step::Redo => self.history.redo(),
            Step::To(ix) => self.history.jump(ix),
        }
        .cloned();
        let Some(state) = state else {
            let what = if matches!(step, Step::Redo) { "Nothing to redo" } else { "Nothing to undo" };
            ui::notify_error(&DbError::new(ErrorKind::Refused, what), window, cx);
            return;
        };
        let Some(grid) = self.grid.clone() else { return };
        let generation = grid.update(cx, |s, cx| {
            let new = s.delegate().new_ids();
            let g = s.delegate_mut().editor.as_mut().map(|ed| {
                ed.restore(&state);
                ed.generation()
            });
            // New rows came or went, moving the rows below them: start afresh.
            if s.delegate().new_ids() != new {
                s.delegate_mut().picks.multi.clear();
            }
            cx.notify();
            g
        });
        self.seen_generation = generation.unwrap_or(self.seen_generation);
        self.save_error = None;
        self.changes_open &= state.count() > 0;
        self.json_dirty = true;
        let n = { let d = grid.read(cx).delegate(); d.new_ids().len() + d.rows.len() };
        self.selected = self.selected.filter(|&r| r < n);
        if let Some(r) = self.selected {
            grid.update(cx, |s, cx| s.set_selected_row(r, cx));
        }
        self.refresh_record(window, cx);
        cx.notify();
    }

    /// The history: one line per state, in the order made, indented where a branch
    /// starts. The current one is marked; a click goes there.
    fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, accent, hover) = (theme.muted_foreground, ui::accent(cx), theme.list_hover);
        let current = self.history.current();
        let layout = self.history.layout();
        let tab = cx.entity().downgrade();
        let rows: Vec<AnyElement> = self
            .history
            .nodes()
            .iter()
            .enumerate()
            .rev()
            .map(|(ix, n)| {
                let (depth, branch) = layout[ix];
                let tab = tab.clone();
                let count = n.state.count();
                h_flex()
                    .id(("history", ix))
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(ui::RADIUS)
                    .cursor_pointer()
                    .hover(move |d| d.bg(hover))
                    .child(div().w(px(14. * depth as f32)).flex_none())
                    .child(div().w(px(10.)).text_color(if ix == current { accent } else { muted }).child(if ix == current { "●" } else if branch { "└" } else { "○" }))
                    .child(div().flex_1().when(ix == current, |d| d.font_weight(FontWeight::MEDIUM)).child(n.label.clone()))
                    .child(div().text_xs().text_color(muted).child(if count == 0 { "no changes".to_string() } else { format!("{count} {}", if count == 1 { "change" } else { "changes" }) }))
                    .on_click(move |_, window, cx| {
                        let _ = tab.update(cx, |t, cx| t.undo_step(Step::To(ix), window, cx));
                    })
                    .into_any_element()
            })
            .collect();
        div().id("history-list").max_h(px(PANEL_H)).flex().flex_col().overflow_y_scroll().children(rows)
    }

    /// Stage one value in several cells, as one step in the history. NULL skips
    /// (and says so) columns that can't hold it.
    fn set_cells(&mut self, cells: Vec<(usize, usize)>, input: CellInput, window: &mut Window, cx: &mut Context<Self>) {
        let generated = |this: &Self, col: usize| this.detail.as_ref().and_then(|d| d.columns().get(col)).is_some_and(Column::generated);
        if cells.iter().any(|&(_, c)| generated(self, c)) {
            return ui::notify_error(&DbError::new(ErrorKind::Refused, "This is a generated column. The database fills it in."), window, cx);
        }
        let nullable = |this: &Self, col: usize| this.detail.as_ref().and_then(|d| d.columns().get(col)).is_none_or(|c| c.nullable);
        let (ok, refused): (Vec<_>, Vec<_>) = cells.into_iter().partition(|&(_, c)| input != CellInput::Null || nullable(self, c));
        if !refused.is_empty() {
            let names: Vec<String> = refused.iter().map(|&(_, c)| self.column_name(c)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            ui::notify_error(&DbError::new(ErrorKind::Refused, format!("Can't be NULL: {}", names.join(", "))), window, cx);
        }
        if ok.is_empty() {
            return;
        }
        let label = match (ok.len(), &input) {
            (1, _) => {
                let verb = if input == CellInput::Null { "NULL in" } else { "Edit" };
                self.cell_label(verb, Some(ok[0].0), ok[0].1, cx)
            }
            (n, CellInput::Null) => format!("NULL in {n} cells"),
            (n, _) => format!("Edit {n} cells"),
        };
        self.batching = true;
        for (row, col) in ok {
            self.stage_cell(row, col, Some(input.clone()), cx);
        }
        self.batching = false;
        self.note(label, None);
        self.record_history(cx);
        self.refresh_record(window, cx);
    }

    /// Edit the current cell in place: a text box over it, with the value selected
    /// (or, when typing started it, that character). Texts that don't fit one line
    /// (long, or several lines) are edited in the record instead. Whether an edit
    /// started.
    fn start_cell_edit(&mut self, how: EditStart, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Never drop an open edit: stage it first.
        if self.cell_edit.is_some() {
            self.finish_cell_edit(true, 0, false, window, cx);
            if self.cell_edit.is_some() {
                return false;
            }
        }
        let (Some(grid), Some(row)) = (self.grid.clone(), self.selected) else { return false };
        if self.multi_count(cx) > 0 || self.view != View::Content {
            return false;
        }
        let d = grid.read(cx).delegate();
        let Some(col) = d.cursor_col.or_else(|| d.shown_columns().first().copied()) else { return false };
        if d.editor.is_none() {
            let why = match d.editable_reason {
                Some(NotEditable::ReadOnlyConnection) => "This connection is read-only. You can change that under Connections.",
                Some(NotEditable::NoPrimaryKey) => "This table has no primary key or unique column to tell its rows apart, so they can't be edited here.",
                Some(NotEditable::NotATable) | None => "This is a view. Only tables can be edited.",
            };
            ui::notify_error(&DbError::new(ErrorKind::Refused, why), window, cx);
            return false;
        }
        let (Some(values), Some(row_ref), Some(cidx)) = (d.row_values(row), d.row_ref(row), d.column_idx(col)) else { return false };
        let value = values[col].clone();
        let column = d.detail().columns()[col].clone();
        let staged = d.editor.as_ref().and_then(|ed| ed.pending(&row_ref, cidx).cloned());
        let is_new = matches!(row_ref, RowRef::New(_));
        let text = match &staged {
            Some(CellInput::Text(t)) => t.clone(),
            Some(_) => String::new(),
            None if column.class == TypeClass::Bool => ui::bool_text(&value).map(String::from).or_else(|| value.to_text()).unwrap_or_default(),
            None => value.to_text().unwrap_or_default(),
        };
        let refuse = match &value {
            _ if d.is_deleted(row) => Some("This row is marked for deletion. Undo that to edit it."),
            _ if column.generated() => Some("This is a generated column. The database fills it in."),
            Value::Bytes(_) => Some("Binary values can't be edited"),
            Value::Truncated(t) if matches!(t.preview, Preview::Bytes(_)) => Some("Binary values can't be edited"),
            Value::Truncated(t) if t.total_len > LONG_MAX => Some("This value is too long to edit"),
            _ => None,
        };
        if let Some(why) = refuse {
            ui::notify_error(&DbError::new(ErrorKind::Refused, why), window, cx);
            return false;
        }
        if self.edited_in_record(row, col, cx) {
            self.edit_in_record(cidx, window, cx);
            return true;
        }
        let is_null = matches!(staged, Some(CellInput::Null)) || (staged.is_none() && value.is_null());
        let placeholder = if is_new && staged.is_none() { "DEFAULT" } else if is_null { "NULL" } else { "" };
        let original = value.to_text().filter(|_| !is_new);
        // A boolean or enum: its values in a pop-up at the cell, not a text box.
        if let Some((choices, fetched)) = choices_for(self.session.info().dialect, &column, &value) {
            let current = match &staged {
                Some(input) => choices.iter().position(|c| &c.input == input),
                None => fetched,
            };
            let at = d.cursor_bounds.get().map(|b| b.bottom_left()).unwrap_or_else(|| point(px(400.), px(300.)));
            let tab = cx.entity().downgrade();
            let mut menu = crate::mac_menu::Menu::new().popup();
            for (ix, c) in choices.into_iter().enumerate() {
                let tab = tab.clone();
                // The fetched value again: nothing to stage (an earlier edit is undone).
                let input = (Some(ix) != fetched).then_some(c.input);
                menu = menu
                    .item(c.label, move |window, cx| {
                        let _ = tab.update(cx, |t, cx| t.pick_choice(row, col, input.clone(), window, cx));
                    })
                    .checked(Some(ix) == current);
            }
            window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
            return true;
        }
        let start = match &how {
            EditStart::Typed(t) => t.clone(),
            _ => text,
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(start).placeholder(placeholder));
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            match how {
                EditStart::Select => s.select_all(window, cx),
                _ => {
                    let end = s.value().len();
                    s.set_selected_range(end..end, cx);
                }
            }
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.finish_cell_edit(true, 0, true, window, cx),
            // Clicking elsewhere keeps what was typed (and leaves the keyboard there).
            InputEvent::Blur => this.finish_cell_edit(true, 0, false, window, cx),
            _ => {}
        });
        grid.update(cx, |s, cx| {
            s.delegate_mut().inline = Some((row, col, input.clone()));
            cx.notify();
        });
        self.cell_edit = Some(CellEdit { row, col, input, original, _sub: sub });
        cx.notify();
        true
    }

    /// Whether this cell's text is edited in the record: it is long, or has several lines.
    fn edited_in_record(&self, row: usize, col: usize, cx: &App) -> bool {
        let Some(d) = self.grid.as_ref().map(|g| g.read(cx).delegate()) else { return false };
        let staged = match (&d.editor, d.row_ref(row), d.column_idx(col)) {
            (Some(ed), Some(r), Some(c)) => ed.pending(&r, c),
            _ => None,
        };
        let long = |t: &str| t.contains('\n') || t.chars().count() > 512;
        match (staged, d.row_values(row).as_ref().and_then(|v| v.get(col))) {
            (Some(CellInput::Text(t)), _) => long(t),
            (Some(_), _) => false,
            (None, Some(Value::Text(t))) => long(t),
            (None, v) => matches!(v, Some(Value::Truncated(_))),
        }
    }

    /// The keyboard to a column's field in the record, shown for it if need be (in this
    /// tab only), and its text read in full first.
    fn edit_in_record(&mut self, col: ColumnIdx, window: &mut Window, cx: &mut Context<Self>) {
        self.record_hidden = false;
        self.set_record_json(false, window, cx);
        self.mark_field(col.get(), cx);
        if self.fields.iter().any(|f| f.col == col && f.cut.is_some()) {
            self.load_long(Some(col), window, cx);
        } else {
            // Once drawn: a record shown just now can't take the keyboard before that.
            cx.defer_in(window, move |this, window, cx| this.focus_field(col.get(), window, cx));
        }
        cx.notify();
    }

    /// A value picked from a boolean's or enum's pop-up: staged (`None`: back to the
    /// fetched value), and the record shows it.
    fn pick_choice(&mut self, row: usize, col: usize, input: Option<CellInput>, window: &mut Window, cx: &mut Context<Self>) {
        self.stage_cell(row, col, input, cx);
        if self.selected == Some(row) {
            self.select_row(Some(row), window, cx);
            self.mark_field(col, cx);
        }
        cx.notify();
    }

    /// End the in-place edit: stage what was typed (`save`) or drop it, then move
    /// `step` cells right (left when negative) and edit that one. `refocus` gives
    /// the keyboard back to the grid.
    fn finish_cell_edit(&mut self, save: bool, step: isize, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.cell_edit.take() else { return };
        let Some(grid) = self.grid.clone() else { return };
        if save {
            let text = edit.input.read(cx).value().to_string();
            let unchanged = match &edit.original {
                Some(o) => *o == text,
                None => text.is_empty(),
            };
            self.stage_cell(edit.row, edit.col, (!unchanged).then_some(CellInput::Text(text)), cx);
        }
        grid.update(cx, |s, cx| {
            s.delegate_mut().inline = None;
            cx.notify();
        });
        // The record shows what is now staged.
        if self.selected == Some(edit.row) {
            self.select_row(Some(edit.row), window, cx);
            self.mark_field(edit.col, cx);
        }
        if refocus {
            let focus = grid.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        if step != 0 {
            self.move_cursor(step, window, cx);
            // Tab stops at a text that is edited in the record, and doesn't go there.
            if !self.current_cell(cx).is_some_and(|(row, col)| self.edited_in_record(row, col, cx)) {
                self.start_cell_edit(EditStart::Select, window, cx);
            }
        }
        cx.notify();
    }

    /// Enter or Esc in the record: the keyboard back to the grid. What was typed stays
    /// staged, and the record open.
    fn back_to_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = &self.grid {
            let focus = g.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Mark a column's field in the record view (and its JSON entry), scrolled into
    /// view, without taking the keyboard. Its position among the fields.
    fn mark_field(&mut self, col: usize, cx: &mut Context<Self>) -> Option<usize> {
        let ix = self.fields.iter().position(|f| f.col.get() == col)?;
        // Where it shows among the record's rows: after the shown fields, a hidden one
        // comes below the "hidden columns" toggle, and isn't there while folded.
        let (shown, hidden) = self.field_order(cx);
        let row = match (shown.iter().position(|&i| i == ix), hidden.iter().position(|&i| i == ix)) {
            (Some(p), _) => Some(p),
            (None, Some(p)) if self.show_hidden_fields => Some(shown.len() + 1 + p),
            _ => None,
        };
        // Scrolled at the next draw, from that draw's layout: the fields' heights
        // change with the row, so positions from the last draw can be stale.
        if let Some(row) = row {
            self.inspector_scroll.scroll_to_item(row);
        }
        self.marked_field = Some(col);
        cx.notify();
        Some(ix)
    }

    /// The record's fields (positions in `fields`) for the grid's shown columns, then
    /// for its hidden ones.
    fn field_order(&self, cx: &App) -> (Vec<usize>, Vec<usize>) {
        let shown: Vec<usize> = self.grid.as_ref().map(|g| g.read(cx).delegate().shown_columns().to_vec()).unwrap_or_default();
        (0..self.fields.len()).partition(|&ix| shown.is_empty() || shown.contains(&self.fields[ix].col.get()))
    }

    /// The grid's current cell is in column `col` (real index).
    fn set_cursor(&mut self, col: usize, cx: &mut Context<Self>) {
        if let Some(g) = &self.grid {
            g.update(cx, |s, cx| {
                s.delegate_mut().cursor_col = Some(col);
                cx.notify();
            });
        }
    }

    /// ⇧↑ / ⇧↓: pick one more (or one fewer) row.
    fn extend_rows(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, cx| crate::grid::extend(s, delta, cx));
        }
        cx.notify();
    }

    /// ←/→: the current cell moves along the row; the record view follows it and
    /// the grid scrolls to keep it in sight. The keyboard stays in the grid.
    fn move_cursor(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        if self.selected.is_none() {
            return;
        }
        let (shown, current) = {
            let d = grid.read(cx).delegate();
            (d.shown_columns().to_vec(), d.cursor_col.or(self.marked_field))
        };
        if shown.is_empty() {
            return;
        }
        let pos = match current.and_then(|c| shown.iter().position(|s| *s == c)) {
            Some(p) => (p as isize + delta).clamp(0, shown.len() as isize - 1) as usize,
            None => 0,
        };
        let col = shown[pos];
        grid.update(cx, |s, cx| {
            s.delegate_mut().cursor_col = Some(col);
            s.scroll_to_col(pos, cx);
            cx.notify();
        });
        self.mark_field(col, cx);
        let _ = window;
    }

    /// Mark the marked column's entry in the JSON view, scrolled into view, with the
    /// cursor at the end of its value. The keyboard stays where it is (the grid, for ↑/↓).
    fn mark_json_entry(&mut self, cx: &mut Context<Self>) {
        use gpui_kit::component::input::{RangeDecoration, RangeDecorationStyle};
        let name = self.marked_field.zip(self.detail.as_ref()).and_then(|(col, d)| d.columns().get(col).map(|c| c.name.clone()));
        let range = name.and_then(|name| ui::json_entry_range(&self.json_view.read(cx).value(), &name));
        let mark = self.json_mark.get_or_insert_with(|| self.json_view.update(cx, |s, cx| s.create_range_decorations_collection(Vec::new(), cx))).clone();
        match range {
            Some(range) => {
                // The grid's selected-row blue, over the key and its whole value; a
                // highlight, not a selection, so it shows while the grid has the keyboard.
                let blue: Hsla = ui::picked_color(cx);
                mark.set(vec![RangeDecoration::new(range.clone()).with_style(RangeDecorationStyle::Fill).with_color(blue)], cx);
                // Moving the cursor there scrolls "just enough": an entry below the
                // view lands on its bottom edge, one above on its top. Go on until it
                // sits near the top with three lines above it; leave a visible entry be.
                self.json_view.update(cx, |s, cx| {
                    let before = s.scroll_y_f64();
                    s.set_selected_range(range.start..range.start, cx);
                    let after = s.scroll_y_f64();
                    let (Some(line), Some(rows)) = (s.line_height(), s.visible_row_range().map(|r| r.len())) else { return };
                    let line = f64::from(f32::from(line));
                    if after < before {
                        s.set_scroll_y_f64(after - (rows as f64 - 5.).max(0.) * line, cx);
                    } else if after > before {
                        s.set_scroll_y_f64((after + 3. * line).min(0.), cx);
                    }
                });
                // The cursor at the end of the value (before its comma), ready to edit
                // it: inside a string's closing quote, so typing adds to the text.
                self.json_view.update(cx, |s, cx| {
                    let end = if s.value()[range.clone()].ends_with('"') { range.end - 1 } else { range.end };
                    s.set_selected_range(end..end, cx);
                });
            }
            None => mark.clear(cx),
        }
    }

    /// Hide a column (real index) from the grid; the Columns menu brings it back.
    fn hide_column(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.picker.clone() else { return };
        picker.update(cx, |p, cx| p.hide_index(col, cx));
        if self.marked_field == Some(col) {
            self.marked_field = None;
        }
        // Back to the grid: a field of the hidden column may have had the keyboard.
        if let Some(g) = &self.grid {
            let focus = g.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The selected row as JSON, with pending edits applied (what a commit would save).
    fn record_json_text(&self, cx: &App) -> String {
        let (Some(grid), Some(row)) = (&self.grid, self.selected) else { return String::new() };
        let d = grid.read(cx).delegate();
        let Some(values) = d.row_values(row) else { return String::new() };
        let row_ref = d.row_ref(row);
        let dialect = self.session.info().dialect;
        let entries: Vec<(String, String)> = d
            .detail()
            .column_indices()
            .zip(values.iter())
            .map(|(c, v)| {
                let staged = match (&d.editor, &row_ref) {
                    (Some(ed), Some(r)) => ed.pending(r, c).cloned(),
                    _ => None,
                };
                let json = staged.map_or_else(|| ui::json_value(v), |input| crate::json_edit::staged(dialect, d.detail().column_at(c).class, &input));
                (d.detail().column_at(c).name.clone(), json)
            })
            .collect();
        let mut entries = entries;
        if self.abc {
            entries.sort_by_cached_key(|(name, _)| name.to_lowercase());
        }
        ui::json_object(&entries)
    }

    /// Stage what changed in the JSON view. Nothing is staged while it has a mistake;
    /// the record view says what's wrong instead.
    fn stage_json(&mut self, cx: &mut Context<Self>) {
        let (Some(grid), Some(row)) = (self.grid.clone(), self.selected) else { return };
        self.note(format!("Edit {} as JSON", self.row_label(Some(row), cx)), Some(format!("json {row}")));
        if !self.record_json {
            return;
        }
        let text = self.json_view.read(cx).value().to_string();
        let edits = {
            let d = grid.read(cx).delegate();
            if d.editor.is_none() {
                return;
            }
            let Some(values) = d.row_values(row) else { return };
            let row_ref = d.row_ref(row);
            let dialect = self.session.info().dialect;
            let cols: Vec<(String, String, String, bool)> = d
                .detail()
                .column_indices()
                .zip(values.iter())
                .map(|(c, v)| {
                    let staged = match (&d.editor, &row_ref) {
                        (Some(ed), Some(r)) => ed.pending(r, c).cloned(),
                        _ => None,
                    };
                    let shown = staged.map_or_else(|| ui::json_value(v), |input| crate::json_edit::staged(dialect, d.detail().column_at(c).class, &input));
                    let editable = !d.detail().column_at(c).generated() && !matches!(v, Value::Truncated(_) | Value::Bytes(_));
                    (d.detail().column_at(c).name.clone(), shown, ui::json_value(v), editable)
                })
                .collect();
            let shown: Vec<crate::json_edit::Shown> = cols
                .iter()
                .map(|(name, shown, fetched, editable)| crate::json_edit::Shown { name, shown, fetched, editable: *editable })
                .collect();
            crate::json_edit::diff(dialect, &shown, &text)
        };
        crate::trace(&format!("json staged: {edits:?}"));
        let edits = match edits {
            Ok(e) => e,
            Err(e) => {
                self.json_error = Some(e);
                return cx.notify();
            }
        };
        if self.json_error.take().is_some() {
            self.save_error = None;
        }
        if !edits.is_empty() {
            let detail = grid.read(cx).delegate().detail().clone();
            self.with_editor(cx, |ed, key| {
                for edit in edits {
                    match edit {
                        crate::json_edit::JsonEdit::Set(name, input) => {
                            if let Some(c) = detail.column(&name) {
                                ed.set_cell(key.clone(), c, input);
                            }
                        }
                        crate::json_edit::JsonEdit::Revert(name) => {
                            if let Some(c) = detail.column(&name) {
                                ed.revert_cell(key, c);
                            }
                        }
                    }
                }
            });
            // Keep the text as typed (with_editor would rebuild it under the cursor).
            self.json_dirty = false;
            self.json_edited = true;
        }
        cx.notify();
    }

    /// Undo the pending edit of one field and put its control back to the fetched value.
    fn revert_field(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.many.is_empty() {
            self.edit_many(ix, "Revert", |_, _| None, cx);
            // What they hold now can only be counted again.
            return self.refresh_record(window, cx);
        }
        let Some(field) = self.fields.get(ix) else { return };
        self.note(self.cell_label("Revert", self.selected, field.col.get(), cx), None);
        let Some(field) = self.fields.get(ix) else { return };
        let (col, original, input) = (field.col, field.original.clone(), field.input.clone());
        match field.choice.as_ref().map(|c| (c.select.clone(), c.original)) {
            Some((select, orig)) => select.update(cx, |s, cx| s.set_selected_index(orig.map(IndexPath::new), window, cx)),
            None => input.update(cx, |s, cx| {
                s.set_value(original.clone().unwrap_or_default(), window, cx);
                s.set_placeholder(if original.is_none() { "NULL" } else { "" }, window, cx);
            }),
        }
        self.with_editor(cx, |ed, key| ed.revert_cell(key, col));
    }

    /// The current row's cell has NULL staged.
    fn staged_null(&self, col: ColumnIdx, cx: &App) -> bool {
        let (Some(grid), Some(row)) = (&self.grid, self.selected) else { return false };
        let d = grid.read(cx).delegate();
        let (Some(ed), Some(r)) = (d.editor.as_ref(), d.row_ref(row)) else { return false };
        matches!(ed.pending(&r, col), Some(CellInput::Null))
    }

    fn with_editor(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut TableEditor, &RowRef)) {
        self.json_dirty = true;
        let (Some(grid), Some(row)) = (self.grid.clone(), self.selected) else { return };
        grid.update(cx, |s, cx| {
            if let Some((ed, r)) = s.delegate_mut().edit_row(row) {
                f(ed, &r);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn stage_field(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(ix) else { return };
        if let Some(many) = &field.many {
            if !field.editable || field.choice.is_some() {
                return;
            }
            let text = field.input.read(cx).value().to_string();
            if text == many.shown {
                let before = many.before.clone();
                return self.edit_many(ix, "Edit", |at, _| before.get(at).cloned().flatten(), cx);
            }
            return self.edit_many(ix, "Edit", |_, fetched| (fetched.map(Cell::of) != Some(Cell::Text(text.clone()))).then(|| CellInput::Text(text.clone())), cx);
        }
        // Typing in a field is one step, however many keys.
        self.note(self.cell_label("Edit", self.selected, field.col.get(), cx), Some(format!("field {:?} {}", self.selected, field.col.get())));
        let Some(field) = self.fields.get(ix) else { return };
        if !field.editable || field.choice.is_some() {
            return;
        }
        let text = field.input.read(cx).value().to_string();
        // An untouched NULL field reads as "" — that is not an edit.
        let unchanged = match &field.original {
            Some(o) => *o == text,
            None => text.is_empty(),
        };
        let col = field.col;
        // A staged NULL also reads as "": keep it, not an empty text.
        if text.is_empty() && self.staged_null(col, cx) {
            return;
        }
        if unchanged {
            self.with_editor(cx, |ed, key| ed.revert_cell(key, col));
        } else {
            self.with_editor(cx, |ed, key| ed.set_cell(key.clone(), col, CellInput::Text(text)));
        }
    }

    /// Stage a dropdown choice; choosing the fetched value again un-stages it.
    fn stage_choice(&mut self, ix: usize, label: &str, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(ix) else { return };
        self.note(self.cell_label("Set", self.selected, field.col.get(), cx), None);
        let Some(field) = self.fields.get(ix) else { return };
        let (Some(choice), true) = (&field.choice, field.editable) else { return };
        let Some(picked) = choice.choices.iter().position(|c| c.label == label) else { return };
        let col = field.col;
        if field.many.is_some() {
            let input = choice.choices[picked].input.clone();
            let (dialect, Some(column)) = (self.session.info().dialect, self.detail.as_ref().map(|d| d.column_at(col).clone())) else { return };
            let fetched_is = |v: &Value| choices_for(dialect, &column, v).and_then(|(_, fetched)| fetched) == Some(picked);
            return self.edit_many(ix, "Set", |_, fetched| (!fetched.is_some_and(fetched_is)).then(|| input.clone()), cx);
        }
        if Some(picked) == choice.original {
            self.with_editor(cx, |ed, key| ed.revert_cell(key, col));
            return;
        }
        let input = choice.choices[picked].input.clone();
        self.with_editor(cx, |ed, key| ed.set_cell(key.clone(), col, input));
    }

    fn set_null(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.many.is_empty() {
            self.edit_many(ix, "NULL in", |_, fetched| (!fetched.is_some_and(Value::is_null)).then_some(CellInput::Null), cx);
            return self.refresh_record(window, cx);
        }
        let Some(field) = self.fields.get(ix) else { return };
        self.note(self.cell_label("NULL in", self.selected, field.col.get(), cx), None);
        let Some(field) = self.fields.get(ix) else { return };
        let (col, input) = (field.col, field.input.clone());
        input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder("NULL", window, cx);
        });
        self.with_editor(cx, |ed, key| ed.set_cell(key.clone(), col, CellInput::Null));
    }

    fn delete_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.picked_rows(cx);
        self.delete_rows(rows, window, cx);
    }

    /// The picked rows (⌘/⇧-click, ⌘A), or else the selected one.
    fn picked_rows(&self, cx: &App) -> Vec<usize> {
        let multi = self.grid.as_ref().map(|g| g.read(cx).delegate().picks.multi.clone()).unwrap_or_default();
        if multi.is_empty() { self.selected.into_iter().collect() } else { multi }
    }

    /// The rows the open context menu acts on.
    fn menu_rows(&self, cx: &App) -> Vec<usize> {
        let Some(d) = self.grid.as_ref().map(|g| g.read(cx).delegate()) else { return Vec::new() };
        d.menu_target.map(|(row, _)| d.targets(row)).unwrap_or_default()
    }

    fn multi_count(&self, cx: &App) -> usize {
        self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().picks.multi.len())
    }

    /// Stage these rows' deletion. Staged new rows just disappear (and the rows
    /// below move up, so a multi-row pick that held one is dropped).
    fn delete_rows(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        let refs: Vec<RowRef> = rows.iter().filter_map(|&r| grid.read(cx).delegate().row_ref(r)).collect();
        if refs.is_empty() {
            return;
        }
        if grid.read(cx).delegate().editor.is_none() {
            return;
        }
        let any_new = refs.iter().any(|r| matches!(r, RowRef::New(_)));
        self.note(if refs.len() == 1 { format!("Delete {}", self.row_label(rows.first().copied(), cx)) } else { format!("Delete {} rows", refs.len()) }, None);
        self.json_dirty = true;
        grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            // In the order they show, new rows last and from the bottom up: one that goes
            // moves the rows below it.
            let mut rows = rows;
            rows.sort_unstable();
            let (new, fetched): (Vec<usize>, Vec<usize>) = rows.into_iter().partition(|&r| matches!(d.slot(r), Some(crate::grid::Slot::New(_))));
            for row in fetched.into_iter().chain(new.into_iter().rev()) {
                if let Some((ed, r)) = d.edit_row(row) {
                    ed.delete_row(r);
                }
            }
            if any_new && !d.picks.multi.is_empty() {
                d.picks.multi.clear();
                s.clear_selection(cx);
            }
            cx.notify();
        });
        let selected = if any_new { None } else { self.selected };
        self.select_row(selected, window, cx);
    }

    /// Right-click › Delete Row: the clicked row becomes the selection (as in Finder),
    /// then is staged for deletion like the record view's Delete.
    fn delete_menu_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.menu_rows(cx);
        self.delete_rows(rows, window, cx);
    }

    /// A column's type beside its field. In SQLite a column can be without one, or take
    /// any: then what this value is, as `typeof()` says it.
    fn type_label(&self, field: &Field, type_name: &str, cx: &App) -> String {
        if self.session.info().dialect != Dialect::Sqlite || !(type_name.is_empty() || type_name.eq_ignore_ascii_case("any")) {
            return type_name.to_owned();
        }
        let value = self.grid.as_ref().zip(self.selected).and_then(|(g, row)| g.read(cx).delegate().fetched(row, field.col.get()).cloned());
        match value {
            Some(Value::Int(_)) => "integer",
            Some(Value::Real(_)) => "real",
            Some(Value::Text(_)) => "text",
            Some(Value::Bytes(_)) => "blob",
            Some(Value::Truncated(t)) => if matches!(t.preview, Preview::Bytes(_)) { "blob" } else { "text" },
            _ => type_name,
        }
        .to_owned()
    }

    fn selected_is_new(&self, cx: &App) -> bool {
        match (&self.grid, self.selected) {
            (Some(g), Some(r)) => matches!(g.read(cx).delegate().slot(r), Some(crate::grid::Slot::New(_))),
            _ => false,
        }
    }

    /// One row's cells as they would be saved: pending edits applied, values shown only
    /// as a preview fetched in full. A new row's untouched columns are `Default`.
    fn row_inputs(&self, row: usize, cx: &App) -> Option<impl std::future::Future<Output = Vec<CellInput>> + use<>> {
        let (mut inputs, fetch) = self.row_inputs_now(row, cx)?;
        Some(async move {
            for (i, reply) in fetch {
                match reply.await {
                    // (As below: binary doesn't round-trip through text.)
                    Ok(Value::Bytes(_)) | Err(_) => {}
                    Ok(v) => inputs[i] = v.to_text().map_or(CellInput::Null, CellInput::Text),
                }
            }
            inputs
        })
    }

    /// A row's values as far as they are loaded, and the fetches for the ones cut
    /// short (by position).
    #[allow(clippy::type_complexity)]
    fn row_inputs_now(&self, row: usize, cx: &App) -> Option<(Vec<CellInput>, Vec<(usize, Reply<Value>)>)> {
        let d = self.grid.as_ref()?.read(cx).delegate();
        let values = d.row_values(row)?;
        let row_ref = d.row_ref(row);
        let is_new = self.grid.as_ref().is_some_and(|g| matches!(g.read(cx).delegate().slot(row), Some(crate::grid::Slot::New(_))));
        let key = d.row_key(row);
        let detail = d.detail().clone();
        let mut inputs = Vec::new();
        let mut fetch = Vec::new();
        for (i, c) in detail.column_indices().enumerate() {
            let staged = match (&d.editor, &row_ref) {
                (Some(ed), Some(r)) => ed.pending(r, c).cloned(),
                _ => None,
            };
            inputs.push(match (staged, &values[i]) {
                (Some(input), _) => input,
                (None, _) if is_new => CellInput::Default,
                (None, Value::Null) => CellInput::Null,
                (None, v @ Value::Truncated(t)) => match &key {
                    Some(k) => {
                        fetch.push((i, self.session.cell(detail.clone(), k.clone(), c)));
                        CellInput::Default
                    }
                    // A view's row can't be found again: the start of a text, marked "…".
                    None if matches!(t.preview, Preview::Text(_)) => CellInput::Text(v.to_text().unwrap_or_default()),
                    None => CellInput::Default,
                },
                // Binary values don't round-trip through text: leave them to the default.
                (None, Value::Bytes(_)) => CellInput::Default,
                (None, v) => CellInput::Text(v.to_text().unwrap_or_default()),
            });
        }
        Some((inputs, fetch))
    }

    fn column_names(&self) -> Vec<String> {
        self.detail.as_ref().map(|d| d.columns().iter().map(|c| c.name.clone()).collect()).unwrap_or_default()
    }

    /// Right-click › Copy Value: the cell as shown, in full; NULL copies as empty.
    fn copy_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, col)) = self.grid.as_ref().and_then(|g| g.read(cx).delegate().menu_target) else { return };
        let Some(job) = self.row_inputs(row, cx) else { return };
        // Binary, which a row's inputs leave out: as hex.
        let binary = self.grid.as_ref().and_then(|g| {
            let d = g.read(cx).delegate();
            let binary = match d.row_values(row)?.get(col)? {
                Value::Bytes(_) => true,
                Value::Truncated(t) => matches!(t.preview, Preview::Bytes(_)),
                _ => false,
            };
            binary.then(|| Some(self.session.cell(d.detail().clone(), d.row_key(row)?, d.column_idx(col)?)))?
        });
        cx.spawn_in(window, async move |_, cx| {
            let inputs = job.await;
            let text = match (inputs.get(col), binary) {
                (Some(CellInput::Text(t)), _) => t.clone(),
                (Some(CellInput::Default), Some(whole)) => whole.await.ok().and_then(|v| v.to_text()).unwrap_or_default(),
                _ => String::new(),
            };
            let _ = cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
        })
        .detach();
    }

    /// Right-click › Show Only / Hide: filter on the clicked cell's value (`hide`:
    /// the rows without it). The keyboard stays in the grid.
    fn filter_by_value(&mut self, hide: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::filter_bar::Op;
        let (Some(grid), Some(filter)) = (self.grid.clone(), self.filter.clone()) else { return };
        let Some((row, col)) = grid.read(cx).delegate().menu_target else { return };
        let Some(value) = grid.read(cx).delegate().row_values(row).and_then(|r| r.get(col).cloned()) else { return };
        let op = match (value.is_null(), hide) {
            (true, false) => Op::IsNull,
            (true, true) => Op::IsNotNull,
            (false, false) => Op::Eq,
            (false, true) => Op::NotEq,
        };
        let mut text = value.to_text().unwrap_or_default();
        // A number stored as text, in a SQLite column that takes both: quoted, as in SQL.
        let any_type = self.session.info().dialect == Dialect::Sqlite && self.detail.as_ref().is_some_and(|d| db::takes_any_type(&d.columns()[col].type_name));
        if any_type && matches!(value, Value::Text(_)) && (db::is_number(&text) || db::quoted_text(&text).is_some()) {
            text = format!("'{}'", text.replace('\'', "''"));
        }
        filter.update(cx, |f, cx| f.add_condition(col, op, text, window, cx));
        let focus = grid.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    /// Right-click › Copy Row: a header line of column names, then the row, tab-separated
    /// (pastes into spreadsheets, and back into Livingstone by column name).
    fn copy_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // All loaded: to the clipboard at once.
        let now: Option<Vec<Vec<CellInput>>> = self.menu_rows(cx).into_iter().map(|r| self.row_inputs_now(r, cx).filter(|(_, f)| f.is_empty()).map(|(i, _)| i)).collect();
        if let Some(rows) = now.filter(|r| !r.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(rows_tsv(&self.column_names(), &rows)));
            ui::notify_ok(if rows.len() == 1 { "Copied row".to_string() } else { format!("Copied {} rows", rows.len()) }, window, cx);
            return;
        }
        let jobs: Vec<_> = self.menu_rows(cx).into_iter().filter_map(|r| self.row_inputs(r, cx)).collect();
        if jobs.is_empty() {
            return;
        }
        let names = self.column_names();
        cx.spawn_in(window, async move |_, cx| {
            let mut rows = Vec::new();
            for job in jobs {
                rows.push(job.await);
            }
            let text = rows_tsv(&names, &rows);
            let _ = cx.update(|window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                ui::notify_ok(if rows.len() == 1 { "Copied row".to_string() } else { format!("Copied {} rows", rows.len()) }, window, cx);
            });
        })
        .detach();
    }

    /// Space in the grid: the current cell's whole value in a window-wide dialog, JSON
    /// laid out. Esc or a click outside closes it.
    fn quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, col)) = self.current_cell(cx) else { return };
        let Some(job) = self.row_inputs(row, cx) else { return };
        let name = self.column_name(col);
        let of = format!("{} {}", self.table.name, self.row_label(Some(row), cx));
        cx.spawn_in(window, async move |_, cx| {
            let inputs = job.await;
            let text = match inputs.get(col) {
                Some(CellInput::Text(t)) => Some(t.clone()),
                _ => None,
            };
            let _ = cx.update(|window, cx| ui::quick_look(name.into(), of.into(), text, window, cx));
        })
        .detach();
    }

    /// ⌘C in the grid: the picked rows (with a header line), or else the current
    /// cell's value.
    fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.aim_menu(cx);
        if self.multi_count(cx) > 0 {
            self.copy_row(window, cx);
        } else {
            self.copy_value(window, cx);
        }
    }

    /// ⌘V in the grid: copied rows become new rows; any other text goes into the
    /// current cell, or that column of every picked row.
    fn paste(&mut self, into: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        if text.contains(['\t', '\n']) {
            let rows = parse_rows(&text, &self.column_names());
            if !rows.is_empty() {
                return self.stage_new_rows(rows, Vec::new(), window, cx);
            }
        }
        let Some(col) = self.current_col(cx) else { return };
        let cells = into.into_iter().map(|r| (r, col)).collect();
        self.set_cells(cells, CellInput::Text(text), window, cx);
    }

    /// ⌫ in the grid: NULL in the current cell, or that column of every picked row.
    /// A NOT NULL text column gets empty text instead.
    fn clear_cells(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(col) = self.current_col(cx) else { return };
        let column = self.detail.as_ref().and_then(|d| d.columns().get(col).cloned());
        let input = match &column {
            Some(c) if !c.nullable && c.class == TypeClass::Text => CellInput::Text(String::new()),
            _ => CellInput::Null,
        };
        let cells = self.picked_rows(cx).into_iter().map(|r| (r, col)).collect();
        self.set_cells(cells, input, window, cx);
    }

    /// Right-click › Duplicate Row: a staged copy of the row.
    fn duplicate_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (jobs, originals): (Vec<_>, Vec<_>) = self
            .menu_rows(cx)
            .into_iter()
            .filter_map(|r| Some((self.row_inputs(r, cx)?, self.grid.as_ref()?.read(cx).delegate().row_values(r)?)))
            .unzip();
        if jobs.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let mut rows = Vec::new();
            for job in jobs {
                rows.push(job.await.into_iter().map(Some).collect());
            }
            let _ = this.update_in(cx, |this, window, cx| this.stage_new_rows(rows, originals, window, cx));
        })
        .detach();
    }

    /// Stage new rows (cells by column position; `None` or `Default` = take the column
    /// default). Primary-key columns are left to the database, so copies get new keys.
    /// The newest row is selected, with the record view open to adjust it.
    /// `originals`: the rows they are copies of, if they are.
    fn stage_new_rows(&mut self, rows: Vec<Vec<Option<CellInput>>>, originals: Vec<Vec<Value>>, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid.as_ref().is_none_or(|g| g.read(cx).delegate().editor.is_none()) {
            return;
        }
        self.note(if rows.len() == 1 { "Add row".into() } else { format!("Add {} rows", rows.len()) }, None);
        let Some(grid) = self.grid.clone() else { return };
        let Some(detail) = self.detail.clone() else { return };
        let pk: Vec<ColumnIdx> = detail.primary_key().unwrap_or(&[]).to_vec();
        let cols: Vec<ColumnIdx> = detail.column_indices().collect();
        grid.update(cx, |s, cx| {
            // New rows go on top, so every picked row's index moves: start afresh.
            s.delegate_mut().picks.multi.clear();
            let Some(ed) = s.delegate_mut().editor.as_mut() else { return };
            for (n, row) in rows.into_iter().enumerate() {
                let id = ed.insert_row();
                for (i, input) in row.into_iter().enumerate() {
                    let (Some(&c), Some(input)) = (cols.get(i), input) else { continue };
                    if pk.contains(&c) || detail.column_at(c).generated() || input == CellInput::Default {
                        continue;
                    }
                    ed.copy_cell(id, c, input, originals.get(n).and_then(|row| row.get(i)));
                }
            }
            s.set_selected_row(0, cx);
            cx.notify();
        });
        self.select_row(Some(0), window, cx);
    }

    /// Discard, with a message that can undo it.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.pending_count(cx);
        if n == 0 {
            return;
        }
        self.drop_changes(window, cx);
        let tab = cx.entity().downgrade();
        ui::notify_undo(format!("Discarded {n} {}", if n == 1 { "change" } else { "changes" }), window, cx, move |window, cx| {
            let _ = tab.update(cx, |t, cx| {
                // Unless they were saved since.
                if t.history.nodes()[0].label == BEFORE_DISCARD {
                    t.undo_step(Step::To(0), window, cx);
                }
            });
        });
    }

    fn drop_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.record_history(cx);
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, cx| {
                if let Some(ed) = s.delegate_mut().editor.as_mut() {
                    ed.discard();
                }
                // Discarded new rows vanish, moving the rows below them.
                s.delegate_mut().picks.multi.clear();
                cx.notify();
            });
        }
        // The steps are discarded too, all but one: undo brings the edits back.
        self.history.collapse(BEFORE_DISCARD.into());
        self.note("Discard all".into(), None);
        self.record_history(cx);
        self.select_row(self.selected, window, cx);
    }

    /// Save, and then (only if that goes through, and nothing is left) `then`.
    pub fn save_then(&mut self, then: AfterSave, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_edit(window, cx);
        if self.pending_count(cx) == 0 && !self.json_unfinished(cx) {
            return then(window, cx);
        }
        self.after_save = Some(then);
        self.commit(window, cx);
    }

    /// What is being typed in a cell counts as a change: stage it.
    pub fn settle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cell_edit.is_some() {
            self.finish_cell_edit(true, 0, true, window, cx);
        }
    }

    /// The save didn't go through: say why in the bar, and go to the row.
    fn save_failed(&mut self, row: Option<RowRef>, e: &DbError, window: &mut Window, cx: &mut Context<Self>) {
        self.after_save = None;
        if let Some(ix) = row.as_ref().and_then(|r| self.find_row(r, cx)) {
            self.goto_row(ix as isize, window, cx);
        }
        let mut text = match &row {
            Some(r) if self.staged_delete(r, cx).is_some() && points_elsewhere(e) => {
                format!("{} can't be deleted while rows{} point to it.\n{}", ref_label(r), self.pointing_tables(cx), e.message)
            }
            Some(r) => format!("{}: {}", ref_label(r), e.message),
            None => e.message.clone(),
        };
        for more in [&e.detail, &e.hint].into_iter().flatten() {
            text.push_str(&format!("\n{more}"));
        }
        self.save_error = Some((text, row));
        cx.emit(NeedsAttention);
    }

    /// The change that deletes this row, if one is waiting to be saved.
    fn staged_delete(&self, row: &RowRef, cx: &App) -> Option<StagedChange> {
        let ed = self.grid.as_ref()?.read(cx).delegate().editor.as_ref()?;
        matches!(row, RowRef::Existing(k) if ed.is_deleted(k)).then(|| StagedChange { row: row.clone(), what: ChangeKind::Deleted })
    }

    /// " in shipments or reviews": the tables whose rows keep one here from being deleted.
    fn pointing_tables(&self, _: &App) -> String {
        let Some(detail) = &self.detail else { return String::new() };
        let mut names: Vec<&str> = detail.referenced_by.iter().filter(|fk| matches!(fk.on_delete.as_deref(), None | Some("restrict"))).map(|fk| fk.from.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        if names.is_empty() { String::new() } else { format!(" in {}", names.join(" or ")) }
    }

    /// What else the database changes when a row here is deleted: "its rows in
    /// order_items are deleted too".
    fn delete_takes(&self) -> Option<String> {
        let detail = self.detail.as_ref()?;
        let named = |action: &str| {
            let mut names: Vec<String> = detail
                .referenced_by
                .iter()
                .filter(|fk| fk.on_delete.as_deref() == Some(action))
                .map(|fk| if action == "cascade" { fk.from.name.clone() } else { format!("{}.{}", fk.from.name, fk.from_columns.join(", ")) })
                .collect();
            names.sort_unstable();
            names.dedup();
            names.join(", ")
        };
        let said = [("cascade", "its rows in ", " are deleted too"), ("set null", "", " is set to NULL"), ("set default", "", " is set to its default")];
        let parts: Vec<String> = said.into_iter().map(|(action, a, b)| (named(action), a, b)).filter(|(n, ..)| !n.is_empty()).map(|(n, a, b)| format!("{a}{n}{b}")).collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// Edit › New Row: an empty one, with the record open to fill it in.
    fn new_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == View::Content {
            self.stage_new_rows(vec![Vec::new()], Vec::new(), window, cx);
        }
    }

    /// Where a row is in the grid, if it is loaded.
    fn find_row(&self, row: &RowRef, cx: &App) -> Option<usize> {
        let d = self.grid.as_ref()?.read(cx).delegate();
        (0..d.new_ids().len() + d.rows.len()).find(|&ix| d.row_ref(ix).as_ref() == Some(row))
    }

    /// The record's JSON says something that can't be saved. What is staged for the row is
    /// then older than what the user sees, so nothing is saved until this is settled.
    fn json_unfinished(&self, cx: &App) -> bool {
        self.json_error.is_some() && self.record_json && self.selected.is_some() && self.multi_count(cx) == 0
    }

    /// The JSON back to what is staged.
    fn revert_json(&mut self, cx: &mut Context<Self>) {
        (self.json_error, self.save_error, self.json_dirty) = (None, None, true);
        cx.notify();
    }

    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.json_unfinished(cx) {
            self.after_save = None;
            self.save_error = Some(("The JSON in the record isn't finished. Correct it or revert it first.".into(), None));
            cx.emit(NeedsAttention);
            return cx.notify();
        }
        // ⌘S while typing in a cell: that edit is saved too.
        if self.cell_edit.is_some() {
            self.finish_cell_edit(true, 0, true, window, cx);
            if self.cell_edit.is_some() {
                return;
            }
        }
        let Some(grid) = self.grid.clone() else { return };
        // Stage what is in the focused field. Only that one: the others may hold values
        // from before an edit made elsewhere, and staging them would quietly undo it.
        // (Fields of several rows are staged as you type.)
        if let Some(ix) = self.fields.iter().position(|f| f.many.is_none() && f.input.read(cx).focus_handle(cx).is_focused(window)) {
            self.stage_field(ix, window, cx);
        }
        let Some(batch) = grid.read(cx).delegate().editor.as_ref().map(|e| e.snapshot()) else { return };
        if batch.is_empty() || self.committing {
            return;
        }
        self.committing = true;
        self.save_error = None;
        let reply = self.session.commit(batch.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.committing = false;
                match result {
                    Ok(Committed::Changed(cells)) => {
                        this.after_save = None;
                        cx.emit(NeedsAttention);
                        this.ask_overwrite(cells, window, cx);
                    }
                    Ok(Committed::Refused(row, e)) => this.save_failed(Some(row), &e, window, cx),
                    Ok(Committed::Saved(r)) => {
                        if let Some(grid) = &this.grid {
                            grid.update(cx, |s, _| {
                                if let Some(ed) = s.delegate_mut().editor.as_mut() {
                                    ed.acknowledge(&batch);
                                }
                            });
                        }
                        // Saved: what is left to undo is only what is still unsaved.
                        this.reset_history(cx);
                        this.changes_open = false;
                        if let Some(then) = this.after_save.take().filter(|_| this.pending_count(cx) == 0) {
                            // Out of this tab's update: it may well be closed.
                            window.defer(cx, then);
                        }
                        let mut parts = vec![];
                        for (n, what) in [(r.updated, "updated"), (r.inserted, "inserted"), (r.deleted, "deleted")] {
                            if n > 0 {
                                parts.push(format!("{n} {what}"));
                            }
                        }
                        ui::notify_ok(format!("Saved: {}", parts.join(", ")), window, cx);
                        this.reload(window, cx);
                    }
                    Err(e) => this.save_failed(None, &e, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Nothing was saved, because someone else changed the same cells since they were
    /// loaded: what each held, holds now and would become. Cancel (Return, Esc) keeps
    /// the edits staged, Overwrite saves them all the same.
    fn ask_overwrite(&mut self, cells: Vec<ChangedCell>, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::WindowExt as _;
        const SHOWN: usize = 5;
        let value = |v: &Value| v.to_text().map_or("NULL".into(), |t| ui::one_line(&t, 60));
        let lines: Vec<(String, [String; 3])> = cells
            .iter()
            .take(SHOWN)
            .map(|c| {
                let yours = match &c.yours {
                    None => "row deleted".into(),
                    Some(input) => input_text(input, 60),
                };
                (format!("{} {}", ref_label(&RowRef::Existing(c.row.clone())), self.column_name(c.column.get())), [value(&c.seen), value(&c.now), yours])
            })
            .collect();
        let more = cells.len().saturating_sub(SHOWN);
        let cells = Rc::new(cells);
        let tab = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
            let (tab, cells) = (tab.clone(), cells.clone());
            // A small table: a line per cell, what would be saved in the colour of an edit.
            // (Values wrap: cut short, two of them could look the same.)
            let cell = || div().flex_1().min_w_0().px_3().py_1p5();
            let (edit_bg, edit_fg) = ui::pending_colors();
            let table = ui::dialog_box(cx)
                .child(ui::dialog_table_head(cx).child(cell()).children(["Was", "Now", "Yours"].map(|name| cell().child(name))))
                .children(lines.iter().map(|(name, [was, now, yours])| {
                    h_flex()
                        .items_start()
                        .border_t_1()
                        .border_color(border)
                        .child(cell().child(name.clone()))
                        .child(cell().text_color(muted).child(was.clone()))
                        .child(cell().child(now.clone()))
                        .child(cell().child(h_flex().child(div().min_w_0().mx(px(-6.)).px(px(6.)).rounded(ui::RADIUS_SMALL).bg(edit_bg).text_color(edit_fg).font_weight(FontWeight::MEDIUM).child(yours.clone()))))
                }))
                .when(more > 0, |d| d.child(div().px_3().py_1p5().border_t_1().border_color(border).text_color(muted).child(format!("And {more} more"))));
            let what = v_flex().gap_1().child("Someone changed this after you loaded it. Nothing is saved yet.").child(table);
            ui::dialog_style(alert, cx).width(px(520.)).title("Overwrite their changes?").description(what).footer(
                // Cancel first, so it has the keyboard, yet at the right, where a Mac has it.
                ui::dialog_buttons(cx)
                    .child(ui::dialog_button("cancel", "Cancel").primary().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(ui::dialog_button("overwrite", "Overwrite").outline().on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let _ = tab.update(cx, |t, cx| t.overwrite(&cells, window, cx));
                    })),
            )
        });
    }

    /// Save over these changes of others.
    fn overwrite(&mut self, cells: &[ChangedCell], window: &mut Window, cx: &mut Context<Self>) {
        if let Some(grid) = &self.grid {
            grid.update(cx, |s, _| {
                if let Some(ed) = s.delegate_mut().editor.as_mut() {
                    ed.accept(cells);
                }
            });
        }
        self.commit(window, cx);
    }

    pub fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        // The keyboard in this tab, or its record (a pane of the workspace's, beside
        // it), goes along to the view shown: the grid for Rows, the tab itself
        // otherwise (the grid, the record and the filter go away).
        let had_keyboard = self.view != view && (self.focus.contains_focused(window, cx) || self.record_focused(window, cx));
        self.view = view;
        if had_keyboard {
            self.focus_handle(cx).focus(window, cx);
        }
        // Fetched each time they're shown: the table may have changed since.
        match view {
            View::Content => {}
            View::Structure => self.refresh_schema(false, window, cx),
            View::Ddl => self.load_ddl(window, cx),
        }
        cx.notify();
    }

    pub fn show_structure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_view(View::Structure, window, cx);
    }

    fn load_ddl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.session.ddl(self.table.clone());
        cx.spawn_in(window, async move |this, cx| {
            // One-line CREATE TABLEs (as SQLite keeps them) get one column per line.
            let text = match reply.await {
                Ok(t) => t.lines().map(|l| pretty_create_table(l).unwrap_or_else(|| l.to_owned())).collect::<Vec<_>>().join("\n"),
                Err(e) => format!("-- {}", e.message),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.ddl.update(cx, |s, cx| {
                    // Unchanged text keeps its scroll position and selection.
                    if s.value() != text.as_str() {
                        s.set_value(text, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// The filter, alone on the top row. Table actions (Columns, ABC, Reload,
    /// Export) are in the bottom bar.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Buttons line up with the first filter row when there are several, and go
        // below the filter when there is no room beside it.
        h_flex()
            .flex_wrap()
            .items_start()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(self.view == View::Content, |bar| {
                let has_filter = self.filter.as_ref().is_some_and(|f| !f.read(cx).is_empty(cx));
                bar.child(match &self.filter {
                    Some(f) => div().flex_1().min_w(px(330.)).child(f.clone()),
                    None => div().flex_1().h(px(26.)),
                })
                .child(h_flex().flex_none().ml_auto().gap_2()
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(
                            ui::toggle(Button::new("sql").small().label("SQL"), self.filter.as_ref().is_some_and(|f| f.read(cx).is_sql()))
                                .tooltip("Write the filter as SQL")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(f) = &this.filter {
                                        f.update(cx, |f, cx| f.toggle_sql(window, cx));
                                    }
                                })),
                        )
                        .child(
                            Button::new("clear")
                                .small()
                                .ghost()
                                .label("Clear")
                                .disabled(!has_filter)
                                .tooltip("Remove the filter")
                                .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx))),
                        ),
                )
                // What the grid shows, beside how it is filtered.
                .child(div().flex_none().w(px(1.)).h(px(18.)).bg(cx.theme().border))
                .child(self.render_column_buttons(cx)))
            })
    }

    /// Columns (which to show) and the View menu.
    fn render_column_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().flex_none().gap_1().child(self.columns_button(cx)).child(self.view_button(cx))
    }

    fn columns_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.picker.clone().map(|picker| {
            let (shown, total) = { let p = picker.read(cx); (p.shown_count(), p.total()) };
            let label = if shown == total { "Columns".to_string() } else { format!("Columns {shown}/{total}") };
            Popover::new("columns")
                .p_0()
                .rounded(ui::RADIUS_PANEL)
                .anchor(gpui_kit::Anchor::TopRight)
                .default_open(crate::dev_var_os("LIVINGSTONE_COLUMNS_OPEN").is_some())
                .trigger(Button::new("columns-button").small().ghost().label(label).dropdown_caret(true))
                .content(move |_, _, _| picker.clone())
        });
        // Until the table's details arrive (a few hundred ms), a stand-in holds
        // the button's place. It looks exactly like the real one, not greyed out,
        // so nothing flickers when it is swapped; a click on it just does nothing.
        columns.map(|c| c.into_any_element()).unwrap_or_else(|| {
            Button::new("columns-button").small().ghost().label("Columns").dropdown_caret(true).into_any_element()
        })
    }

    /// Reload and Export, for the bottom bar.
    fn reload_button(&self, tip: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new("reload").small().ghost().label("Reload").tooltip_with_action(tip, &crate::Reload, None).on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))
    }

    fn render_table_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let picked = self.multi_count(cx);
        h_flex()
            .flex_none()
            .gap_1p5()
            .child(self.reload_button("Reload rows", cx))
            .child(crate::save_export::button(
                "export",
                if picked > 0 { "Save the picked rows (shown columns) to a file" } else { "Save the rows that match the filter (shown columns) to a file" },
                picked,
                false,
                self.export_scope(cx),
                Rc::new(move |format, window, cx| {
                    let _ = this.update(cx, |t, cx| t.export(format, window, cx));
                }),
            ))
    }

    /// The tab's keyboard and menu actions, on its own view and on the record view
    /// (which the workspace places beside the tabs, outside this view).
    fn with_actions(&self, el: Div, cx: &mut Context<Self>) -> Div {
        el.key_context("TableTab")
            .on_action(cx.listener(|this, _: &Commit, window, cx| this.commit(window, cx)))
            .on_action(cx.listener(|this, _: &Reload, window, cx| this.reload(window, cx)))
            .on_action(cx.listener(|this, _: &crate::ExportCsv, window, cx| this.export(ExportFormat::Csv, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ExportJson, window, cx| this.export(ExportFormat::Json, window, cx)))
            .on_action(cx.listener(|this, _: &crate::CellLeft, window, cx| this.move_cursor(-1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ExtendUp, _, cx| this.extend_rows(-1, cx)))
            .on_action(cx.listener(|this, _: &crate::ExtendDown, _, cx| this.extend_rows(1, cx)))
            .on_action(cx.listener(|this, _: &crate::CellRight, window, cx| this.move_cursor(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                if this.view != View::Content {
                    this.set_view(View::Content, window, cx);
                }
                if let Some(f) = &this.filter {
                    f.update(cx, |f, cx| f.focus(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CopyValue, window, cx| this.copy_value(window, cx)))
            .on_action(cx.listener(|this, _: &FilterToValue, window, cx| this.filter_by_value(false, window, cx)))
            .on_action(cx.listener(|this, _: &FilterOutValue, window, cx| this.filter_by_value(true, window, cx)))
            .on_action(cx.listener(|this, _: &CopyRow, window, cx| this.copy_row(window, cx)))
            .on_action(cx.listener(|this, _: &PasteHere, window, cx| this.paste(this.menu_rows(cx), window, cx)))
            .on_action(cx.listener(|this, _: &crate::NewRow, window, cx| this.new_row(window, cx)))
            .on_action(cx.listener(|this, _: &DuplicateRow, window, cx| this.duplicate_row(window, cx)))
            // ⌘D: the picked rows, or else the current one.
            .on_action(cx.listener(|this, _: &crate::DuplicateSelectedRows, window, cx| {
                this.aim_menu(cx);
                this.duplicate_row(window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteRow, window, cx| this.delete_menu_row(window, cx)))
            .on_action(cx.listener(|this, _: &DeleteSelectedRows, window, cx| this.delete_row(window, cx)))
            .on_action(cx.listener(|this, _: &crate::ClearCells, window, cx| {
                this.clear_cells(window, cx)
            }))
            // The Edit menu (and ⌘C, ⌘X, ⌘V, ⌘A, ⌘Z, ⌘⇧Z) in the grid. A text box with
            // the keyboard handles these itself, so they only get here from the grid.
            .on_action(cx.listener(|this, _: &input::Copy, window, cx| this.copy_selection(window, cx)))
            .on_action(cx.listener(|this, _: &input::Cut, window, cx| {
                this.copy_selection(window, cx);
                if this.multi_count(cx) > 0 {
                    this.delete_row(window, cx);
                } else {
                    this.clear_cells(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &input::Paste, window, cx| this.paste(this.picked_rows(cx), window, cx)))
            .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| {
                if let Some(g) = &this.grid {
                    g.update(cx, crate::grid::pick_all);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &input::Undo, window, cx| this.undo_step(Step::Undo, window, cx)))
            .on_action(cx.listener(|this, _: &input::Redo, window, cx| this.undo_step(Step::Redo, window, cx)))
            .on_action(cx.listener(|this, _: &crate::FirstRow, window, cx| this.goto_row(0, window, cx)))
            .on_action(cx.listener(|this, _: &crate::LastRow, window, cx| this.goto_row(isize::MAX, window, cx)))
            .on_action(cx.listener(|this, _: &crate::FirstColumn, window, cx| this.set_column_at(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::LastColumn, window, cx| this.set_column_at(true, window, cx)))
            .on_action(cx.listener(|this, _: &PinColumn, _, cx| {
                if let (Some(col), Some(p)) = (this.grid.as_ref().and_then(|g| g.read(cx).delegate().menu_col()), &this.picker) {
                    p.update(cx, |p, cx| p.toggle_pin(col, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &HideColumn, window, cx| {
                if let Some(col) = this.grid.as_ref().and_then(|g| g.read(cx).delegate().menu_col()) {
                    this.hide_column(col, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &HideCurrentColumn, window, cx| match this.marked_field {
                Some(col) => this.hide_column(col, window, cx),
                None => ui::notify_error(&DbError::new(ErrorKind::Refused, "Click a cell first: ⇧⌘H hides its column"), window, cx),
            }))
            .on_action(cx.listener(|this, _: &ShowAllColumns, _, cx| {
                if let Some(p) = &this.picker {
                    p.update(cx, |p, cx| p.show_all(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAllRows, _, cx| {
                if let Some(g) = &this.grid {
                    g.update(cx, crate::grid::pick_all);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowContent, window, cx| this.set_view(View::Content, window, cx)))
            // Esc in a record field (text fields have their own Escape action): keep
            // what was typed and go back to the grid. The next Esc, the table's own,
            // clears the selection.
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                let in_record = this.fields.iter().any(|f| f.input.read(cx).focus_handle(cx).is_focused(window))
                    || this.json_view.read(cx).focus_handle(cx).is_focused(window);
                if in_record {
                    this.back_to_grid(window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Cancel, window, cx| {
                let grid_focused = this.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window));
                let field_focused = this.fields.iter().any(|f| f.input.read(cx).focus_handle(cx).is_focused(window));
                if field_focused {
                    // Esc in a record field: keep what was typed, back to the grid.
                    this.back_to_grid(window, cx);
                    cx.stop_propagation();
                } else if grid_focused && this.multi_count(cx) > 0 {
                    this.clear_multi(window, cx);
                    cx.stop_propagation();
                }
            }))
            // Return in the grid (a query's results open the record instead): edit
            // the current cell in place.
            .on_action(cx.listener(|this, _: &crate::EditCell, window, cx| {
                // Return in a cell's text box reaches here too: it keeps the edit.
                if this.cell_edit.is_some() {
                    this.finish_cell_edit(true, 0, true, window, cx);
                } else {
                    this.start_cell_edit(EditStart::Select, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleRecord, window, cx| this.toggle_record(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::UndoEdit, window, cx| this.undo_step(Step::Undo, window, cx)))
            // With several rows picked, ↑/↓ in the grid carry on from them.
            .capture_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectUp, window, cx| {
                if this.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window) && g.update(cx, |s, cx| crate::grid::step_from_picks(s, -1, cx))) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectDown, window, cx| {
                if this.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle(cx).is_focused(window) && g.update(cx, |s, cx| crate::grid::step_from_picks(s, 1, cx))) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &crate::RedoEdit, window, cx| this.undo_step(Step::Redo, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ToggleRecordJson, window, cx| this.toggle_record(true, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ViewRecord, window, cx| this.view_record(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ViewRecordJson, window, cx| this.view_record(true, window, cx)))
            // In a cell's text box: Esc drops the edit, Tab and ⇧Tab keep it and edit
            // the next or previous cell.
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                if this.cell_edit_focused(window, cx) {
                    this.finish_cell_edit(false, 0, true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &crate::NextField, window, cx| {
                if this.cell_edit_focused(window, cx) {
                    this.finish_cell_edit(true, 1, true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &crate::PrevField, window, cx| {
                if this.cell_edit_focused(window, cx) {
                    this.finish_cell_edit(true, -1, true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenLink, _, cx| this.open_link(cx)))
            .on_action(cx.listener(|this, _: &ShowStructure, window, cx| this.set_view(View::Structure, window, cx)))
            .on_action(cx.listener(|this, _: &ShowDdl, window, cx| this.set_view(View::Ddl, window, cx)))
            .on_action(cx.listener(|this, _: &crate::NextPage, window, cx| this.turn_page(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::PrevPage, window, cx| this.turn_page(-1, window, cx)))
    }

    /// The record view for the workspace to show beside the tabs: the selected row's
    /// fields (or the multi-row summary), or `None` when there is nothing to show.
    pub fn record_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.record_toggle(cx) != Some(true) {
            return None;
        }
        self.record_started = true;
        let multi = self.multi_count(cx);
        if multi > 0 && self.grid.as_ref().is_some_and(|g| g.read(cx).delegate().picks.multi != self.many_picks) {
            self.select_row(None, window, cx);
        }
        let panel = if multi > 0 {
            self.render_inspector(cx).into_any_element()
        } else if self.selected.is_none() {
            // Shown (⌘I) with no row selected: say so, rather than no pane at all.
            self.render_no_row(cx).into_any_element()
        } else {
            let refreshed = self.record_json && self.json_dirty;
            if refreshed {
                self.json_dirty = false;
                let text = self.record_json_text(cx);
                self.json_view.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            // The clicked cell's entry, selected (and scrolled to) in the JSON view.
            if self.record_json && (refreshed || self.json_marked != self.marked_field) {
                self.json_marked = self.marked_field;
                self.mark_json_entry(cx);
            }
            self.render_inspector(cx).into_any_element()
        };
        // Esc anywhere else in the record (a dropdown with the keyboard, once its list
        // is closed, passes it on): back to the grid.
        let panel_div = self.with_actions(div().size_full(), cx)
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.back_to_grid(window, cx);
                cx.stop_propagation();
            }))
            // A field lets Return through once it has kept the value. It ends here, or the
            // key would still be typed into the text, as a line break.
            .on_action(|_: &input::Enter, _, _| {});
        Some(panel_div.child(panel).into_any_element())
    }

    fn clear_multi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = &self.grid {
            g.update(cx, |s, cx| {
                s.delegate_mut().picks.multi.clear();
                cx.notify();
            });
        }
        self.select_row(None, window, cx);
    }

    /// The record with no row selected.
    fn render_no_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, sidebar) = (theme.border, theme.muted_foreground, theme.sidebar);
        v_flex()
            .size_full()
            .bg(sidebar)
            .child(
                h_flex()
                    .px_3()
                    .h(px(RECORD_HEADER_H))
                    .flex_none()
                    .border_b_1()
                    .border_color(border)
                    .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(self.table.name.clone())),
            )
            .child(div().flex_1().flex().items_center().justify_center().p_3().text_sm().text_color(muted).child("Select a row to see it here."))
    }

    fn render_inspector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(detail) = &self.detail else { return div() };
        let theme = cx.theme();
        let (border, muted, sidebar, hover) = (theme.border, theme.muted_foreground, theme.sidebar, theme.list_hover);
        let danger = theme.danger;
        // A read-only value: flat (no border), on a faint grey, in normal text.
        let readonly_bg = ui::readonly_bg();
        // Rows of a table without a primary key can't be saved, so their JSON is read-only.
        let editable_json = self.grid.as_ref().is_some_and(|g| g.read(cx).delegate().editor.is_some());
        let link_blue = ui::accent(cx);
        let key_text = self
            .grid
            .as_ref()
            .zip(self.selected)
            .and_then(|(g, r)| g.read(cx).delegate().row_key(r))
            .map(|k| format!("#{}", k.0.iter().map(|v| v.to_text().unwrap_or_default()).collect::<Vec<_>>().join(", ")))
            .or_else(|| self.selected_is_new(cx).then(|| "· new row".to_string()));
        let deleted = self
            .grid
            .as_ref()
            .zip(self.selected)
            .is_some_and(|(g, r)| {
                let d = g.read(cx).delegate();
                matches!((&d.editor, d.row_key(r)), (Some(ed), Some(k)) if ed.is_deleted(&k))
            });
        let several = self.multi_count(cx);
        // JSON is one row's.
        let record_json = self.record_json && several == 0;
        // Which rows: ⌘A picks the loaded ones, which may not be all there are.
        let loaded = self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().rows.len());
        let of = self.count.filter(|&n| several >= loaded && n as usize > several).map(|n| format!(" of {}", group_thousands(n as usize))).unwrap_or_default();
        let several_text = format!("{}{}{of} rows", if self.many.is_empty() { "" } else { "Editing " }, group_thousands(several));
        let too_many = several > MANY_MAX && self.grid.as_ref().is_some_and(|g| g.read(cx).delegate().editor.is_some());
        let edited: Vec<bool> = match (&self.grid, self.selected) {
            _ if several > 0 => self.fields.iter().map(|f| f.many.as_ref().is_some_and(|m| m.edited > 0)).collect(),
            (Some(g), Some(r)) => {
                let d = g.read(cx).delegate();
                let row_ref = d.row_ref(r);
                self.fields
                    .iter()
                    .map(|f| matches!((&d.editor, &row_ref), (Some(ed), Some(rr)) if ed.pending(rr, f.col).is_some()))
                    .collect()
            }
            _ => vec![],
        };
        let (_, warn) = ui::pending_colors();
        let new_row = self.selected_is_new(cx);
        // Foreign keys from this row (per field) and to it (from other tables).
        type Incoming = Vec<(String, Option<FkLink>)>;
        let (field_links, incoming): (Vec<Option<FkLink>>, Incoming) = match (&self.grid, self.selected) {
            (Some(g), Some(r)) => {
                let d = g.read(cx).delegate();
                let dialect = self.session.info().dialect;
                let row = d.row_values(r).unwrap_or_default();
                (
                    self.fields.iter().map(|f| d.link_at(r, f.col.get())).collect(),
                    detail
                        .referenced_by
                        .iter()
                        .map(|fk| (format!("{} ({})", fk.from.name, fk.from_columns.join(", ")), links::incoming(dialect, detail, fk, &row)))
                        .collect(),
                )
            }
            _ => (vec![], vec![]),
        };
        // The grid's hidden columns are hidden here too, behind a toggle below the rest.
        let (shown, hidden) = self.field_order(cx);
        let field_el = |ix: usize, f: &Field| {
                        let c = detail.column_at(f.col);
                        let is_edited = edited.get(ix).copied().unwrap_or(false);
                        let marked = self.marked_field == Some(f.col.get());
                        // A new row is new as a whole: no field of it is "edited".
                        let tinted = is_edited && !new_row;
                        ui::record_field(tinted, marked)
                            .child(
                                ui::record_label(cx)
                                    .child(
                                        h_flex().gap_1().child(c.name.clone()).when(is_edited, |h| {
                                            h.when(tinted, |h| h.child(div().text_color(warn).font_weight(FontWeight::SEMIBOLD).child(match &f.many {
                                                Some(m) => format!("edited in {} {}", m.edited, if m.edited == 1 { "row" } else { "rows" }),
                                                None => "edited".into(),
                                            }))).child(
                                                Button::new(("revert", ix)).xsmall().ghost().label("↺").tooltip("Revert this field").on_click(
                                                    cx.listener(move |this, _, window, cx| this.revert_field(ix, window, cx)),
                                                ),
                                            )
                                        }),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            // A text longer than what is shown.
                                            .children(f.cut.filter(|n| *n > LONG_AUTO).map(|n| {
                                                let size = ui::human_bytes(n);
                                                let col = f.col;
                                                if n <= LONG_MAX {
                                                    Button::new(("whole", ix)).xsmall().ghost().label(format!("Load all {size}")).on_click(cx.listener(move |this, _, window, cx| this.load_long(Some(col), window, cx))).into_any_element()
                                                } else {
                                                    div().child(format!("start of {size}")).into_any_element()
                                                }
                                            }))
                                            .child(self.type_label(f, &c.type_name, cx))
                                            .when(f.editable && c.nullable && f.choice.is_none(), |h| {
                                                h.child(Button::new(("null", ix)).xsmall().ghost().label("NULL").tooltip("Set to NULL").on_click(
                                                    cx.listener(move |this, _, window, cx| this.set_null(ix, window, cx)),
                                                ))
                                            })
                                            .children(field_links.get(ix).cloned().flatten().map(|link| {
                                                let tip = format!("Open {} where {}", link.table.name, link.where_sql);
                                                Button::new(("fk", ix)).xsmall().ghost().icon(Icon::empty().path(crate::assets::LINK_ICON)).tooltip(tip).on_click(
                                                    cx.listener(move |_, _, _, cx| cx.emit(FollowLink(link.clone()))),
                                                )
                                            })),
                                    ),
                            )
                            // Read-only: the value as plain dark text you can select and
                            // copy (a disabled control fades it), dropdowns included.
                            .child(match &f.choice {
                                _ if !f.editable => Textarea::new(&f.input).small().readonly(true).bordered(false).bg(readonly_bg).into_any_element(),
                                Some(choice) => Select::new(&choice.select)
                                    .small()
                                    .placeholder(f.many.as_ref().map(|m| m.hint.clone()).or_else(|| f.original.clone().map(Into::into)).unwrap_or_else(|| "NULL".into()))
                                    .disabled(!f.editable)
                                    .into_any_element(),
                                None => Textarea::new(&f.input).small().into_any_element(),
                            }).into_any_element()
        };
        v_flex()
            .size_full()
            .bg(sidebar)
            .child(
                h_flex()
                    .px_3()
                    // As tall as the tab bar beside it, so their bottom edges are one line.
                    .h(px(RECORD_HEADER_H))
                    .flex_none()
                    .justify_between()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        // Shrinks (the name is cut short) so the controls always fit.
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(self.table.name.clone()))
                            .children(key_text.map(|k| div().flex_none().text_color(muted).child(k)))
                            .when(several > 0, |h| h.child(div().flex_none().text_color(muted).child(several_text)))
                            .when(deleted, |h| h.child(div().text_xs().text_color(danger).child("· to be deleted")))
                            .children(ui::hint("⌘4", cx)),
                    )
                    .when(several == 0, |h| h.child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .child(
                                ui::small_switcher("record-mode", &["Fields", "JSON"], if self.record_json { 1 } else { 0 }, true, cx.listener(|this, ix: &usize, window, cx| {
                                        this.set_record_json(*ix == 1, window, cx);
                                        ui::save_record_sidebar(true);
                                    }), cx),
                            ),
                    )),
            )
            .when(record_json, |p| {
                p.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .p_2()
                        .child(Editor::new(&self.json_view).h_full().readonly(!editable_json))
                        .child(ui::floating_copy(
                            Button::new("copy-json").tooltip("Copy JSON").on_click(cx.listener(|this, _, window, cx| {
                                // As it stands in the box, finished or not.
                                cx.write_to_clipboard(ClipboardItem::new_string(this.json_view.read(cx).value().to_string()));
                                ui::notify_ok("Copied JSON", window, cx);
                            })),
                            self.json_searching,
                            cx,
                        ))
                        .when_some(self.json_error.clone(), |d, e| {
                            d.child(
                                h_flex()
                                    .absolute()
                                    .bottom(px(14.))
                                    .left(px(14.))
                                    .right(px(14.))
                                    .px_2()
                                    .py_1()
                                    .gap_2()
                                    .rounded(ui::RADIUS)
                                    .bg(ui::danger_bg(cx))
                                    .text_xs()
                                    .text_color(danger)
                                    .child(div().flex_1().min_w_0().child(e).child(div().child("Save is off until this is fixed.")))
                                    .child(Button::new("revert-json").flex_none().small().outline().label("Revert").tooltip("Back to the record as it was before").on_click(cx.listener(|this, _, _, cx| this.revert_json(cx)))),
                            )
                        }),

                )
            })
            .when(!record_json, |p| p.child(
                v_flex()
                    .id("inspector-fields")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.inspector_scroll)
                    .p_3()
                    .gap(ui::RECORD_GAP)
                    .children(self.delete_takes().filter(|_| deleted).map(|t| div().pb_1().text_xs().text_color(danger).child(format!("When this row is deleted, {t}."))))
                    .when(too_many, |v| v.child(div().text_xs().text_color(muted).child(format!("Up to {} rows can be edited at a time.", group_thousands(MANY_MAX)))))
                    .children(shown.iter().map(|&ix| field_el(ix, &self.fields[ix])))
                    .when(!hidden.is_empty(), |v| {
                        let n = hidden.len();
                        let label = format!("{n} hidden column{}", if n == 1 { "" } else { "s" });
                        v.child(
                            h_flex()
                                .id("hidden-fields")
                                .mx(px(-6.))
                                .px(px(6.))
                                .h(px(26.))
                                .gap_1()
                                .rounded(ui::RADIUS)
                                .text_xs()
                                .text_color(muted)
                                .cursor_pointer()
                                .hover(|s| s.bg(hover))
                                .child(Icon::new(if self.show_hidden_fields { IconName::ChevronDown } else { IconName::ChevronRight }).xsmall())
                                .child(label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_hidden_fields = !this.show_hidden_fields;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(self.show_hidden_fields, |v| v.children(hidden.iter().map(|&ix| field_el(ix, &self.fields[ix]))))
                    .when(!incoming.is_empty(), |v| {
                        v.child(div().pt_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child("REFERENCED BY")).children(
                            // Left-aligned rows on the fields' edge, the link icon at the
                            // right (as in the grid); the full name is in the tooltip.
                            incoming.into_iter().enumerate().map(|(i, (label, link))| {
                                let enabled = link.is_some();
                                let tip = SharedString::from(label.clone());
                                let group = SharedString::from(format!("incoming-{i}"));
                                h_flex()
                                    .id(("incoming", i))
                                    .group(group.clone())
                                    .mx(px(-6.))
                                    .px(px(6.))
                                    .h(px(26.))
                                    .gap_2()
                                    .rounded(ui::RADIUS)
                                    .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(hover)))
                                    .when(!enabled, |d| d.text_color(muted))
                                    .child(div().flex_1().min_w_0().truncate().child(label))
                                    .when(enabled, |d| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .text_color(muted)
                                                .group_hover(group, |s| s.text_color(link_blue))
                                                .child(Icon::empty().path(crate::assets::LINK_ICON).size_3()),
                                        )
                                    })
                                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if let Some(link) = &link {
                                            cx.emit(FollowLink(link.clone()));
                                        }
                                    }))
                            }),
                        )
                    }),
            ))
    }

    /// Structure › Type: the type on one line (all of it on hover), and for an enum
    /// its values under it, the first few until "+N more" is clicked.
    fn render_type_cell(&self, c: &Column, short: bool, cx: &mut Context<Self>) -> AnyElement {
        const FEW: usize = 6;
        let theme = cx.theme();
        let (muted, link) = (theme.muted_foreground, ui::accent(cx));
        let name = if short { short_type_name(&c.type_name) } else { c.type_name.clone() };
        let values = &c.enum_values;
        let tip = if values.is_empty() { name.clone() } else { format!("{name}\n\n{}", values.join("\n")) };
        let open = self.enum_open.contains(&c.name);
        let shown = if open { values.len() } else { values.len().min(FEW) };
        let more = values.len() - shown;
        let column = c.name.clone();
        v_flex()
            .child(div().id(SharedString::from(format!("type-{}", c.name))).truncate().child(name).tooltip(text_tip(tip)))
            .when(!values.is_empty(), |v| {
                v.child(
                    h_flex()
                        .flex_wrap()
                        .gap_x_1()
                        .text_xs()
                        .text_color(muted)
                        .w_full()
                        // One piece per value, so the line wraps between values.
                        .children(values[..shown].iter().enumerate().map(|(i, v)| {
                            let last = i + 1 == shown && more == 0;
                            div().whitespace_nowrap().child(if last { v.clone() } else { format!("{v} ·") })
                        }))
                        .when(more > 0, |h| {
                            h.child(div().id(SharedString::from(format!("more-{}", c.name))).text_color(link).cursor_pointer().child(format!("+{more} more")).on_click(cx.listener(move |this, _, _, cx| {
                                this.enum_open.insert(column.clone());
                                cx.notify();
                            })))
                        }),
                )
            })
            .into_any_element()
    }

    /// A table's name that opens it, in its Structure view. An `arrow` before it is
    /// part of what can be clicked, but only the name is underlined.
    fn table_link(&self, id: String, table: &TableRef, name: String, arrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let target = table.clone();
        let id = SharedString::from(id);
        h_flex()
            .id(id.clone())
            .group(id.clone())
            .gap_1()
            .text_color(ui::accent(cx))
            // The weight of the column name beside it, so the line reads as one.
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(arrow, |d| d.child("→"))
            // Without an id GPUI wouldn't underline it.
            .child(div().id("name").group_hover(id, |d| d.underline()).child(name))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenStructure(target.clone()))))
            .into_any_element()
    }

    /// What the table is made of. One scrolling page of sections; a section with
    /// nothing in it isn't shown.
    fn render_structure(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = self.structure.clone().or_else(|| self.detail.clone()) else { return div().into_any_element() };
        let theme = cx.theme();
        let (border, muted, head) = (theme.border, theme.muted_foreground, theme.table_head);
        let own_schema = d.table.schema.clone();
        // Another schema's table is named with its schema.
        let table_name = move |t: &TableRef| match &t.schema {
            Some(s) if t.schema != own_schema => format!("{s}.{}", t.name),
            _ => t.name.clone(),
        };
        let title = |title: &str, n: usize| div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(format!("{title} · {n}"));
        // None of these may shrink: the page scrolls instead.
        let section = |head: AnyElement, rows: Vec<Div>| {
            v_flex().flex_none().gap_2().child(head).child(
                v_flex().border_1().border_color(border).rounded(ui::RADIUS).overflow_hidden().children(
                    rows.into_iter().enumerate().map(|(i, r)| r.flex_none().when(i > 0, |r| r.border_t_1().border_color(border))),
                ),
            )
        };
        let row = || h_flex().px_3().py_1().gap_6().items_start();
        // As wide as a column's widest text, up to `max` (with some room: names are a
        // heavier weight than what's measured).
        let mut fit = |texts: Vec<String>, max: f32, cx: &App| {
            let texts = texts.into_iter().map(|t| SharedString::from(t.replace(['\n', '\r'], " ")));
            let widest = ui::widest_cell_text(texts, window, cx).unwrap_or_default();
            px((f32::from(widest) * 1.04 + 4.).ceil().min(max))
        };
        // When space is short, texts that wrap (defaults, comments) give way before names
        // and types, which would be cut off.
        let cell = |width: Pixels| div().flex_basis(width).flex_grow(0.).flex_shrink(0.1).min_w_0();
        // The last cell: whatever is left.
        let rest = || div().flex_1().min_w_0();
        // Long text wraps to a few lines; all of it on hover.
        let clamped = |id: String, text: String, tip: String| div().id(SharedString::from(id)).text_color(muted).line_clamp(3).text_ellipsis().tooltip(text_tip(tip)).child(text);
        let long = |id: String, text: String| clamped(id, text.clone(), text);
        let name_text = |id: String, name: &str| div().id(SharedString::from(id)).max_w_full().truncate().font_weight(FontWeight::MEDIUM).tooltip(text_tip(name.to_owned())).child(name.to_owned());
        let tag = |t: &str| div().flex_none().text_xs().text_color(muted).child(t.to_owned());

        let short = ui::short_types(cx);
        // Columns only some tables have anything in.
        let has_defaults = d.columns().iter().any(|c| c.default.is_some());
        let has_comments = d.columns().iter().any(|c| c.comment.as_deref().is_some_and(|s| !s.is_empty()));
        let has_required = d.columns().iter().any(|c| !c.nullable);
        // Where each column's foreign keys lead, shown beside its name.
        let links = |c: &Column| d.references.iter().filter(|fk| fk.from_columns.contains(&c.name)).collect::<Vec<_>>();
        let names = d.column_indices().zip(d.columns()).map(|(ix, c)| {
            let pk = if d.is_pk_column(ix) { "  PK" } else { "" };
            links(c).iter().fold(format!("{}{pk}", c.name), |s, fk| format!("{s}  → {}", table_name(&fk.to)))
        });
        let name_w = fit(names.chain(["Name".to_owned()]).collect(), 340., cx);
        // An enum's values get a few words' room under the type.
        let types = d.columns().iter().flat_map(|c| {
            let name = if short { short_type_name(&c.type_name) } else { c.type_name.clone() };
            [name, c.enum_values.iter().take(3).cloned().collect::<Vec<_>>().join(" · ")]
        });
        let type_w = fit(types.chain(["Type".to_owned()]).collect(), 280., cx);
        let null_w = px(80.);
        // The last of these also takes the space that's left.
        let default_w = fit(d.columns().iter().filter_map(|c| c.default.clone()).chain(["Default".to_owned()]).collect(), 280., cx);
        let comment_w = fit(d.columns().iter().filter_map(|c| c.comment.clone()).chain(["Comment".to_owned()]).collect(), 280., cx);
        let default_cell = || cell(default_w).flex_shrink(1.).when(!has_comments, |c| c.flex_grow(1.));
        let comment_cell = || cell(comment_w).flex_shrink(1.).flex_grow(1.);
        let mut columns = vec![
            row()
                .bg(head)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(cell(name_w).child("Name"))
                .child(cell(type_w).child("Type"))
                .when(has_required, |r| r.child(div().flex_none().w(null_w).child("Nullable")))
                .when(has_defaults, |r| r.child(default_cell().child("Default")))
                .when(has_comments, |r| r.child(comment_cell().child("Comment"))),
        ];
        for (ix, c) in d.column_indices().zip(d.columns()) {
            let links: Vec<AnyElement> = links(c)
                .into_iter()
                .map(|fk| self.table_link(format!("to-{}-{}", c.name, fk.name), &fk.to, table_name(&fk.to), true, cx))
                .collect();
            columns.push(
                row()
                    .child(cell(name_w).child(
                        h_flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x_2()
                            .child(name_text(format!("col-{}", c.name), &c.name))
                            .when(d.is_pk_column(ix), |h| h.child(tag("PK")))
                            .children(links),
                    ))
                    .child(cell(type_w).child(self.render_type_cell(c, short, cx)))
                    .when(has_required, |r| r.child(div().flex_none().w(null_w).when(c.nullable, |d| d.text_color(muted)).child(if c.nullable { "nullable" } else { "NOT NULL" })))
                    .when(has_defaults, |r| r.child(default_cell().children(c.default.clone().map(|t| long(format!("default-{}", c.name), t)))))
                    .when(has_comments, |r| r.child(comment_cell().children(c.comment.clone().map(|t| long(format!("comment-{}", c.name), t))))),
            );
        }

        // Indexes, checks and triggers line up with each other.
        let pair_names = d.indexes.iter().map(|ix| format!("{}  {}", ix.name, if ix.primary { "PRIMARY" } else if ix.unique { "UNIQUE" } else { ix.method.as_deref().unwrap_or("") }));
        let pair_names = pair_names.chain(d.checks.iter().filter_map(|c| c.name.clone())).chain(d.triggers.iter().map(|t| t.name.clone()));
        let pair_w = fit(pair_names.collect(), 400., cx);
        // Name and tags, then what it covers (its full definition on hover).
        let pair = |id: String, name: &str, tags: Vec<&str>, text: String, definition: Option<&str>| {
            let tip = definition.unwrap_or(&text).to_owned();
            row()
                .child(cell(pair_w).child(h_flex().flex_wrap().items_baseline().gap_x_2().child(name_text(format!("{id}-name"), name)).children(tags.into_iter().map(tag))))
                .child(rest().child(clamped(id, text, tip)))
        };
        let indexes: Vec<Div> = d
            .indexes
            .iter()
            .map(|ix| {
                let method = ix.method.as_deref().map(str::to_uppercase);
                let mut tags = vec![];
                if ix.primary {
                    tags.push("PRIMARY");
                } else if ix.unique {
                    tags.push("UNIQUE");
                }
                tags.extend(method.as_deref());
                let columns = ix.columns.iter().map(|c| bare_name(c)).collect::<Vec<_>>().join(", ");
                let text = match &ix.predicate {
                    Some(p) => format!("{columns} · where {p}"),
                    None => columns,
                };
                pair(format!("ix-{}", ix.name), &ix.name, tags, text, ix.definition.as_deref())
            })
            .collect();
        let relation = |label: &str, parts: Vec<AnyElement>, fk: &ForeignKey| {
            let rules = [("delete", &fk.on_delete), ("update", &fk.on_update)];
            let rules: Vec<String> = rules.iter().filter_map(|(on, rule)| Some(format!("on {on} {}", rule.as_ref()?))).collect();
            row()
                .child(div().flex_none().w(px(84.)).pt(px(2.)).text_xs().text_color(muted).child(label.to_owned()))
                .child(h_flex().flex_1().min_w_0().flex_wrap().items_baseline().gap_x_1p5().children(parts).when(!rules.is_empty(), |h| h.child(div().ml_2().text_xs().text_color(muted).child(rules.join(" · ")))))
        };
        let mut relations: Vec<Div> = Vec::new();
        for fk in &d.references {
            let parts = vec![
                div().child(format!("{} →", fk.from_columns.join(", "))).into_any_element(),
                self.table_link(format!("ref-{}", fk.name), &fk.to, table_name(&fk.to), false, cx),
                div().text_color(muted).child(format!("({})", fk.to_columns.join(", "))).into_any_element(),
            ];
            relations.push(relation("References", parts, fk));
        }
        for (i, fk) in d.referenced_by.iter().enumerate() {
            let parts = vec![
                self.table_link(format!("by-{i}-{}", fk.name), &fk.from, table_name(&fk.from), false, cx),
                div().text_color(muted).child(format!("({})", fk.from_columns.join(", "))).into_any_element(),
            ];
            relations.push(relation("Referenced by", parts, fk));
        }
        let checks: Vec<Div> = d
            .checks
            .iter()
            .enumerate()
            .map(|(i, c)| match &c.name {
                Some(name) => pair(format!("check-{i}"), name, vec![], c.expression.clone(), None),
                None => row().child(rest().child(long(format!("check-{i}"), c.expression.clone()))),
            })
            .collect();
        let triggers: Vec<Div> = d.triggers.iter().map(|t| pair(format!("trigger-{}", t.name), &t.name, vec![], trigger_summary(&t.definition), Some(&t.definition))).collect();

        v_flex()
            .id("structure")
            .size_full()
            .track_scroll(&self.structure_scroll)
            .overflow_y_scroll()
            .px_3()
            .py_4()
            .gap_5()
            .children(d.comment.clone().filter(|c| !c.is_empty()).map(|c| div().flex_none().child(c)))
            .child(section(
                h_flex()
                    .justify_between()
                    .child(title("COLUMNS", d.columns().len()))
                    // Type names as Postgres reports them, or as usually written.
                    .child(
                        h_flex().gap_2().child(div().text_xs().text_color(muted).child("Types")).child(
                            ui::small_switcher("type-names", &["Full", "Short"], if short { 1 } else { 0 }, true, |ix: &usize, _, cx| ui::set_short_types(*ix == 1, cx), cx),
                        ),
                    )
                    .into_any_element(),
                columns,
            ))
            .children([("INDEXES", indexes), ("RELATIONS", relations), ("CHECKS", checks), ("TRIGGERS", triggers)].into_iter().filter(|(_, rows)| !rows.is_empty()).map(
                |(name, rows)| section(title(name, rows.len()).into_any_element(), rows),
            ))
            .into_any_element()
    }

    /// The table's CREATE statements, filling the tab as the query editor does.
    fn render_ddl(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        div()
            .relative()
            .size_full()
            .p_1()
            .child(ui::with_line_select("ddl-lines", &self.ddl, Editor::new(&self.ddl).h_full().bordered(false).readonly(true), window, cx).h_full())
            .child(ui::floating_copy(
                Button::new("copy-ddl").tooltip("Copy SQL").on_click(cx.listener(|this, _, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.ddl.read(cx).value().to_string()));
                    ui::notify_ok("Copied SQL", window, cx);
                })),
                self.ddl_searching,
                cx,
            ))
            .into_any_element()
    }

    /// "Not saved. #4: …", on a line of its own over the bottom bar, until something
    /// changes or the next save.
    fn save_error_line(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, row) = self.save_error.as_ref()?;
        let undo = row.as_ref().and_then(|r| self.staged_delete(r, cx));
        let theme = cx.theme();
        let (danger, bar, border) = (theme.danger, theme.status_bar, theme.border);
        Some(
            div()
                .flex_none()
                .bg(bar)
                .border_t_1()
                .border_color(border)
                .child(
                    h_flex()
                        .bg(danger.opacity(0.1))
                        .child(
                    div()
                        .id("save-error")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(danger)
                        .child(format!("Not saved. {text}")),
                        )
                        .children(undo.map(|change| {
                            Button::new("undo-delete").mr_2().flex_none().small().outline().label("Undo Delete").on_click(cx.listener(move |this, _, window, cx| {
                                this.save_error = None;
                                this.take_back(&change, window, cx);
                            }))
                        })),
                )
                .into_any_element(),
        )
    }

    /// While there are changes to save: how many (which opens the panel that lists
    /// them), Discard and Save.
    fn changes_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let kinds = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| e.pending_kinds())).unwrap_or_default();
        let n = kinds.0 + kinds.1 + kinds.2;
        let theme = cx.theme();
        let (fg, hover) = (theme.foreground, theme.list_hover);
        let swatches = change_colors(cx).into_iter().zip([kinds.0, kinds.1, kinds.2]).filter(|(_, n)| *n > 0);
        let swatches: Vec<_> = swatches.map(|(c, _)| ui::swatch(c)).collect();
        let (tab, toggle) = (cx.entity().downgrade(), cx.entity().downgrade());
        h_flex()
            .flex_none()
            .gap_1p5()
            .child(
                Popover::new("changes")
                    .p_0()
                    .rounded(ui::RADIUS_PANEL)
                    .anchor(gpui_kit::Anchor::BottomRight)
                    .open(self.changes_open)
                    .on_open_change(move |open, _, cx| {
                        let open = *open;
                        let _ = toggle.update(cx, |t, cx| {
                            t.changes_open = open;
                            cx.notify();
                        });
                    })
                    .trigger(
                        Button::new("changes-button").ghost().small().tooltip("What will be saved, as a list and as SQL, and the steps to it").child(
                            h_flex()
                                .gap_1p5()
                                .text_color(fg)
                                .when(n < 1000, |h| h.child(h_flex().gap(px(2.)).children(swatches)))
                                .child(format!("{} {}", group_thousands(n), if n == 1 { "change" } else { "changes" }))
                                // (The squares and this not beside a long number: the bar has to fit the
                                // narrowest tab.)
                                .when(n < 100, |h| h.child(Icon::new(if self.changes_open { IconName::ChevronDown } else { IconName::ChevronUp }).xsmall())),
                        ),
                    )
                    .content(move |_, window, cx| match tab.upgrade() {
                        Some(t) => t.update(cx, |t, cx| t.render_changes(hover, window, cx).into_any_element()),
                        None => div().into_any_element(),
                    }),
            )
            .child(Button::new("discard").small().outline().label("Discard").on_click(cx.listener(|this, _, window, cx| this.discard(window, cx))))
            .child(ui::with_hint(
                Button::new("commit")
                    .primary()
                    .small()
                    .label("Save")
                    .disabled(self.json_unfinished(cx))
                    .tooltip_with_action("Save all changes in one transaction", &crate::Commit, None)
                    .loading(self.committing)
                    .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
                "⌘S",
                cx,
            ))
    }

    /// The panel behind "3 changes": each of them in words, the SQL that saves them, or
    /// the steps that led here.
    fn render_changes(&mut self, hover: Hsla, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = match self.changes_tab {
            1 => self.render_changes_sql(window, cx),
            2 => self.render_history(cx).into_any_element(),
            _ => self.render_change_list(hover, cx),
        };
        v_flex()
            .w(px(PANEL_W))
            .text_sm()
            .child(
                ui::panel_head(cx).justify_between().child(
                    ui::small_switcher("changes-tabs", &["Changes", "SQL Preview", "History"], self.changes_tab, false, cx.listener(|this, ix: &usize, _, cx| {
                            this.changes_tab = *ix;
                            cx.notify();
                        }), cx),
                )
                .when(self.changes_tab == 1, |d| {
                    d.child(Button::new("copy-changes-sql").small().ghost().icon(Icon::new(IconName::Copy)).label("Copy").tooltip("Copy SQL").on_click(cx.listener(|this, _, window, cx| {
                        if let Some((_, editor)) = &this.changes_sql {
                            cx.write_to_clipboard(ClipboardItem::new_string(editor.read(cx).value().to_string()));
                            ui::notify_ok("Copied SQL", window, cx);
                        }
                    })))
                }),
            )
            .child(div().p_1p5().child(body))
    }

    /// The changes in words. A click goes to the row, ↺ takes that one back.
    fn render_change_list(&self, hover: Hsla, cx: &mut Context<Self>) -> AnyElement {
        const SHOWN: usize = 200;
        let changes = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| e.changes())).unwrap_or_default();
        let muted = cx.theme().muted_foreground;
        let [edited, deleted, added] = change_colors(cx);
        let takes = self.delete_takes();
        let more = changes.len().saturating_sub(SHOWN);
        let rows: Vec<AnyElement> = changes
            .into_iter()
            .take(SHOWN)
            .enumerate()
            .map(|(i, change)| {
                let color = match change.what {
                    ChangeKind::Edited { .. } => edited,
                    ChangeKind::Deleted => deleted,
                    ChangeKind::Added(_) => added,
                };
                let words = h_flex().flex_1().min_w_0().gap_1p5().child(div().flex_none().max_w(px(150.)).truncate().child(ref_label(&change.row)));
                let words = match &change.what {
                    ChangeKind::Edited { column, before, after } => {
                        let before = before.as_ref().map(|v| v.to_text().map_or("NULL".into(), |t| ui::one_line(&t, 40)));
                        words
                            .child(div().flex_none().max_w(px(150.)).truncate().child(self.column_name(column.get())))
                            .children(before.map(|b| div().flex_none().max_w(px(110.)).truncate().text_color(muted).child(if b.is_empty() { "empty text".into() } else { b })))
                            .child(div().flex_none().text_color(muted).child("→"))
                            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(input_text(after, 80)))
                    }
                    ChangeKind::Deleted => words.child("deleted").children(takes.clone().map(|t| div().flex_1().min_w_0().truncate().text_color(muted).child(t))),
                    ChangeKind::Added(cells) => {
                        let cells = cells.iter().take(6).map(|(c, input)| format!("{} {}", self.column_name(c.get()), input_text(input, 30))).collect::<Vec<_>>().join(" · ");
                        words.child(div().flex_1().min_w_0().truncate().text_color(muted).child(cells))
                    }
                };
                let (goto, back) = (change.clone(), change);
                h_flex()
                    .id(("change", i))
                    .gap_2()
                    .px_2()
                    .h(px(28.))
                    .flex_none()
                    .rounded(ui::RADIUS)
                    .cursor_pointer()
                    .hover(move |d| d.bg(hover))
                    .child(ui::swatch(color))
                    .child(words)
                    .child(Button::new(("take-back", i)).xsmall().ghost().label("↺").tooltip("Undo only this change").on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.take_back(&back, window, cx);
                    })))
                    .on_click(cx.listener(move |this, _, window, cx| this.goto_change(&goto, window, cx)))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("change-list")
            .max_h(px(PANEL_H))
            .overflow_y_scroll()
            .children(rows)
            .when(more > 0, |d| d.child(div().px_2().py_1().text_color(muted).child(format!("And {more} more."))))
            .into_any_element()
    }

    /// The statements a save runs, values written in, laid out as in a query tab.
    fn render_changes_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((batch, generation)) = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| (e.snapshot(), e.generation()))) else { return div().into_any_element() };
        if self.changes_sql.as_ref().is_none_or(|(g, _)| *g != generation) {
            let layout = ui::sql_layout(cx);
            // A long list of rows wraps: the formatter gives each a line of its own.
            let lay_out = |s: &String| match s.split_once("\" WHERE ").filter(|_| s.starts_with("DELETE ")) {
                Some((table, rows)) => format!("{table}\"\nWHERE {rows}"),
                None => {
                    let sql = db::format_sql(s, layout).unwrap_or_else(|| s.clone());
                    // The list is the last thing in an UPDATE.
                    match sql.rsplit_once(" IN (\n").filter(|_| s.starts_with("UPDATE ") && s.ends_with(')') && !s.contains('\n')) {
                        Some((head, rows)) => {
                            let rows = rows.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                            format!("{head} IN ({})", rows.trim_end_matches(')').trim_end())
                        }
                        None => sql,
                    }
                }
            };
            let text = match db::preview_commit(self.session.info().dialect, &batch) {
                Ok(all) => all.iter().map(|s| lay_out(s) + ";").collect::<Vec<_>>().join("\n\n"),
                Err(e) => e.message,
            };
            let editor = cx.new(|cx| EditorState::new(window, cx).language("sql").line_number(false).active_line_only_when_focused(true).default_value(text));
            self.changes_sql = Some((generation, editor));
        }
        let Some((_, editor)) = &self.changes_sql else { return div().into_any_element() };
        // As tall as the statements, up to a point. About 60 characters fit on a line.
        let lines: usize = editor.read(cx).value().lines().map(|l| l.chars().count().div_ceil(60).max(1)).sum();
        let line = 21. * f32::from(cx.theme().mono_font_size) / 13.;
        Editor::new(editor).appearance(false).h(px((lines as f32 * line + 20.).clamp(60., PANEL_H))).readonly(true).into_any_element()
    }

    /// Undo one change of the list, wherever it is in the history.
    fn take_back(&mut self, change: &StagedChange, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid.clone() else { return };
        self.note(format!("Undo change to {}", ref_label(&change.row)), None);
        // The row the record shows, again after a new row above it went.
        let shown = self.selected.and_then(|r| grid.read(cx).delegate().row_ref(r));
        grid.update(cx, |s, cx| {
            if let Some(ed) = s.delegate_mut().editor.as_mut() {
                ed.revert(change);
            }
            s.delegate_mut().picks.multi.clear();
            cx.notify();
        });
        self.record_history(cx);
        self.selected = shown.and_then(|r| self.find_row(&r, cx));
        if let Some(r) = self.selected {
            grid.update(cx, |s, cx| s.set_selected_row(r, cx));
        }
        self.refresh_record(window, cx);
        cx.notify();
    }

    /// To a changed row and cell. One that isn't loaded (filtered out, or on another
    /// page) is looked up by its key.
    fn goto_change(&mut self, change: &StagedChange, window: &mut Window, cx: &mut Context<Self>) {
        self.changes_open = false;
        if self.view != View::Content {
            self.set_view(View::Content, window, cx);
        }
        if let ChangeKind::Edited { column, .. } = &change.what {
            self.set_cursor(column.get(), cx);
        }
        match (self.find_row(&change.row, cx), &change.row) {
            (Some(ix), _) => {
                self.goto_row(ix as isize, window, cx);
                self.move_cursor(0, window, cx);
            }
            (None, RowRef::Existing(key)) => {
                let (Some(filter), Some(detail)) = (self.filter.clone(), self.detail.clone()) else { return };
                let Some(columns) = detail.row_key() else { return };
                filter.update(cx, |f, cx| {
                    f.clear(window, cx);
                    for (c, v) in columns.iter().zip(&key.0) {
                        f.add_condition(c.get(), crate::filter_bar::Op::Eq, v.to_text().unwrap_or_default(), window, cx);
                    }
                });
                // Once the filter has been applied, and its rows are in.
                let key = key.clone();
                cx.defer_in(window, move |this, _, _| this.reselect = Some((key, 0, false)));
            }
            (None, RowRef::New(_)) => {}
        }
        if let Some(g) = &self.grid {
            let focus = g.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The first few changes, for a question about them, and how many more there are.
    pub fn changes_lines(&self, cx: &App) -> (Vec<ui::AskLine>, usize) {
        const SHOWN: usize = 4;
        let changes = self.grid.as_ref().and_then(|g| g.read(cx).delegate().editor.as_ref().map(|e| e.changes())).unwrap_or_default();
        // "And 1 more" would take the place of the one.
        let shown = if changes.len() == SHOWN + 1 { SHOWN + 1 } else { SHOWN };
        let [edited, deleted, added] = change_colors(cx);
        let lines = changes
            .iter()
            .take(shown)
            .map(|change| {
                let row = ref_label(&change.row);
                let line = |mark, what, was, now| ui::AskLine { mark: Some(mark), what, was, now };
                match &change.what {
                    ChangeKind::Edited { column, before, after } => {
                        let was = before.as_ref().map(|v| match v.to_text() {
                            None => "NULL".to_string(),
                            Some(t) if t.is_empty() => "empty text".into(),
                            Some(t) => ui::one_line(&t, 40),
                        });
                        line(edited, format!("{row} {}", self.column_name(column.get())), was, input_text(after, 40))
                    }
                    ChangeKind::Deleted => line(deleted, row, None, "deleted".into()),
                    ChangeKind::Added(cells) => {
                        let cells = cells.iter().take(3).map(|(c, input)| format!("{} {}", self.column_name(c.get()), input_text(input, 20))).collect::<Vec<_>>().join(" · ");
                        line(added, row, None, cells)
                    }
                }
            })
            .collect();
        (lines, changes.len().saturating_sub(shown))
    }

    /// "1 cell edited, 2 rows deleted", for a question about them. `None`: no changes.
    pub fn changes_summary(&self, cx: &App) -> Option<String> {
        let (cells, deleted, added) = self.grid.as_ref()?.read(cx).delegate().editor.as_ref()?.pending_kinds();
        let unfinished = self.json_unfinished(cx).then(|| "JSON not finished".to_string());
        let some = |n: usize, one: &str, many: &str| (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }));
        let parts: Vec<String> = [some(cells, "cell edited", "cells edited"), some(deleted, "row deleted", "rows deleted"), some(added, "row added", "rows added"), unfinished].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// Rows a page at a time, or all of them (`None`): for this tab, and the ones
    /// opened after it.
    fn set_row_limit(&mut self, limit: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.row_limit = limit;
        ui::set_default_row_limit(limit, cx);
        if let Some(g) = self.grid.clone() {
            g.update(cx, |s, cx| s.delegate_mut().set_limit(limit, cx));
            self.new_page(window, cx);
        }
        cx.notify();
    }

    /// Other rows are loading in place of these: the record waits for them, then
    /// shows the first.
    fn new_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_row(None, window, cx);
        self.pending_select = true;
    }

    /// The previous (-1) or next (1) page.
    fn turn_page(&mut self, dir: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(n), Some(g)) = (self.row_limit, self.grid.clone()) else { return };
        let at = g.read(cx).delegate().offset();
        let to = if dir < 0 { at.saturating_sub(n) } else { at + n };
        // Not past the end: the count, or a short page, says where that is.
        let past_end = dir > 0 && (self.count.is_some_and(|t| to >= t) || g.read(cx).delegate().rows.len() < n as usize);
        if to != at && !past_end {
            g.update(cx, |s, cx| s.delegate_mut().show_from(to, cx));
            self.new_page(window, cx);
        }
    }

    /// The limit menu (a native one, like Format's): all rows, or a page of so many.
    fn limit_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.row_limit {
            None => "All rows".to_string(),
            Some(n) => format!("{} per page", group_thousands(n as usize)),
        };
        let now = self.row_limit;
        Button::new("row-limit").small().ghost().label(label).dropdown_caret(true).tooltip("How many rows to show").on_click(cx.listener(move |_, ev: &ClickEvent, window, cx| {
            let this = cx.entity().downgrade();
            let menu = ui::ROW_LIMITS.iter().fold(crate::mac_menu::Menu::new(), |menu, &limit| {
                let this = this.clone();
                let label = match limit {
                    None => "All, More as You Scroll".to_string(),
                    Some(n) => format!("{} per Page", group_thousands(n as usize)),
                };
                menu.item(label, move |window, cx| {
                    let _ = this.update(cx, |t, cx| t.set_row_limit(limit, window, cx));
                })
                .checked(limit == now)
            });
            let at = ev.position();
            window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
        }))
    }

    /// With a limit: ‹ 101–200 of 800 ›, and the limit menu. Where that doesn't fit, less
    /// of it. The way to the other pages stays, except where Discard and Save need its place.
    fn render_pager(&self, n: u64, loaded: usize, done: bool, cx: &mut Context<Self>) -> impl IntoElement {
        // (It gives way before the view switcher does.)
        let mut forms: Vec<AnyElement> = (0..4).map(|less| self.pager_form(less, n, loaded, done, cx)).collect();
        if self.pending_count(cx) > 0 {
            forms.push(div().into_any_element());
        }
        ui::widest_that_fits(forms, 1000.)
    }

    /// The pager, whole (`less` 0), without the limit menu (1), the count (2), the rows (3).
    fn pager_form(&self, less: usize, n: u64, loaded: usize, done: bool, cx: &mut Context<Self>) -> AnyElement {
        let at = self.grid.as_ref().map_or(0, |g| g.read(cx).delegate().offset());
        let shown = loaded as u64;
        let range = match shown {
            0 if done => "No rows".to_string(),
            0 => "…".to_string(),
            k => format!("{}–{}", group_thousands((at + 1) as usize), group_thousands((at + k) as usize)),
        };
        let text = match self.count {
            Some(total) if less < 2 && (shown > 0 || done) => format!("{range} of {}", group_thousands(total as usize)),
            _ => range,
        };
        // A full page may have more after it; the count, once known, says for sure.
        let more = shown == n && self.count.is_none_or(|t| at + n < t);
        h_flex()
            .id(("pager", less))
            .flex_none()
            .gap_1()
            .child(
                Button::new("page-prev")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::ChevronLeft))
                    .tooltip_with_action("Previous page", &crate::PrevPage, None)
                    .disabled(at == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.turn_page(-1, window, cx))),
            )
            .when(less < 3, |h| h.child(div().when(less < 2, |d| d.min_w(px(90.))).text_center().child(text)))
            .child(
                Button::new("page-next")
                    .small()
                    .ghost()
                    .icon(Icon::new(IconName::ChevronRight))
                    .tooltip_with_action("Next page", &crate::NextPage, None)
                    .disabled(!more)
                    .on_click(cx.listener(|this, _, window, cx| this.turn_page(1, window, cx))),
            )
            .when(less < 1, |h| h.child(self.limit_button(cx)))
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, bar) = (theme.border, theme.muted_foreground, theme.status_bar);
        let (loaded, done, loading, reason) = match &self.grid {
            Some(g) => {
                let d = g.read(cx).delegate();
                (d.rows.len(), d.is_done(), d.is_loading(), // (The lock by the connection's name says that one.)
                d.editable_reason.filter(|r| self.view == View::Content && *r != NotEditable::ReadOnlyConnection))
            }
            None => (0, false, true, None),
        };
        let count = match (self.count, self.counting.is_some(), self.estimate) {
            (Some(n), _, _) => format!("{} row{}", group_thousands(n as usize), if n == 1 { "" } else { "s" }),
            (None, true, Some(e)) => format!("≈ {} rows · counting…", ui::human_count(e)),
            (None, true, None) => "counting…".into(),
            (None, false, Some(e)) => format!("≈ {} rows", ui::human_count(e)),
            (None, false, None) => String::new(),
        };
        let selected = match self.view {
            View::Content => 0,
            View::Structure => 1,
            View::Ddl => 2,
        };
        let saving = self.pending_count(cx) > 0;
        // Big enough to notice: the row count and the view switch matter.
        h_flex()
            .h(px(44.))
            .px_3()
            .gap_4()
            .when(saving, |h| h.gap_2().px_2())
            .text_sm()
            .text_color(muted)
            .border_t_1()
            .border_color(border)
            .bg(bar)
            .child(
                {
                    let tab = cx.entity().downgrade();
                    let pick: ui::PickFn = std::rc::Rc::new(move |ix, window, cx| {
                        let view = [View::Content, View::Structure, View::Ddl][ix];
                        let _ = tab.update(cx, |t, cx| t.set_view(view, window, cx));
                    });
                    let names = ["Rows", "Schema", "Definition"];
                    let switcher = ui::view_switcher(&names, &["⌥⌘1", "⌥⌘2", "⌥⌘3"], selected, pick.clone(), cx);
                    // Where the bar is narrow or the text large, the same three in a menu:
                    // what gives way is never the changes, Discard or Save.
                    let menu = Button::new("view-switch").outline().small().label(names[selected]).dropdown_caret(true).tooltip("Rows, Schema or Definition").on_click(move |ev: &ClickEvent, window, cx| {
                        let item = |menu: crate::mac_menu::Menu, ix: usize| {
                            let pick = pick.clone();
                            menu.item(names[ix], move |window, cx| pick(ix, window, cx)).checked(ix == selected)
                        };
                        let menu = item(crate::mac_menu::Menu::new(), 0).shortcut_of(ShowContent);
                        let menu = item(menu, 1).shortcut_of(ShowStructure);
                        let menu = item(menu, 2).shortcut_of(ShowDdl);
                        let at = ev.position();
                        window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
                    });
                    ui::widest_that_fits(vec![switcher.into_any_element(), ui::with_hint(menu, "⌥⌘1–3", cx).into_any_element()], 1.)
                },
            )
            .children(match (self.view, self.row_limit) {
                (View::Content, Some(n)) => Some(self.render_pager(n, loaded, done, cx)),
                _ => None,
            })
            .child(ui::fitting({
                let rows = self.view == View::Content;
                let all = rows && self.row_limit.is_none();
                let mut items = Vec::new();
                if !rows || all {
                    items.push(div().child(count).into_any_element());
                }
                if all {
                    items.push(self.limit_button(cx).into_any_element());
                }
                items.extend(reason.map(|r| div().child(format!("Read-only: {r}")).into_any_element()));
                // Nothing until the first rows arrive (no "0 loaded · loading…" flash).
                if all && !done && loaded > 0 {
                    let more = if loading { "loading…" } else { "scroll for more" };
                    items.push(div().child(format!("{} loaded · {more}", group_thousands(loaded))).into_any_element());
                }
                items
            }))
            // With changes to save, they take the place of Reload and Export (⌘R still
            // reloads, and the File menu exports).
            .map(|s| match self.view {
                _ if saving => s.child(self.changes_controls(cx)),
                View::Content => s.child(self.render_table_actions(cx)),
                View::Structure | View::Ddl => s.child(self.reload_button("Reload", cx)),
            })
    }
}


impl EventEmitter<FollowLink> for TableTab {}

/// Emitted to open another table in its Structure view (a link in this one's).
pub struct OpenStructure(pub TableRef);

/// Something here has to be seen (a save that didn't go through): show this tab.
pub struct NeedsAttention;
impl EventEmitter<NeedsAttention> for TableTab {}
impl EventEmitter<OpenStructure> for TableTab {}

/// The table's details arrived from the database (the workspace caches them).
pub struct DetailLoaded(pub Arc<TableDetail>);
impl EventEmitter<DetailLoaded> for TableTab {}

impl Focusable for TableTab {
    /// The grid once it exists, so ↑/↓ move between rows as soon as the tab is shown.
    /// Tab-level actions (⌘S, ⌘R, …) still arrive: the grid is inside this view.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match (&self.grid, self.view) {
            (Some(grid), View::Content) => grid.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl Render for TableTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A safety net (the workspace has one too): the keyboard was in something of
        // this tab's that's gone, a rebuilt field or a closed record, and nothing has
        // it now. The grid takes it (or the tab), so keys never go dead.
        if window.focused(cx).is_none() && window.is_window_active() {
            crate::trace("focus lost: back to the grid");
            cx.defer_in(window, |this, window, cx| {
                if window.focused(cx).is_none() {
                    match &this.grid {
                        Some(g) if this.view == View::Content => g.read(cx).focus_handle(cx).focus(window, cx),
                        _ => this.focus_handle(cx).focus(window, cx),
                    }
                }
            });
        }
        let toolbar_in_body = self.error.is_none() && self.grid.is_some();
        let body = match (&self.error, &self.grid, self.view) {
            (Some(e), _, _) => div().size_full().p_3().child(ui::error_box(e.message.clone(), None, None, cx)).into_any_element(),
            (None, None, _) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .when(self.opened.elapsed() >= crate::grid::QUIET, |d| d.child("Loading…"))
                .into_any_element(),
            (None, Some(grid), View::Content) => {
                // The filter and column controls sit above the grid only; the record
                // view beside them runs from the top of the tab.
                let table = v_flex()
                    .size_full()
                    .child(self.render_toolbar(cx))
                    .child(div().flex_1().min_h_0().on_key_down(cx.listener(Self::type_into_cell)).child({
                        let table = gpui_kit::base::FocusableExt::focus_ring(DataTable::new(grid).stripe(false).bordered(false), false).header_row_height(px(30.));
                        if self.grid_view.wrap { table.with_size(gpui_kit::component::Size::Size(px(crate::grid::WRAP_ROW_HEIGHT))) } else { table.small() }
                    }));
                table.into_any_element()
            }
            (None, Some(_), View::Structure) => self.render_structure(window, cx),
            (None, Some(_), View::Ddl) => self.render_ddl(window, cx),
        };
        v_flex()
            .track_focus(&self.focus)
            .size_full()
            .map(|el| self.with_actions(el, cx))
            // While the grid is shown, its toolbar is part of it (above).
            .when(self.view == View::Content && !toolbar_in_body, |v| v.child(self.render_toolbar(cx)))
            .child(div().flex_1().min_h_0().child(body))
            .children(self.save_error_line(cx))
            .child(self.render_status(cx))

    }
}

/// Would a grid built from `b` look and work like one built from `a`? (Not so for a new
/// column or key; a new index or comment only matters to Structure.)
fn same_grid(a: &TableDetail, b: &TableDetail) -> bool {
    a.kind == b.kind && a.columns() == b.columns() && a.primary_key() == b.primary_key() && a.row_key() == b.row_key() && a.references == b.references && a.referenced_by == b.referenced_by
}

/// A tooltip with the whole of a text that may be cut off.
fn text_tip(text: String) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = SharedString::from(text);
    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}

/// `"bankId"` → `bankId`: an index column as a plain name. Expressions stay as they are.
fn bare_name(column: &str) -> String {
    match column.strip_prefix('"').and_then(|c| c.strip_suffix('"')) {
        Some(inner) if !inner.replace("\"\"", "").contains('"') => inner.replace("\"\"", "\""),
        _ => column.to_owned(),
    }
}

/// When a trigger fires and what it does: its CREATE statement after the name, on one line.
fn trigger_summary(definition: &str) -> String {
    let words: Vec<&str> = definition.split_whitespace().collect();
    let fires = |w: &&str| ["BEFORE", "AFTER", "INSTEAD"].iter().any(|k| w.eq_ignore_ascii_case(k));
    // SQLite allows leaving the timing out (it means BEFORE): then all of it.
    match words.iter().position(|w| w.eq_ignore_ascii_case("trigger")).and_then(|t| words.iter().skip(t + 2).position(fires).map(|i| t + 2 + i)) {
        Some(i) => words[i..].join(" "),
        None => words.join(" "),
    }
}

/// The record view's header height: the workspace's tab bar height.
const RECORD_HEADER_H: f32 = 32.;

/// (background, accent, text) for the unsaved-changes banner: amber.
fn pending_amber() -> (Hsla, Hsla, Hsla) {
    if ui::dark() { (rgb(0x2e2610).into(), rgb(0xe0a100).into(), rgb(0xf5cf72).into()) } else { (rgb(0xfff4d6).into(), rgb(0xe0a100).into(), rgb(0x6b4600).into()) }
}


/// A filter as a tab title shows it: the SQL as typed, or the rows as
/// "status = paid and total > 5"; `None` when nothing filters. Pure.
pub fn filter_summary(filters: &[(String, FilterOp)], any: bool, raw: Option<&str>) -> Option<String> {
    if let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) {
        // On one line, for the tab's title.
        return Some(raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" "));
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|(col, op)| match op {
            FilterOp::Eq(v) => format!("{col} = {v}"),
            FilterOp::NotEq(v) => format!("{col} ≠ {v}"),
            FilterOp::Lt(v) => format!("{col} < {v}"),
            FilterOp::Lte(v) => format!("{col} ≤ {v}"),
            FilterOp::Gt(v) => format!("{col} > {v}"),
            FilterOp::Gte(v) => format!("{col} ≥ {v}"),
            FilterOp::Contains(v) => format!("{col} contains {v}"),
            FilterOp::StartsWith(v) => format!("{col} starts with {v}"),
            FilterOp::In(vs) => format!("{col} in ({})", vs.join(", ")),
            FilterOp::IsNull => format!("{col} is null"),
            FilterOp::IsNotNull => format!("{col} is not null"),
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(if any { " or " } else { " and " }))
}

/// Rows as tab-separated text with a header line of column names. NULL and DEFAULT
/// are empty cells; tabs and line breaks inside values become spaces.
pub fn rows_tsv(names: &[String], rows: &[Vec<CellInput>]) -> String {
    let field = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut out = names.iter().map(|n| field(n)).collect::<Vec<_>>().join("\t");
    for row in rows {
        out.push('\n');
        let cells: Vec<String> = row
            .iter()
            .map(|c| match c {
                CellInput::Text(t) => field(t),
                _ => String::new(),
            })
            .collect();
        out.push_str(&cells.join("\t"));
    }
    out
}

/// Pasted text → rows of cells by column position. Tab-separated lines; when the first
/// line is all column names (as Copy Row writes), cells are matched by name, so rows
/// paste across tables; otherwise by position. Empty cells are NULL; columns not in
/// the paste are `None` (take their default).
pub fn parse_rows(text: &str, names: &[String]) -> Vec<Vec<Option<CellInput>>> {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty()).collect();
    let Some(first) = lines.first() else { return vec![] };
    let header: Vec<&str> = first.split('\t').collect();
    let by_name = header.iter().all(|h| names.iter().any(|n| n == h));
    let (mapping, data): (Vec<Option<usize>>, &[&str]) = if by_name {
        (header.iter().map(|h| names.iter().position(|n| n == h)).collect(), &lines[1..])
    } else {
        ((0..names.len()).map(Some).collect(), &lines[..])
    };
    data.iter()
        .map(|line| {
            let mut row = vec![None; names.len()];
            for (cell, target) in line.split('\t').zip(&mapping) {
                if let Some(i) = *target {
                    row[i] = Some(if cell.is_empty() { CellInput::Null } else { CellInput::Text(cell.to_owned()) });
                }
            }
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring in gpui's `test` macro and shadow `#[test]`.
    use super::{CellInput, Column, Dialect, FilterOp, TypeClass, Value, choices_for, filter_summary, parse_bool, parse_rows, rows_tsv};

    fn names() -> Vec<String> {
        ["id", "status", "note"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn structure_texts() {
        use super::{bare_name, trigger_summary};
        assert_eq!(bare_name("\"bankId\""), "bankId");
        assert_eq!(bare_name("lower(\"a\")"), "lower(\"a\")");
        assert_eq!(bare_name("\"a\" || \"b\""), "\"a\" || \"b\"");
        assert_eq!(trigger_summary("CREATE TRIGGER before BEFORE UPDATE ON t\n  EXECUTE FUNCTION f()"), "BEFORE UPDATE ON t EXECUTE FUNCTION f()");
        assert_eq!(trigger_summary("create trigger if not exists x after insert on t begin select 1; end"), "after insert on t begin select 1; end");
        assert_eq!(trigger_summary("CREATE TRIGGER x UPDATE ON t BEGIN END"), "CREATE TRIGGER x UPDATE ON t BEGIN END");
    }

    #[test]
    fn copied_rows_paste_back_by_name() {
        let tsv = rows_tsv(&names(), &[vec![CellInput::Text("7".into()), CellInput::Text("paid\tlate".into()), CellInput::Null]]);
        assert_eq!(tsv, "id\tstatus\tnote\n7\tpaid late\t");
        let rows = parse_rows(&tsv, &names());
        assert_eq!(rows, vec![vec![Some(CellInput::Text("7".into())), Some(CellInput::Text("paid late".into())), Some(CellInput::Null)]]);
        // Header in another order, a column missing: matched by name, the rest default.
        let rows = parse_rows("note\tid\nhi\t3\n", &names());
        assert_eq!(rows, vec![vec![Some(CellInput::Text("3".into())), None, Some(CellInput::Text("hi".into()))]]);
    }

    #[test]
    fn rows_without_a_header_paste_by_position() {
        let rows = parse_rows("1\tnew\n2\t\n", &names());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1], vec![Some(CellInput::Text("2".into())), Some(CellInput::Null), None]);
        assert!(parse_rows("  \n", &names()).is_empty());
    }

    fn column(class: TypeClass, nullable: bool, default: Option<&str>, enum_values: &[&str]) -> Column {
        Column {
            name: "c".into(),
            type_name: "t".into(),
            class,
            nullable,
            default: default.map(str::to_owned),
            comment: None,
            enum_values: enum_values.iter().map(|v| v.to_string()).collect(),
        }
    }

    fn labels(choices: &[super::Choice]) -> Vec<&str> {
        choices.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn boolean_choices_per_dialect_and_column() {
        let (c, original) = choices_for(Dialect::Postgres, &column(TypeClass::Bool, true, Some("false"), &[]), &Value::Bool(true)).unwrap();
        assert_eq!(labels(&c), ["TRUE", "FALSE", "NULL", "DEFAULT (false)"]);
        assert_eq!(original, Some(0));
        assert_eq!(c[1].input, CellInput::Text("false".into()));
        assert_eq!(c[3].input, CellInput::Default);

        let (c, original) = choices_for(Dialect::Sqlite, &column(TypeClass::Bool, false, Some("0"), &[]), &Value::Int(0)).unwrap();
        assert_eq!(labels(&c), ["1", "0"], "as stored. Not nullable, and SQLite can't SET col = DEFAULT");
        assert_eq!((original, &c[0].input), (Some(1), &CellInput::Text("1".into())));

        let (_, original) = choices_for(Dialect::Sqlite, &column(TypeClass::Bool, true, None, &[]), &Value::Null).unwrap();
        assert_eq!(original, Some(2), "NULL is the third choice");
        for other in [Value::Int(7), Value::Text("yes".into())] {
            assert!(choices_for(Dialect::Sqlite, &column(TypeClass::Bool, true, None, &[]), &other).is_none(), "SQLite takes it: a text input");
        }
        // CHECK (n IN (0, 1))
        let (c, original) = choices_for(Dialect::Sqlite, &column(TypeClass::Integer, false, None, &["0", "1"]), &Value::Int(1)).unwrap();
        assert_eq!((labels(&c), original), (vec!["0", "1"], Some(1)));
    }

    #[test]
    fn enum_choices_and_values_outside_the_list() {
        let col = column(TypeClass::Text, true, Some("'pending'::order_status"), &["pending", "paid"]);
        let (c, original) = choices_for(Dialect::Postgres, &col, &Value::Text("paid".into())).unwrap();
        assert_eq!(labels(&c), ["pending", "paid", "NULL", "DEFAULT ('pending'::order_status)"]);
        assert_eq!(original, Some(1));
        let (_, original) = choices_for(Dialect::Postgres, &col, &Value::Text("legacy".into())).unwrap();
        assert_eq!(original, None, "a value not in the list selects nothing");
        assert!(choices_for(Dialect::Postgres, &column(TypeClass::Text, true, None, &[]), &Value::Text("x".into())).is_none());
    }

    #[test]
    fn booleans_from_postgres() {
        assert_eq!(parse_bool(&Value::Bool(true)), Ok(Some(true)));
        assert_eq!(parse_bool(&Value::Text("t".into())), Ok(Some(true)), "pg text rendering");
        assert_eq!(parse_bool(&Value::Null), Ok(None));
        assert!(parse_bool(&Value::Text("maybe".into())).is_err(), "not boolean: keep the text input");
    }

    #[test]
    fn tab_titles_follow_the_filter() {
        assert_eq!(filter_summary(&[], false, None), None);
        assert_eq!(filter_summary(&[], false, Some("  ")), None);
        assert_eq!(filter_summary(&[], false, Some("id = 4")), Some("id = 4".into()));
        let rows = vec![("status".to_string(), FilterOp::Eq("paid".into())), ("total".to_string(), FilterOp::Gt("5".into()))];
        assert_eq!(filter_summary(&rows, false, None), Some("status = paid and total > 5".into()));
        assert_eq!(filter_summary(&rows, true, None), Some("status = paid or total > 5".into()));
    }
}
