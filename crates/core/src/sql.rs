//! Pure SQL text helpers: quoting, parameterised statements, script splitting and
//! statement classification. No I/O.

use std::ops::Range;

use crate::catalog::{Column, TableRef};
use crate::value::{TypeClass, Value};

/// The databases core knows how to talk to. A closed enum: adding a database fails the
/// build at every site that has to care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    Sqlite,
}

impl Dialect {
    /// Always quotes; never trusts identifiers.
    pub fn ident(self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    pub fn table(self, t: &TableRef) -> String {
        match &t.schema {
            Some(s) => format!("{}.{}", self.ident(s), self.ident(&t.name)),
            None => self.ident(&t.name),
        }
    }
}

/// A statement parameter, as text. pg casts it server-side; SQLite binds a `Number`
/// as a number, since affinity alone doesn't make `'5'` equal `5` everywhere (columns
/// without a declared type, computed view columns).
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    Text(String),
    /// Text that reads as a number, bound as one.
    Number(String),
    /// SQLite: a blob, as `X'01FF'` (the key of a row can be one).
    Blob(String),
}

impl Param {
    pub fn text(&self) -> &str {
        match self {
            Param::Text(t) | Param::Number(t) | Param::Blob(t) => t,
        }
    }
}

/// A core-generated statement. Values are never spliced into `sql`; only quoted
/// identifiers and integer literals are.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub sql: String,
    pub params: Vec<Param>,
}

impl Query {
    pub fn raw(sql: impl Into<String>) -> Self {
        Self { sql: sql.into(), params: Vec::new() }
    }
}

/// Builds a [`Query`], numbering placeholders per dialect.
pub(crate) struct QueryBuilder {
    dialect: Dialect,
    sql: String,
    params: Vec<Param>,
}

impl QueryBuilder {
    pub fn new(dialect: Dialect) -> Self {
        Self { dialect, sql: String::new(), params: Vec::new() }
    }

    pub fn push(&mut self, s: &str) -> &mut Self {
        self.sql.push_str(s);
        self
    }

    pub fn ident(&mut self, name: &str) -> &mut Self {
        let q = self.dialect.ident(name);
        self.push(&q)
    }

    /// Bind `value` as text. pg: `$n::text::<cast>` when a cast is given.
    pub fn param(&mut self, value: impl Into<String>, cast: Option<&str>) -> &mut Self {
        self.params.push(Param::Text(value.into()));
        let n = self.params.len();
        let placeholder = match (self.dialect, cast) {
            (Dialect::Postgres, Some(ty)) => format!("${n}::text::{ty}"),
            (Dialect::Postgres, None) => format!("${n}"),
            (Dialect::Sqlite, _) => format!("?{n}"),
        };
        self.push(&placeholder)
    }

    /// Like [`param`](Self::param), but a value that reads as a number is sent as
    /// one when `numeric` (the column is numeric).
    pub fn value(&mut self, value: impl Into<String>, cast: Option<&str>, numeric: bool) -> &mut Self {
        let value = value.into();
        let number = numeric && is_number(&value);
        self.param(value, cast);
        if number && let Some(last) = self.params.pop() {
            self.params.push(Param::Number(last.text().to_string()));
        }
        self
    }

    /// SQLite: bind this, whatever it is.
    pub fn bind(&mut self, param: Param) -> &mut Self {
        self.param("", None);
        if let Some(last) = self.params.last_mut() {
            *last = param;
        }
        self
    }

    /// A value read from a row, to find it again. SQLite: as the type it has, since in a
    /// column that takes any type 1 and '1' are two values.
    pub fn same_value(&mut self, value: &Value, cast: Option<&str>) -> &mut Self {
        let text = value.to_text().unwrap_or_default();
        match (self.dialect, value) {
            (Dialect::Sqlite, Value::Int(_) | Value::Float(_) | Value::Real(_)) => self.bind(Param::Number(text)),
            (Dialect::Sqlite, Value::Bytes(_)) => self.bind(Param::Blob(text)),
            _ => self.param(text, cast),
        }
    }

    pub fn finish(self) -> Query {
        Query { sql: self.sql, params: self.params }
    }
}

/// A plain decimal number (`-12`, `3.5`, `1e3`): what can be sent or written as one.
pub fn is_number(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) && s.parse::<f64>().is_ok_and(f64::is_finite)
}

/// SQLite: a column that stores whatever type it is given. Without a declared type, or
/// `BLOB`, a column has no affinity to convert to, and in a STRICT table `ANY` has none.
pub fn takes_any_type(type_name: &str) -> bool {
    let t = type_name.trim().to_ascii_uppercase();
    t.is_empty() || t == "ANY" || t == "BLOB"
}

/// SQLite: what was typed for a cell of a column, as the literal it stands for. A column
/// with a numeric type gets a number when it reads as one, as SQLite would convert it. A
/// column that takes any type keeps the type the cell had: text stays text and a real a
/// real, otherwise a number is a number.
pub(crate) fn sqlite_param(column: &Column, had: Option<&Value>, typed: &str) -> Param {
    let text_before = matches!(had, Some(Value::Text(_) | Value::Truncated(_) | Value::Bytes(_)));
    let number = match column.class {
        TypeClass::Bool | TypeClass::Integer | TypeClass::Float | TypeClass::Numeric => true,
        _ => takes_any_type(&column.type_name) && !text_before,
    };
    match typed.trim() {
        t if !number || !is_number(t) => Param::Text(typed.to_owned()),
        t if matches!(had, Some(Value::Real(_))) && t.parse::<i64>().is_ok() => Param::Number(format!("{t}.0")),
        t => Param::Number(t.to_owned()),
    }
}

/// `'it''s'` → `it's`: a value typed as SQL writes text.
pub fn quoted_text(v: &str) -> Option<String> {
    v.trim().strip_prefix('\'')?.strip_suffix('\'').map(|t| t.replace("''", "'"))
}

/// How the console treats a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatementClass {
    /// BEGIN/START/COMMIT/END/ROLLBACK/ABORT/SAVEPOINT/RELEASE/PREPARE TRANSACTION, and
    /// `SET [SESSION] CHARACTERISTICS` / `SET TRANSACTION`.
    TransactionControl,
    Other,
}

/// Every statement plainly only reads. Errs towards `false` (WITH, PRAGMA).
pub fn only_reads(dialect: Dialect, script: &str) -> bool {
    split(dialect, script)
        .into_iter()
        .all(|span| matches!(leading_words(&script[span], 1).first().map(String::as_str), Some("SELECT" | "VALUES" | "EXPLAIN")))
}

/// What an agent may run by itself (on its own read-only connection): one statement
/// that starts like a read. One, so a read-only setting reset before it holds for all
/// of it (Postgres' `set_config` can turn the setting off for later statements). The
/// database refuses anything that writes all the same (a data-modifying WITH, say).
pub fn agent_may_run(dialect: Dialect, script: &str) -> std::result::Result<(), &'static str> {
    let spans = split(dialect, script);
    let [span] = spans.as_slice() else {
        return Err(if spans.is_empty() { "The SQL is empty." } else { "Run one statement at a time." });
    };
    match leading_words(&script[span.clone()], 1).first().map(String::as_str) {
        Some("SELECT" | "WITH" | "VALUES" | "EXPLAIN" | "SHOW" | "TABLE") => Ok(()),
        _ => Err("Only queries that read run here (SELECT, WITH, VALUES, EXPLAIN, SHOW, TABLE). To change data, put the SQL in a tab with open_query for the user to run."),
    }
}

pub(crate) fn classify(statement: &str) -> StatementClass {
    let words = leading_words(statement, 2);
    let first = words.first().map(String::as_str).unwrap_or("");
    let second = words.get(1).map(String::as_str).unwrap_or("");
    match first {
        "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE" => {
            StatementClass::TransactionControl
        }
        "PREPARE" if second == "TRANSACTION" => StatementClass::TransactionControl,
        "SET" if matches!(second, "TRANSACTION" | "SESSION") => StatementClass::TransactionControl,
        _ => StatementClass::Other,
    }
}

/// The first `n` words of a statement, upper-cased, skipping whitespace and comments.
fn leading_words(s: &str, n: usize) -> Vec<String> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() && out.len() < n {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            i = skip_block_comment(b, i, true);
        } else if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(s[start..i].to_ascii_uppercase());
        } else {
            break;
        }
    }
    out
}

/// Split a script into statement byte ranges on top-level `;`. Honours single-quoted
/// strings (incl. pg `E'..'` backslash escapes), double-quoted identifiers, `--` and
/// `/* */` comments (nested in pg), pg `$tag$..$tag$` bodies, sqlite `[..]`/backtick
/// identifiers, and `BEGIN … END` bodies in `CREATE TRIGGER/FUNCTION/PROCEDURE`.
/// Ranges are trimmed; statements that are empty or only comments are dropped.
pub fn split(dialect: Dialect, script: &str) -> Vec<Range<usize>> {
    let b = script.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    // CREATE ... TRIGGER/FUNCTION/PROCEDURE bodies: BEGIN/CASE open, END closes.
    let mut depth: u32 = 0;
    let mut is_routine: Option<bool> = None;

    while i < b.len() {
        let c = b[i];
        match c {
            b'\'' => {
                let escapes = dialect == Dialect::Postgres && i > 0 && matches!(b[i - 1], b'E' | b'e')
                    && (i < 2 || !(b[i - 2].is_ascii_alphanumeric() || b[i - 2] == b'_'));
                i = skip_quoted(b, i, b'\'', escapes);
            }
            b'"' => i = skip_quoted(b, i, b'"', false),
            b'`' if dialect == Dialect::Sqlite => i = skip_quoted(b, i, b'`', false),
            b'[' if dialect == Dialect::Sqlite => {
                i += 1;
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if b[i..].starts_with(b"--") => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b[i..].starts_with(b"/*") => i = skip_block_comment(b, i, dialect == Dialect::Postgres),
            b'$' if dialect == Dialect::Postgres => match dollar_tag(b, i) {
                Some(tag_len) => {
                    let tag = &b[i..i + tag_len];
                    i += tag_len;
                    loop {
                        if i >= b.len() {
                            break;
                        }
                        if b[i..].starts_with(tag) {
                            i += tag_len;
                            break;
                        }
                        i += 1;
                    }
                }
                None => i += 1,
            },
            b';' if depth == 0 => {
                push_trimmed(script, start..i, &mut out);
                i += 1;
                start = i;
                is_routine = None;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let w_start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let routine = *is_routine.get_or_insert_with(|| {
                    let words = leading_words(&script[start..], 4);
                    words.first().is_some_and(|w| w == "CREATE")
                        && words.iter().any(|w| matches!(w.as_str(), "TRIGGER" | "FUNCTION" | "PROCEDURE"))
                });
                if routine {
                    let word = &script[w_start..i];
                    if word.eq_ignore_ascii_case("BEGIN") || word.eq_ignore_ascii_case("CASE") {
                        depth += 1;
                    } else if word.eq_ignore_ascii_case("END") {
                        depth = depth.saturating_sub(1);
                    }
                }
            }
            _ => i += 1,
        }
    }
    push_trimmed(script, start..b.len().max(start), &mut out);
    out
}

fn push_trimmed(script: &str, r: Range<usize>, out: &mut Vec<Range<usize>>) {
    let r = r.start.min(script.len())..r.end.min(script.len());
    let text = &script[r.clone()];
    let lead = text.len() - text.trim_start().len();
    let trail = text.len() - text.trim_end().len();
    let trimmed = r.start + lead..r.end - trail;
    if trimmed.is_empty() || leading_words_or_symbol(&script[trimmed.clone()]) {
        return;
    }
    out.push(trimmed);
}

/// True when the text is only comments.
fn leading_words_or_symbol(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            i = skip_block_comment(b, i, true);
        } else {
            return false;
        }
    }
    true
}

/// `i` at the opening quote; returns the index after the closing quote. A doubled quote
/// is an escaped quote. With `backslash`, `\x` escapes the next byte.
fn skip_quoted(b: &[u8], mut i: usize, q: u8, backslash: bool) -> usize {
    i += 1;
    while i < b.len() {
        if backslash && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            if i + 1 < b.len() && b[i + 1] == q {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

fn skip_block_comment(b: &[u8], mut i: usize, nested: bool) -> usize {
    let mut depth = 0;
    while i < b.len() {
        if b[i..].starts_with(b"/*") && (nested || depth == 0) {
            depth += 1;
            i += 2;
        } else if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    b.len()
}

/// Length of a `$tag$` opener at `i` (`$$` or `$ident$`), if any. `$1` is a parameter.
fn dollar_tag(b: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
        return None; // part of an identifier like a$b
    }
    let mut j = i + 1;
    if j < b.len() && b[j].is_ascii_digit() {
        return None;
    }
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
        j += 1;
    }
    (j < b.len() && b[j] == b'$').then_some(j - i + 1)
}

/// Words always written in capitals. Reserved in both databases, so they can't be
/// bare column or table names and capitalizing them never changes meaning.
const KEYWORDS: &[&str] = &[
    "all", "alter", "and", "as", "asc", "between", "by", "case", "cast", "constraint", "create", "cross", "default", "delete",
    "desc", "distinct", "drop", "else", "end", "except", "exists", "false", "foreign", "from", "full", "group", "having", "ilike",
    "in", "inner", "insert", "intersect", "into", "is", "join", "lateral", "left", "like", "limit", "not", "null", "nulls",
    "offset", "on", "or", "order", "outer", "primary", "recursive", "references", "returning", "right", "select", "set", "table",
    "then", "true", "union", "unique", "update", "using", "values", "when", "where", "with",
];

/// Words that are keywords only right after certain others ("PRIMARY KEY", "NULLS
/// FIRST", "CREATE INDEX"); on their own they are common column names.
const AFTER: &[(&str, &[&str])] = &[
    ("key", &["primary", "foreign"]),
    ("first", &["nulls"]),
    ("last", &["nulls"]),
    ("index", &["create", "drop", "unique", "exists"]),
    ("view", &["create", "drop", "replace", "materialized", "exists"]),
    ("materialized", &["create", "drop", "refresh"]),
    ("replace", &["or"]),
    ("column", &["add", "drop", "alter", "rename"]),
    ("add", &["table"]),
    ("if", &["table", "index", "view", "drop", "exists"]),
    ("begin", &[]),
    ("commit", &[]),
    ("rollback", &[]),
    ("explain", &[]),
    ("analyze", &["explain"]),
    ("over", &[]),
    ("filter", &[]),
    ("partition", &["over", "("]),
];

/// Capitalize-as-you-type: after a word-ending character is typed at byte `cursor`
/// (the character just before it), the keyword it ended, as (byte range, capitals).
/// `None` when the word isn't a keyword, is already in capitals, follows a `.`
/// (`o.order`), or sits inside a string, quoted identifier or comment.
pub fn keyword_to_capitalize(text: &str, cursor: usize) -> Option<(Range<usize>, String)> {
    let b = text.as_bytes();
    if cursor == 0 || cursor > b.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let typed = b[cursor - 1];
    if !(typed.is_ascii_whitespace() || b"(),;".contains(&typed)) {
        return None;
    }
    let end = cursor - 1;
    let start = b[..end].iter().rposition(|c| !(c.is_ascii_alphanumeric() || *c == b'_')).map_or(0, |i| i + 1);
    if start == end || !b[start].is_ascii_alphabetic() || (start > 0 && matches!(b[start - 1], b'.' | b'"' | b'$' | b':')) {
        return None;
    }
    let word = &text[start..end];
    let lower = word.to_ascii_lowercase();
    if word == lower.to_ascii_uppercase() {
        return None;
    }
    let keyword = KEYWORDS.contains(&lower.as_str())
        || AFTER.iter().any(|(w, prev)| *w == lower && (prev.is_empty() || prev.contains(&previous_word(text, start).as_str())));
    if !keyword || !in_code(b, start) {
        return None;
    }
    // `begin`/`commit`/… only as the first word of a statement.
    if AFTER.iter().any(|(w, prev)| *w == lower && prev.is_empty()) && !matches!(previous_word(text, start).as_str(), "" | ";") {
        return None;
    }
    Some((start..end, lower.to_ascii_uppercase()))
}

/// A Postgres type name as it's usually written: `timestamp with time zone` →
/// `timestamptz`, `character varying(10)` → `varchar(10)`, `double precision` →
/// `float8`; modifiers and array brackets kept (`timestamp(3) with time zone` →
/// `timestamptz(3)`). Names without a shorter form come back as they are. Pure.
pub fn short_type_name(full: &str) -> String {
    let (base, array) = match full.find("[]") {
        Some(i) => (&full[..i], &full[i..]),
        None => (full, ""),
    };
    // Pull out a "(…)" modifier wherever it sits ("timestamp(3) with time zone").
    let (words, modifier) = match (base.find('('), base.find(')')) {
        (Some(open), Some(close)) if close > open => (format!("{}{}", &base[..open], &base[close + 1..]), &base[open..=close]),
        _ => (base.to_string(), ""),
    };
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = match words.to_ascii_lowercase().as_str() {
        "timestamp with time zone" => "timestamptz",
        "timestamp without time zone" => "timestamp",
        "time with time zone" => "timetz",
        "time without time zone" => "time",
        "character varying" => "varchar",
        "character" => "char",
        "bit varying" => "varbit",
        "double precision" => "float8",
        "real" => "float4",
        "integer" => "int",
        "boolean" => "bool",
        _ => return full.to_string(),
    };
    format!("{short}{modifier}{array}")
}

/// Every keyword in `text` in capitals, by the same rules as capitalize-as-you-type
/// (so `status` or `name` columns keep their case). Pure.
pub fn capitalize_keywords(text: &str) -> String {
    // A trailing space lets the last word end like any other.
    let mut out = format!("{text} ");
    let mut i = 1;
    while i <= out.len() {
        if out.is_char_boundary(i)
            && let Some((range, caps)) = keyword_to_capitalize(&out, i)
        {
            out.replace_range(range, &caps);
        }
        i += 1;
    }
    out.pop();
    out
}

/// The word (lower-case) or punctuation character before byte `at`, skipping spaces.
fn previous_word(text: &str, at: usize) -> String {
    let before = text[..at].trim_end();
    let b = before.as_bytes();
    match b.last() {
        None => String::new(),
        Some(c) if c.is_ascii_alphanumeric() || *c == b'_' => {
            let s = b.iter().rposition(|c| !(c.is_ascii_alphanumeric() || *c == b'_')).map_or(0, |i| i + 1);
            before[s..].to_ascii_lowercase()
        }
        Some(c) => (*c as char).to_string(),
    }
}

/// Whether byte `at` is plain SQL: not inside a string, quoted identifier, comment
/// or dollar-quoted body.
fn in_code(b: &[u8], at: usize) -> bool {
    let mut i = 0;
    while i < at {
        let next = match b[i] {
            b'\'' => skip_quoted(b, i, b'\'', i > 0 && (b[i - 1] == b'E' || b[i - 1] == b'e')),
            b'"' => skip_quoted(b, i, b'"', false),
            b'`' => skip_quoted(b, i, b'`', false),
            b'-' if b[i..].starts_with(b"--") => b[i..].iter().position(|c| *c == b'\n').map_or(b.len(), |p| i + p + 1),
            b'/' if b[i..].starts_with(b"/*") => skip_block_comment(b, i, true),
            b'$' => match dollar_tag(b, i) {
                Some(n) => {
                    let tag = &b[i..i + n];
                    b[i + n..].windows(n).position(|w| w == tag).map_or(b.len(), |p| i + n + p + n)
                }
                None => i + 1,
            },
            _ => i + 1,
        };
        if next > at {
            return false;
        }
        i = next;
    }
    true
}

/// Lay out a one-line `CREATE TABLE … (a, b, …)` with one column or constraint per
/// line, as SQLite stores whatever the author typed and often that is one long line.
/// `None` when the statement already spans lines or isn't a CREATE TABLE with a
/// column list. Quote-aware: commas inside strings, identifiers or parentheses
/// (`NUMERIC(12,2)`, `CHECK (x IN ('a','b'))`) don't split.
pub fn pretty_create_table(stmt: &str) -> Option<String> {
    if stmt.contains('\n') {
        return None;
    }
    let open = stmt.find('(')?;
    let head = &stmt[..open];
    let words: Vec<String> = head.split_whitespace().map(|w| w.to_ascii_uppercase()).collect();
    if words.first().map(String::as_str) != Some("CREATE") || !words.iter().any(|w| w == "TABLE") {
        return None;
    }
    let bytes: Vec<char> = stmt[open..].chars().collect();
    let (mut depth, mut quote, mut parts, mut cur, mut close) = (0usize, None::<char>, Vec::new(), String::new(), None);
    for (i, &c) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                cur.push(c);
            }
            '[' => {
                quote = Some(']');
                cur.push(c);
            }
            '(' => {
                depth += 1;
                if depth > 1 {
                    cur.push(c);
                }
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
                cur.push(c);
            }
            ',' if depth == 1 => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    let close = close?;
    parts.push(cur);
    let parts: Vec<&str> = parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    let tail: String = bytes[close + 1..].iter().collect();
    Some(format!("{} (\n    {}\n){}", head.trim_end(), parts.join(",\n    "), tail))
}

#[cfg(test)]
mod tests {

    #[test]
    fn agents_run_one_reading_statement() {
        let ok = |sql: &str| agent_may_run(Dialect::Postgres, sql).is_ok();
        assert!(ok("SELECT 1;"));
        assert!(ok("  with t as (select 1) select * from t"));
        assert!(ok("-- why\nEXPLAIN SELECT 1"));
        assert!(!ok("DELETE FROM t"));
        assert!(!ok("SELECT 1; SELECT 2"));
        assert!(!ok("SELECT set_config('default_transaction_read_only', 'off', false); DELETE FROM t"));
        assert!(!ok("SET default_transaction_read_only = off"));
        assert!(!ok("  ;  "));
    }

    use super::*;

    #[test]
    fn pretty_create_table_splits_top_level_only() {
        let s = "CREATE TABLE orders (id INTEGER PRIMARY KEY, total NUMERIC(12,2) NOT NULL, status TEXT CHECK (status IN ('a,b', 'c')), note TEXT DEFAULT 'x, y');";
        assert_eq!(
            pretty_create_table(s).unwrap(),
            "CREATE TABLE orders (\n    id INTEGER PRIMARY KEY,\n    total NUMERIC(12,2) NOT NULL,\n    status TEXT CHECK (status IN ('a,b', 'c')),\n    note TEXT DEFAULT 'x, y'\n);"
        );
        assert_eq!(pretty_create_table("CREATE INDEX i ON t(a, b);"), None);
        assert_eq!(pretty_create_table("CREATE TABLE t (\n a int\n);"), None);
    }

    fn parts(d: Dialect, s: &str) -> Vec<&str> {
        split(d, s).into_iter().map(|r| &s[r]).collect()
    }

    #[test]
    fn splits_on_top_level_semicolons_only() {
        let s = "select ';' ; select \"a;b\" from t; -- c;\n/* d; */ select 1;;  ";
        assert_eq!(parts(Dialect::Postgres, s), ["select ';'", "select \"a;b\" from t", "-- c;\n/* d; */ select 1"]);
    }

    #[test]
    fn pg_dollar_quotes_and_e_strings() {
        let s = "create function f() returns int as $body$ begin; return 1; end $body$ language plpgsql; select E'it\\'s;'; select $1";
        assert_eq!(parts(Dialect::Postgres, s).len(), 3);
        assert_eq!(parts(Dialect::Postgres, "select a$b; select 2").len(), 2);
    }

    #[test]
    fn nested_comments_in_pg() {
        assert_eq!(parts(Dialect::Postgres, "/* a /* b; */ c; */ select 1; select 2"), ["/* a /* b; */ c; */ select 1", "select 2"]);
    }

    #[test]
    fn sqlite_trigger_bodies_stay_whole() {
        let s = "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET x = CASE WHEN 1 THEN 2 END; DELETE FROM c; END; select [we;ird] from `x;y`";
        let p = parts(Dialect::Sqlite, s);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].ends_with("END"));
    }

    #[test]
    fn comment_only_and_empty_statements_are_dropped() {
        assert!(parts(Dialect::Sqlite, " ; -- nothing\n ; /* x */").is_empty());
    }

    #[test]
    fn classifies_transaction_control() {
        for s in ["begin", "  -- x\n COMMIT", "rollback to savepoint a", "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE", "set transaction read write", "start transaction"] {
            assert_eq!(classify(s), StatementClass::TransactionControl, "{s}");
        }
        for s in ["select 1", "set search_path = x", "update t set a = 1"] {
            assert_eq!(classify(s), StatementClass::Other, "{s}");
        }
    }

    #[test]
    fn builder_numbers_params_per_dialect() {
        let mut q = QueryBuilder::new(Dialect::Postgres);
        q.push("x = ").param("1", Some("int8")).push(" and y = ").param("a", None);
        assert_eq!(q.finish().sql, "x = $1::text::int8 and y = $2");
        let mut q = QueryBuilder::new(Dialect::Sqlite);
        q.param("1", Some("int8")).param("2", None);
        assert_eq!(q.finish().sql, "?1?2");
    }

    fn caps(text_with_cursor: &str) -> Option<String> {
        let at = text_with_cursor.find('|').unwrap();
        let text = text_with_cursor.replace('|', "");
        keyword_to_capitalize(&text, at).map(|(r, k)| format!("{}{}{}", &text[..r.start], k, &text[r.end..]))
    }

    #[test]
    fn short_type_names() {
        for (full, short) in [
            ("timestamp with time zone", "timestamptz"),
            ("timestamp(3) with time zone", "timestamptz(3)"),
            ("timestamp without time zone", "timestamp"),
            ("character varying(10)", "varchar(10)"),
            ("character varying[]", "varchar[]"),
            ("character(2)", "char(2)"),
            ("double precision", "float8"),
            ("integer", "int"),
            ("boolean", "bool"),
            ("time with time zone", "timetz"),
        ] {
            assert_eq!(short_type_name(full), short, "{full}");
        }
        // Nothing shorter: unchanged.
        for same in ["text", "bigint", "numeric(10,2)", "jsonb", "uuid", "INTEGER PRIMARY KEY"] {
            assert_eq!(short_type_name(same), same);
        }
    }

    #[test]
    fn capitalizes_the_keyword_just_ended() {
        assert_eq!(caps("select |").as_deref(), Some("SELECT "));
        assert_eq!(caps("SELECT * from |").as_deref(), Some("SELECT * FROM "));
        assert_eq!(caps("select * from t where x in(|").as_deref(), Some("select * from t where x IN("));
        assert_eq!(caps("select 1\nfrom\n|").as_deref(), Some("select 1\nFROM\n"));
        assert_eq!(caps("id integer primary key,|").as_deref(), Some("id integer primary KEY,"));
        assert_eq!(caps("order by x nulls last |").as_deref(), Some("order by x nulls LAST "));
        assert_eq!(caps("begin;|").as_deref(), Some("BEGIN;"));
    }

    #[test]
    fn leaves_non_keywords_and_quoted_text_alone() {
        assert_eq!(caps("SELECT |"), None); // already capitals
        assert_eq!(caps("select name |"), None);
        assert_eq!(caps("select last |"), None); // a column called last
        assert_eq!(caps("select key, |"), None);
        assert_eq!(caps("select o.order |"), None);
        assert_eq!(caps("select 'from |"), None);
        assert_eq!(caps("select \"from |"), None);
        assert_eq!(caps("-- select from |"), None);
        assert_eq!(caps("/* where |"), None);
        assert_eq!(caps("do $$ select |"), None);
        assert_eq!(caps("select x::text |"), None);
        assert_eq!(caps("select from|"), None); // still typing the word
        assert_eq!(caps("select 'a' from |").as_deref(), Some("select 'a' FROM "));
        assert_eq!(caps("select x as begin |"), None);
    }

    #[test]
    fn what_counts_as_a_number() {
        for yes in ["5", "-12", " 3.50 ", "1e3", "+7", "007"] {
            assert!(super::is_number(yes), "{yes}");
        }
        for no in ["", "abc", "1,000", "inf", "NaN", "0x10", "12px"] {
            assert!(!super::is_number(no), "{no}");
        }
    }
}
