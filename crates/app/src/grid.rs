//! Table delegates for the virtualized grid.
//!
//! * [`GridDelegate`]: a table browse. Pages are fetched as the user scrolls (the
//!   worker continues from the last row it saw), edits are staged in a `TableEditor`
//!   and drawn over the fetched values.
//! * [`ResultDelegate`]: a SQL editor result set, held in memory, sorted locally.

use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenu;
use crate::mac_menu::{MacContextMenu as _, Menu};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

use crate::links::{self, FkLink};
use crate::ui::{self, CellKind};

const PAGE: u64 = 500;

/// Loading indicators wait this long, so a fast load shows no flash of "Loading…" or
/// a skeleton before the rows (most loads finish well within it).
pub const QUIET: std::time::Duration = std::time::Duration::from_millis(400);

/// What a foreign-key arrow click does (set by the owning tab).
type ClearFn = Rc<dyn Fn(&mut Window, &mut App)>;
pub type FollowFn = Rc<dyn Fn(FkLink, &mut Window, &mut App)>;

pub struct GridDelegate {
    session: Session,
    detail: Arc<TableDetail>,
    query: BrowseQuery,
    browse: Browse,
    pub rows: Vec<Vec<Value>>,
    /// Rows a page at a time (the bottom bar's limit): `None` loads them all, more as
    /// you scroll. `offset` is where the loaded rows start.
    limit: Option<u64>,
    offset: u64,
    done: bool,
    loading: bool,
    /// Bumped on every reset, so pages of an older browse are ignored.
    generation: u64,
    /// How many rows the next load should bring at least (see [`Self::refetch`]).
    refetch: u64,
    /// `None` when the table can't be edited; `editable_reason` says why.
    pub editor: Option<TableEditor>,
    pub editable_reason: Option<NotEditable>,
    pub error: Option<DbError>,
    /// Per column: the outgoing foreign key it is part of.
    fk_of: Vec<Option<usize>>,
    /// Real column indices of the columns the grid shows, in table order. The table
    /// widget only sees these; every `col_ix` it passes is a position in this list.
    shown: Vec<usize>,
    /// Columns listed A–Z instead of in table order.
    alphabetical: bool,
    /// The Columns picker's choice, one flag per table column.
    visible: Vec<bool>,
    /// Columns pinned to the left (the Columns popover), per table column.
    pinned: Vec<bool>,
    /// Per table column: NULL in every loaded row. Kept through a reload until
    /// the new first page arrives, so columns don't flash back meanwhile.
    empty: Vec<bool>,
    /// Per table column: its width fitted to the first page's values (set once, so
    /// later pages don't make columns jump).
    fitted: Vec<Option<Pixels>>,
    /// The View menu's toggles.
    pub view: GridView,
    /// How many of `shown` (at its start) are pinned to the left.
    frozen: usize,
    /// Called when the user clicks a foreign-key arrow in a cell.
    pub on_follow: Option<FollowFn>,
    /// Called by Clear Filter, where no row matches it.
    pub on_clear_filter: Option<ClearFn>,
    /// Real index of the column last pressed with the mouse. Set on mouse-down, before
    /// the table selects the row, so the row-selection handler can read it (`take()`).
    /// Keyboard navigation leaves it `None`.
    pub clicked_col: Rc<Cell<Option<usize>>>,
    /// Real index of the column last right-clicked (for the context menu).
    pub(crate) menu_col: Rc<Cell<Option<usize>>>,
    /// Display row and real column the open context menu is for.
    pub menu_target: Option<(usize, usize)>,
    /// The table's selected row, mirrored by the tab (see `render_tr`).
    pub current: Option<usize>,
    /// The current cell's column (real index) in that row: set by a click or ←/→,
    /// kept as ↑/↓ move rows.
    pub cursor_col: Option<usize>,
    /// Rows picked with ⌘-click, ⇧-click or ⌘A, ascending: two or more, or empty.
    /// While set, the table's own (single) selection is cleared.
    pub picks: Picks,
    /// When the current first page was requested (for [`QUIET`]).
    started: db::time::Instant,
    /// The cell being edited in place: display row, real column, and its text box.
    pub inline: Option<(usize, usize, Entity<InputState>)>,
    /// Where the current cell was last drawn, in the window: a boolean's or enum's
    /// pop-up opens there.
    pub cursor_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// What a display row of the grid is: a staged new row (shown at the top, newest
/// first) or a fetched one (index into `rows`).
#[derive(Clone, Copy)]
pub enum Slot {
    New(NewRowId),
    Fetched(usize),
}

impl GridDelegate {
    pub fn new(session: Session, detail: Arc<TableDetail>) -> Self {
        let query = BrowseQuery::new(detail.clone());
        let browse = session.browse(query.clone());
        let (editor, editable_reason) = match session.editor(detail.clone()) {
            Ok(e) => (Some(e), None),
            Err(reason) => (None, Some(reason)),
        };
        Self {
            session,
            query,
            browse,
            rows: Vec::new(),
            limit: None,
            offset: 0,
            done: false,
            loading: false,
            generation: 0,
            refetch: 0,
            editor,
            editable_reason,
            error: None,
            fk_of: links::fk_by_column(&detail),
            shown: (0..detail.columns().len()).collect(),
            alphabetical: false,
            visible: Vec::new(),
            pinned: Vec::new(),
            empty: Vec::new(),
            fitted: Vec::new(),
            view: GridView::default(),
            frozen: 0,
            on_follow: None,
            on_clear_filter: None,
            clicked_col: Rc::new(Cell::new(None)),
            menu_col: Rc::new(Cell::new(None)),
            menu_target: None,
            inline: None,
            cursor_bounds: Rc::default(),
            current: None,
            cursor_col: None,
            picks: Picks::default(),
            started: db::time::Instant::now(),
            detail,
        }
    }

    pub fn detail(&self) -> &Arc<TableDetail> {
        &self.detail
    }

    pub fn query(&self) -> &BrowseQuery {
        &self.query
    }

    /// Fetches every row under the current filters and sort, the shown columns in
    /// order, with full values: for export. Nothing is sent until it is called.
    pub fn exporter(&self) -> impl FnOnce() -> Reply<Rows> + 'static {
        let (session, query) = (self.session.clone(), self.query.clone());
        let columns: Vec<ColumnIdx> = self.shown.iter().filter_map(|&i| self.detail.column_indices().nth(i)).collect();
        move || session.browse(query).export(columns)
    }

    pub fn is_filtered(&self) -> bool {
        !self.query.filters().is_empty() || self.query.raw_where_sql().is_some()
    }

    /// Exact row count under the current filters.
    pub fn count(&self) -> Reply<u64> {
        self.browse.count()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Development aid (LIVINGSTONE_SORT=column[:desc]): sort by a column on open.
    pub fn sort_by(&mut self, column: &str, dir: SortDir, cx: &mut Context<TableState<Self>>) {
        if let Ok(q) = self.query.clone().sort(column, dir) {
            self.set_query(q, cx);
        }
    }

    pub fn set_query(&mut self, query: BrowseQuery, cx: &mut Context<TableState<Self>>) {
        self.query = query;
        self.offset = 0;
        self.reload(cx);
    }

    /// Where the loaded rows start (0 unless paging).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Set before the first load (the tab's limit, for a rebuilt grid).
    pub fn with_limit(mut self, limit: Option<u64>) -> Self {
        self.limit = limit;
        self
    }

    /// Rows a page at a time, or all of them (`None`). Back to the first page.
    pub fn set_limit(&mut self, limit: Option<u64>, cx: &mut Context<TableState<Self>>) {
        self.limit = limit;
        self.show_from(0, cx);
    }

    /// The page starting at `offset` (with a limit). The browse, and with it where
    /// earlier pages ended, is kept, so the next page continues from the last row's
    /// key instead of an OFFSET.
    pub fn show_from(&mut self, offset: u64, cx: &mut Context<TableState<Self>>) {
        self.offset = offset;
        self.rows.clear();
        self.picks.multi.clear();
        self.done = false;
        self.loading = false;
        self.error = None;
        self.generation += 1;
        self.load_next(cx);
        cx.notify();
    }

    /// Fetch the same rows again (after a commit, or Reload): as many as were loaded,
    /// so that the current row is still among them.
    pub fn refetch(&mut self, cx: &mut Context<TableState<Self>>) {
        self.refetch = self.rows.len() as u64;
        self.reload(cx);
    }

    /// Drop the fetched rows and start again from the top (after a filter or sort
    /// change).
    pub fn reload(&mut self, cx: &mut Context<TableState<Self>>) {
        self.browse = self.session.browse(self.query.clone());
        self.rows.clear();
        self.picks.multi.clear();
        self.done = false;
        self.loading = false;
        self.error = None;
        self.generation += 1;
        self.started = db::time::Instant::now();
        self.load_next(cx);
        cx.notify();
    }

    pub fn load_next(&mut self, cx: &mut Context<TableState<Self>>) {
        if self.loading || self.done {
            return;
        }
        self.loading = true;
        let start = self.offset + self.rows.len() as u64;
        // (No more than the database worker gives at once.)
        let size = self.limit.unwrap_or(PAGE.max(std::mem::take(&mut self.refetch).min(10_000)));
        let reply = self.browse.page(start..start + size);
        let generation = self.generation;
        // Redraw once the quiet period is over, so a slow first page gets its indicator.
        if self.rows.is_empty() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(QUIET).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |state, cx| {
                let d = state.delegate_mut();
                if d.generation != generation {
                    return;
                }
                d.loading = false;
                match result {
                    Ok(page) => {
                        if d.rows.is_empty() {
                            crate::trace(&format!("first page: {} rows", page.rows.rows.len()));
                        }
                        // With a limit, one page is all: no more as you scroll.
                        d.done = d.limit.is_some() || (page.rows.rows.len() as u64) < size;
                        let first = d.rows.is_empty();
                        d.rows.extend(page.rows.rows);
                        if d.note_empty(first) {
                            state.refresh(cx);
                        }
                    }
                    Err(e) => {
                        d.done = true;
                        d.error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Which columns to show (one flag per table column). Call `TableState::refresh`
    /// afterwards so the table re-reads its columns.
    pub fn set_visible(&mut self, visible: &[bool], pinned: &[bool]) {
        self.visible = visible.to_vec();
        self.pinned = pinned.to_vec();
        self.order_shown();
    }

    /// Whether a column (real index) is pinned to the left.
    pub fn is_pinned(&self, col: usize) -> bool {
        self.pinned.get(col).copied().unwrap_or(false)
    }

    /// Change the View toggles. Call `TableState::refresh` after.
    pub fn set_view(&mut self, view: GridView) {
        self.view = view;
        self.order_shown();
    }

    /// After a page arrives: which columns are NULL in every loaded row. A
    /// reload's first page replaces what the last browse found. True when the
    /// shown columns changed (the caller refreshes the table).
    fn note_empty(&mut self, first_page: bool) -> bool {
        let n = self.detail.columns().len();
        let empty: Vec<bool> = if self.rows.is_empty() {
            vec![false; n]
        } else {
            (0..n).map(|i| self.rows.iter().all(|r| r.get(i).is_none_or(Value::is_null))).collect()
        };
        // The first page ever: fit the columns to it (a reload keeps the widths).
        let fit = first_page && self.fitted.is_empty() && !self.rows.is_empty();
        if fit {
            self.fitted = self
                .detail
                .columns()
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let widest = self.rows.iter().map(|r| r.get(i).map_or(0, |v| ui::cell_text(v).0.chars().count())).max().unwrap_or(0);
                    Some(ui::fitted_width(c.class, &c.name, widest))
                })
                .collect();
        }
        if empty == self.empty && !first_page {
            return false;
        }
        self.empty = empty;
        let before = self.shown.clone();
        self.order_shown();
        fit || self.shown != before
    }

    /// List the columns A–Z (or back in table order). Call `TableState::refresh` after.
    pub fn set_alphabetical(&mut self, on: bool) {
        self.alphabetical = on;
        self.order_shown();
    }

    /// Work out `shown` and `frozen` from the picker's choice, the empty columns
    /// and the View toggles.
    fn order_shown(&mut self) {
        let columns = self.detail.columns();
        let keys: Vec<bool> = (0..columns.len()).map(|i| self.column_idx(i).is_some_and(|c| self.detail.is_pk_column(c))).collect();
        let layout = column_layout(&ColumnInputs {
            names: &columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            visible: &self.visible,
            pinned: &self.pinned,
            empty: &self.empty,
            keys: &keys,
            alphabetical: self.alphabetical,
            view: self.view,
        });
        self.shown = layout.0;
        self.frozen = layout.1;
    }

    /// Real column indices hidden only because they're empty (for "Columns 5/7"
    /// and the View menu).
    pub fn hidden_empty(&self) -> usize {
        if !self.view.hide_empty {
            return 0;
        }
        (0..self.detail.columns().len()).filter(|&i| self.visible.get(i).copied().unwrap_or(true) && self.empty.get(i).copied().unwrap_or(false)).count()
    }

    /// Real column indices of the columns shown, in display order.
    pub fn shown_columns(&self) -> &[usize] {
        &self.shown
    }

    pub fn column_idx(&self, col_ix: usize) -> Option<ColumnIdx> {
        self.detail.column_indices().nth(col_ix)
    }

    /// Staged new rows in display order (newest first).
    pub fn new_ids(&self) -> Vec<NewRowId> {
        let mut ids: Vec<NewRowId> = self.editor.as_ref().map(|e| e.new_rows().collect()).unwrap_or_default();
        ids.reverse();
        ids
    }

    pub fn slot(&self, row_ix: usize) -> Option<Slot> {
        let new = self.new_ids();
        match new.get(row_ix) {
            Some(id) => Some(Slot::New(*id)),
            None => {
                let f = row_ix - new.len();
                (f < self.rows.len()).then_some(Slot::Fetched(f))
            }
        }
    }

    /// The fetched row's values, or all NULL for a staged new row (its values are
    /// all pending edits).
    pub fn row_values(&self, row_ix: usize) -> Option<Vec<Value>> {
        match self.slot(row_ix)? {
            Slot::Fetched(f) => self.rows.get(f).cloned(),
            Slot::New(_) => Some(vec![Value::Null; self.detail.columns().len()]),
        }
    }

    /// One fetched value (`None` for a new row).
    pub fn fetched(&self, row_ix: usize, col: usize) -> Option<&Value> {
        match self.slot(row_ix)? {
            Slot::Fetched(f) => self.rows.get(f)?.get(col),
            Slot::New(_) => None,
        }
    }

    /// The row as the editor knows it: by primary key, or a staged new row.
    pub fn row_ref(&self, row_ix: usize) -> Option<RowRef> {
        match self.slot(row_ix)? {
            Slot::New(id) => Some(RowRef::New(id)),
            Slot::Fetched(_) => self.row_key(row_ix).map(RowRef::Existing),
        }
    }

    /// A long value, read in full, takes the place of its preview. Whether that row is
    /// still here.
    pub fn fill(&mut self, key: &RowKey, col: ColumnIdx, value: Value) -> bool {
        let detail = self.detail.clone();
        let Some(row) = self.rows.iter_mut().find(|r| detail.key_of(r).as_ref() == Some(key)) else { return false };
        row[col.get()] = value;
        true
    }

    /// To stage a change to a row: the editor, told what the row holds on screen (the
    /// commit checks that it still does), and the row as it knows it. Every edit of an
    /// existing row goes through here.
    pub fn edit_row(&mut self, row_ix: usize) -> Option<(&mut TableEditor, RowRef)> {
        let row_ref = self.row_ref(row_ix)?;
        let fetched = match self.slot(row_ix)? {
            Slot::Fetched(f) => self.rows.get(f),
            Slot::New(_) => None,
        };
        let editor = self.editor.as_mut()?;
        if let Some(row) = fetched {
            editor.see(row);
        }
        Some((editor, row_ref))
    }

    /// Primary key of a fetched row (`None` for new rows and tables without one).
    pub fn row_key(&self, row_ix: usize) -> Option<RowKey> {
        let Some(Slot::Fetched(f)) = self.slot(row_ix) else { return None };
        self.detail.key_of(self.rows.get(f)?)
    }

    /// Real index of the column last right-clicked (cell or header).
    pub fn menu_col(&self) -> Option<usize> {
        self.menu_col.get()
    }

    /// Whether this row is already staged for deletion.
    pub fn is_deleted(&self, row_ix: usize) -> bool {
        match (&self.editor, self.row_key(row_ix)) {
            (Some(ed), Some(key)) => ed.is_deleted(&key),
            _ => false,
        }
    }

    /// Where the foreign-key arrow in this cell leads, if anywhere.
    pub fn link_at(&self, row_ix: usize, col_ix: usize) -> Option<FkLink> {
        let Some(Slot::Fetched(f)) = self.slot(row_ix) else { return None };
        let fk = &self.detail.references[self.fk_of.get(col_ix).copied().flatten()?];
        links::outgoing(self.session.info().dialect, &self.detail, fk, self.rows.get(f)?)
    }

    /// "Open customers #8", for the menu of a cell with a link.
    fn link_title(&self, row_ix: usize, col_ix: usize, link: &FkLink) -> String {
        let key = self.fk_of.get(col_ix).copied().flatten().zip(self.row_values(row_ix)).map(|(fk, row)| {
            let columns = self.detail.references[fk].from_columns.iter();
            columns.filter_map(|name| ui::cell_text(row.get(self.detail.columns().iter().position(|c| c.name == *name)?)?).0.into()).collect::<Vec<SharedString>>().join(", ")
        });
        match key {
            Some(k) if k.chars().count() <= 24 => format!("Open {} #{k}", link.table.name),
            _ => format!("Open Row in {}", link.table.name),
        }
    }

    fn sort_of(&self, col: ColumnIdx) -> ColumnSort {
        match self.query.sort_keys().iter().find(|k| k.column == col) {
            Some(k) if k.dir == SortDir::Asc => ColumnSort::Ascending,
            Some(_) => ColumnSort::Descending,
            None => ColumnSort::Default,
        }
    }
}

fn input_text(input: &CellInput) -> (SharedString, CellKind) {
    match input {
        CellInput::Null => ("NULL".into(), CellKind::Null),
        CellInput::Text(t) => (t.replace(['\n', '\r', '\t'], " ").into(), CellKind::Plain),
        CellInput::Default => ("DEFAULT".into(), CellKind::Null),
    }
}

/// Cell padding: the grid's first and last columns get the pane's 12 px inset, so the
/// first column lines up with the toolbar and tab above; inner columns keep 6 px.
fn paddings(col_ix: usize, count: usize) -> Edges<Pixels> {
    Edges {
        top: px(3.),
        bottom: px(3.),
        left: px(if col_ix == 0 { 12. } else { 6. }),
        right: px(if col_ix + 1 == count { 12. } else { 6. }),
    }
}

/// Header sort cycle on click, as in Finder: ascending, descending, off.
fn next_sort(sort: ColumnSort) -> ColumnSort {
    match sort {
        ColumnSort::Default => ColumnSort::Ascending,
        ColumnSort::Ascending => ColumnSort::Descending,
        ColumnSort::Descending => ColumnSort::Default,
    }
}

/// A column header: name, type when it fits, and the sort state. Clicking it sorts.
/// The sorted column shows ↑/↓; others show a faint ↕ only while hovered. (The
/// table's own sort icon is not used: it can't be hidden on unsorted columns.)
#[allow(clippy::too_many_arguments)]
fn header<D: TableDelegate>(
    col_ix: usize,
    name: &str,
    type_name: &str,
    numeric: bool,
    sort: ColumnSort,
    cx: &mut Context<TableState<D>>,
) -> Stateful<Div> {
    let muted = cx.theme().muted_foreground;
    let group = SharedString::from(format!("th-{col_ix}"));
    let hover_group = group.clone();
    let icon = || match sort {
        ColumnSort::Ascending => Icon::new(IconName::ArrowUp).xsmall().text_color(cx.theme().foreground).into_any_element(),
        ColumnSort::Descending => Icon::new(IconName::ArrowDown).xsmall().text_color(cx.theme().foreground).into_any_element(),
        ColumnSort::Default => div()
            .opacity(0.)
            .group_hover(hover_group.clone(), |s| s.opacity(0.6))
            .child(Icon::new(IconName::ChevronsUpDown).xsmall().text_color(muted))
            .into_any_element(),
    };
    // The type shows on hover, keeping the header (and the column) compact.
    let tip = SharedString::from(format!("{name} · {type_name}"));
    h_flex()
        .id(("th", col_ix))
        .group(group)
        .w_full()
        .gap_1p5()
        .overflow_hidden()
        .cursor_pointer()
        .when(numeric, |h| h.justify_end())
        // If the column is dragged narrower than its header, the name ends in "…"
        // (never cut at the left edge of a right-aligned header).
        // Right-aligned (numeric) headers put the arrow first, so the text's right
        // edge lines up with the numbers below.
        .when(numeric, |h| h.child(div().flex_shrink_0().child(icon())))
        .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(name.to_owned()))
        .when(!numeric, |h| h.child(div().flex_shrink_0().child(icon())))
        // Not over its own right-click menu.
        .when(!crate::mac_menu::is_open(cx), |d| d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
        .on_click(cx.listener(move |state, _, window, cx| {
            state.delegate_mut().perform_sort(col_ix, next_sort(sort), window, cx);
            cx.notify();
        }))
}

/// Over the whole cell, its padding too: notes which column the mouse went down in, for
/// the row's own click, which can't tell.
fn pressed(pads: Edges<Pixels>, col_ix: usize, left: Rc<Cell<Option<usize>>>, right: Rc<Cell<Option<usize>>>) -> Div {
    div()
        .absolute()
        .top(-pads.top)
        .bottom(-pads.bottom)
        .left(-pads.left)
        .right(-pads.right)
        .on_mouse_down(MouseButton::Left, move |_, _, _| left.set(Some(col_ix)))
        .on_mouse_down(MouseButton::Right, move |_, _, _| right.set(Some(col_ix)))
}

fn cell(text: SharedString, kind: CellKind, numeric: bool, wrap: bool, cx: &App) -> Div {
    div()
        .w_full()
        .overflow_hidden()
        // Wrapped: up to WRAP_LINES lines (the rows are made that tall).
        .map(|d| if wrap && !numeric { d.whitespace_normal().line_clamp(WRAP_LINES) } else { d.whitespace_nowrap() })
        .text_ellipsis()
        .when(numeric, |d| d.text_right())
        .when(matches!(kind, CellKind::Null), |d| d.italic().text_color(cx.theme().muted_foreground))
        .when(matches!(kind, CellKind::Truncated), |d| d.text_color(cx.theme().muted_foreground))
        .child(text)
}

/// How a modified click changes the picked rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    /// ⌘-click: add the row, or take it out.
    Toggle,
    /// ⇧-click: every row from the anchor to this one.
    Range,
}

/// The rows picked after a modified click on `row`, ascending. Pure.
pub fn pick_rows(current: &[usize], anchor: Option<usize>, row: usize, pick: Pick) -> Vec<usize> {
    match pick {
        Pick::Toggle => {
            let mut out: Vec<usize> = current.iter().copied().filter(|&r| r != row).collect();
            if !current.contains(&row) {
                out.push(row);
            }
            out.sort_unstable();
            out
        }
        Pick::Range => {
            let a = anchor.unwrap_or(row);
            (a.min(row)..=a.max(row)).collect()
        }
    }
}

impl GridDelegate {
    pub(crate) fn row_menu(&mut self, row_ix: usize) -> Menu {
        let col = self.menu_col.get().unwrap_or(0);
        self.menu_target = Some((row_ix, col));
        let editable = self.editor.is_some();
        let targets = self.targets(row_ix);
        let rows = |verb: &str| match targets.len() {
            1 => format!("{verb} Row"),
            n => format!("{verb} {n} Rows"),
        };
        let all_deleted = targets.iter().all(|&r| self.is_deleted(r));
        // Filter on the clicked value: keep only the rows that have it, or hide them.
        let name = self.detail.columns().get(col).map(|c| c.name.clone()).unwrap_or_default();
        let value = self.row_values(row_ix).and_then(|r| r.get(col).cloned());
        let filterable = value.as_ref().is_some_and(|v| !matches!(v, Value::Truncated(_) | Value::Bytes(_)));
        let link = self.link_at(row_ix, col).filter(|_| targets.len() == 1).zip(self.on_follow.clone()).map(|(link, follow)| (self.link_title(row_ix, col, &link), link, follow));
        let (only, hide) = match &value {
            Some(v) if v.is_null() => (format!("Show Only {name} is NULL"), format!("Hide {name} is NULL")),
            Some(v) => {
                let text = ui::cell_text(v).0.to_string();
                let text = if text.chars().count() > 24 { format!("{}…", text.chars().take(23).collect::<String>()) } else { text };
                (format!("Show Only {name} = {text}"), format!("Hide {name} = {text}"))
            }
            None => ("Show Only This Value".into(), "Hide This Value".into()),
        };
        Menu::new()
            .action_if("Edit Cell", crate::EditCell, targets.len() == 1 && editable)
            .action("View Record", crate::ViewRecord)
            .shortcut_of(crate::ToggleRecord)
            .action("View Record as JSON", crate::ViewRecordJson)
            .shortcut_of(crate::ToggleRecordJson)
            .map_if(link.is_some(), |m| match link {
                Some((title, link, follow)) => m.item(title, move |window, cx| follow(link.clone(), window, cx)).shortcut_of(crate::OpenLink),
                None => m,
            })
            .separator()
            // ⌘C copies the cell, or the picked rows when there are some.
            .action("Copy Value", crate::CopyValue)
            .map_if(targets.len() == 1, |m| m.shortcut_of(gpui_kit::component::input::Copy))
            .action_if("Paste", crate::PasteHere, editable)
            .shortcut_of(gpui_kit::component::input::Paste)
            .separator()
            .action_if(only, crate::FilterToValue, filterable)
            .action_if(hide, crate::FilterOutValue, filterable)
            .separator()
            .action(rows("Copy"), crate::CopyRow)
            .map_if(targets.len() > 1, |m| m.shortcut_of(gpui_kit::component::input::Copy))
            .action_if("New Row", crate::NewRow, editable)
            .action_if(rows("Duplicate"), crate::DuplicateRow, editable)
            .shortcut_of(crate::DuplicateSelectedRows)
            .action_if(rows("Delete"), crate::DeleteRow, editable && !all_deleted)
            .shortcut_of(crate::DeleteSelectedRows)
    }

    pub fn targets(&self, row: usize) -> Vec<usize> {
        self.picks.targets(row)
    }
}

/// A grid whose rows can be picked several at a time (⌘/⇧-click, ⇧↑/⇧↓, ⌘A).
pub trait PickRows: TableDelegate {
    fn picks(&mut self) -> &mut Picks;
}

/// The picked rows (empty unless there are two or more), and the ends of a range.
#[derive(Default)]
pub struct Picks {
    /// Ascending.
    pub multi: Vec<usize>,
    pub anchor: Option<usize>,
    /// The moving end of a range (⇧-click or ⇧↑/⇧↓); the anchor is the fixed end.
    pub lead: Option<usize>,
}

impl Picks {
    /// The rows a row's context menu acts on: all picked rows when it is one of
    /// them, otherwise just that row.
    pub fn targets(&self, row: usize) -> Vec<usize> {
        if self.multi.contains(&row) { self.multi.clone() } else { vec![row] }
    }

    /// The end that moves, while several rows are picked.
    fn lead(&self) -> Option<usize> {
        self.lead.filter(|l| self.multi.contains(l)).or(self.multi.last().copied())
    }
}

/// Apply a ⌘/⇧-click to the grid: two or more rows become the picked set (and the
/// table's own selection is cleared); one is an ordinary selection; none, nothing.
pub fn pick<D: PickRows>(table: &mut TableState<D>, row: usize, how: Pick, cx: &mut Context<TableState<D>>) {
    let selected = table.selected_row();
    let p = table.delegate_mut().picks();
    let current: Vec<usize> = if p.multi.is_empty() { selected.into_iter().collect() } else { p.multi.clone() };
    let anchor = p.anchor.or(selected);
    let rows = pick_rows(&current, anchor, row, how);
    p.anchor = if how == Pick::Toggle { Some(row) } else { anchor };
    p.lead = Some(row);
    match rows.as_slice() {
        [] => {
            p.multi.clear();
            table.clear_selection(cx);
        }
        [one] => {
            p.multi.clear();
            table.set_selected_row(*one, cx);
        }
        _ => {
            p.multi = rows;
            if selected.is_some() {
                table.clear_selection(cx);
            }
            cx.notify();
        }
    }
}

/// ⇧↑ / ⇧↓: grow or shrink the picked rows by one at the moving end, as in
/// Finder; the row where it started stays put. Scrolls to keep that end in sight.
pub fn extend<D: PickRows>(table: &mut TableState<D>, delta: isize, cx: &mut Context<TableState<D>>) {
    let n = table.delegate().rows_count(cx);
    let selected = table.selected_row();
    let p = table.delegate_mut().picks();
    let lead = match p.lead() {
        Some(lead) => lead,
        // Starting from a single selected row: it is the fixed end.
        None => {
            let Some(row) = selected else { return };
            p.anchor = Some(row);
            row
        }
    };
    let next = lead.saturating_add_signed(delta).min(n.saturating_sub(1));
    pick(table, next, Pick::Range, cx);
    table.scroll_to_row(next, cx);
}

/// ↑ / ↓ while several rows are picked: just the row above or below the moving end
/// (the table alone would start over at the first row). False when none are.
pub fn step_from_picks<D: PickRows>(table: &mut TableState<D>, delta: isize, cx: &mut Context<TableState<D>>) -> bool {
    let last = table.delegate().rows_count(cx).saturating_sub(1);
    let p = table.delegate_mut().picks();
    let Some(lead) = p.lead() else { return false };
    p.multi.clear();
    let next = lead.saturating_add_signed(delta).min(last);
    table.set_selected_row(next, cx);
    table.scroll_to_row(next, cx);
    true
}

/// ⌘A: every loaded row.
pub fn pick_all<D: PickRows>(table: &mut TableState<D>, cx: &mut Context<TableState<D>>) {
    let n = table.delegate().rows_count(cx);
    match n {
        0 => {}
        1 => table.set_selected_row(0, cx),
        _ => {
            table.delegate_mut().picks().multi = (0..n).collect();
            table.clear_selection(cx);
        }
    }
}

/// What picking needs of a grid's row: ⌘/⇧-click, and a right-click outside the
/// picked rows selecting just that row (as in Finder).
fn pickable<D: PickRows>(row: Stateful<Div>, row_ix: usize, cx: &mut Context<TableState<D>>) -> Stateful<Div> {
    // Runs before the table's own click handler, which ignores modified clicks
    // (`select_on_modifier_click(false)`).
    row.on_click(cx.listener(move |table, e: &ClickEvent, _, cx| {
        let m = e.modifiers();
        if m.platform {
            pick(table, row_ix, Pick::Toggle, cx);
        } else if m.shift {
            pick(table, row_ix, Pick::Range, cx);
        }
    }))
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |table, _: &MouseDownEvent, _, cx| {
            if !table.delegate_mut().picks().multi.contains(&row_ix) && table.selected_row() != Some(row_ix) {
                table.delegate_mut().picks().multi.clear();
                table.set_selected_row(row_ix, cx);
            }
        }),
    )
}

impl PickRows for GridDelegate {
    fn picks(&mut self) -> &mut Picks {
        &mut self.picks
    }
}

impl PickRows for ResultDelegate {
    fn picks(&mut self) -> &mut Picks {
        &mut self.picks
    }
}

impl TableDelegate for GridDelegate {
    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let picked = self.picks.multi.binary_search(&row_ix).is_ok();
        let picked_bg = ui::picked_color(cx);
        // New rows green, rows marked for deletion red; deeper when current or
        // picked, so the selection's blue never hides them. The table paints its
        // selection over this element's background, so the tint is a child laid
        // under the cells instead.
        let strong = picked || self.current == Some(row_ix);
        let tint = if self.is_deleted(row_ix) {
            Some(ui::deleted_row_colors())
        } else if matches!(self.slot(row_ix), Some(Slot::New(_))) {
            Some(ui::new_row_colors())
        } else {
            None
        };
        let row_bg: Option<Hsla> = tint.map(|(quiet, deep)| if strong { deep } else { quiet });
        pickable(div().id(("row", row_ix)), row_ix, cx)
            .relative()
            // Over the table's own (faint) current-row blue.
            .when(picked, |d| d.child(div().absolute().inset_0().bg(picked_bg)))
            .when_some(row_bg, |d, bg| d.child(div().absolute().inset_0().bg(bg)))
            // The right-clicked cell becomes the current one, so View Record lands on
            // its field.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|table, _: &MouseDownEvent, _, cx| {
                    if let Some(col) = table.delegate().menu_col.get() {
                        table.delegate_mut().cursor_col = Some(col);
                        cx.notify();
                    }
                }),
            )
            .mac_menu(table_menu(cx.entity().downgrade(), move |d: &mut Self| d.row_menu(row_ix)))
    }

    fn columns_count(&self, _: &App) -> usize {
        self.shown.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        // With every column hidden, show the empty state (which says why) rather
        // than blank stripes.
        if self.shown.is_empty() { 0 } else { self.new_ids().len() + self.rows.len() }
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        let pads = paddings(col_ix, self.shown.len());
        let c = &self.detail.columns()[self.shown[col_ix]];
        let col = Column::new(SharedString::from(c.name.clone()), SharedString::from(c.name.clone()))
            .width(self.fitted.get(self.shown[col_ix]).copied().flatten().unwrap_or_else(|| ui::column_width(c.class, &c.name)) * ui::text_scale(cx))
            .paddings(pads);
        let col = if col_ix < self.frozen { col.fixed_left() } else { col };
        if ui::is_numeric(c.class) { col.text_right() } else { col }
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        let col_ix = self.shown[col_ix];
        let name = self.detail.columns()[col_ix].name.clone();
        let q = self.query.clone();
        let q = match sort {
            ColumnSort::Default => Ok(q.clear_sort()),
            ColumnSort::Ascending => q.sort(&name, SortDir::Asc),
            ColumnSort::Descending => q.sort(&name, SortDir::Desc),
        };
        if let Ok(q) = q {
            self.set_query(q, cx);
        }
    }

    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let real = self.shown[col_ix];
        let sort = self.column_idx(real).map_or(ColumnSort::Default, |i| self.sort_of(i));
        let c = &self.detail.columns()[real];
        let (name, type_name, class) = (c.name.clone(), c.type_name.clone(), c.class);
        let menu_col = self.menu_col.clone();
        let all_shown = self.shown.len() == self.detail.columns().len();
        let pinned = self.is_pinned(real);
        header(col_ix, &name, &type_name, ui::is_numeric(class), sort, cx)
            .on_mouse_down(MouseButton::Right, move |_, _, _| menu_col.set(Some(real)))
            .mac_menu(table_menu(cx.entity().downgrade(), move |_: &mut Self| {
                Menu::new()
                    .action(if pinned { "Unpin Column" } else { "Pin Column" }, crate::PinColumn)
                    .action("Hide Column", crate::HideColumn)
                    .shortcut_of(crate::HideCurrentColumn)
                    .action_if("Show All Columns", crate::ShowAllColumns, !all_shown)
            }))
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let pads = paddings(col_ix, self.shown.len());
        let col_ix = self.shown[col_ix];
        let numeric = ui::is_numeric(self.detail.columns()[col_ix].class);
        let slot = self.slot(row_ix);
        let is_new = matches!(slot, Some(Slot::New(_)));
        let row_ref = self.row_ref(row_ix);
        let col = self.column_idx(col_ix);
        let staged = match (&self.editor, &row_ref, col) {
            (Some(ed), Some(r), Some(c)) => ed.pending(r, c).cloned(),
            _ => None,
        };
        let is_bool = self.detail.columns()[col_ix].class == TypeClass::Bool;
        let value = match slot {
            Some(Slot::Fetched(f)) => self.rows[f][col_ix].clone(),
            _ => Value::Null,
        };
        let (text, kind) = match &staged {
            // A boolean staged as `false` reads as the fetched ones do: FALSE.
            Some(CellInput::Text(t)) if is_bool && t.parse::<bool>().is_ok() => (t.to_uppercase().into(), CellKind::Plain),
            Some(input) => input_text(input),
            // A new row's untouched column takes the column default on insert.
            // "DEFAULT" doesn't fit a narrow column (an id): "auto".
            None if is_new && self.fitted.get(col_ix).copied().flatten().is_some_and(|w| w < px(82.)) => ("auto".into(), CellKind::Null),
            None if is_new => ("DEFAULT".into(), CellKind::Null),
            None => match ui::bool_text(&value).filter(|_| is_bool) {
                Some(b) => (b.into(), CellKind::Plain),
                None => ui::cell_text(&value),
            },
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (yellow, pending_fg) = ui::pending_colors();
        let link_color = ui::accent(cx);
        // The current cell (click or ←/→): a thin blue ring at the cell's edges, as in
        // a spreadsheet.
        let is_cursor = self.current == Some(row_ix) && self.cursor_col == Some(col_ix);
        let deleted = self.is_deleted(row_ix);
        let content = cell(text, kind, numeric, self.view.wrap, cx)
            .when(staged.is_some() && !is_new, |d| d.text_color(pending_fg))
            .when(deleted, |d| d.line_through().text_color(muted));
        let editing = self.inline.as_ref().filter(|(r, c, _)| *r == row_ix && *c == col_ix).map(|(_, _, s)| s.clone());
        let is_editing = editing.is_some();
        let link = if staged.is_none() && editing.is_none() { self.link_at(row_ix, col_ix) } else { None };
        let clicked = self.clicked_col.clone();
        let menu_col = self.menu_col.clone();
        let el = match (link, self.on_follow.clone()) {
            // A faint ↗ that turns blue while the cell is hovered; clicking it follows.
            (Some(link), Some(follow)) => h_flex()
                .group("fk-cell")
                .w_full()
                .gap_1()
                .child(div().flex_1().min_w_0().child(content))
                .child(
                    div()
                        .id(ElementId::NamedInteger(format!("fk-{col_ix}").into(), row_ix as u64))
                        .flex_none()
                        .p(px(2.))
                        // The current cell's stands out: ⌘O opens that one.
                        .map(|d| if is_cursor { d.text_color(link_color) } else { d.text_color(muted).opacity(0.45) })
                        .cursor_pointer()
                        .group_hover("fk-cell", |s| s.text_color(link_color).opacity(1.))
                        .child(gpui_kit::component::Icon::empty().path(crate::assets::LINK_ICON).size_3())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            follow(link.clone(), window, cx);
                        }),
                ),
            _ => match editing {
                // Edited in place: a bare text box, less its own padding, so the value stays put.
                Some(state) => h_flex().mx(px(-8.)).child(Input::new(&state).appearance(false).small().w_full().when(numeric, |i| i.text_right())),
                None => h_flex().w_full().child(content),
            },
        };
        // The current cell's mark, drawn under the text (first child), over the
        // whole cell, edge to edge.
        // Inset 1 px from the cell's edges, so neighbours stay apart.
        let full = || div().absolute().top(-(pads.top - px(1.))).bottom(-(pads.bottom - px(1.))).left(-(pads.left - px(1.))).right(-(pads.right - px(1.))).rounded(px(2.));
        // An unsaved edit: the whole cell in yellow. (A new row is green as a whole.)
        let pending = (staged.is_some() && !is_new).then(|| full().bg(yellow));
        // The current cell: a ring. Being typed in: white, with a thicker ring.
        let mark = if is_editing {
            Some(full().bg(cx.theme().background).border_2().border_color(ui::accent(cx)))
        } else {
            is_cursor.then(|| full().border_1().border_color(cx.theme().table_active_border))
        };
        let bounds = is_cursor.then(|| {
            let at = self.cursor_bounds.clone();
            canvas(move |b, _, _| at.set(Some(b)), |_, _, _, _| {}).absolute().size_full()
        });
        div()
            .relative()
            .w_full()
            .children(pending)
            .children(mark)
            .children(bounds)
            .child(el)
            .child(pressed(pads, col_ix, clicked, menu_col))
    }

    /// Our own menus (`mac_menu`) replace the table's: an empty one never opens.
    fn context_menu(&mut self, _: usize, menu: PopupMenu, _: &mut Window, _: &mut Context<TableState<Self>>) -> PopupMenu {
        menu
    }

    /// Double-click on a column's edge: just wide enough for its loaded values
    /// (as shown: TRUE/FALSE, NULL, previews), plus the foreign-key arrow if it has one.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let real = *self.shown.get(col_ix)?;
        let is_bool = self.detail.columns()[real].class == TypeClass::Bool;
        let texts = self.rows.iter().filter_map(|r| r.get(real)).map(|v| match ui::bool_text(v).filter(|_| is_bool) {
            Some(b) => SharedString::from(b),
            None => ui::cell_text(v).0,
        });
        let widest = ui::widest_cell_text(texts, window, cx)?;
        // The ↗ beside a foreign key: a 12 pt icon, 2 pt padding each side, 4 pt gap.
        let arrow = if self.fk_of.get(real).copied().flatten().is_some() { px(20.) } else { px(0.) };
        Some(widest + arrow)
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let col_ix = *self.shown.get(col_ix)?;
        self.row_values(row_ix).map(|r| ui::cell_text(&r[col_ix]).0)
    }

    fn loading(&self, _: &App) -> bool {
        self.loading && self.rows.is_empty() && self.started.elapsed() >= QUIET
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        // Still within the quiet period of the first page: nothing yet, not "No rows".
        if self.loading && self.rows.is_empty() {
            return div().size_full();
        }
        if let Some(e) = &self.error {
            return div().size_full().p_3().child(ui::error_box(e.message.clone(), None, None, cx));
        }
        let (msg, clear) = if self.shown.is_empty() {
            ("All columns are hidden. Pick some under Columns.", None)
        } else if self.is_filtered() {
            ("No rows match the filter", self.on_clear_filter.clone())
        } else {
            ("No rows", None)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(msg)
            .children(clear.map(|clear| gpui_kit::component::button::Button::new("clear-filter").small().outline().label("Clear Filter").on_click(move |_, window, cx| clear(window, cx))))
    }

    fn has_more(&self, _: &App) -> bool {
        !self.done
    }

    fn load_more_threshold(&self) -> usize {
        150
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.load_next(cx);
    }
}

/// One result set from the SQL editor.
pub struct ResultDelegate {
    pub rows: Rows,
    /// Real column last right-clicked, and the row/column the open menu is for.
    pub(crate) menu_col: Rc<Cell<Option<usize>>>,
    pub menu_target: Option<(usize, usize)>,
    /// The current cell, as in a table's grid: the selected row and this column.
    /// `current` is the row, told to us as the table can't be asked while it draws.
    pub current: Option<usize>,
    pub cursor_col: usize,
    /// Column of the last left click, until the row's selection event takes it.
    pub(crate) clicked_col: Rc<Cell<Option<usize>>>,
    pub picks: Picks,
    /// What ⌘F looks for, in lower case. Cells that have it are tinted.
    pub find: String,
    /// The table's own: the ring is faint while the keyboard is elsewhere.
    pub focus: Option<FocusHandle>,
    sort: Option<(usize, ColumnSort)>,
    /// Per column: right-align? (Expression columns have no declared type in SQLite,
    /// so this also looks at the values.)
    numeric: Vec<bool>,
    /// Per column: fitted to the first rows' values, as a table's first page does.
    widths: Vec<Pixels>,
}

impl ResultDelegate {
    pub fn new(rows: Rows) -> Self {
        let numeric = (0..rows.columns.len())
            .map(|i| {
                ui::is_numeric(rows.columns[i].class)
                    || (rows.columns[i].class == TypeClass::Other
                        && rows.rows.iter().map(|r| &r[i]).find(|v| !v.is_null()).is_some_and(|v| matches!(v, Value::Int(_) | Value::Float(_) | Value::Real(_))))
            })
            .collect();
        let widths = rows
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let widest = rows.rows.iter().take(500).map(|r| ui::cell_text(&r[i]).0.chars().count()).max().unwrap_or(0);
                ui::fitted_width(c.class, &c.name, widest)
            })
            .collect();
        Self {
            rows,
            widths,
            sort: None,
            numeric,
            menu_col: Rc::new(Cell::new(None)),
            menu_target: None,
            current: None,
            cursor_col: 0,
            clicked_col: Rc::default(),
            picks: Picks::default(),
            find: String::new(),
            focus: None,
        }
    }
}

fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Int(x), Value::Float(y) | Value::Real(y)) => (*x as f64).total_cmp(y),
        (Value::Float(x) | Value::Real(x), Value::Int(y)) => x.total_cmp(&(*y as f64)),
        (Value::Float(x) | Value::Real(x), Value::Float(y) | Value::Real(y)) => x.total_cmp(y),
        _ => {
            let (x, y) = (a.to_text().unwrap_or_default(), b.to_text().unwrap_or_default());
            match (x.parse::<f64>(), y.parse::<f64>()) {
                (Ok(x), Ok(y)) => x.total_cmp(&y),
                _ => x.cmp(&y),
            }
        }
    }
}

impl TableDelegate for ResultDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.rows.columns.len()
    }

    /// Double-click on a column's edge: just wide enough for its values.
    fn fit_column(&mut self, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> Option<Pixels> {
        let texts = self.rows.rows.iter().filter_map(|r| r.get(col_ix)).map(|v| ui::cell_text(v).0);
        ui::widest_cell_text(texts, window, cx)
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.rows.len()
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        let c = &self.rows.columns[col_ix];
        let col = Column::new(SharedString::from(format!("{col_ix}")), SharedString::from(c.name.clone()))
            .width(self.widths[col_ix] * ui::text_scale(cx))
            .paddings(paddings(col_ix, self.rows.columns.len()));
        if self.numeric[col_ix] { col.text_right() } else { col }
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        match sort {
            ColumnSort::Default => {}
            ColumnSort::Ascending => self.rows.rows.sort_by(|a, b| compare(&a[col_ix], &b[col_ix])),
            ColumnSort::Descending => self.rows.rows.sort_by(|a, b| compare(&b[col_ix], &a[col_ix])),
        }
        self.sort = Some((col_ix, sort));
        // Picked by position, and the rows have moved.
        self.picks = Picks::default();
        cx.notify();
    }

    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let sort = match self.sort {
            Some((ix, s)) if ix == col_ix => s,
            _ => ColumnSort::Default,
        };
        let c = &self.rows.columns[col_ix];
        let (name, type_name) = (c.name.clone(), c.type_name.clone());
        let numeric = self.numeric[col_ix];
        header(col_ix, &name, &type_name, numeric, sort, cx)
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let v = &self.rows.rows[row_ix][col_ix];
        let (text, kind) = match ui::bool_text(v).filter(|_| self.rows.columns[col_ix].class == TypeClass::Bool) {
            Some(b) => (b.into(), CellKind::Plain),
            None => ui::cell_text(v),
        };
        let menu_col = self.menu_col.clone();
        let clicked = self.clicked_col.clone();
        // The current cell's ring, as in a table's grid (1 px inside the cell's edges).
        let ring = (self.current == Some(row_ix) && self.cursor_col == col_ix).then(|| {
            let pads = paddings(col_ix, self.rows.columns.len());
            let here = self.focus.as_ref().is_some_and(|f| f.is_focused(window));
            let color = cx.theme().table_active_border;
            div()
                .absolute()
                .top(-(pads.top - px(1.)))
                .bottom(-(pads.bottom - px(1.)))
                .left(-(pads.left - px(1.)))
                .right(-(pads.right - px(1.)))
                .rounded(px(2.))
                .border_1()
                .border_color(if here { color } else { color.opacity(0.3) })
        });
        let found = self.finds(row_ix, col_ix).then(|| {
            let pads = paddings(col_ix, self.rows.columns.len());
            div().absolute().top(-pads.top).bottom(-pads.bottom).left(-pads.left).right(-pads.right).bg(ui::pending_colors().0)
        });
        div()
            .relative()
            .w_full()
            .children(found)
            .children(ring)
            .child(cell(text, kind, self.numeric[col_ix], false, cx))
            .child(pressed(paddings(col_ix, self.rows.columns.len()), col_ix, clicked, menu_col))
    }

    fn render_tr(&mut self, row_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let picked = self.picks.multi.binary_search(&row_ix).is_ok();
        pickable(div().id(("row", row_ix)), row_ix, cx)
            .relative()
            .when(picked, |d| d.child(div().absolute().inset_0().bg(ui::picked_color(cx))))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|table, _: &MouseDownEvent, _, cx| {
                    let d = table.delegate_mut();
                    if let Some(col) = d.menu_col.get() {
                        d.cursor_col = col;
                        cx.notify();
                    }
                }),
            )
            .mac_menu(table_menu(cx.entity().downgrade(), move |d: &mut Self| d.row_menu(row_ix)))
    }

    fn context_menu(&mut self, _: usize, menu: PopupMenu, _: &mut Window, _: &mut Context<TableState<Self>>) -> PopupMenu {
        menu
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        self.rows.rows.get(row_ix).map(|r| ui::cell_text(&r[col_ix]).0)
    }
}

/// A right-click menu built from a table's delegate. The table takes the
/// keyboard (as a Finder list does) and receives the menu's actions.
impl ResultDelegate {
    /// Right-click on a result row: as a table's rows offer, less what a query
    /// result can't do (edit, filter, hide columns).
    pub(crate) fn row_menu(&mut self, row_ix: usize) -> Menu {
        self.menu_target = Some((row_ix, self.menu_col.get().unwrap_or(0)));
        let n = self.picks.targets(row_ix).len();
        Menu::new()
            .action("View Record", crate::ViewRecord)
            .shortcut_of(crate::ToggleRecord)
            .action("View Record as JSON", crate::ViewRecordJson)
            .shortcut_of(crate::ToggleRecordJson)
            .separator()
            .action("Copy Value", crate::CopyValue)
            .map_if(n == 1, |m| m.shortcut_of(gpui_kit::component::input::Copy))
            .action(if n == 1 { "Copy Row".into() } else { format!("Copy {n} Rows") }, crate::CopyRow)
            .map_if(n > 1, |m| m.shortcut_of(gpui_kit::component::input::Copy))
    }

    /// Whether a cell has what ⌘F looks for, as shown.
    fn finds(&self, row: usize, col: usize) -> bool {
        !self.find.is_empty() && self.rows.rows.get(row).and_then(|r| r.get(col)).is_some_and(|v| self.shown_text(v, col).to_lowercase().contains(&self.find))
    }

    fn shown_text(&self, v: &Value, col: usize) -> SharedString {
        match ui::bool_text(v).filter(|_| self.rows.columns[col].class == TypeClass::Bool) {
            Some(b) => b.into(),
            None => ui::cell_text(v).0,
        }
    }

    /// Every cell ⌘F finds, in reading order.
    pub fn found(&self) -> Vec<(usize, usize)> {
        let cols = self.rows.columns.len();
        (0..self.rows.rows.len()).flat_map(|r| (0..cols).map(move |c| (r, c))).filter(|&(r, c)| self.finds(r, c)).collect()
    }

    /// What Export saves: the picked rows, or all of them when none are picked.
    pub fn export_rows(&self) -> Rows {
        if self.picks.multi.is_empty() {
            return self.rows.clone();
        }
        let rows = self.picks.multi.iter().filter_map(|&r| self.rows.rows.get(r).cloned()).collect();
        Rows { columns: self.rows.columns.clone(), rows }
    }

    /// These rows for the clipboard: a line of column names, then one per row.
    pub fn tsv(&self, rows: &[usize]) -> String {
        let names: Vec<String> = self.rows.columns.iter().map(|c| c.name.clone()).collect();
        let cells: Vec<Vec<CellInput>> = rows
            .iter()
            .filter_map(|&r| self.rows.rows.get(r))
            .map(|values| values.iter().map(|v| v.to_text().map_or(CellInput::Null, CellInput::Text)).collect())
            .collect();
        crate::table_tab::rows_tsv(&names, &cells)
    }
}

fn table_menu<D: TableDelegate>(
    table: WeakEntity<TableState<D>>,
    build: impl Fn(&mut D) -> Menu + 'static,
) -> impl Fn(&mut Window, &mut App) -> Menu + 'static {
    move |window, cx| {
        let Some(table) = table.upgrade() else { return Menu::new() };
        let handle = table.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        table.update(cx, |t, _| build(t.delegate_mut())).target(handle)
    }
}

#[cfg(test)]
mod pick_tests {
    use super::{Pick, Picks, ResultDelegate, pick_rows};
    use db::{ColumnMeta, Rows, TypeClass, Value};

    #[test]
    fn picked_result_rows_copy_with_column_names() {
        let col = |name: &str, class| ColumnMeta { name: name.into(), type_name: String::new(), class };
        let rows = (1..=4).map(|i| vec![Value::Int(i), if i == 3 { Value::Null } else { Value::Text(format!("n{i}")) }]).collect();
        let mut d = ResultDelegate::new(Rows { columns: vec![col("id", TypeClass::Integer), col("name", TypeClass::Text)].into(), rows });
        d.picks = Picks { multi: vec![0, 2], anchor: Some(0), lead: Some(2) };
        assert_eq!(d.tsv(&d.picks.targets(2)), "id\tname\n1\tn1\n3\t", "all picked rows");
        assert_eq!(d.tsv(&d.picks.targets(1)), "id\tname\n2\tn2", "a row outside them: itself");
        assert_eq!(d.export_rows().rows, vec![d.rows.rows[0].clone(), d.rows.rows[2].clone()], "Export: the picked rows");
        d.picks = Picks::default();
        assert_eq!(d.export_rows().rows.len(), 4, "none picked: all");
        assert_eq!(d.found(), [], "nothing looked for");
        d.find = "n".into();
        assert_eq!(d.found(), [(0, 1), (1, 1), (2, 1), (3, 1)], "NULL too, as shown");
        d.find = "2".into();
        assert_eq!(d.found(), [(1, 0), (1, 1)]);
    }

    #[test]
    fn cmd_click_adds_and_removes() {
        assert_eq!(pick_rows(&[3], Some(3), 7, Pick::Toggle), [3, 7]);
        assert_eq!(pick_rows(&[3, 7, 9], Some(9), 7, Pick::Toggle), [3, 9]);
        assert_eq!(pick_rows(&[], None, 2, Pick::Toggle), [2]);
    }

    #[test]
    fn shift_click_spans_from_the_anchor_either_way() {
        assert_eq!(pick_rows(&[4], Some(4), 7, Pick::Range), [4, 5, 6, 7]);
        assert_eq!(pick_rows(&[4, 9], Some(4), 1, Pick::Range), [1, 2, 3, 4]);
        assert_eq!(pick_rows(&[], None, 5, Pick::Range), [5]);
    }
}

/// The View menu's toggles for a table grid.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct GridView {
    /// Pin the primary-key columns (or the first column) to the left.
    pub freeze_key: bool,
    /// Hide columns that are NULL in every loaded row.
    pub hide_empty: bool,
    /// Let text wrap onto up to [`WRAP_LINES`] lines.
    pub wrap: bool,
}

/// Lines a wrapped cell shows, and the row height that fits them.
pub const WRAP_LINES: usize = 3;
pub const WRAP_ROW_HEIGHT: f32 = 74.;

pub struct ColumnInputs<'a> {
    pub names: &'a [&'a str],
    /// The picker's choice (missing = shown).
    pub visible: &'a [bool],
    /// Pinned to the left (missing = not).
    pub pinned: &'a [bool],
    /// NULL in every loaded row (missing = not empty).
    pub empty: &'a [bool],
    /// Part of the primary key.
    pub keys: &'a [bool],
    pub alphabetical: bool,
    pub view: GridView,
}

/// The grid's columns, as real indices in display order, and how many at the
/// start are frozen. Frozen columns come first (the table requires it): with
/// Freeze ID, the key columns (or the first shown column when there is no key and
/// nothing is pinned), then the pinned columns, each group in display order. A
/// pinned column is shown even when empty. Pure.
pub fn column_layout(c: &ColumnInputs) -> (Vec<usize>, usize) {
    let flag = |v: &[bool], i: usize, default: bool| v.get(i).copied().unwrap_or(default);
    let pinned = |i: usize| flag(c.pinned, i, false);
    let mut shown: Vec<usize> = (0..c.names.len())
        .filter(|&i| flag(c.visible, i, true) || pinned(i))
        .filter(|&i| pinned(i) || !(c.view.hide_empty && flag(c.empty, i, false)))
        .collect();
    crate::ui::order_columns(&mut shown, c.names, c.alphabetical);
    let key = |i: usize| c.view.freeze_key && flag(c.keys, i, false);
    let mut front: Vec<usize> = shown.iter().copied().filter(|&i| key(i)).collect();
    front.extend(shown.iter().copied().filter(|&i| !key(i) && pinned(i)));
    if front.is_empty() {
        let frozen = usize::from(c.view.freeze_key && !shown.is_empty());
        return (shown, frozen);
    }
    let frozen = front.len();
    let rest: Vec<usize> = shown.into_iter().filter(|i| !front.contains(i)).collect();
    front.extend(rest);
    (front, frozen)
}

#[cfg(test)]
mod column_layout_tests {
    use super::{ColumnInputs, GridView, column_layout};

    fn layout(view: GridView, keys: &[bool], empty: &[bool], abc: bool) -> (Vec<usize>, usize) {
        column_layout(&ColumnInputs { names: &["note", "id", "b_name", "a_email"], visible: &[true, true, true, false], pinned: &[], empty, keys, alphabetical: abc, view })
    }

    #[test]
    fn pinned_columns_come_first_after_the_key() {
        let names = ["note", "id", "b_name", "a_email"];
        let inputs = |pinned: &'static [bool], freeze: bool| {
            (
                pinned,
                GridView {
                    freeze_key: freeze,
                    ..Default::default()
                },
            )
        };
        let run = |(pinned, view): (&[bool], GridView)| {
            column_layout(&ColumnInputs {
                names: &names,
                visible: &[true, true, true, false],
                pinned,
                empty: &[],
                keys: &[false, true, false, false],
                alphabetical: false,
                view,
            })
        };
        // Pinned alone: those columns, frozen, in table order.
        assert_eq!(
            run(inputs(&[false, false, true, false], false)),
            (vec![2, 0, 1], 1)
        );
        // With Freeze ID: the key first, then the pinned ones.
        assert_eq!(
            run(inputs(&[true, false, true, false], true)),
            (vec![1, 0, 2], 3)
        );
        // A pinned column the picker hid is shown anyway.
        assert_eq!(
            run(inputs(&[false, false, false, true], false)),
            (vec![3, 0, 1, 2], 1)
        );
    }

    #[test]
    fn hidden_and_empty_columns_drop_out() {
        let empty = [true, false, false, false];
        assert_eq!(layout(GridView::default(), &[], &empty, false), (vec![0, 1, 2], 0));
        let hide = GridView { hide_empty: true, ..Default::default() };
        assert_eq!(layout(hide, &[], &empty, false), (vec![1, 2], 0));
    }

    #[test]
    fn frozen_key_comes_first_even_a_to_z() {
        let freeze = GridView { freeze_key: true, ..Default::default() };
        let keys = [false, true, false, false];
        assert_eq!(layout(freeze, &keys, &[], false), (vec![1, 0, 2], 1));
        assert_eq!(layout(freeze, &keys, &[], true), (vec![1, 2, 0], 1));
        // No key: the first shown column is frozen where it is.
        assert_eq!(layout(freeze, &[], &[], true), (vec![2, 1, 0], 1));
    }
}
