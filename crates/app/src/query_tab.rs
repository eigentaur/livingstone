//! A SQL editor tab: its own connection (Console), editor on top, results below.

use db::*;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use crate::save_export::group_thousands;
use gpui_kit::component::input::{GutterDecoration, GutterDecorationCollection, RopeExt as _, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{Icon, ResizableState, Sizable as _, h_flex, h_resizable, resizable_panel, v_flex, v_resizable};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

use crate::grid::ResultDelegate;
use crate::{CancelQuery, Run};

struct Record {
    /// The row, or the selected ones.
    rows: Vec<usize>,
    fields: Vec<RecordField>,
}

struct RecordField {
    name: String,
    type_name: String,
    /// Selectable, read-only text of the value.
    input: Entity<TextareaState>,
    note: Option<String>,
}

/// Why a run failed, shown where its rows would have been.
struct Failure {
    message: String,
    hint: Option<String>,
    /// The line it is about, from 1, and where in it, from 0.
    line: usize,
    character: usize,
}

struct Message {
    text: String,
    error: bool,
}

/// The query was renamed in its toolbar; the workspace renames it (in Saved
/// Queries too, when saved).
pub struct QueryRenamed(pub String);
impl EventEmitter<QueryRenamed> for QueryTab {}

pub struct QueryTab {
    /// The tab's own, for as long as it is open (`open_queries`).
    id: SavedQueryId,
    pub title: SharedString,
    /// The title, editable in place at the start of the toolbar.
    title_input: Entity<InputState>,
    /// Named by the user (not "Query 3"), so saving needn't ask for a name.
    pub named: bool,
    /// The title is being edited (the input shows in place of the text).
    editing_title: bool,
    /// The saved query this tab holds, and its SQL as last saved (for the "•" marker).
    pub saved: Option<SavedQueryId>,
    pub saved_sql: String,
    /// Text length at the last change, to tell one typed character from a paste.
    last_len: usize,
    console: Option<Console>,
    connect_error: Option<DbError>,
    editor: Entity<EditorState>,
    result: Option<Entity<TableState<ResultDelegate>>>,
    result_sub: Option<[Subscription; 2]>,
    more_available: bool,
    /// Record view of the selected result row (read-only: a result set can't be
    /// mapped back to a table row in general).
    record: Option<Record>,
    /// Esc hid the record view; Enter or a click in the results shows it again.
    record_hidden: bool,
    /// Results | record split; kept so its width survives reopening.
    split: Entity<ResizableState>,
    /// Editor | results split, so a dragged height survives re-renders.
    editor_split: Entity<ResizableState>,
    /// Record view shows JSON instead of fields.
    record_json: bool,
    record_scroll: ScrollHandle,
    /// ⌘F in the results: the box, and which of the found cells is current.
    find: Option<(Entity<InputState>, Subscription)>,
    found: Vec<(usize, usize)>,
    found_at: usize,
    /// The line the database complained about, marked in the SQL until it changes.
    error_mark: Option<RangeDecorationCollection>,
    /// A bar beside each of the selected statements, how many there are, and the
    /// selection they were made for. `None`: the SQL changed since.
    bars: GutterDecorationCollection,
    bar_count: usize,
    bars_for: Option<std::ops::Range<usize>>,
    dialect: Dialect,
    json_view: Entity<EditorState>,
    /// The JSON view's search bar (⌘F) is open: the floating Copy moves below it.
    json_searching: bool,
    messages: Vec<Message>,
    failure: Option<Failure>,
    /// The connection refuses changes, so there is nothing to commit.
    read_only: bool,
    /// Some of the result's values were cut short when they were fetched.
    values_cut: bool,
    running: Option<CancelHandle>,
    /// When the running script started: the busy look (spinner, Cancel, "Running…")
    /// waits `grid::QUIET`, so quick queries don't flash the toolbar.
    started: db::time::Instant,
    tx: TxStatus,
    mode: TxMode,
    /// Run once the connection is up (an agent asked, before it was).
    run_when_ready: bool,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// The word, quoted name or sign at a byte offset. Pure.
fn word_at(script: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let rest = &script[at..];
    let first = rest.chars().next().filter(|c| !c.is_whitespace())?;
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let len = match first {
        '"' | '\'' | '`' => rest[1..].find([first, '\n']).map_or(1, |i| i + 2),
        c if word(c) => rest.find(|c| !word(c)).unwrap_or(rest.len()),
        c => c.len_utf8(),
    };
    Some(at..at + len)
}

/// How far into its line a byte offset is, as the editor counts. Pure.
fn character_of(script: &str, at: usize) -> usize {
    let before = &script[..script.floor_char_boundary(at.min(script.len()))];
    before[before.rfind('\n').map_or(0, |i| i + 1)..].encode_utf16().count()
}

/// 1-based line of a byte offset.
fn line_of(text: &str, pos: usize) -> usize {
    text[..pos.min(text.len())].matches('\n').count() + 1
}

impl QueryTab {
    pub fn new(session: &Session, title: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language("sql").line_number(true).searchable(true).placeholder("-- ⌘↵ runs the script, or what is selected")
        });
        let provider = crate::completion::SqlCompletionProvider::new(session.clone(), cx);
        editor.update(cx, |s, _| s.lsp_mut().completion_provider = Some(provider));
        let json_view = cx.new(|cx| EditorState::new(window, cx).language("json").searchable(true));
        let sub = cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::PressEnter { secondary: true, .. } => this.run(window, cx),
                InputEvent::Change => {
                    this.capitalize_keyword(window, cx);
                    this.mark_error(None, cx);
                    this.bars_for = None;
                    this.mark_statements(cx);
                    // The tab title shows "•" while a saved query is changed, and the
                    // workspace keeps the text for next time.
                    cx.notify();
                }
                _ => {}
            }
        });
        // Made now, so that the text doesn't move when the first bar shows.
        let bars = editor.update(cx, |s, cx| s.create_gutter_decorations_collection(Vec::new(), cx));
        let marks_sub = cx.observe(&editor, |this, _, cx| this.mark_statements(cx));
        // Development aid: LIVINGSTONE_SQL prefills the editor and runs it once connected.
        let demo_sql = crate::dev_var("LIVINGSTONE_SQL").ok();
        if let Some(sql) = &demo_sql {
            editor.update(cx, |s, cx| s.set_value(sql.clone(), window, cx));
        }
        let reply = session.console();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(c) => {
                        this.console = Some(c);
                        // Development aid: LIVINGSTONE_QUERY_MENU=format|mode,x,y opens that
                        // toolbar menu there (window points).
                        if let Some((which, x, y)) = crate::dev_var("LIVINGSTONE_QUERY_MENU").ok().and_then(|v| {
                            let mut p = v.split(',');
                            Some((p.next()?.to_string(), p.next()?.parse::<f32>().ok()?, p.next()?.parse::<f32>().ok()?))
                        }) {
                            let menu = if which == "mode" { this.mode_menu(cx) } else { Self::format_menu(cx) };
                            window.defer(cx, move |window, cx| crate::mac_menu::open(menu, point(px(x), px(y)), window, cx));
                        }
                        // Development aid: LIVINGSTONE_EDIT_TITLE=1 starts renaming the query.
                        if crate::dev_var_os("LIVINGSTONE_EDIT_TITLE").is_some() {
                            this.edit_title(window, cx);
                        }
                        if crate::dev_var_os("LIVINGSTONE_COMPLETE").is_some() {
                            this.demo_completions(window, cx);
                        } else if demo_sql.is_some() || this.run_when_ready {
                            this.run(window, cx);
                        }
                    }
                    Err(e) => this.connect_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        let focus = cx.focus_handle();
        editor.update(cx, |s, cx| s.focus(window, cx));
        // Enter or clicking away renames; a blank name puts the old one back.
        let title_input = cx.new(|cx| InputState::new(window, cx).default_value(title.clone()));
        let title_sub = cx.subscribe_in(&title_input, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => {
                this.finish_title(true, window, cx);
                this.editor.update(cx, |s, cx| s.focus(window, cx));
            }
            InputEvent::Blur => this.finish_title(true, window, cx),
            _ => {}
        });
        Self {
            title,
            title_input,
            id: SavedQueryId::new(),
            named: false,
            editing_title: false,
            saved: None,
            saved_sql: String::new(),
            last_len: editor.read(cx).value().len(),
            console: None,
            connect_error: None,
            editor,
            result: None,
            result_sub: None,
            more_available: false,
            record: None,
            // Shown or hidden (⌘I) as last left, in table tabs too.
            record_hidden: !crate::ui::record_sidebar(),
            split: cx.new(|_| ResizableState::default()),
            editor_split: cx.new(|_| ResizableState::default()),
            record_json: false,
            record_scroll: ScrollHandle::new(),
            find: None,
            found: Vec::new(),
            found_at: 0,
            error_mark: None,
            bars,
            bar_count: 0,
            bars_for: None,
            dialect: session.info().dialect,
            json_view: json_view.clone(),
            json_searching: false,
            messages: Vec::new(),
            failure: None,
            read_only: session.info().access == db::Access::ReadOnly,
            values_cut: false,
            running: None,
            started: db::time::Instant::now(),
            tx: TxStatus::Idle,
            mode: TxMode::AutoCommit,
            run_when_ready: false,
            focus,
            _subs: vec![sub, title_sub, marks_sub, crate::ui::watch_search(&json_view, |this: &mut Self| &mut this.json_searching, cx)],
        }
    }

    /// Double-click on the tab: a field for its name, all of it selected.
    pub fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_title = true;
        let title = self.title.clone();
        self.title_input.update(cx, |s, cx| {
            s.set_value(title, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    /// End editing the title: keep the new name (`keep`), or put the old one back
    /// (Esc, or a blank name).
    fn finish_title(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_title {
            return;
        }
        self.editing_title = false;
        let name = self.title_input.read(cx).value().trim().to_owned();
        if keep && !name.is_empty() && name != self.title.as_ref() {
            cx.emit(QueryRenamed(name));
        } else {
            let title = self.title.clone();
            self.title_input.update(cx, |s, cx| s.set_value(title, window, cx));
        }
        cx.notify();
    }

    pub fn sql(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// A saved query whose text has changed since it was saved.
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.saved.is_some() && self.sql(cx) != self.saved_sql
    }

    /// Open a saved query in this (new) tab.
    pub fn load_saved(&mut self, id: SavedQueryId, name: String, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| s.set_value(sql.clone(), window, cx));
        self.last_len = sql.len();
        self.mark_saved(id, name, sql, cx);
    }

    #[cfg(not(target_family = "wasm"))]
    /// An agent's SQL in the editor (one ⌘Z takes it out), run if asked.
    pub fn fill(&mut self, sql: String, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| s.set_value(sql, window, cx));
        if run {
            if self.console.is_some() { self.run(window, cx) } else { self.run_when_ready = true }
        }
        cx.notify();
    }

    #[cfg(not(target_family = "wasm"))]
    /// What an agent is told about this tab (src/agent.rs).
    pub fn agent_view(&self, cx: &App) -> serde_json::Value {
        let error = self.messages.iter().rev().find(|m| m.error).map(|m| m.text.clone());
        serde_json::json!({ "kind": "query", "title": self.title.to_string(), "sql": self.sql(cx), "running": self.running.is_some(), "last_error": error })
    }

    /// This tab, for `open-queries.toml` and for ⇧⌘T. `None` when nothing is in it.
    pub fn snapshot(&self, connection: db::ConnectionId, cx: &App) -> Option<db::OpenQuery> {
        let sql = self.sql(cx);
        (!sql.trim().is_empty()).then(|| db::OpenQuery { id: self.id, connection, title: self.title.to_string(), named: self.named, sql, saved: self.saved })
    }

    /// Back as it was left. `saved`: the name and SQL of the saved query it is from,
    /// if that still exists.
    pub fn restore(&mut self, q: db::OpenQuery, saved: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        self.id = q.id;
        self.named = q.named;
        self.last_len = q.sql.len();
        self.editor.update(cx, |s, cx| s.set_value(q.sql, window, cx));
        match (q.saved, saved) {
            (Some(id), Some((name, sql))) => self.mark_saved(id, name, sql, cx),
            _ => self.title = q.title.into(),
        }
        cx.notify();
    }

    /// Statements have run that aren't committed: closing the tab rolls them back.
    pub fn in_transaction(&self) -> bool {
        self.tx != TxStatus::Idle
    }

    pub fn mark_saved(&mut self, id: SavedQueryId, name: String, sql: String, cx: &mut Context<Self>) {
        self.saved = Some(id);
        self.title = name.into();
        self.saved_sql = sql;
        cx.notify();
    }

    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(console) = self.console.clone() else { return };
        if self.running.is_some() {
            crate::trace("run: skipped, still running");
            return;
        }
        let mut script = self.editor.read(cx).value().to_string();
        crate::trace(&format!("run: {script:?}"));
        if script.trim().is_empty() {
            return;
        }
        // With text selected, only that runs, as it is.
        let picked = self.picked_sql(cx);
        let base = picked.as_ref().map_or(0, |r| r.start);
        // Tidy the SQL first (one ⌘Z undoes it). What runs is the formatted text, so
        // error line numbers match the editor; it means the same as what was typed,
        // or `format_sql` leaves it alone.
        if picked.is_none()
            && crate::ui::flag(crate::ui::FORMAT_ON_RUN, true, cx)
            && let Some(formatted) = db::format_sql(&script, crate::ui::sql_layout(cx))
        {
            self.replace_text(&script, &formatted, window, cx);
            script = formatted;
        }
        let reply = console.run(picked.map_or_else(|| script.clone(), |r| script[r].to_string()), ExecOptions::default());
        self.running = Some(reply.cancel_handle());
        self.started = db::time::Instant::now();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::grid::QUIET).await;
            let _ = this.update(cx, |this, cx| {
                if this.running.is_some() {
                    this.messages = vec![Message { text: "Running…".into(), error: false }];
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let out = reply.await;
            crate::trace(&format!("run: reply ok={}", out.is_ok()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.running = None;
                this.show(&script, base, out, window, cx);
            });
        })
        .detach();
    }

    /// The selected part of the SQL. `None`: nothing, only blanks, or all of it.
    fn picked_sql(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let editor = self.editor.read(cx);
        let (range, text) = (editor.selected_range(), editor.value());
        (range.len() < text.len() && text.get(range.clone()).is_some_and(|t| !t.trim().is_empty())).then_some(range)
    }

    /// With several statements selected, a bar by the line numbers for each: what runs
    /// as one is one bar.
    fn mark_statements(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (range, text) = (editor.selected_range(), editor.text());
        if self.bars_for.as_ref() == Some(&range) {
            return;
        }
        let statements = if range.is_empty() { Vec::new() } else { split_script(self.dialect, &text.slice(range.clone()).to_string()) };
        let mut marks = Vec::new();
        if statements.len() > 1 {
            let (blue, back) = (crate::ui::accent(cx), cx.theme().background);
            let rows = |r: &std::ops::Range<usize>| (text.offset_to_point(range.start + r.start).row, text.offset_to_point(range.start + r.end).row);
            marks.extend(statements.iter().map(|s| GutterDecoration::new(range.start + s.start..range.start + s.end).with_color(blue)));
            // A gap where one ends on the line above the next.
            marks.extend(statements.windows(2).filter(|w| rows(&w[0]).1 + 1 == rows(&w[1]).0).map(|w| {
                let at = text.line_start_offset(rows(&w[1]).0);
                GutterDecoration::new(at..at).with_color(back)
            }));
        }
        self.bars_for = Some(range);
        let count = if marks.is_empty() { 0 } else { statements.len() };
        if count > 0 || self.bar_count > 0 {
            self.bars.set(marks, cx);
        }
        self.bar_count = count;
    }

    /// The cursor to a place in the SQL.
    fn go_to_line(&mut self, line: usize, character: usize, window: &mut Window, cx: &mut Context<Self>) {
        let position = gpui_kit::component::input::Position { line: line.saturating_sub(1) as u32, character: character as u32 };
        self.editor.update(cx, |s, cx| s.set_cursor_position(position, window, cx));
        self.focus_sql(window, cx);
    }

    /// Replace the editor's whole text, as one undoable edit, keeping the cursor on
    /// the same character.
    fn replace_text(&mut self, before: &str, after: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = db::map_cursor(before, self.editor.read(cx).cursor(), after);
        let line_start = after[..cursor].rfind('\n').map_or(0, |i| i + 1);
        let position = gpui_kit::component::input::Position {
            line: after[..cursor].matches('\n').count() as u32,
            character: after[line_start..cursor].encode_utf16().count() as u32,
        };
        let all = 0..before.encode_utf16().count();
        self.editor.update(cx, |s, cx| {
            gpui_kit::EntityInputHandler::replace_text_in_range(s, Some(all), after, window, cx);
            s.set_cursor_position(position, window, cx);
        });
        self.last_len = after.len();
    }

    /// `script`: the editor's SQL when it ran, `base`: where in it the part that ran starts.
    fn show(&mut self, script: &str, base: usize, out: db::Result<ScriptOutput>, window: &mut Window, cx: &mut Context<Self>) {
        self.messages.clear();
        self.failure = None;
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                if e.kind != ErrorKind::Cancelled {
                    self.clear_result(window, cx);
                }
                // Lost with the connection.
                if e.kind == ErrorKind::Disconnected {
                    self.tx = TxStatus::Idle;
                }
                self.messages.push(Message { text: e.message, error: true });
                cx.notify();
                return;
            }
        };
        let several = out.statements.len() > 1;
        let results = out.statements.iter().filter(|st| matches!(st.result, Ok(StatementResult::Rows { .. }))).count();
        let mut seen = 0;
        let mut last_rows = None;
        let (mut failed, mut cancelled) = (false, false);
        for st in out.statements {
            // Which one, when there are several.
            let line = if several { format!("Line {}: ", line_of(script, base + st.span.start)) } else { String::new() };
            let ms = st.elapsed.as_secs_f64() * 1000.;
            match st.result {
                Ok(StatementResult::Rows { rows, more_available }) => {
                    let n = rows.rows.len();
                    let more = if more_available { "+ (capped)" } else { "" };
                    let s = if n == 1 { "" } else { "s" };
                    seen += 1;
                    let shown = if results > 1 && seen == results { " · shown above" } else { "" };
                    self.messages.push(Message { text: format!("{line}{}{more} row{s} · {ms:.1} ms{shown}", group_thousands(n)), error: false });
                    last_rows = Some((rows, more_available));
                }
                Ok(StatementResult::Affected { rows }) => {
                    self.messages.push(Message { text: format!("{line}{rows} row{} affected · {ms:.1} ms", if rows == 1 { "" } else { "s" }), error: false });
                }
                Err(e) => {
                    let at = e.position.map(|p| format!(" (line {})", line_of(script, base + p))).unwrap_or_default();
                    let mut text = format!("Error{at}: {}", e.message);
                    if let Some(h) = &e.hint {
                        text.push_str(&format!(" — {h}"));
                    }
                    self.messages.push(Message { text, error: true });
                    if e.kind == ErrorKind::Cancelled {
                        cancelled = true;
                    } else {
                        failed = true;
                        let at = base + e.position.unwrap_or(st.span.start);
                        self.failure = Some(Failure { message: e.message.clone(), hint: e.hint.clone(), line: line_of(script, at), character: character_of(script, at) });
                        self.mark_error(Some((script, at, e.position.is_some())), cx);
                    }
                }
            }
            for n in st.notices {
                self.messages.push(Message { text: format!("{}: {}", n.severity, n.message), error: false });
            }
        }
        self.tx = out.tx_status;
        self.mode = out.mode;
        // The rows of the run before aren't this one's: they go, or Export and Copy would
        // take them for it. Only a cancelled run leaves them, and says so.
        if last_rows.is_none() && self.result.is_some() {
            if cancelled && !failed {
                self.messages.push(Message { text: "The rows shown are from the run before.".into(), error: false });
            } else {
                self.clear_result(window, cx);
            }
        }
        if let Some((rows, more)) = last_rows {
            self.close_find(window, cx);
            self.more_available = more;
            self.values_cut = rows.rows.iter().flatten().any(|v| matches!(v, Value::Truncated(_)));
            let result = cx.new(|cx| {
                TableState::new(ResultDelegate::new(rows), window, cx).sortable(true).col_resizable(true).col_selectable(false).row_selectable(true).loop_selection(false).select_on_modifier_click(false)
            });
            result.update(cx, |s, cx| s.delegate_mut().focus = Some(s.focus_handle(cx)));
            let picks = cx.subscribe_in(&result, window, |this, result, ev: &TableEvent, window, cx| {
                if let TableEvent::SelectRow(_) | TableEvent::ClearSelection = ev {
                    result.update(cx, |s, cx| {
                        let current = s.selected_row();
                        let d = s.delegate_mut();
                        d.current = current;
                        // One row selected ends a multi-row pick (unless a pick has
                        // replaced the selection since: events arrive late).
                        if current.is_some() {
                            d.picks.multi.clear();
                            d.picks.anchor = current;
                        }
                        if let Some(col) = d.clicked_col.take() {
                            d.cursor_col = col;
                        }
                        cx.notify();
                    });
                }
                if let TableEvent::SelectRow(ix) = ev {
                    this.open_record(Some(*ix), window, cx);
                    this.show_current_field(cx);
                }
                cx.notify();
            });
            self.result_sub = Some([picks, crate::ui::refit_columns(&result, cx)]);
            // Run again from the results: the keyboard stays in them.
            let had_keyboard = self.result.as_ref().is_some_and(|r| r.read(cx).focus_handle(cx).is_focused(window));
            self.result = Some(result.clone());
            self.record = None;
            if had_keyboard {
                self.focus_results(window, cx);
            }
            // Development aid: LIVINGSTONE_SELECT=<row> opens that result row's record view.
            if let Some(row) = crate::dev_var("LIVINGSTONE_SELECT").ok().and_then(|r| r.parse().ok()) {
                result.update(cx, |s, cx| s.set_selected_row(row, cx));
                self.open_record(Some(row), window, cx);
                // LIVINGSTONE_RESULT_MENU=open shows that row's right-click menu. =pick does
                // what its first item does (View Record): a background run draws no
                // frame for the menu, or freshly made results, to take actions in.
                // Once: a long result arrives in more than one batch.
                static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if let Ok(how) = crate::dev_var("LIVINGSTONE_RESULT_MENU")
                    && !SHOWN.swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                        // The results as they are by then (a later batch replaces them).
                        let _ = this.update_in(cx, |this, window, cx| {
                            let Some(result) = this.result.clone() else { return };
                            let handle = result.read(cx).focus_handle(cx);
                            handle.focus(window, cx);
                            if how == "pick" {
                                this.view_record(false, window, cx);
                            } else {
                                let m = result.update(cx, |t, _| t.delegate_mut().row_menu(row)).target(handle);
                                crate::mac_menu::open(m, point(px(560.), px(560.)), window, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        }
        cx.notify();
    }

    /// No rows to show: the query failed.
    fn clear_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_keyboard = self.has_keyboard(window, cx);
        self.close_find(window, cx);
        (self.result, self.result_sub, self.record, self.more_available) = (None, None, None, false);
        if had_keyboard {
            self.focus_sql(window, cx);
        }
    }

    /// Tint the word at byte `at` of the SQL as run, its whole line when that isn't `exact`,
    /// or nothing.
    fn mark_error(&mut self, at: Option<(&str, usize, bool)>, cx: &mut Context<Self>) {
        let marks = match at {
            Some((script, at, exact)) => {
                let at = script.floor_char_boundary(at.min(script.len()));
                let line = script[..at].rfind('\n').map_or(0, |i| i + 1)..script[at..].find('\n').map_or(script.len(), |i| at + i);
                let std::ops::Range { start, end } = word_at(script, at).filter(|_| exact).unwrap_or(line);
                let red: Hsla = cx.theme().danger.opacity(0.16);
                vec![RangeDecoration::new(start..end).with_style(RangeDecorationStyle::Fill).with_color(red)]
            }
            None if self.error_mark.is_none() => return,
            None => Vec::new(),
        };
        let editor = self.editor.clone();
        self.error_mark.get_or_insert_with(|| editor.update(cx, |s, cx| s.create_range_decorations_collection(Vec::new(), cx))).set(marks, cx);
    }

    /// ⌘F: look for text in the results. Again: the box, its text selected.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.result.is_none() {
            return;
        }
        let input = match &self.find {
            Some((input, _)) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in the results"));
                let sub = cx.subscribe_in(&input, window, |this: &mut Self, input, ev: &InputEvent, _, cx| match ev {
                    InputEvent::Change => {
                        let text = input.read(cx).value().trim().to_lowercase();
                        if let Some(r) = &this.result {
                            r.update(cx, |s, cx| {
                                s.delegate_mut().find = text;
                                cx.notify();
                            });
                        }
                        this.find_next(0, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => this.find_next(if *shift { -1 } else { 1 }, cx),
                    _ => {}
                });
                self.find = Some((input.clone(), sub));
                input
            }
        };
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    /// To the next (1) or previous (-1) cell found, around at the ends. 0: the first
    /// one from the current cell on (the text changed).
    fn find_next(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(r) = self.result.clone() else { return };
        // Looked up again each time: sorting moves the rows.
        self.found = r.read(cx).delegate().found();
        let n = self.found.len();
        if n > 0 {
            let here = (r.read(cx).selected_row().unwrap_or(0), r.read(cx).delegate().cursor_col);
            self.found_at = match step {
                0 => self.found.iter().position(|&f| f >= here).unwrap_or(0),
                _ => (self.found_at as isize + step).rem_euclid(n as isize) as usize,
            };
            let (row, col) = self.found[self.found_at];
            r.update(cx, |s, cx| {
                s.delegate_mut().cursor_col = col;
                s.set_selected_row(row, cx);
                s.scroll_to_row(row, cx);
                s.scroll_to_col(col, cx);
            });
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = self.find.take() else { return };
        self.found.clear();
        let had_keyboard = input.read(cx).focus_handle(cx).is_focused(window);
        if let Some(r) = &self.result {
            r.update(cx, |s, cx| {
                s.delegate_mut().find.clear();
                cx.notify();
            });
        }
        if had_keyboard {
            self.focus_results(window, cx);
        }
        cx.notify();
    }

    /// For the window's record button: whether the record shows, `None` before there
    /// are results.
    pub fn record_toggle(&self) -> Option<bool> {
        self.result.is_some().then_some(!self.record_hidden)
    }

    pub fn record_json(&self) -> bool {
        self.record_json
    }

    /// The record shows a row, so Tab goes there.
    pub fn record_open(&self, cx: &App) -> bool {
        self.result.is_some() && !self.record_hidden && self.record.is_some() && self.picked(cx) == 0
    }

    /// Capitalize a keyword once the character after it is typed ("select " →
    /// "SELECT "). Only for a single typed character, so pasted or loaded SQL keeps
    /// its case; the change is its own undo step, so ⌘Z restores what was typed.
    fn capitalize_keyword(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::completion::capitalize_typed_keyword(&self.editor, &mut self.last_len, window, cx);
    }

    /// Development aid (LIVINGSTONE_COMPLETE): put the cursor at the end and open the
    /// completion menu once the table list has loaded.
    fn demo_completions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.clone();
        cx.spawn_in(window, async move |_, cx| {
            let executor = cx.background_executor().clone();
            let pause = |ms| executor.timer(std::time::Duration::from_millis(ms));
            pause(500).await;
            let _ = editor.update_in(cx, |s, window, cx| {
                let text = s.value().to_string();
                let line = text.matches('\n').count() as u32;
                let character = text.rsplit('\n').next().map_or(0, |l| l.encode_utf16().count()) as u32;
                s.set_cursor_position(gpui_kit::component::input::Position { line, character }, window, cx);
            });
            // LIVINGSTONE_TYPE: type these characters one by one through the keyboard's input
            // path (auto-close, completion triggers, keyword capitals) instead of
            // opening the menu directly.
            match crate::dev_var("LIVINGSTONE_TYPE") {
                Ok(keys) => {
                    for ch in keys.chars() {
                        let _ = editor.update_in(cx, |s, window, cx| {
                            gpui_kit::EntityInputHandler::replace_text_in_range(s, None, &ch.to_string(), window, cx);
                        });
                        pause(15).await;
                    }
                }
                Err(_) => {
                    let _ = editor.update_in(cx, |s, window, cx| s.show_completions(window, cx));
                }
            }
        })
        .detach();
    }

    /// What Export saves, for its menu.
    fn export_scope(&self, cx: &App) -> Vec<String> {
        let Some(result) = &self.result else { return Vec::new() };
        let mut scope = Vec::new();
        if self.picked(cx) == 0 {
            let n = result.read(cx).delegate().rows.rows.len();
            let rows = if n == 1 { "row" } else { "rows" };
            scope.push(if self.more_available { format!("Only the first {} rows", group_thousands(n)) } else { format!("{} {rows}", group_thousands(n)) });
        }
        if self.values_cut {
            scope.push("Values over 4 kB are cut short".into());
        }
        scope
    }

    /// Save the result as loaded. A statement isn't run again for this: it might
    /// change data. So a capped result or cut-off values are exported as shown, and
    /// the notification says so.
    fn export(&mut self, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = &self.result else { return };
        let d = result.read(cx).delegate();
        let rows = d.export_rows();
        let capped = self.more_available && d.picks.multi.is_empty();
        let cut = rows.rows.iter().flatten().any(|v| matches!(v, Value::Truncated(_)));
        let note = match (capped, cut) {
            (true, true) => Some("The result was capped and long values were cut off (…), as shown.".to_string()),
            (true, false) => Some("The result was capped. Add LIMIT and OFFSET, or export the table, for all rows.".to_string()),
            (false, true) => Some("Values over 4 kB were cut off (…), as shown.".to_string()),
            (false, false) => None,
        };
        let name = self.title.to_string();
        crate::save_export::save(&name, format, move || async move { Ok(rows) }, note, window, cx);
    }

    /// ⌘I / ⌘⇧I: show the record as fields or JSON, switch, or hide it (remembered).
    /// Shown with no row picked: the first row's.
    pub fn toggle_record(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let record_had_keyboard = self.record_focused(window, cx);
        (self.record_hidden, self.record_json) = crate::ui::toggle_record(self.record_hidden, self.record_json, json);
        if !self.record_hidden {
            self.ensure_row(window, cx);
        } else if record_had_keyboard {
            self.focus_results(window, cx);
        }
        cx.notify();
    }

    /// Right-click › View Record (as JSON): shown in that form, even if it was.
    fn view_record(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        (self.record_hidden, self.record_json) = crate::ui::show_record(json);
        self.ensure_row(window, cx);
        cx.notify();
    }

    /// How many result rows are picked (⌘/⇧-click, ⇧↑/⇧↓, ⌘A): two or more, or 0.
    fn picked(&self, cx: &App) -> usize {
        self.result.as_ref().map_or(0, |r| r.read(cx).delegate().picks.multi.len())
    }

    /// ⇧↑ / ⇧↓: pick one more (or one fewer) row.
    fn extend_rows(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(r) = &self.result {
            r.update(cx, |s, cx| crate::grid::extend(s, delta, cx));
        }
        cx.notify();
    }

    /// ↑ / ↓ with several rows picked: on from the last one, before the table's own.
    fn step_from_picks(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.result.clone().filter(|r| r.read(cx).focus_handle(cx).is_focused(window)) else { return };
        if r.update(cx, |s, cx| crate::grid::step_from_picks(s, delta, cx)) {
            cx.stop_propagation();
        }
    }

    /// Only the last-picked row again.
    fn unpick(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.result {
            r.update(cx, |s, cx| crate::grid::step_from_picks(s, 0, cx));
        }
        cx.notify();
    }

    /// A row picked in the results, the first if none was, with its record made.
    fn ensure_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.result.clone() else { return };
        if self.picked(cx) > 0 {
            return;
        }
        let row = match r.read(cx).selected_row() {
            Some(row) => row,
            None if !r.read(cx).delegate().rows.rows.is_empty() => {
                r.update(cx, |s, cx| s.set_selected_row(0, cx));
                0
            }
            None => return,
        };
        if self.record.as_ref().is_none_or(|rec| rec.rows != [row]) {
            self.open_record(Some(row), window, cx);
        }
    }

    /// Development aid (tools/keys-check.sh): where the keyboard is, the picked row and
    /// whether the record shows.
    #[cfg(feature = "shots")]
    pub fn dev_state(&self, window: &Window, cx: &App) -> String {
        let focus = if self.record_focused(window, cx) {
            "record"
        } else if self.editor.read(cx).focus_handle(cx).is_focused(window) {
            "editor"
        } else if self.result.as_ref().is_some_and(|r| r.read(cx).focus_handle(cx).is_focused(window)) {
            "results"
        } else if self.focus.contains_focused(window, cx) {
            "tab"
        } else {
            "elsewhere"
        };
        let row = self.result.as_ref().and_then(|r| r.read(cx).selected_row()).map_or("none".into(), |r| r.to_string());
        let record = match (&self.record, self.record_hidden) {
            (_, true) => "hidden",
            (Some(_), false) => "shown",
            (None, false) => "empty",
        };
        let col = self.result.as_ref().map_or(0, |r| r.read(cx).delegate().cursor_col);
        let results = self.result.as_ref().map_or("none".into(), |r| r.read(cx).delegate().rows.rows.len().to_string());
        format!("tab=query name={} focus={focus} row={row} record={record} col={col} picked={} results={results} marked={:?} bars={}", self.title.replace(' ', "-"), self.picked(cx), self.editor.read(cx).selected_range(), self.bar_count)
    }

    pub fn editor_focused(&self, window: &Window, cx: &App) -> bool {
        self.editor.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Whether the keyboard is somewhere in this tab (the SQL, the results, the record).
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub fn record_focused(&self, window: &Window, cx: &App) -> bool {
        self.record.as_ref().is_some_and(|rec| rec.fields.iter().any(|f| f.input.read(cx).focus_handle(cx).is_focused(window)))
            || self.json_view.read(cx).focus_handle(cx).is_focused(window)
    }

    /// The keyboard to the results, a row picked (the first if none was), so ↑/↓ and
    /// the record work at once. False when there are none.
    pub fn focus_results(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(r) = self.result.clone() else { return false };
        self.ensure_row(window, cx);
        r.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
        true
    }

    /// ⌘↑ / ⌘↓ in the results: the first or last row, as in a table tab.
    fn jump_row(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.result.clone() else { return };
        let n = r.read(cx).delegate().rows.rows.len();
        if n == 0 {
            return;
        }
        let row = if last { n - 1 } else { 0 };
        r.update(cx, |s, cx| {
            s.set_selected_row(row, cx);
            s.scroll_to_row(row, cx);
        });
        self.open_record(Some(row), window, cx);
    }

    /// The current column's field, scrolled into view in the record.
    fn show_current_field(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.result {
            self.record_scroll.scroll_to_item(r.read(cx).delegate().cursor_col);
        }
        cx.notify();
    }

    /// ←/→ in the results: the current cell moves `delta` columns along its row,
    /// stopping at the ends (⌘← / ⌘→ go there by asking for more than there are).
    fn move_col(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_row(window, cx);
        let Some(r) = self.result.clone() else { return };
        r.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let Some(last) = d.rows.columns.len().checked_sub(1) else { return };
            let col = d.cursor_col.saturating_add_signed(delta).min(last);
            d.cursor_col = col;
            s.scroll_to_col(col, cx);
            cx.notify();
        });
        self.show_current_field(cx);
    }

    /// Space in the results: the current cell's whole value.
    fn quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.result.clone() else { return };
        let s = r.read(cx);
        let rows = &s.delegate().rows;
        let col = s.delegate().cursor_col;
        let Some(v) = s.selected_row().and_then(|row| rows.rows.get(row)?.get(col)) else { return };
        let title = rows.columns[col].name.clone();
        let of = format!("row {}", group_thousands(s.selected_row().map_or(0, |r| r + 1)));
        let value = if v.is_null() { None } else { Some(v.to_text().unwrap_or_default()) };
        crate::ui::quick_look(title.into(), of.into(), value, window, cx);
    }

    /// ⌘3 inside the tab: between the SQL and the results.
    pub fn switch_editor_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).focus_handle(cx).is_focused(window) {
            self.focus_results(window, cx);
        } else {
            self.focus_sql(window, cx);
        }
    }

    /// ⌥⌘↑, or Esc in the results: the keyboard to the SQL, its cursor where it was.
    pub fn focus_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// ⌘4: the record of the picked row (the first if none was), shown, with the keyboard.
    pub fn focus_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.result.is_none() {
            return;
        }
        if self.record_hidden {
            self.record_hidden = false;
            crate::ui::save_record_sidebar(true);
        }
        self.ensure_row(window, cx);
        // Once drawn: a field made just now can't take the keyboard before that.
        cx.defer_in(window, |this, window, cx| {
            if this.record_json {
                this.json_view.update(cx, |s, cx| s.focus(window, cx));
            } else if let Some(f) = this.record.as_ref().and_then(|r| r.fields.get(this.result.as_ref().map_or(0, |t| t.read(cx).delegate().cursor_col))) {
                f.input.update(cx, |s, cx| s.focus(window, cx));
            }
        });
        cx.notify();
    }

    /// Tab (1) or ⇧Tab (-1) in the record: the keyboard to the next or previous field,
    /// from the last on to the first.
    pub fn step_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(rec), Some(result)) = (&self.record, self.result.clone()) else { return };
        let Some(now) = rec.fields.iter().position(|f| f.input.read(cx).focus_handle(cx).is_focused(window)) else { return };
        let col = (now as isize + delta).rem_euclid(rec.fields.len() as isize) as usize;
        rec.fields[col].input.clone().update(cx, |s, cx| {
            s.focus(window, cx);
            let end = s.value().len();
            s.set_selected_range(0..end, cx);
        });
        result.update(cx, |s, cx| {
            s.delegate_mut().cursor_col = col;
            s.scroll_to_col(col, cx);
            cx.notify();
        });
        self.show_current_field(cx);
    }

    /// Show (or close, with `None`) the record view for a result row.
    fn open_record(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(row), Some(result)) = (row, self.result.clone()) else {
            self.record = None;
            return cx.notify();
        };
        let rows = &result.read(cx).delegate().rows;
        let Some(values) = rows.rows.get(row).cloned() else { return };
        let columns = rows.columns.clone();
        let json: Vec<(String, String)> = columns.iter().zip(&values).map(|(c, v)| (c.name.clone(), crate::ui::json_value(v))).collect();
        let json = crate::ui::json_object(&json);
        self.json_view.update(cx, |s, cx| s.set_value(json, window, cx));
        let fields = columns
            .iter()
            .zip(values)
            .map(|(c, v)| {
                let note = match &v {
                    Value::Truncated(t) => {
                        let shown = match &t.preview {
                            Preview::Text(p) => p.len(),
                            Preview::Bytes(b) => b.len(),
                        };
                        Some(format!("truncated · {shown} of {} bytes shown", t.total_len))
                    }
                    _ => None,
                };
                let text = match &v {
                    Value::Null => String::new(),
                    // As the grid shows it: TRUE, not 1.
                    v if c.class == TypeClass::Bool && crate::ui::bool_text(v).is_some() => crate::ui::bool_text(v).unwrap_or_default().into(),
                    other => other.to_text().unwrap_or_default(),
                };
                let null = v.is_null();
                // One line, growing with a long value, as in a table's record.
                let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).default_value(text).placeholder(if null { "NULL" } else { "" }));
                RecordField { name: c.name.clone(), type_name: c.type_name.clone(), input, note }
            })
            .collect();
        self.record = Some(Record { rows: vec![row], fields });
        cx.notify();
    }

    /// The record of several rows: a field per column, with the value they share or how
    /// many different ones there are.
    fn open_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = self.result.clone() else { return };
        let d = result.read(cx).delegate();
        let picks = d.picks.multi.clone();
        if self.record.as_ref().is_some_and(|r| r.rows == picks) {
            return;
        }
        let made: Vec<(String, String, String, String)> = d
            .rows
            .columns
            .iter()
            .enumerate()
            .map(|(col, c)| {
                let values = || picks.iter().filter_map(|&row| d.rows.rows.get(row)?.get(col));
                let shared = crate::shared::shared(values().map(crate::shared::Cell::of));
                let (mut text, hint) = shared.show();
                // As the grid shows it: TRUE, not 1.
                if let (false, TypeClass::Bool, Some(b)) = (text.is_empty(), c.class, values().next().and_then(crate::ui::bool_text)) {
                    text = b.into();
                }
                (c.name.clone(), c.type_name.clone(), text, hint)
            })
            .collect();
        let fields = made
            .into_iter()
            .map(|(name, type_name, text, hint)| {
                let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).default_value(text).placeholder(hint));
                RecordField { name, type_name, input, note: None }
            })
            .collect();
        self.record = Some(Record { rows: picks, fields });
    }

    /// The record's place before a row is picked, so the grid keeps its width.
    fn render_no_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(record_header(cx))
            .child(div().flex_1().flex().items_center().justify_center().p_3().text_sm().text_color(theme.muted_foreground).child("Select a row to see it here."))
    }

    fn render_record(&self, record: &Record, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, sidebar) = (theme.muted_foreground, theme.sidebar);
        // The grid's current column, marked here as in a table's record.
        let current = self.result.as_ref().map(|r| r.read(cx).delegate().cursor_col);
        let several = record.rows.len() > 1;
        // JSON is one row's.
        let record_json = self.record_json && !several;
        let title = if several { format!("{} rows", group_thousands(record.rows.len())) } else { format!("Row {}", record.rows.first().map_or(0, |r| r + 1)) };
        v_flex()
            .size_full()
            .bg(sidebar)
            .child(
                record_header(cx)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_xs().text_color(muted).child("read-only"))
                            .children(crate::ui::hint("⌘4", cx)),
                    )
                    .when(!several, |h| h.child(
                        h_flex()
                            .gap_1()
                            .child(
                                crate::ui::small_switcher("result-record-mode", &["Fields", "JSON"], if self.record_json { 1 } else { 0 }, true, cx.listener(|this, ix: &usize, _, cx| {
                                        this.record_json = *ix == 1;
                                        crate::ui::save_record_sidebar(true);
                                        cx.notify();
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
                        .child(Editor::new(&self.json_view).h_full().readonly(true))
                        .child(crate::ui::floating_copy(
                            Button::new("copy-result-json").tooltip("Copy JSON").on_click(cx.listener(|this, _, window, cx| {
                                let text = this.json_view.read(cx).value().to_string();
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                crate::ui::notify_ok("Copied JSON", window, cx);
                            })),
                            self.json_searching,
                            cx,
                        )),
                )
            })
            .when(!record_json, |p| p.child(
                v_flex().id("record-fields").flex_1().overflow_y_scroll().track_scroll(&self.record_scroll).p_3().gap(crate::ui::RECORD_GAP).children(record.fields.iter().enumerate().map(|(ix, f)| {
                    crate::ui::record_field(false, current == Some(ix))
                        .child(crate::ui::record_label(cx).child(f.name.clone()).child(f.type_name.clone()))
                        .child(Textarea::new(&f.input).small().readonly(true).bordered(false).bg(crate::ui::readonly_bg()))
                        .children(f.note.clone().map(|n| div().text_xs().text_color(muted).child(n)))
                })),
            ))
    }

    /// Right-click › Copy Value / Copy Row on a result cell. A row is copied as a header
    /// line of column names plus the row, tab-separated (as in table tabs).
    fn copy_result(&mut self, whole_row: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = &self.result else { return };
        let d = result.read(cx).delegate();
        let Some((row, col)) = d.menu_target else { return };
        let rows = d.picks.targets(row);
        let text = if whole_row {
            d.tsv(&rows)
        } else {
            d.rows.rows.get(row).and_then(|r| r.get(col)?.to_text()).unwrap_or_default()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if whole_row {
            crate::ui::notify_ok(if rows.len() == 1 { "Copied row".into() } else { format!("Copied {} rows", rows.len()) }, window, cx);
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &self.running {
            c.cancel();
        }
        cx.notify();
    }

    fn toggle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(console) = self.console.clone() else { return };
        let next = if self.mode == TxMode::AutoCommit { TxMode::Manual } else { TxMode::AutoCommit };
        let reply = console.set_mode(next);
        cx.spawn_in(window, async move |this, cx| {
            let r = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match r {
                    Ok(()) => this.mode = next,
                    Err(e) => crate::ui::notify_error(&e, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Formatting preferences. They live here only, not in Settings.
    fn format_menu(cx: &mut App) -> crate::mac_menu::Menu {
        use crate::ui::{CAPITALIZE_KEYWORDS, FORMAT_ON_RUN, SQL_EXPANDED, flag, set_flag};
        let (on_run, expanded, caps) = (flag(FORMAT_ON_RUN, true, cx), flag(SQL_EXPANDED, false, cx), flag(CAPITALIZE_KEYWORDS, true, cx));
        crate::mac_menu::Menu::new()
            .item("Format SQL When Running", move |_, cx| set_flag(FORMAT_ON_RUN, !on_run, cx))
            .checked(on_run)
            .item("Capitalize Keywords as You Type", move |_, cx| set_flag(CAPITALIZE_KEYWORDS, !caps, cx))
            .checked(caps)
            .separator()
            .label("Layout")
            .item("Compact", |_, cx| set_flag(SQL_EXPANDED, false, cx))
            .checked(!expanded)
            .item("Expanded", |_, cx| set_flag(SQL_EXPANDED, true, cx))
            .checked(expanded)
    }

    fn format_button(&self) -> Button {
        Button::new("format-menu").small().ghost().label("Format").dropdown_caret(true).tooltip("How SQL is laid out").on_click(|ev: &ClickEvent, window, cx| {
            let menu = Self::format_menu(cx);
            let at = ev.position();
            window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
        })
    }

    /// Auto-commit or manual commit, each with what it means.
    fn mode_menu(&self, cx: &mut Context<Self>) -> crate::mac_menu::Menu {
        let auto = self.mode == TxMode::AutoCommit;
        let tab = cx.entity().downgrade();
        let pick = |want: bool| {
            let tab = tab.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = tab.update(cx, |t, cx| {
                    if (t.mode == TxMode::AutoCommit) != want {
                        t.toggle_mode(window, cx);
                    }
                });
            }
        };
        crate::mac_menu::Menu::new()
            .item("Auto-commit", pick(true))
            .checked(auto)
            .note("Each statement is saved as it runs")
            .separator()
            .item("Manual commit", pick(false))
            .checked(!auto)
            .note("Commit or roll back when you're done")
    }

    fn mode_button(&self, ready: bool, cx: &mut Context<Self>) -> Button {
        let auto = self.mode == TxMode::AutoCommit;
        let tab = cx.entity().downgrade();
        Button::new("mode-menu")
            .small()
            .ghost()
            .label(if auto { "Auto-commit" } else { "Manual commit" })
            .dropdown_caret(true)
            .disabled(!ready)
            .tooltip(if auto { "Each statement is saved as soon as it runs" } else { "Statements wait in a transaction until you commit or roll back" })
            .on_click(move |ev: &ClickEvent, window, cx| {
                let Ok(menu) = tab.update(cx, |t, cx| t.mode_menu(cx)) else { return };
                let at = ev.position();
                window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
            })
    }

    fn end_tx(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(console) = self.console.clone() else { return };
        let reply = console.end_tx(commit);
        cx.spawn_in(window, async move |this, cx| {
            let r = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match r {
                    Ok(s) => this.tx = s,
                    Err(e) => crate::ui::notify_error(&e, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Focusable for QueryTab {
    /// The editor: activating the tab (opening it, switching to it) puts the cursor
    /// there. Tab-level actions (⌘↵, ⌘.) still arrive, since the editor is inside the
    /// tab's tracked root.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl Render for QueryTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editor.read(cx).focus_handle(cx).is_focused(window) {
            crate::trace_once("query editor focused");
        }
        let theme = cx.theme();
        let (border, muted, danger, warn, bar) = (theme.border, theme.muted_foreground, theme.danger, theme.warning, theme.status_bar);
        let ready = self.console.is_some();
        // Busy only once a run has taken a while (see `started`).
        let running = self.running.is_some() && self.started.elapsed() >= crate::grid::QUIET;
        let sql = crate::ui::with_line_select("sql-lines", &self.editor, Editor::new(&self.editor).h_full().bordered(false), window, cx).h_full();
        let toolbar = h_flex()
            .flex_none()
            .gap_2()
            .px_3()
            // As tall as a table's filter bar.
            .h(px(41.))
            .border_b_1()
            .border_color(border)
            // The name is on the tab: here only while it is changed.
            .when(self.editing_title, |h| {
                h.child(
                    div()
                        .w(px(240.))
                        // Esc puts the old name back.
                        .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                            this.finish_title(false, window, cx);
                            this.editor.update(cx, |s, cx| s.focus(window, cx));
                            cx.stop_propagation();
                        }))
                        .child(Input::new(&self.title_input).small()),
                )
            })
            .child(crate::ui::with_hint(
                Button::new("run")
                    .small()
                    .primary()
                    .label(if self.picked_sql(cx).is_some() { "Run Selection" } else { "Run" })
                    .tooltip_with_action("Run all of it, or what is selected", &crate::Run, None)
                    .disabled(!ready)
                    .loading(running)
                    .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
                "⌘↩",
                cx,
            ))
            .child(
                Button::new("save-query")
                    .small()
                    .outline()
                    .label("Save")
                    .tooltip_with_action("Save query", &crate::SaveQuery, Some("QueryTab"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::SaveQuery), cx)),
            )
            .when(running, |t| t.child(Button::new("cancel").small().danger().label("Cancel").tooltip_with_action("Cancel query", &crate::CancelQuery, None).on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))))
            .child(div().flex_1())
            .when(self.tx != TxStatus::Idle, |t| {
                t.child(div().text_xs().text_color(warn).child(if self.tx == TxStatus::Failed { "Transaction failed" } else { "In transaction" }))
                    .child(Button::new("commit-tx").small().label("Commit").on_click(cx.listener(|this, _, window, cx| this.end_tx(true, window, cx))))
                    .child(Button::new("rollback-tx").small().label("Rollback").on_click(cx.listener(|this, _, window, cx| this.end_tx(false, window, cx))))
            })
            // Formatting preferences, in a menu:
            // set once and left alone, so they don't need a place on the toolbar.
            .child(self.format_button())
            // The commit mode stays in sight: it decides whether what runs is saved
            // at once. Its label says which mode is on, a menu switches.
            .when(!self.read_only, |t| t.child(self.mode_button(ready, cx)));
        // The error is in the results' place then, so the bar doesn't repeat it.
        let failed_here = self.result.is_none() && self.failure.is_some();
        let bottom_bar = h_flex()
            .flex_none()
            .items_start()
            .gap_3()
            .pr_3()
            .border_t_1()
            .border_color(border)
            .bg(bar)
            .text_sm()
            .child(
                v_flex()
                    .id("messages")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(140.))
                    .min_h(px(43.))
                    .justify_center()
                    .overflow_y_scroll()
                    .pl_3()
                    .py_2()
                    .gap_0p5()
                    // One line each beside the find box, so the bar stays as low as it was.
                            .children(self.messages.iter().filter(|m| !(m.error && failed_here)).map(|m| div().when(self.find.is_some(), |d| d.truncate()).text_color(if m.error { danger } else { muted }).child(m.text.clone()))),
            )
            .child(
                h_flex()
                    .flex_none()
                    .h(px(43.))
                    .gap_3()
                            .children(self.find.as_ref().map(|(input, _)| {
                                let typed = !input.read(cx).value().trim().is_empty();
                                let count = match self.found.len() {
                                    0 if typed => "None".to_string(),
                                    0 => String::new(),
                                    n => format!("{} of {}", group_thousands(self.found_at + 1), group_thousands(n)),
                                };
                                h_flex()
                                    .gap_1()
                                    .child(div().mr_1().text_xs().text_color(muted).child(count))
                                    .child(div().w(px(190.)).child(Input::new(input).small()))
                                    .child(Button::new("find-prev").small().ghost().icon(Icon::new(gpui_kit::assets::IconName::ChevronUp)).tooltip("Previous (⇧↩)").on_click(cx.listener(|this, _, _, cx| this.find_next(-1, cx))))
                                    .child(Button::new("find-next").small().ghost().icon(Icon::new(gpui_kit::assets::IconName::ChevronDown)).tooltip("Next (↩)").on_click(cx.listener(|this, _, _, cx| this.find_next(1, cx))))
                                    .child(Button::new("find-close").small().ghost().icon(Icon::new(gpui_kit::assets::IconName::Close)).tooltip("Done (Esc)").on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))))
                            }))
                            // The way to the results from the SQL, while it has the keyboard.
                            .when(self.result.is_some() && self.editor.read(cx).focus_handle(cx).is_focused(window), |h| {
                        h.child(div().text_xs().text_color(muted).child("⌥⌘↓ to the results"))
                    })
                    // Bottom right, as in a table tab. Always there (disabled until a
                    // result arrives), so nothing shifts.
                    .child({
                        let this = cx.entity().downgrade();
                        crate::save_export::button(
                            "export-result",
                            "Save the result rows to a file",
                            self.picked(cx),
                            self.result.is_none(),
                            self.export_scope(cx),
                            std::rc::Rc::new(move |format, window, cx| {
                                let _ = this.update(cx, |t, cx| t.export(format, window, cx));
                            }),
                        )
                    }),
            );
        let grid = match &self.result {
            Some(r) => div()
                .size_full()
                // Space: Quick Look, as in a table tab.
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    let m = &ev.keystroke.modifiers;
                    if ev.keystroke.key == "space" && !(m.platform || m.control || m.alt || m.shift) {
                        cx.stop_propagation();
                        this.quick_look(window, cx);
                    }
                }))
                .child(gpui_kit::base::FocusableExt::focus_ring(DataTable::new(r).stripe(false).bordered(false).small(), false).header_row_height(px(RESULT_HEADER_H)))
                .into_any_element(),
            None if let Some(f) = &self.failure => {
                let (line, character) = (f.line, f.character);
                v_flex()
                    .id("query-failed")
                    .size_full()
                    .overflow_y_scroll()
                    .p_3()
                    .child(crate::ui::error_box(
                        f.message.clone(),
                        f.hint.clone(),
                        Some(Button::new("go-to-line").small().outline().label(format!("Go to Line {line}")).on_click(cx.listener(move |this, _, window, cx| this.go_to_line(line, character, window, cx)))),
                        cx,
                    ))
                    .into_any_element()
            }
            None if let Some(e) = &self.connect_error => div().size_full().p_3().child(crate::ui::error_box(e.message.clone(), None, None, cx)).into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(match ready {
                    _ if self.messages.iter().any(|m| m.error) => "The query failed. What went wrong is below.",
                    true if !self.messages.is_empty() => "This run returned no rows.",
                    true => "No results yet",
                    false => "Connecting…",
                })
                .into_any_element(),
        };
        // The bar goes with the grid, the record beside both, as in a table tab.
        let main = v_flex().size_full().child(div().flex_1().min_h_0().child(grid)).child(bottom_bar);
        let results = if self.record_toggle() == Some(true) {
            if self.picked(cx) > 0 {
                self.open_picked(window, cx);
            }
            let record = match &self.record {
                Some(record) => self.render_record(record, cx).into_any_element(),
                None => self.render_no_row(cx).into_any_element(),
            };
            h_resizable("result-record-split")
                .with_state(&self.split)
                .child(resizable_panel().size_range(px(480.)..Pixels::MAX).child(main))
                .child(resizable_panel().size(px(340.)).size_range(px(240.)..px(900.)).child(record))
                .into_any_element()
        } else {
            main.into_any_element()
        };
        v_flex()
            .track_focus(&self.focus)
            .key_context("QueryTab")
            .size_full()
            .on_action(cx.listener(|this, _: &Run, window, cx| this.run(window, cx)))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &crate::Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &crate::EditCell, window, cx| this.focus_record(window, cx)))
            .on_action(cx.listener(|this, _: &crate::ExportCsv, window, cx| this.export(ExportFormat::Csv, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ExportJson, window, cx| this.export(ExportFormat::Json, window, cx)))
            .on_action(cx.listener(|this, _: &crate::CopyValue, window, cx| this.copy_result(false, window, cx)))
            // ⌘C (Edit › Copy) in the results: the current cell, or
            // the picked rows. The SQL editor handles its own, so this only runs from the results.
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Copy, window, cx| {
                let Some(result) = this.result.clone() else { return };
                result.update(cx, |s, _| {
                    let row = s.selected_row();
                    let d = s.delegate_mut();
                    d.menu_target = d.picks.multi.first().copied().or(row).map(|r| (r, d.cursor_col));
                });
                this.copy_result(this.picked(cx) > 0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::CopyRow, window, cx| this.copy_result(true, window, cx)))
            // Esc in the editor with nothing to dismiss (the editor passes it on): the
            // keyboard to the results, or the tab itself.
            // Esc in the record: back to the results (before its read-only field takes it).
            .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                if this.record_focused(window, cx) {
                    // After the key is done with: the field would keep the keyboard.
                    cx.defer_in(window, |this, window, cx| {
                        this.focus_results(window, cx);
                    });
                } else if this.find.as_ref().is_some_and(|(i, _)| i.read(cx).focus_handle(cx).is_focused(window)) {
                    cx.defer_in(window, |this, window, cx| this.close_find(window, cx));
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| {
                if !this.editor.read(cx).focus_handle(cx).is_focused(window) {
                    return;
                }
                if !this.focus_results(window, cx) {
                    this.focus.focus(window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleRecord, window, cx| this.toggle_record(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::FirstRow, window, cx| this.jump_row(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::LastRow, window, cx| this.jump_row(true, window, cx)))
            .on_action(cx.listener(|this, _: &crate::CellLeft, window, cx| this.move_col(-1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::CellRight, window, cx| this.move_col(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::FirstColumn, window, cx| this.move_col(isize::MIN, window, cx)))
            .on_action(cx.listener(|this, _: &crate::LastColumn, window, cx| this.move_col(isize::MAX, window, cx)))
            // Esc in the results: first back to one row, then up to the SQL.
            .on_action(cx.listener(|this, _: &crate::LeaveResults, window, cx| {
                if this.picked(cx) > 0 { this.unpick(cx) } else { this.focus_sql(window, cx) }
            }))
            .on_action(cx.listener(|this, _: &crate::ExtendUp, _, cx| this.extend_rows(-1, cx)))
            .on_action(cx.listener(|this, _: &crate::ExtendDown, _, cx| this.extend_rows(1, cx)))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::SelectAll, _, cx| {
                if let Some(r) = &this.result {
                    r.update(cx, crate::grid::pick_all);
                }
                cx.notify();
            }))
            .capture_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectUp, window, cx| this.step_from_picks(-1, window, cx)))
            .capture_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectDown, window, cx| this.step_from_picks(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ToggleRecordJson, window, cx| this.toggle_record(true, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ViewRecord, window, cx| this.view_record(false, window, cx)))
            .on_action(cx.listener(|this, _: &crate::ViewRecordJson, window, cx| this.view_record(true, window, cx)))
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("query-split")
                        .with_state(&self.editor_split)
                        .child(resizable_panel().size(px(260.)).child(v_flex().size_full().child(div().flex_1().min_h_0().p_1().child(sql))))
                        .child(resizable_panel().child(results)),
                ),
            )
    }
}

/// Height of the results' header row, and of the record's header beside it, so
/// their bottom edges are one line.
const RESULT_HEADER_H: f32 = 30.;

fn record_header(cx: &App) -> Div {
    h_flex().px_3().h(px(RESULT_HEADER_H)).flex_none().justify_between().border_b_1().border_color(cx.theme().border)
}

#[cfg(test)]
mod tests {
    use super::{character_of, word_at};

    #[test]
    fn an_error_marks_the_word_it_is_about() {
        let sql = "SELECT å\n FORM \"my table\" , x";
        let word = |what: &str| word_at(sql, sql.find(what).unwrap()).map(|r| &sql[r]);
        assert_eq!(word("FORM"), Some("FORM"));
        assert_eq!(word("\"my"), Some("\"my table\""));
        assert_eq!(word(","), Some(","));
        assert_eq!(word("å"), Some("å"));
        assert_eq!((word("\n"), word_at(sql, sql.len())), (None, None));
        assert_eq!(character_of(sql, sql.find("FORM").unwrap()), 1);
        assert_eq!(character_of(sql, sql.find('\n').unwrap()), 8);
    }
}
