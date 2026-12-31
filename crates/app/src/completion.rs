//! SQL autocomplete for the query editor.
//!
//! [`analyze`] and [`suggest`] are pure: they look at the statement around the cursor,
//! work out what kind of name belongs there (a table after FROM/JOIN, a column after
//! `alias.`, anything otherwise) and rank candidates from a [`Catalog`].
//! [`SqlCompletionProvider`] adapts them to the editor: it loads the table list once
//! and fetches column lists only for tables a statement mentions, caching them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use db::{RelationKind, Session, TableDetail, TableRef};
use gpui_kit::component::input::CompletionProvider;
use gpui_kit::component::{Rope, RopeExt as _};
use gpui_kit::{App, Task, Window};
use lsp_types::{CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, Range as LspRange, TextEdit};

// ---------------------------------------------------------------- catalog

#[derive(Clone, Debug)]
pub struct TableEntry {
    pub table: TableRef,
    /// `orders`, or `audit.events` outside the default schema.
    pub label: String,
    pub is_view: bool,
}

#[derive(Clone, Debug)]
pub struct ColumnEntry {
    pub name: String,
    pub type_name: String,
    /// Enum values, in their defined order (empty when not an enum).
    pub values: Vec<String>,
}

#[derive(Default, Debug)]
pub struct Catalog {
    pub tables: Vec<TableEntry>,
    pub columns: HashMap<TableRef, Vec<ColumnEntry>>,
}

impl Catalog {
    /// Resolve `name` or `schema.name` (case-insensitive) to a table.
    fn resolve(&self, text: &str) -> Option<&TableEntry> {
        let (schema, name) = match text.rsplit_once('.') {
            Some((s, n)) => (Some(s), n),
            None => (None, text),
        };
        let matches = |e: &&TableEntry| {
            e.table.name.eq_ignore_ascii_case(name)
                && schema.is_none_or(|s| e.table.schema.as_deref().is_some_and(|es| es.eq_ignore_ascii_case(s)))
        };
        // Prefer the default schema when the name is ambiguous.
        self.tables
            .iter()
            .filter(matches)
            .min_by_key(|e| !matches!(e.table.schema.as_deref(), None | Some("public")))
    }

    fn schemas(&self) -> HashSet<&str> {
        self.tables.iter().filter_map(|t| t.table.schema.as_deref()).collect()
    }
}

// ---------------------------------------------------------------- analysis

#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    /// After FROM / JOIN / UPDATE / INTO / TABLE, or a comma in a FROM list.
    Tables,
    /// After `qualifier.`: columns of that table/alias, or tables of that schema.
    Qualified(String),
    /// Anywhere else: columns of the statement's tables first, then keywords.
    Any,
    /// Inside a string compared to a column (`status = '`, `status IN ('a', '`):
    /// that column's enum values.
    Value { qualifier: Option<String>, column: String },
    /// Inside a comment or an unrelated string: nothing.
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    /// Byte range of the partial word being completed (replaced on accept).
    pub prefix: Range<usize>,
    pub want: Want,
    /// Tables named in the statement: (table text, alias).
    pub referenced: Vec<(String, Option<String>)>,
    /// True when the text right after the cursor already closes the string.
    pub closed: bool,
}

impl Analysis {
    pub fn prefix_text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.prefix.clone()]
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Dot,
    Comma,
    Other,
}

/// Identifiers (quotes removed), dots and commas; strings, comments and numbers are
/// skipped or reduced to `Other`.
fn tokenize(s: &str) -> Vec<Tok> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && !b[i..].starts_with(b"*/") {
                i += 1;
            }
            i += 2;
        } else if c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != b'\'' {
                i += 1;
            }
            i += 1;
            out.push(Tok::Other);
        } else if c == b'"' || c == b'`' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != c {
                i += 1;
            }
            out.push(Tok::Ident(s[start..i.min(s.len())].to_owned()));
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(Tok::Ident(s[start..i].to_owned()));
        } else if c == b'.' {
            out.push(Tok::Dot);
            i += 1;
        } else if c == b',' {
            out.push(Tok::Comma);
            i += 1;
        } else {
            out.push(Tok::Other);
            i += 1;
        }
    }
    out
}

fn is_kw(t: &Tok, kws: &[&str]) -> bool {
    matches!(t, Tok::Ident(s) if kws.iter().any(|k| s.eq_ignore_ascii_case(k)))
}

const TABLE_INTRO: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE"];
/// Words that end a FROM list or can't be an alias.
const CLAUSE: &[&str] = &[
    "WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "ON", "USING", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER", "FULL",
    "CROSS", "NATURAL", "SET", "VALUES", "RETURNING", "UNION", "EXCEPT", "INTERSECT", "WINDOW", "SELECT", "AS", "FROM", "LATERAL",
];

/// Walk tokens collecting `FROM a [AS] x, b JOIN c y` references. Returns them and
/// whether the token stream ends inside a FROM list (so a trailing comma means
/// "another table").
fn references(toks: &[Tok]) -> (Vec<(String, Option<String>)>, bool) {
    let mut refs = Vec::new();
    let mut in_from = false;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let starts_table = is_kw(t, TABLE_INTRO) || (in_from && toks.get(i) == Some(&Tok::Comma));
        if starts_table {
            in_from = is_kw(t, &["FROM"]) || (in_from && *t == Tok::Comma);
            // table name: ident (. ident)?
            let mut j = i + 1;
            if let Some(Tok::Ident(first)) = toks.get(j).filter(|t| !is_kw(t, CLAUSE)) {
                let mut name = first.clone();
                j += 1;
                if toks.get(j) == Some(&Tok::Dot)
                    && let Some(Tok::Ident(second)) = toks.get(j + 1)
                {
                    name = format!("{name}.{second}");
                    j += 2;
                }
                if is_kw(toks.get(j).unwrap_or(&Tok::Other), &["AS"]) {
                    j += 1;
                }
                let alias = match toks.get(j) {
                    Some(Tok::Ident(a)) if !is_kw(&toks[j], CLAUSE) => {
                        j += 1;
                        Some(a.clone())
                    }
                    _ => None,
                };
                refs.push((name, alias));
                i = j;
                continue;
            }
        } else if is_kw(t, CLAUSE) && !is_kw(t, &["AS", "LATERAL"]) {
            in_from = false;
        }
        i += 1;
    }
    (refs, in_from)
}

enum Lex {
    Code,
    /// Inside a single-quoted string that opened at this byte.
    Str(usize),
    Comment,
}

/// Lexical state at `offset`, scanning from `start`.
fn lex_state(sql: &str, start: usize, offset: usize) -> Lex {
    let b = sql.as_bytes();
    let mut i = start;
    while i < offset {
        match b[i] {
            b'\'' => {
                let open = i;
                i += 1;
                loop {
                    if i >= offset {
                        return Lex::Str(open);
                    }
                    if b[i] == b'\'' {
                        if i + 1 < offset && b[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < offset && b[i] != b'"' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < offset && b[i] != b'\n' {
                    i += 1;
                }
                if i >= offset {
                    return Lex::Comment;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => match sql[i + 2..offset].find("*/") {
                Some(end) => i += end + 4,
                None => return Lex::Comment,
            },
            _ => i += 1,
        }
    }
    Lex::Code
}

/// The (qualifier, column) at the end of `text`: `status`, `o.status`, `"Status"`.
fn trailing_column(text: &str) -> Option<(Option<String>, String)> {
    fn trailing_ident(t: &str) -> Option<(String, &str)> {
        if let Some(rest) = t.strip_suffix('"') {
            let start = rest.rfind('"')?;
            return Some((rest[start + 1..].to_owned(), &rest[..start]));
        }
        let start = t.rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).map_or(0, |i| i + 1);
        (start < t.len()).then(|| (t[start..].to_owned(), &t[..start]))
    }
    let (column, rest) = trailing_ident(text.trim_end())?;
    let qualifier = rest.strip_suffix('.').and_then(trailing_ident).map(|(q, _)| q);
    Some((qualifier, column))
}

/// Which column a string literal opening at `quote` is compared to: `col = '`,
/// `col <> '`, `col != '`, `col [NOT] IN ('a', '`.
fn value_target(sql: &str, stmt_start: usize, quote: usize) -> Option<(Option<String>, String)> {
    let mut before = sql[stmt_start..quote].trim_end();
    for op in ["<>", "!=", "="] {
        if let Some(rest) = before.strip_suffix(op) {
            return trailing_column(rest);
        }
    }
    // An IN list: skip earlier 'values', then "(", "IN", optional "NOT".
    while let Some(rest) = before.strip_suffix(',') {
        let rest = rest.trim_end().strip_suffix('\'')?;
        let mut j = rest.len();
        loop {
            let open = rest[..j].rfind('\'')?;
            // '' inside a literal is an escaped quote: keep going left.
            if open > 0 && rest.as_bytes()[open - 1] == b'\'' {
                j = open - 1;
                continue;
            }
            before = rest[..open].trim_end();
            break;
        }
    }
    let rest = before.strip_suffix('(')?.trim_end();
    let upper = rest.to_ascii_uppercase();
    let rest = if upper.ends_with(" IN") || upper.ends_with("\nIN") || upper.ends_with("\tIN") { &rest[..rest.len() - 2] } else { return None };
    let rest = rest.trim_end();
    let rest = if rest.to_ascii_uppercase().ends_with(" NOT") { &rest[..rest.len() - 3] } else { rest };
    trailing_column(rest)
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// What belongs at `offset` in `sql`.
pub fn analyze(sql: &str, offset: usize) -> Analysis {
    let mut offset = offset.min(sql.len());
    while !sql.is_char_boundary(offset) {
        offset -= 1;
    }
    let stmt_start = sql[..offset].rfind(';').map_or(0, |i| i + 1);
    let stmt_end = sql[offset..].find(';').map_or(sql.len(), |i| offset + i);
    let closed = sql[offset..].starts_with('\'');
    match lex_state(sql, stmt_start, offset) {
        Lex::Comment => return Analysis { prefix: offset..offset, want: Want::Nothing, referenced: vec![], closed },
        Lex::Str(quote) => {
            let mut whole = tokenize(&sql[stmt_start..quote]);
            whole.extend(tokenize(&sql[offset..stmt_end]));
            let (referenced, _) = references(&whole);
            let want = match value_target(sql, stmt_start, quote) {
                Some((qualifier, column)) => Want::Value { qualifier, column },
                None => Want::Nothing,
            };
            return Analysis { prefix: quote + 1..offset, want, referenced, closed };
        }
        Lex::Code => {}
    }
    let b = sql.as_bytes();
    let mut p = offset;
    while p > stmt_start && is_word_byte(b[p - 1]) {
        p -= 1;
    }
    let prefix = p..offset;

    let before = tokenize(&sql[stmt_start..p]);
    let mut whole = before.clone();
    whole.extend(tokenize(&sql[offset..stmt_end]));
    let (referenced, _) = references(&whole);

    let want = if before.last() == Some(&Tok::Dot) {
        match before.get(before.len().wrapping_sub(2)) {
            Some(Tok::Ident(q)) => Want::Qualified(q.clone()),
            _ => Want::Any,
        }
    } else {
        let (_, in_from) = references(&before);
        match before.last() {
            Some(t) if is_kw(t, TABLE_INTRO) => Want::Tables,
            Some(Tok::Comma) if in_from => Want::Tables,
            _ => Want::Any,
        }
    };
    Analysis { prefix, want, referenced, closed }
}

/// Tables whose columns the suggestions need.
pub fn tables_needed(catalog: &Catalog, a: &Analysis) -> Vec<TableRef> {
    let mut names: Vec<&str> = match &a.want {
        Want::Tables | Want::Nothing => vec![],
        Want::Value { qualifier: Some(q), .. } => {
            let via_alias = a.referenced.iter().find(|(_, alias)| alias.as_deref().is_some_and(|al| al.eq_ignore_ascii_case(q)));
            vec![via_alias.map_or(q.as_str(), |(t, _)| t.as_str())]
        }
        Want::Value { qualifier: None, .. } => a.referenced.iter().map(|(t, _)| t.as_str()).collect(),
        Want::Qualified(q) => {
            let via_alias = a.referenced.iter().find(|(_, alias)| alias.as_deref().is_some_and(|al| al.eq_ignore_ascii_case(q)));
            vec![via_alias.map_or(q.as_str(), |(t, _)| t.as_str())]
        }
        Want::Any => a.referenced.iter().map(|(t, _)| t.as_str()).collect(),
    };
    names.dedup();
    names.into_iter().filter_map(|n| catalog.resolve(n)).map(|e| e.table.clone()).collect()
}

// ---------------------------------------------------------------- suggestions

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Value,
    Column,
    Table,
    Keyword,
    Function,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub insert: String,
    pub detail: String,
    pub kind: Kind,
}

const KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "NULL", "IS", "IN", "LIKE", "ILIKE", "BETWEEN", "EXISTS", "DISTINCT", "AS", "JOIN",
    "LEFT JOIN", "INNER JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "ON", "USING", "GROUP BY", "ORDER BY", "HAVING", "LIMIT",
    "OFFSET", "ASC", "DESC", "NULLS FIRST", "NULLS LAST", "UNION", "UNION ALL", "EXCEPT", "INTERSECT", "WITH", "CASE", "WHEN",
    "THEN", "ELSE", "END", "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "RETURNING", "CREATE TABLE", "CREATE INDEX",
    "CREATE VIEW", "ALTER TABLE", "ADD COLUMN", "DROP TABLE", "DROP INDEX", "PRIMARY KEY", "FOREIGN KEY", "REFERENCES", "DEFAULT",
    "BEGIN", "COMMIT", "ROLLBACK", "EXPLAIN", "ANALYZE", "TRUE", "FALSE",
];

const FUNCTIONS: &[&str] = &[
    "count", "sum", "avg", "min", "max", "coalesce", "nullif", "lower", "upper", "length", "substr", "replace", "trim", "round",
    "abs", "now", "date", "cast", "string_agg", "array_agg", "json_extract", "date_trunc", "extract", "group_concat",
];

/// Quote an identifier unless it is plain lower-case.
fn quote_ident(name: &str) -> String {
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain { name.to_owned() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// Lower-case function names when the user types in lower case.
fn match_case(word: &str, prefix: &str, default_upper: bool) -> String {
    let upper = if prefix.is_empty() { default_upper } else { prefix.chars().any(|c| c.is_ascii_uppercase()) };
    if upper { word.to_uppercase() } else { word.to_lowercase() }
}

/// 0 = prefix match, 1 = word-start match ("id" in "customer_id"), 2 = contains
/// (3+ characters, so short prefixes stay precise).
fn match_rank(label: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    let (l, p) = (label.to_lowercase(), prefix.to_lowercase());
    if l.starts_with(&p) {
        Some(0)
    } else if l.split(['_', '.', ' ']).any(|w| w.starts_with(&p)) {
        Some(1)
    } else if p.len() >= 3 && l.contains(&p) {
        Some(2)
    } else {
        None
    }
}

/// Enum values for a `Want::Value` position, in their defined order.
fn suggest_values(catalog: &Catalog, a: &Analysis, sql: &str, qualifier: Option<&str>, column: &str) -> Vec<Suggestion> {
    let prefix = a.prefix_text(sql).to_lowercase();
    let tables: Vec<&str> = match qualifier {
        Some(q) => vec![
            a.referenced.iter().find(|(_, al)| al.as_deref().is_some_and(|al| al.eq_ignore_ascii_case(q))).map_or(q, |(t, _)| t.as_str()),
        ],
        None => a.referenced.iter().map(|(t, _)| t.as_str()).collect(),
    };
    let entry = tables
        .into_iter()
        .filter_map(|t| catalog.resolve(t))
        .filter_map(|t| catalog.columns.get(&t.table).map(|cols| (t, cols)))
        .find_map(|(t, cols)| cols.iter().find(|c| c.name.eq_ignore_ascii_case(column) && !c.values.is_empty()).map(|c| (t, c)));
    let Some((table, col)) = entry else { return vec![] };
    let close = if a.closed { "" } else { "'" };
    col.values
        .iter()
        .filter(|v| v.to_lowercase().starts_with(&prefix))
        .map(|v| Suggestion {
            label: v.clone(),
            insert: format!("{}{close}", v.replace('\'', "''")),
            detail: format!("{} · {}.{}", col.type_name, table.table.name, col.name),
            kind: Kind::Value,
        })
        .collect()
}

pub fn suggest(catalog: &Catalog, a: &Analysis, sql: &str) -> Vec<Suggestion> {
    match &a.want {
        Want::Nothing => return vec![],
        Want::Value { qualifier, column } => return suggest_values(catalog, a, sql, qualifier.as_deref(), column),
        _ => {}
    }
    let prefix = a.prefix_text(sql);
    let mut out: Vec<(u8, u8, Suggestion)> = Vec::new();
    let mut push = |priority: u8, s: Suggestion| {
        if let Some(r) = match_rank(&s.label, prefix) {
            out.push((r, priority, s));
        }
    };
    let tables = |push: &mut dyn FnMut(u8, Suggestion), priority: u8, schema: Option<&str>| {
        for t in &catalog.tables {
            if schema.is_some_and(|s| !t.table.schema.as_deref().is_some_and(|ts| ts.eq_ignore_ascii_case(s))) {
                continue;
            }
            let label = if schema.is_some() { t.table.name.clone() } else { t.label.clone() };
            let insert = label.split('.').map(quote_ident).collect::<Vec<_>>().join(".");
            push(priority, Suggestion { label, insert, detail: (if t.is_view { "view" } else { "table" }).into(), kind: Kind::Table });
        }
    };
    let columns_of = |push: &mut dyn FnMut(u8, Suggestion), priority: u8, table: &TableRef| {
        for c in catalog.columns.get(table).into_iter().flatten() {
            push(priority, Suggestion { label: c.name.clone(), insert: quote_ident(&c.name), detail: format!("{} · {}", c.type_name, table.name), kind: Kind::Column });
        }
    };
    match &a.want {
        Want::Tables => tables(&mut push, 0, None),
        Want::Qualified(q) => {
            let target = a
                .referenced
                .iter()
                .find(|(_, alias)| alias.as_deref().is_some_and(|al| al.eq_ignore_ascii_case(q)))
                .map_or(q.as_str(), |(t, _)| t.as_str());
            if let Some(entry) = catalog.resolve(target) {
                columns_of(&mut push, 0, &entry.table);
            } else if catalog.schemas().iter().any(|s| s.eq_ignore_ascii_case(q)) {
                tables(&mut push, 0, Some(q));
            }
        }
        Want::Any => {
            let mut seen = HashSet::new();
            for (t, _) in &a.referenced {
                if let Some(entry) = catalog.resolve(t)
                    && seen.insert(entry.table.clone())
                {
                    columns_of(&mut push, 0, &entry.table);
                }
            }
            for k in KEYWORDS {
                // (Want::Value / Nothing returned above.)
                push(1, Suggestion { label: k.to_string(), insert: k.to_string(), detail: "keyword".into(), kind: Kind::Keyword });
            }
            for f in FUNCTIONS {
                push(2, Suggestion { label: f.to_string(), insert: format!("{}(", match_case(f, prefix, false)), detail: "function".into(), kind: Kind::Function });
            }
            tables(&mut push, 3, None);
        }
        Want::Value { .. } | Want::Nothing => {}
    }
    // Typed something: best match first (shorter labels win ties). Nothing typed yet:
    // keep the natural order (columns as the table defines them).
    if !prefix.is_empty() {
        out.sort_by(|a, b| (a.0, a.1, a.2.label.len(), &a.2.label).cmp(&(b.0, b.1, b.2.label.len(), &b.2.label)));
    } else {
        out.sort_by_key(|x| x.1);
    }
    // The same column name from two tables: keep the first.
    let mut labels = HashSet::new();
    out.into_iter().map(|(_, _, s)| s).filter(|s| labels.insert((s.label.clone(), s.kind))).take(200).collect()
}

// ---------------------------------------------------------------- editor glue

/// Call on every change of a SQL editor: when one character was just typed and it
/// ended a keyword ("select "), capitalize the keyword ("SELECT "). `last_len` is the
/// text length at the previous change, so pasted or loaded SQL keeps its case. The
/// change is its own undo step, so ⌘Z restores what was typed.
pub fn capitalize_typed_keyword(editor: &gpui_kit::Entity<gpui_kit::component::input::EditorState>, last_len: &mut usize, window: &mut Window, cx: &mut App) {
    let (text, cursor, selection) = {
        let s = editor.read(cx);
        (s.value().to_string(), s.cursor(), s.selected_range())
    };
    // One typed character, or two when the editor auto-closes a bracket or quote.
    let typed_one = matches!(text.len().checked_sub(*last_len), Some(1 | 2)) && selection.is_empty();
    *last_len = text.len();
    if !typed_one || !crate::ui::flag(crate::ui::CAPITALIZE_KEYWORDS, true, cx) {
        return;
    }
    let Some((range, caps)) = db::keyword_to_capitalize(&text, cursor) else { return };
    let utf16 = |byte: usize| text[..byte].encode_utf16().count();
    let position = |byte: usize| {
        let line_start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
        gpui_kit::component::input::Position {
            line: text[..byte].matches('\n').count() as u32,
            character: text[line_start..byte].encode_utf16().count() as u32,
        }
    };
    editor.update(cx, |s, cx| {
        gpui_kit::EntityInputHandler::replace_text_in_range(s, Some(utf16(range.start)..utf16(range.end)), &caps, window, cx);
        s.set_cursor_position(position(cursor), window, cx);
    });
}

pub struct SqlCompletionProvider {
    session: Session,
    catalog: Rc<RefCell<Catalog>>,
    /// Text the editor's content is read after, e.g. `SELECT * FROM orders WHERE `
    /// for a table's filter, so its columns complete. Empty for the query editor.
    context: String,
}

impl SqlCompletionProvider {
    /// Loads the table list in the background; column lists load on first use.
    pub fn new(session: Session, cx: &mut App) -> Rc<Self> {
        Self::with_context(session, String::new(), cx)
    }

    /// For a filter box: completes the editor text as a WHERE clause on `table`.
    pub fn for_filter(session: Session, table: &TableRef, cx: &mut App) -> Rc<Self> {
        let context = format!("SELECT * FROM {} WHERE ", session.info().dialect.table(table));
        Self::with_context(session, context, cx)
    }

    fn with_context(session: Session, context: String, cx: &mut App) -> Rc<Self> {
        let catalog = Rc::new(RefCell::new(Catalog::default()));
        let reply = session.catalog();
        let target = catalog.clone();
        cx.spawn(async move |_| {
            if let Ok(schemas) = reply.await {
                let multi = schemas.len() > 1;
                target.borrow_mut().tables = schemas
                    .into_iter()
                    .flat_map(|s| s.relations)
                    .map(|r| {
                        let label = match r.table.schema.as_deref() {
                            Some(s) if multi && s != "public" => format!("{s}.{}", r.table.name),
                            _ => r.table.name.clone(),
                        };
                        TableEntry { label, is_view: r.kind != RelationKind::Table, table: r.table }
                    })
                    .collect();
            }
        })
        .detach();
        Rc::new(Self { session, catalog, context })
    }
}

fn columns(detail: &TableDetail) -> Vec<ColumnEntry> {
    detail
        .columns()
        .iter()
        .map(|c| ColumnEntry { name: c.name.clone(), type_name: c.type_name.clone(), values: c.enum_values.clone() })
        .collect()
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(&self, text: &Rope, offset: usize, _: CompletionContext, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<CompletionResponse>> {
        let shift = self.context.len();
        let sql = format!("{}{}", self.context, text);
        let analysis = analyze(&sql, offset + shift);
        crate::trace(&format!("completions at {offset}: {:?} prefix {:?}", analysis.want, analysis.prefix_text(&sql)));
        let missing: Vec<_> = {
            let cat = self.catalog.borrow();
            tables_needed(&cat, &analysis).into_iter().filter(|t| !cat.columns.contains_key(t)).collect()
        };
        let replies: Vec<_> = missing.into_iter().map(|t| (t.clone(), self.session.table(t))).collect();
        let catalog = self.catalog.clone();
        let rope = text.clone();
        cx.spawn(async move |_| {
            for (table, reply) in replies {
                if let Ok(detail) = reply.await {
                    let detail: Arc<TableDetail> = detail;
                    catalog.borrow_mut().columns.insert(table, columns(&detail));
                }
            }
            let (start, end) = (analysis.prefix.start.saturating_sub(shift), analysis.prefix.end.saturating_sub(shift));
            let range = LspRange { start: rope.offset_to_position(start), end: rope.offset_to_position(end) };
            let items = suggest(&catalog.borrow(), &analysis, &sql)
                .into_iter()
                .enumerate()
                .map(|(i, s)| CompletionItem {
                    label: s.label,
                    kind: Some(match s.kind {
                        Kind::Column => CompletionItemKind::FIELD,
                        Kind::Table => CompletionItemKind::CLASS,
                        Kind::Keyword => CompletionItemKind::KEYWORD,
                        Kind::Function => CompletionItemKind::FUNCTION,
                        Kind::Value => CompletionItemKind::ENUM_MEMBER,
                    }),
                    detail: Some(s.detail),
                    sort_text: Some(format!("{i:04}")),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text: s.insert })),
                    ..Default::default()
                })
                .collect();
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().last().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '.' || c == '\'')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let t = |schema: Option<&str>, name: &str| TableEntry {
            table: TableRef::new(schema, name),
            label: match schema {
                Some(s) if s != "public" => format!("{s}.{name}"),
                _ => name.to_owned(),
            },
            is_view: false,
        };
        let mut c = Catalog { tables: vec![t(Some("public"), "orders"), t(Some("public"), "customers"), t(Some("audit"), "events")], ..Default::default() };
        let cols = |names: &[&str]| {
            names
                .iter()
                .map(|n| ColumnEntry {
                    name: (*n).into(),
                    type_name: "text".into(),
                    values: if *n == "status" { vec!["pending".into(), "paid".into(), "shipped".into(), "it's odd".into()] } else { vec![] },
                })
                .collect()
        };
        c.columns.insert(TableRef::new(Some("public"), "orders"), cols(&["id", "customer_id", "status", "total"]));
        c.columns.insert(TableRef::new(Some("public"), "customers"), cols(&["id", "email", "Name"]));
        c
    }

    /// `|` marks the cursor.
    fn at(sql: &str) -> (String, Analysis) {
        let pos = sql.find('|').unwrap();
        let s = sql.replacen('|', "", 1);
        let a = analyze(&s, pos);
        (s, a)
    }

    fn labels(sql: &str) -> Vec<String> {
        let (s, a) = at(sql);
        suggest(&catalog(), &a, &s).into_iter().map(|x| x.label).collect()
    }

    #[test]
    fn tables_after_from_and_join() {
        assert_eq!(labels("select * from or|"), ["orders"]);
        assert_eq!(at("select * from orders o join |").1.want, Want::Tables);
        assert_eq!(at("select * from orders, |").1.want, Want::Tables);
        assert_eq!(at("select a, | from orders").1.want, Want::Any);
    }

    #[test]
    fn alias_dot_gives_that_tables_columns() {
        let sql = "select c.| from orders o join customers c on c.id = o.customer_id";
        assert_eq!(labels(sql), ["id", "email", "Name"], "table order when nothing is typed");
        assert_eq!(labels("select o.st| from orders as o"), ["status"]);
        assert_eq!(labels("select orders.to| from orders"), ["total"]);
    }

    #[test]
    fn any_position_prefers_statement_columns_then_keywords() {
        let l = labels("select * from orders where cus|");
        assert_eq!(l.first().map(String::as_str), Some("customer_id"));
        let l = labels("select * from orders where id = 1 gr|");
        assert_eq!(l.first().map(String::as_str), Some("GROUP BY"));
    }

    #[test]
    fn schema_qualified_tables_and_quoting() {
        assert_eq!(labels("select * from audit.|"), ["events"]);
        assert_eq!(labels("select * from ev|"), ["audit.events"]);
        let (s, a) = at("select n| from customers");
        let name = suggest(&catalog(), &a, &s).into_iter().find(|x| x.label == "Name").unwrap();
        assert_eq!(name.insert, "\"Name\"");
    }

    #[test]
    fn keywords_complete_in_capitals() {
        // Typed keywords are capitalized as you go, so completions match.
        let (s, a) = at("select * from orders whe|");
        let w = suggest(&catalog(), &a, &s).into_iter().find(|x| x.label == "WHERE").unwrap();
        assert_eq!(w.insert, "WHERE");
        let (s, a) = at("SELECT * FROM orders WHE|");
        assert_eq!(suggest(&catalog(), &a, &s).into_iter().find(|x| x.label == "WHERE").unwrap().insert, "WHERE");
    }

    #[test]
    fn only_the_current_statement_counts() {
        let (_, a) = at("select * from customers; select | from orders");
        assert_eq!(a.referenced, vec![("orders".to_string(), None)]);
        assert_eq!(tables_needed(&catalog(), &a), vec![TableRef::new(Some("public"), "orders")]);
    }

    #[test]
    fn strings_and_comments_dont_confuse_it() {
        let (_, a) = at("select * from orders where note = 'from x' -- join y\n and |");
        assert_eq!(a.referenced, vec![("orders".to_string(), None)]);
        assert_eq!(a.want, Want::Any);
    }

    fn inserts(sql: &str) -> Vec<String> {
        let (s, a) = at(sql);
        suggest(&catalog(), &a, &s).into_iter().map(|x| x.insert).collect()
    }

    #[test]
    fn enum_values_after_comparisons_and_in_lists() {
        assert_eq!(labels("select * from orders where status = '|"), ["pending", "paid", "shipped", "it's odd"]);
        assert_eq!(labels("select * from orders where status = 'p|"), ["pending", "paid"]);
        assert_eq!(labels("select * from orders o where o.status <> 'sh|"), ["shipped"]);
        assert_eq!(labels("update orders set status = 'pa|"), ["paid"]);
        assert_eq!(labels("select * from orders where status not in ('paid', 'it''s odd', 'sh|"), ["shipped"]);
        assert_eq!(labels("select * from orders where \"status\" in (\n'pe|"), ["pending"]);
    }

    #[test]
    fn enum_inserts_close_the_quote_once_and_escape() {
        assert_eq!(inserts("select * from orders where status = 'pa|"), ["paid'"]);
        assert_eq!(inserts("select * from orders where status = 'pa|'"), ["paid"], "auto-closed quote already there");
        assert_eq!(inserts("select * from orders where status = 'it|"), ["it''s odd'"]);
    }

    #[test]
    fn plain_strings_and_comments_suggest_nothing() {
        assert!(labels("select * from orders where note = 'sel|").is_empty(), "note is not an enum");
        assert!(labels("select 'from x' as label, 'wh|").is_empty());
        assert!(labels("select * from orders -- whe|").is_empty());
        assert!(labels("select * /* or| */ from orders").is_empty());
        assert_eq!(labels("select 'a''b' from orders where st|").first().map(String::as_str), Some("status"), "escaped quotes close properly");
    }

    #[test]
    fn prefix_range_covers_the_partial_word() {
        let (s, a) = at("select cust|");
        assert_eq!(a.prefix_text(&s), "cust");
    }
}
