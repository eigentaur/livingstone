//! A table's filter: rows of column / operator / value joined by AND or OR, or a WHERE
//! clause written as SQL (highlighted, with completion of the table's columns).
//!
//! The bar only edits; it emits [`ApplyFilter`] when the filter should run (Enter, a
//! dropdown pick, removing a row, the Filter button) and the table tab rebuilds its
//! browse query from it.

use std::sync::Arc;

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, GutterStyle, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;

use crate::column_list::{ColumnList, Picked};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The SQL box grows to this many lines.
const SQL_LINES: usize = 8;

/// Run this filter.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyFilter {
    /// (column name, condition), from the rows; empty in SQL mode.
    pub filters: Vec<(String, FilterOp)>,
    /// Rows join with OR instead of AND.
    pub any: bool,
    /// The SQL-mode WHERE clause.
    pub raw: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    NotEq,
    Lt,
    Lte,
    Gt,
    Gte,
    Contains,
    StartsWith,
    In,
    IsNull,
    IsNotNull,
}

impl Op {
    fn label(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::NotEq => "≠",
            Op::Lt => "<",
            Op::Lte => "≤",
            Op::Gt => ">",
            Op::Gte => "≥",
            Op::Contains => "contains",
            Op::StartsWith => "starts with",
            Op::In => "is one of",
            Op::IsNull => "is NULL",
            Op::IsNotNull => "is not NULL",
        }
    }

    /// The operators that make sense for a column of this class.
    fn for_class(class: TypeClass) -> &'static [Op] {
        use Op::*;
        match class {
            TypeClass::Bool => &[Eq, NotEq, IsNull, IsNotNull],
            TypeClass::Bytes => &[IsNull, IsNotNull],
            TypeClass::Text | TypeClass::Json | TypeClass::Uuid | TypeClass::Other => {
                &[Contains, Eq, NotEq, StartsWith, In, Lt, Lte, Gt, Gte, IsNull, IsNotNull]
            }
            _ => &[Eq, NotEq, Lt, Lte, Gt, Gte, In, Contains, IsNull, IsNotNull],
        }
    }

    fn needs_value(self) -> bool {
        !matches!(self, Op::IsNull | Op::IsNotNull)
    }

    /// The condition, or `None` while a needed value is still empty.
    pub fn condition(self, value: &str) -> Option<FilterOp> {
        let v = value.to_owned();
        if self.needs_value() && value.trim().is_empty() {
            return None;
        }
        Some(match self {
            Op::Eq => FilterOp::Eq(v),
            Op::NotEq => FilterOp::NotEq(v),
            Op::Lt => FilterOp::Lt(v),
            Op::Lte => FilterOp::Lte(v),
            Op::Gt => FilterOp::Gt(v),
            Op::Gte => FilterOp::Gte(v),
            Op::Contains => FilterOp::Contains(v),
            Op::StartsWith => FilterOp::StartsWith(v),
            Op::In => FilterOp::In(split_list(value)),
            Op::IsNull => FilterOp::IsNull,
            Op::IsNotNull => FilterOp::IsNotNull,
        })
    }
}

/// `a, b, 'c, d'` → `a`, `b`, `c, d`. Single quotes group (doubled to escape).
pub fn split_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if quoted && chars.peek() == Some(&'\'') => {
                chars.next();
                cur.push('\'');
            }
            '\'' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()
}

/// One filter row: column name, its type class, operator, value as typed.
pub type RowSpec = (String, TypeClass, Op, String);

/// The rows as a WHERE clause the user can go on editing in SQL mode. Numbers for
/// numeric columns and booleans are written bare (`"id" = 5`, `"gift" = TRUE`);
/// everything else is a quoted string.
pub fn rows_sql(dialect: Dialect, rows: &[RowSpec], any: bool) -> String {
    let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let like = |v: &str, prefix: &str| {
        let pattern = format!("{prefix}{}%", v.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        match dialect {
            Dialect::Postgres => format!("::text ILIKE {}", quote(&pattern)),
            Dialect::Sqlite => format!(" LIKE {} ESCAPE '\\'", quote(&pattern)),
        }
    };
    let conds: Vec<String> = rows
        .iter()
        .filter(|(_, _, op, v)| op.condition(v).is_some())
        .map(|(col, class, op, v)| {
            let c = dialect.ident(col);
            // SQLite columns without a declared type compare numbers as numbers, and '5' as
            // the text. Its booleans are numbers.
            let any_type = dialect == Dialect::Sqlite && *class == TypeClass::Other;
            let class = if dialect == Dialect::Sqlite && matches!(class, TypeClass::Other | TypeClass::Bool) { TypeClass::Numeric } else { *class };
            let lit = |v: &str| if any_type && db::quoted_text(v).is_some() { v.trim().to_owned() } else { literal(class, v, &quote) };
            match op {
                Op::Eq => format!("{c} = {}", lit(v)),
                Op::NotEq => format!("{c} <> {}", lit(v)),
                Op::Lt => format!("{c} < {}", lit(v)),
                Op::Lte => format!("{c} <= {}", lit(v)),
                Op::Gt => format!("{c} > {}", lit(v)),
                Op::Gte => format!("{c} >= {}", lit(v)),
                Op::Contains => format!("{c}{}", like(v, "%")),
                Op::StartsWith => format!("{c}{}", like(v, "")),
                Op::In => format!("{c} IN ({})", split_list(v).iter().map(|x| lit(x)).collect::<Vec<_>>().join(", ")),
                Op::IsNull => format!("{c} IS NULL"),
                Op::IsNotNull => format!("{c} IS NOT NULL"),
            }
        })
        .collect();
    conds.join(if any { " OR " } else { " AND " })
}

/// A value as SQL for a column of this class: bare when it is a number for a numeric
/// column or a boolean for a boolean one, quoted otherwise.
fn literal(class: TypeClass, v: &str, quote: &dyn Fn(&str) -> String) -> String {
    let t = v.trim();
    match class {
        TypeClass::Integer | TypeClass::Float | TypeClass::Numeric if db::is_number(t) => t.to_string(),
        TypeClass::Bool => match t.to_ascii_lowercase().as_str() {
            "true" | "t" | "1" => "TRUE".into(),
            "false" | "f" | "0" => "FALSE".into(),
            _ => quote(v),
        },
        _ => quote(v),
    }
}

/// What to type for this column and operator.
fn hint(class: TypeClass, op: Op) -> &'static str {
    match op {
        Op::In => "a, b, c",
        _ if class == TypeClass::Temporal => "2026-01-31",
        _ if matches!(class, TypeClass::Integer | TypeClass::Float | TypeClass::Numeric) => "number",
        _ => "value",
    }
}

struct Row {
    /// Index into the table's columns.
    column: usize,
    op: Op,
    value: Entity<InputState>,
    _sub: Subscription,
}

pub struct FilterBar {
    detail: Arc<TableDetail>,
    dialect: Dialect,
    rows: Vec<Row>,
    any: bool,
    sql_mode: bool,
    sql: Entity<EditorState>,
    /// The SQL's length at its last change (for capitalizing typed keywords).
    sql_len: usize,
    /// Tab is handing Enter to the suggestion list.
    accepting: bool,
    /// The searchable column list, shared by every row's column popover.
    column_list: Entity<ColumnList>,
    /// The row whose column popover is open.
    open_column: Option<usize>,
    /// Bumped per keystroke in a value, so only the last pause applies the filter.
    typing: u64,
    _sub: Subscription,
    _picked: Subscription,
}

impl EventEmitter<ApplyFilter> for FilterBar {}

/// What's in a filter bar, to put in the next one when the table's columns change.
pub struct FilterState {
    rows: Vec<RowSpec>,
    any: bool,
    sql_mode: bool,
    sql: String,
}

impl FilterBar {
    /// `initial_where` (a followed foreign key) opens in SQL mode with that clause.
    pub fn new(session: &Session, detail: Arc<TableDetail>, initial_where: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let provider = crate::completion::SqlCompletionProvider::for_filter(session.clone(), &detail.table, cx);
        let sql = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .placeholder("status = 'paid' AND total > 100")
                .default_value(initial_where.clone().unwrap_or_default())
        });
        sql.update(cx, |s, _| s.lsp_mut().completion_provider = Some(provider));
        let sub = cx.subscribe_in(&sql, window, |this, sql, ev: &InputEvent, window, cx| {
            if let InputEvent::Change = ev {
                crate::completion::capitalize_typed_keyword(sql, &mut this.sql_len, window, cx);
                // The box may need another line.
                cx.notify();
            }
        });
        let names = detail.columns().iter().map(|c| (c.name.clone(), c.type_name.clone())).collect();
        let column_list = cx.new(|cx| ColumnList::new(names, window, cx));
        let picked = cx.subscribe_in(&column_list, window, |this: &mut Self, _, Picked(i): &Picked, window, cx| {
            if let Some(ix) = this.open_column.take() {
                this.set_column(ix, *i, window, cx);
            }
            cx.notify();
        });
        let mut this = Self {
            column_list,
            open_column: None,
            typing: 0,
            _picked: picked,
            dialect: session.info().dialect,
            detail,
            rows: Vec::new(),
            any: false,
            sql_mode: initial_where.is_some(),
            sql_len: initial_where.as_deref().map_or(0, str::len),
            accepting: false,
            sql,
            _sub: sub,
        };
        this.add_row(0, window, cx);
        this.demo_open_columns(window, cx);
        this
    }

    /// Development aid: LIVINGSTONE_FILTER_COLUMNS=<search> opens the first row's column
    /// list with that search typed. Runs before the first frame: a popover opened
    /// later animates in, and a background window draws no frames to animate.
    fn demo_open_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(search) = crate::dev_var("LIVINGSTONE_FILTER_COLUMNS") else { return };
        self.open_column = Some(0);
        let current = self.rows[0].column;
        self.column_list.update(cx, |l, cx| {
            l.open(current, window, cx);
            l.set_search(&search, window, cx);
        });
        cx.notify();
    }

    /// Development aid: LIVINGSTONE_FILTER="status|=|paid;total|>|100" sets filter rows
    /// (operator as labelled in the menu), LIVINGSTONE_FILTER_ANY=1 joins them with OR.
    /// Returns whether any were set; the table tab then applies them.
    pub fn demo_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Ok(sql) = crate::dev_var("LIVINGSTONE_FILTER_SQL") {
            self.sql_mode = true;
            self.sql_len = sql.len();
            self.sql.update(cx, |s, cx| {
                s.set_value(sql, window, cx);
                let end = s.value().encode_utf16().count() as u32;
                s.set_cursor_position(gpui_kit::component::input::Position { line: 0, character: end }, window, cx);
                s.focus(window, cx);
                if crate::dev_var_os("LIVINGSTONE_COMPLETE").is_some() {
                    s.show_completions(window, cx);
                }
            });
            return false;
        }
        let Ok(spec) = crate::dev_var("LIVINGSTONE_FILTER") else { return false };
        self.any = crate::dev_var_os("LIVINGSTONE_FILTER_ANY").is_some();
        for (i, part) in spec.split(';').enumerate() {
            let bits: Vec<&str> = part.splitn(3, '|').collect();
            let Some(column) = self.detail.columns().iter().position(|c| c.name == bits[0]) else { continue };
            let class = self.detail.columns()[column].class;
            let op = Op::for_class(class).iter().copied().find(|o| Some(&o.label()) == bits.get(1)).unwrap_or(Op::Eq);
            if i > 0 {
                self.add_row(i, window, cx);
            }
            let row = &mut self.rows[i];
            row.column = column;
            row.op = op;
            let value = bits.get(2).unwrap_or(&"").to_string();
            row.value.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        true
    }

    /// The first text column, else the first column: what a new row filters on.
    fn default_column(&self) -> usize {
        let cols = self.detail.columns();
        cols.iter().position(|c| c.class == TypeClass::Text && !c.enum_values.is_empty())
            .or_else(|| cols.iter().position(|c| c.class == TypeClass::Text))
            .unwrap_or(0)
    }

    fn add_row(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let column = self.rows.get(at.wrapping_sub(1)).map_or_else(|| self.default_column(), |r| r.column);
        let class = self.detail.columns()[column].class;
        let op = Op::for_class(class)[0];
        let value = cx.new(|cx| InputState::new(window, cx).placeholder(hint(class, op)));
        let sub = cx.subscribe_in(&value, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.apply(cx),
            // Typing filters by itself once it pauses (no Filter button to press).
            InputEvent::Change => this.apply_soon(cx),
            // The box around the whole condition shows where the keyboard is.
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
        });
        let row = Row { column, op, value, _sub: sub };
        let at = at.min(self.rows.len());
        self.rows.insert(at, row);
        if at > 0 {
            self.rows[at].value.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn remove_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.len() == 1 {
            self.rows[0].value.update(cx, |s, cx| s.set_value("", window, cx));
        } else {
            self.rows.remove(ix);
        }
        self.apply(cx);
    }

    fn set_column(&mut self, ix: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(ix) else { return };
        if row.column == column {
            return;
        }
        row.column = column;
        let ops = Op::for_class(self.detail.columns()[column].class);
        if !ops.contains(&row.op) {
            row.op = ops[0];
        }
        let placeholder = hint(self.detail.columns()[column].class, row.op);
        // A value for another column rarely fits this one.
        row.value.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(placeholder, window, cx);
            s.focus(window, cx);
        });
        self.apply(cx);
    }

    fn set_op(&mut self, ix: usize, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(ix) else { return };
        row.op = op;
        let placeholder = hint(self.detail.columns()[row.column].class, op);
        row.value.update(cx, |s, cx| {
            s.set_placeholder(placeholder, window, cx);
            if op.needs_value() {
                s.focus(window, cx);
            }
        });
        self.apply(cx);
    }

    fn set_value(&mut self, ix: usize, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        row.value.update(cx, |s, cx| s.set_value(value, window, cx));
        self.apply(cx);
    }

    pub fn toggle_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sql_mode = !self.sql_mode;
        if self.sql_mode {
            // Carry the rows over, so switching to SQL is a way to refine them.
            let rows = self.row_values(cx);
            let text = rows_sql(self.dialect, &rows, self.any);
            if !text.is_empty() || self.sql.read(cx).value().is_empty() {
                self.sql_len = text.len();
                self.sql.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            self.sql.update(cx, |s, cx| s.focus(window, cx));
        } else if let Some(r) = self.rows.first() {
            r.value.update(cx, |s, cx| s.focus(window, cx));
        }
        self.apply(cx);
    }

    /// Add `column op value` to the filter (right-click › Show Only / Hide) and
    /// apply it: in the only row while it's still empty, else as one more row joined
    /// with AND. Rows joined with OR, and SQL mode, get it ANDed onto the SQL.
    pub fn add_condition(&mut self, column: usize, op: Op, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sql_mode && self.any && self.rows.len() > 1 {
            self.toggle_sql(window, cx);
        }
        let (name, class) = { let c = &self.detail.columns()[column]; (c.name.clone(), c.class) };
        if self.sql_mode {
            let clause = rows_sql(self.dialect, &[(name, class, op, value)], false);
            let current = self.sql.read(cx).value().trim().to_string();
            let text = if current.is_empty() { clause } else { format!("({current}) AND {clause}") };
            self.sql_len = text.len();
            self.sql.update(cx, |s, cx| s.set_value(text, window, cx));
            return self.apply(cx);
        }
        let empty = |r: &Row| r.op.needs_value() && r.value.read(cx).value().trim().is_empty();
        let ix = match self.rows.iter().position(empty) {
            Some(ix) => ix,
            None => {
                self.add_row(self.rows.len(), window, cx);
                self.rows.len() - 1
            }
        };
        let row = &mut self.rows[ix];
        row.column = column;
        row.op = op;
        let placeholder = hint(class, op);
        row.value.update(cx, |s, cx| {
            s.set_value(value, window, cx);
            s.set_placeholder(placeholder, window, cx);
        });
        self.apply(cx);
    }

    /// List columns A–Z in the column menu.
    pub fn set_alphabetical(&mut self, on: bool, cx: &mut Context<Self>) {
        self.column_list.update(cx, |l, cx| l.set_alphabetical(on, cx));
    }

    pub fn is_sql(&self) -> bool {
        self.sql_mode
    }

    /// Empty the filter and show every row.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.truncate(1);
        if let Some(r) = self.rows.first() {
            r.value.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.sql_len = 0;
        self.sql.update(cx, |s, cx| s.set_value("", window, cx));
        self.apply(cx);
    }

    fn row_values(&self, cx: &App) -> Vec<RowSpec> {
        let cols = self.detail.columns();
        self.rows.iter().map(|r| (cols[r.column].name.clone(), cols[r.column].class, r.op, r.value.read(cx).value().to_string())).collect()
    }

    pub fn state(&self, cx: &App) -> FilterState {
        FilterState { rows: self.row_values(cx), any: self.any, sql_mode: self.sql_mode, sql: self.sql.read(cx).value().to_string() }
    }

    /// Put a filter back, without applying it. Conditions on columns that are gone, or
    /// whose new type doesn't have that operator, are left out.
    pub fn restore(&mut self, state: FilterState, window: &mut Window, cx: &mut Context<Self>) {
        self.any = state.any;
        self.sql_mode = state.sql_mode;
        self.sql_len = state.sql.len();
        self.sql.update(cx, |s, cx| s.set_value(state.sql, window, cx));
        let mut at = 0;
        for (name, _, op, value) in state.rows {
            let Some(column) = self.detail.columns().iter().position(|c| c.name == name && Op::for_class(c.class).contains(&op)) else { continue };
            if at == self.rows.len() {
                self.add_row(at, window, cx);
            }
            let placeholder = hint(self.detail.columns()[column].class, op);
            let row = &mut self.rows[at];
            row.column = column;
            row.op = op;
            row.value.update(cx, |s, cx| {
                s.set_value(value, window, cx);
                s.set_placeholder(placeholder, window, cx);
            });
            at += 1;
        }
        cx.notify();
    }

    /// The filter as it stands.
    pub fn current(&self, cx: &App) -> ApplyFilter {
        if self.sql_mode {
            let raw = self.sql.read(cx).value().trim().to_string();
            return ApplyFilter { filters: Vec::new(), any: false, raw: (!raw.is_empty()).then_some(raw) };
        }
        let filters = self.row_values(cx).into_iter().filter_map(|(c, _, op, v)| op.condition(&v).map(|f| (c, f))).collect();
        ApplyFilter { filters, any: self.any, raw: None }
    }

    /// Apply after a short pause in typing; each keystroke restarts the wait.
    fn apply_soon(&mut self, cx: &mut Context<Self>) {
        self.typing += 1;
        let at = self.typing;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = this.update(cx, |this, cx| {
                if this.typing == at {
                    this.apply(cx);
                }
            });
        })
        .detach();
    }

    /// No condition set (nothing to clear).
    pub fn is_empty(&self, cx: &App) -> bool {
        let f = self.current(cx);
        f.filters.is_empty() && f.raw.is_none() && (self.sql_mode || self.rows.len() == 1)
    }

    /// Enter runs the filter, even with suggestions open. Tab takes the suggestion.
    /// ⇧Enter starts a new line.
    fn on_enter(&mut self, enter: &gpui_kit::component::input::Enter, _: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.accepting) {
            return;
        }
        self.sql.update(cx, |s, cx| s.dismiss_completion_overlay(cx));
        if enter.shift {
            return;
        }
        cx.stop_propagation();
        self.apply(cx);
    }

    fn on_tab(&mut self, _: &gpui_kit::component::input::IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.sql.read(cx).completion_menu_state().open {
            cx.stop_propagation();
            self.accepting = true;
            window.dispatch_action(Box::new(gpui_kit::component::input::Enter { secondary: false, shift: false }), cx);
        }
    }

    /// The lines the SQL box shows at once.
    fn sql_lines(&self, cx: &App) -> usize {
        self.sql.read(cx).display_map().display_row_count().clamp(1, SQL_LINES)
    }

    pub fn apply(&mut self, cx: &mut Context<Self>) {
        self.typing += 1;
        cx.emit(self.current(cx));
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sql_mode {
            self.sql.update(cx, |s, cx| s.focus(window, cx));
        } else if let Some(r) = self.rows.first() {
            r.value.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn render_row(&self, ix: usize, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = &self.rows[ix];
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let cols = self.detail.columns();
        let col = &cols[row.column];
        let this = cx.entity().downgrade();

        // "where" on the first row; "and"/"or" on the others, a click flips all.
        let joiner = if ix == 0 { "where" } else if self.any { "or" } else { "and" };
        let joiner = div()
            .id(("joiner", ix))
            .min_w(px(40.))
            .flex_none()
            .whitespace_nowrap()
            .text_right()
            .text_sm()
            .text_color(muted)
            .flex()
            .justify_end()
            .items_center()
            .gap_1()
            .when(ix == 0, |d| d.children(crate::ui::hint("⌘F", cx)))
            .child(joiner)
            .when(ix > 0, |d| {
                d.cursor_pointer()
                    .hover(|s| s.text_color(theme.foreground))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Match all rows (and) or any (or)").build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.any = !this.any;
                        this.apply(cx);
                    }))
            });

        let column_menu = {
            let this = this.clone();
            let list = self.column_list.clone();
            let current = row.column;
            Popover::new(("column", ix))
                .p_0()
                .rounded(crate::ui::RADIUS_PANEL)
                .open(self.open_column == Some(ix))
                .on_open_change(move |open, window, cx| {
                    let _ = this.update(cx, |t, cx| {
                        t.open_column = open.then_some(ix);
                        if *open {
                            t.column_list.update(cx, |l, cx| l.open(current, window, cx));
                        }
                        cx.notify();
                    });
                })
                .track_focus(&self.column_list.read(cx).search_focus(cx))
                .trigger(Button::new(("column-button", ix)).small().ghost().h_full().label(col.name.clone()))
                .content(move |_, _, _| list.clone())
        };

        let op_menu = {
            let this = this.clone();
            let ops = Op::for_class(col.class);
            let current = row.op;
            Button::new(("op", ix)).small().ghost().h_full().text_color(muted).label(row.op.label()).dropdown_menu(move |menu, _, _| {
                ops.iter().fold(menu, |menu, &op| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(op.label()).checked(op == current).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |t, cx| t.set_op(ix, op, window, cx));
                    }))
                })
            })
        };

        // Booleans and enums pick from their values; everything else is typed.
        let choices: Vec<String> = match col.class {
            TypeClass::Bool if self.dialect == Dialect::Sqlite => vec!["1".into(), "0".into()],
            TypeClass::Bool => vec!["true".into(), "false".into()],
            _ => col.enum_values.clone(),
        };
        let choices_empty = choices.is_empty();
        let value: AnyElement = if !row.op.needs_value() {
            div().into_any_element()
        } else if !choices.is_empty() && matches!(row.op, Op::Eq | Op::NotEq) {
            let current = row.value.read(cx).value().to_string();
            // A box like a typed value has, and as empty until one is picked.
            let label = div().flex_1().min_w_0().truncate().text_left().map(|d| if current.is_empty() { d.text_color(muted).child("value") } else { d.child(current.clone()) });
            let arrow = gpui_kit::component::Icon::empty().path("icons/chevron-down.svg").xsmall().text_color(muted);
            let this = this.clone();
            h_flex()
                .h_full()
                .child(Button::new(("choice", ix)).small().ghost().h_full().w(px(180.)).child(h_flex().w_full().gap_1().child(label).child(arrow)).dropdown_menu(move |menu, _, _| {
                    choices.iter().fold(menu, |menu, v| {
                        let (this, v2) = (this.clone(), v.clone());
                        menu.item(PopupMenuItem::new(v.clone()).checked(*v == current).on_click(move |_, window, cx| {
                            let _ = this.update(cx, |t, cx| t.set_value(ix, v2.clone(), window, cx));
                        }))
                    })
                }))
                .into_any_element()
        } else {
            div().flex_1().min_w_0().child(Input::new(&row.value).small().appearance(false).cleanable(true)).into_any_element()
        };

        // One condition, one box: column, operator and value, with lines between.
        let typed = row.op.needs_value() && (choices_empty || !matches!(row.op, Op::Eq | Op::NotEq));
        let focused = typed && row.value.read(cx).focus_handle(cx).is_focused(window);
        let edge = if focused { theme.ring } else { theme.input };
        // As around any field with the keyboard.
        let halo = BoxShadow { color: theme.ring.opacity(0.5), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(3.), inset: false };
        let line = || div().flex_none().w(px(1.)).h_full().bg(theme.border);
        let condition = h_flex()
            .when(typed, |d| d.flex_1())
            .min_w_0()
            .h(px(26.))
            .border_1()
            .border_color(edge)
            .when(focused, |d| d.shadow(vec![halo]))
            .rounded(crate::ui::RADIUS)
            .bg(theme.background)
            .child(column_menu)
            .child(line())
            .child(op_menu)
            .when(row.op.needs_value(), |d| d.child(line()))
            .child(value);
        let blank = self.rows.len() == 1 && row.op.needs_value() && row.value.read(cx).value().is_empty();
        h_flex()
            .gap_1()
            .items_center()
            .child(joiner)
            .child(condition)
            .child(
                h_flex().flex_none().child(
                Button::new(("remove", ix))
                    .small()
                    .ghost()
                    .label("−")
                    .disabled(blank)
                    .tooltip("Remove this condition")
                    .on_click(cx.listener(move |this, _, window, cx| this.remove_row(ix, window, cx))),
            )
            .child(
                Button::new(("add", ix))
                    .small()
                    .ghost()
                    .label("+")
                    .tooltip("Add a condition")
                    .on_click(cx.listener(move |this, _, window, cx| this.add_row(ix + 1, window, cx))),
            ))
    }
}

impl Render for FilterBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sql_mode {
            // As tall as the SQL, long lines wrapped, up to SQL_LINES. Then it scrolls.
            let lines = self.sql_lines(cx);
            let line_height = self.sql.read(cx).line_height().unwrap_or(px(20.));
            let view = cx.entity().downgrade();
            let theme = cx.theme();
            return h_flex()
                .gap_1()
                .items_start()
                .child(div().min_w(px(40.)).h(px(26.)).flex().items_center().justify_end().flex_none().whitespace_nowrap().text_right().text_sm().text_color(theme.muted_foreground).child("where"))
                .children(crate::ui::hint("⌘F", cx))
                .child(div().flex_1().capture_action(cx.listener(Self::on_enter)).capture_action(cx.listener(Self::on_tab)).child(Editor::new(&self.sql).small().h(px(26.) + line_height * (lines - 1) as f32).text_sm().gutter_style(GutterStyle::default().with_gap(px(0.)))))
                // The editor wraps when it is laid out, after this: draw again if that
                // gave another number of lines.
                .child(canvas(
                    move |_, window, cx| {
                        if view.upgrade().is_some_and(|v| v.read(cx).sql_lines(cx) != lines) {
                            window.defer(cx, move |_, cx| {
                                let _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                    |_, _, _, _| {},
                ).w_0())
                .into_any_element();
        }
        let rows: Vec<AnyElement> = (0..self.rows.len()).map(|ix| self.render_row(ix, window, cx).into_any_element()).collect();
        v_flex().gap_1().children(rows).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Op, rows_sql, split_list};
    use db::{Dialect, FilterOp, TypeClass};

    #[test]
    fn lists_split_on_commas_outside_quotes() {
        assert_eq!(split_list("paid, shipped ,,"), ["paid", "shipped"]);
        assert_eq!(split_list("'a, b', 'it''s'"), ["a, b", "it's"]);
    }

    #[test]
    fn empty_values_are_not_conditions_yet() {
        assert_eq!(Op::Eq.condition("  "), None);
        assert_eq!(Op::IsNull.condition(""), Some(FilterOp::IsNull));
        assert_eq!(Op::In.condition("1, 2"), Some(FilterOp::In(vec!["1".into(), "2".into()])));
    }

    #[test]
    fn rows_become_editable_sql() {
        let r = |c: &str, class, op, v: &str| (c.to_string(), class, op, v.to_string());
        let rows = vec![
            r("status", TypeClass::Text, Op::Eq, "it's"),
            r("note", TypeClass::Text, Op::Contains, "50%"),
            r("total", TypeClass::Numeric, Op::Gt, ""), // incomplete: left out
            r("id", TypeClass::Integer, Op::In, "1, 2, x"),
            r("total", TypeClass::Numeric, Op::Gte, " 12.5 "),
            r("gift", TypeClass::Bool, Op::Eq, "true"),
            r("zip", TypeClass::Text, Op::Eq, "0123"),
        ];
        assert_eq!(
            rows_sql(Dialect::Postgres, &rows, false),
            "\"status\" = 'it''s' AND \"note\"::text ILIKE '%50\\%%' AND \"id\" IN (1, 2, 'x') AND \"total\" >= 12.5 \
             AND \"gift\" = TRUE AND \"zip\" = '0123'"
        );
        let any = vec![r("a", TypeClass::Text, Op::IsNull, ""), r("b", TypeClass::Text, Op::StartsWith, "x")];
        let sqlite = vec![r("gift", TypeClass::Bool, Op::Eq, "1"), r("free", TypeClass::Other, Op::Eq, "5"), r("free", TypeClass::Other, Op::NotEq, "'5'")];
        assert_eq!(rows_sql(Dialect::Sqlite, &sqlite, false), "\"gift\" = 1 AND \"free\" = 5 AND \"free\" <> '5'");
        assert_eq!(rows_sql(Dialect::Sqlite, &any, true), "\"a\" IS NULL OR \"b\" LIKE 'x%' ESCAPE '\\'");
    }
}
