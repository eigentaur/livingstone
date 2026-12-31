//! SQLite engine for livingstone. Synchronous, like the rest of the driver contract: it runs
//! on its connection's worker thread.
//!
//! Public surface: [`SqliteConnector`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use livingstone_core::time::Instant;

use livingstone_core::driver::{Connector, Engine, Interrupt, Limits, Notice, Output};
use livingstone_core::{Check, Trigger};
use livingstone_core::{
    Access, Column, ColumnMeta, DbError, Dialect, ErrorKind, ForeignKey, Index, RelationKind,
    RelationSummary, Result, Rows, SchemaSummary, ServerInfo, TableDetail, TableRef, TxStatus,
    TypeClass, Value,
};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, ffi};

/// Opens a SQLite database file. The file must exist (a typo never silently creates an
/// empty database).
pub struct SqliteConnector {
    path: PathBuf,
}

impl SqliteConnector {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl Connector for SqliteConnector {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn connect(&self, access: Access) -> Result<Box<dyn Engine>> {
        let mode = match access {
            Access::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
            Access::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
        };
        let flags = mode | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.path, flags).map_err(|e| {
            DbError::new(ErrorKind::Connect, format!("{}: {e}", self.path.display()))
        })?;
        conn.busy_timeout(Duration::from_secs(2)).map_err(map_err)?;
        conn.execute_batch("PRAGMA foreign_keys = ON").map_err(map_err)?;
        if access == Access::ReadOnly {
            conn.execute_batch("PRAGMA query_only = ON").map_err(map_err)?;
        }
        Ok(Box::new(SqliteEngine { conn }))
    }
}

/// The browser build: put a database file's bytes in SQLite's memory VFS under
/// `name`, so every connection that opens `name` shares it.
#[cfg(target_family = "wasm")]
pub fn load_in_memory(name: &str, bytes: &[u8]) -> Result<()> {
    use sqlite_wasm_rs::vfs::memvfs::MemVfsUtil;
    use sqlite_wasm_rs::vfs::transfer::DbTransfer;
    let fail = |e: &dyn std::fmt::Display| DbError::new(ErrorKind::Connect, format!("{name}: {e}"));
    // Opening any database initializes SQLite, which installs the memory VFS.
    Connection::open_in_memory().map_err(|e| fail(&e))?;
    // Safety: the browser build is single-threaded; all SQLite use is on this thread.
    let vfs = unsafe { MemVfsUtil::get() }.map_err(|e| fail(&e))?;
    vfs.import_db(name, bytes).map_err(|e| fail(&e))
}

/// Whether SQLite's command line would run this now, rather than wait for more of it.
#[cfg(not(target_family = "wasm"))]
pub fn is_complete(sql: &str) -> bool {
    // SAFETY: a zero-terminated string that outlives the call, which only reads it.
    std::ffi::CString::new(sql).is_ok_and(|s| unsafe { ffi::sqlite3_complete(s.as_ptr()) } != 0)
}

/// The definitions of a database that is elsewhere, in an empty one here: it knows
/// tables, columns and types, without a row.
#[cfg(not(target_family = "wasm"))]
pub struct Definitions(SqliteEngine);

#[cfg(not(target_family = "wasm"))]
impl Definitions {
    /// From the `type`, `name` and `sql` of `sqlite_schema`. Also the names of the
    /// tables and views that couldn't be made here (a virtual table of a kind only the
    /// other SQLite has, say): [`Definitions::stand_in`] is for those.
    pub fn new(schema: &[(String, String, String)]) -> Result<(Self, Vec<String>)> {
        let conn = Connection::open_in_memory().map_err(map_err)?;
        let mut missing = Vec::new();
        // Virtual tables make tables of their own, which are in the list as well.
        let virtual_table = |sql: &str| tokens(sql).get(1).is_some_and(|(t, _)| t.is("VIRTUAL"));
        let rank = |kind: &str, sql: &str| match kind {
            "table" if virtual_table(sql) => 0,
            "table" => 1,
            "view" => 2,
            _ => 3,
        };
        let mut all: Vec<_> = schema.iter().filter(|(_, name, sql)| !name.starts_with("sqlite_") && !sql.is_empty()).collect();
        all.sort_by_key(|(kind, _, sql)| rank(kind, sql));
        for (kind, name, sql) in all {
            let made = conn.execute_batch(sql).is_ok() || conn.query_row("SELECT 1 FROM sqlite_schema WHERE name = ?1", [name], |_| Ok(())).is_ok();
            if !made && matches!(kind.as_str(), "table" | "view") {
                missing.push(name.clone());
            }
        }
        Ok((Self(SqliteEngine { conn }), missing))
    }

    /// A plain table with these columns and types for one that couldn't be made.
    pub fn stand_in(&self, name: &str, columns: &[(String, String)]) {
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let columns: Vec<String> = columns.iter().map(|(name, ty)| if ty.is_empty() { quote(name) } else { format!("{} {}", quote(name), quote(ty)) }).collect();
        let _ = self.0.conn.execute_batch(&format!("CREATE TABLE {} ({})", quote(name), columns.join(", ")));
    }

    /// The columns of a statement's result, and whether it only reads. Doesn't run it.
    pub fn check(&self, sql: &str) -> Result<(Arc<[ColumnMeta]>, bool)> {
        let stmt = self.0.conn.prepare(sql).map_err(map_err)?;
        Ok((meta(&stmt), stmt.readonly()))
    }

    pub fn engine(&mut self) -> &mut dyn Engine {
        &mut self.0
    }
}

struct SqliteEngine {
    conn: Connection,
}

struct SqliteInterrupt(rusqlite::InterruptHandle);

impl Interrupt for SqliteInterrupt {
    fn interrupt(&self) {
        // sqlite3_interrupt only affects statements running now; once the statement count
        // drops to zero it is a no-op, so a late call cannot hit the next statement.
        self.0.interrupt();
    }
}

fn map_err(e: rusqlite::Error) -> DbError {
    match e {
        rusqlite::Error::SqliteFailure(f, msg) => {
            let kind = match f.code {
                ffi::ErrorCode::OperationInterrupted => ErrorKind::Cancelled,
                ffi::ErrorCode::ReadOnly => ErrorKind::ReadOnly,
                ffi::ErrorCode::CannotOpen | ffi::ErrorCode::NotADatabase => ErrorKind::Connect,
                _ => ErrorKind::Sql,
            };
            let mut err = DbError::new(kind, msg.unwrap_or_else(|| f.to_string()));
            err.code = Some(format!("{:?}", f.code));
            err
        }
        rusqlite::Error::SqlInputError { error, msg, offset, .. } => {
            let mut err = DbError::new(ErrorKind::Sql, msg);
            err.code = Some(format!("{:?}", error.code));
            err.position = usize::try_from(offset).ok();
            err
        }
        other => DbError::new(ErrorKind::Sql, other.to_string()),
    }
}

/// Type class from a declared type, following SQLite's affinity rules plus a few common
/// spellings (BOOLEAN, DATE, JSON, UUID). It decides how a column is laid out and
/// compared. The values themselves are shown as they are stored.
fn class_of(decl: &str) -> TypeClass {
    let t = decl.to_ascii_uppercase();
    if t.is_empty() || t == "ANY" {
        TypeClass::Other
    } else if t.contains("BOOL") {
        TypeClass::Bool
    } else if t.contains("INT") {
        TypeClass::Integer
    } else if t.contains("JSON") {
        TypeClass::Json
    } else if t.contains("UUID") {
        TypeClass::Uuid
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        TypeClass::Text
    } else if t.contains("BLOB") {
        TypeClass::Bytes
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        TypeClass::Float
    } else if t.contains("DATE") || t.contains("TIME") {
        TypeClass::Temporal
    } else {
        TypeClass::Numeric
    }
}

fn value(v: ValueRef<'_>, limit: Option<usize>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Real(f),
        ValueRef::Text(t) => {
            let s = String::from_utf8_lossy(t).into_owned();
            match limit {
                Some(l) => Value::truncate_text(s, l),
                None => Value::Text(s),
            }
        }
        ValueRef::Blob(b) => match limit {
            Some(l) => Value::truncate_bytes(livingstone_core::Bytes::Blob(b.to_vec()), l),
            None => Value::Bytes(livingstone_core::Bytes::Blob(b.to_vec())),
        },
    }
}

/// `X'01FF'` → its bytes.
fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.trim_start_matches(['X', '\'']).chars().filter_map(|c| c.to_digit(16)).map(|d| d as u8).collect();
    digits.as_chunks::<2>().0.iter().map(|[high, low]| high << 4 | low).collect()
}

fn meta(stmt: &rusqlite::Statement<'_>) -> Arc<[ColumnMeta]> {
    stmt.columns()
        .map(|c| {
            let decl = c.decl_type().unwrap_or("").to_owned();
            ColumnMeta { name: c.name().to_owned(), class: class_of(&decl), type_name: decl }
        })
        .collect()
}

impl SqliteEngine {
    fn prepare_bound(&self, q: &livingstone_core::driver::Query) -> Result<rusqlite::Statement<'_>> {
        let mut stmt = self.conn.prepare(&q.sql).map_err(map_err)?;
        for (i, p) in q.params.iter().enumerate() {
            match p {
                livingstone_core::driver::Param::Text(t) => stmt.raw_bind_parameter(i + 1, t.as_str()),
                livingstone_core::driver::Param::Blob(t) => stmt.raw_bind_parameter(i + 1, unhex(t)),
                // A number compared with a numeric column: bound as one.
                livingstone_core::driver::Param::Number(t) => match t.trim().parse::<i64>() {
                    Ok(n) => stmt.raw_bind_parameter(i + 1, n),
                    Err(_) => match t.trim().parse::<f64>() {
                        Ok(f) => stmt.raw_bind_parameter(i + 1, f),
                        Err(_) => stmt.raw_bind_parameter(i + 1, t.as_str()),
                    },
                },
            }
            .map_err(map_err)?;
        }
        Ok(stmt)
    }

    /// Run a catalog query with text params and collect rows of owned values.
    fn rows(&self, sql: &str, params: &[&str]) -> Result<Vec<Vec<Value>>> {
        let mut stmt = self.conn.prepare(sql).map_err(map_err)?;
        for (i, p) in params.iter().enumerate() {
            stmt.raw_bind_parameter(i + 1, *p).map_err(map_err)?;
        }
        let n = stmt.column_count();
        let mut rows = stmt.raw_query();
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(map_err)? {
            out.push((0..n).map(|i| value(r.get_ref(i).expect("index in range"), None)).collect());
        }
        Ok(out)
    }

    fn relation_kind(&self, name: &str) -> Result<RelationKind> {
        let rows = self.rows("SELECT type FROM sqlite_schema WHERE name = ?1", &[name])?;
        match rows.first().and_then(|r| r.first()) {
            Some(Value::Text(t)) if t == "view" => Ok(RelationKind::View),
            Some(_) => Ok(RelationKind::Table),
            None => Err(DbError::new(ErrorKind::Sql, format!("no such table: {name}"))),
        }
    }

    fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKey>> {
        let rows = self.rows(
            "SELECT id, \"table\", \"from\", \"to\", on_delete, on_update FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
            &[table],
        )?;
        let mut by_id: BTreeMap<i64, ForeignKey> = BTreeMap::new();
        for r in rows {
            let id = int(&r[0]);
            let to = text(&r[1]);
            let fk = by_id.entry(id).or_insert_with(|| ForeignKey {
                name: format!("{table}_fk{id}"),
                from: TableRef::new(None, table),
                from_columns: vec![],
                to: TableRef::new(None, &to),
                to_columns: vec![],
                on_delete: Some(text(&r[4]).to_ascii_lowercase()).filter(|s| s != "no action"),
                on_update: Some(text(&r[5]).to_ascii_lowercase()).filter(|s| s != "no action"),
            });
            fk.from_columns.push(text(&r[2]));
            if !r[3].is_null() {
                fk.to_columns.push(text(&r[3]));
            }
        }
        // `REFERENCES t` without columns means t's primary key.
        for fk in by_id.values_mut() {
            if fk.to_columns.is_empty() {
                fk.to_columns = self
                    .rows("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk", &[&fk.to.name])?
                    .iter()
                    .map(|r| text(&r[0]))
                    .collect();
            }
        }
        Ok(by_id.into_values().collect())
    }
}

/// Every `[CONSTRAINT name] CHECK (…)` in a CREATE TABLE statement, in order. Skips
/// over strings, quoted names and comments, so a "CHECK (" inside one isn't taken.
fn check_constraints(sql: &str) -> Vec<Check> {
    let b = sql.as_bytes();
    // The end of the string, quoted name or comment starting at `i`, if one does.
    let quoted_end = |i: usize| -> Option<usize> {
        let close: &[u8] = match b[i] {
            b'\'' => b"'",
            b'"' => b"\"",
            b'`' => b"`",
            b'[' => b"]",
            b'-' if b.get(i + 1) == Some(&b'-') => b"\n",
            b'/' if b.get(i + 1) == Some(&b'*') => b"*/",
            _ => return None,
        };
        let mut j = i + if matches!(b[i], b'-' | b'/') { 2 } else { 1 };
        while j < b.len() {
            if b[j..].starts_with(close) {
                j += close.len();
                // A doubled quote is an escaped one, not the end.
                if matches!(b[i], b'\'' | b'"' | b'`') && b.get(j) == Some(&b[i]) {
                    j += 1;
                    continue;
                }
                return Some(j);
            }
            j += 1;
        }
        Some(b.len())
    };
    let mut out = Vec::new();
    // The last two words (bare or quoted): CONSTRAINT and its name.
    let (mut before, mut last) = (String::new(), String::new());
    let mut i = 0;
    while i < b.len() {
        if let Some(end) = quoted_end(i) {
            if matches!(b[i], b'"' | b'`' | b'[') {
                before = std::mem::replace(&mut last, sql.get(i + 1..end - 1).unwrap_or_default().to_owned());
            }
            i = end;
        } else if b[i].is_ascii_alphabetic() || b[i] == b'_' || !b[i].is_ascii() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || !b[i].is_ascii()) {
                i += 1;
            }
            let word = &sql[start..i];
            let mut open = i;
            while b.get(open).is_some_and(u8::is_ascii_whitespace) {
                open += 1;
            }
            if word.eq_ignore_ascii_case("check") && b.get(open) == Some(&b'(') {
                let (mut depth, mut j) = (0, open);
                while j < b.len() {
                    if let Some(end) = quoted_end(j) {
                        j = end;
                        continue;
                    }
                    match b[j] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    j += 1;
                }
                let name = before.eq_ignore_ascii_case("constraint").then(|| last.clone());
                out.push(Check { name, expression: sql[open + 1..j.min(b.len())].trim().to_owned() });
                i = (j + 1).min(b.len());
            }
            before = std::mem::replace(&mut last, word.to_owned());
        } else {
            i += 1;
        }
    }
    out
}

/// A piece of SQL, as far as reading a table's definition needs it.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// A word or a quoted name. `true`: in double quotes, which SQLite takes for a text
    /// when there is no such column.
    Name(String, bool),
    Text(String),
    Number(String),
    Symbol(char),
}

impl Token {
    fn is(&self, keyword: &str) -> bool {
        matches!(self, Token::Name(w, false) if w.eq_ignore_ascii_case(keyword))
    }
}

/// The tokens of `sql` with where each starts and ends. Comments are left out.
fn tokens(sql: &str) -> Vec<(Token, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut chars = sql.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        let next = sql[start + c.len_utf8()..].chars().next();
        let token = match c {
            c if c.is_whitespace() => continue,
            '-' if next == Some('-') => {
                while chars.next_if(|(_, c)| *c != '\n').is_some() {}
                continue;
            }
            '/' if next == Some('*') => {
                let end = sql[start + 2..].find("*/").map_or(sql.len(), |n| start + 2 + n + 2);
                while chars.next_if(|(i, _)| *i < end).is_some() {}
                continue;
            }
            '\'' | '"' | '`' | '[' => {
                let close = if c == '[' { ']' } else { c };
                let mut text = String::new();
                while let Some((_, c)) = chars.next() {
                    // A doubled quote is one of the text, not the end.
                    if c == close && (close == ']' || chars.next_if(|(_, n)| *n == close).is_none()) {
                        break;
                    }
                    text.push(c);
                }
                if c == '\'' { Token::Text(text) } else { Token::Name(text, c == '"') }
            }
            c if c.is_ascii_digit() => {
                let mut n = String::from(c);
                while let Some((_, c)) = chars.next_if(|(_, c)| c.is_ascii_alphanumeric() || *c == '.') {
                    n.push(c);
                }
                Token::Number(n)
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut w = String::from(c);
                while let Some((_, c)) = chars.next_if(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '$')) {
                    w.push(c);
                }
                Token::Name(w, false)
            }
            c => Token::Symbol(c),
        };
        let end = chars.peek().map_or(sql.len(), |(i, _)| *i);
        out.push((token, start..end));
    }
    out
}

/// The column and the only values a check lets it have besides NULL: `col IN ('a', 'b')`
/// or `col = 'a' OR col = 'b'`, also with `OR col IS NULL`. `None` when the check allows
/// anything more, or says something else.
fn allowed_values(check: &str, columns: &[Column]) -> Option<(String, Vec<String>)> {
    let all: Vec<Token> = tokens(check).into_iter().map(|(t, _)| t).collect();
    let mut list: &[Token] = &all;
    // Parentheses around the whole of it.
    while let [Token::Symbol('('), inner @ .., Token::Symbol(')')] = list {
        let mut depth = 0;
        let whole = inner.iter().all(|t| {
            match t {
                Token::Symbol('(') => depth += 1,
                Token::Symbol(')') => depth -= 1,
                _ => {}
            }
            depth >= 0
        });
        if !whole {
            break;
        }
        list = inner;
    }
    let is_column = |name: &str| columns.iter().find(|c| c.name.eq_ignore_ascii_case(name));
    let literal = |tokens: &[Token]| match tokens {
        [Token::Text(t)] => Some(t.clone()),
        [Token::Number(n)] => Some(n.clone()),
        [Token::Symbol('-'), Token::Number(n)] => Some(format!("-{n}")),
        [Token::Name(t, true)] if is_column(t).is_none() => Some(t.clone()),
        _ => None,
    };
    let mut column: Option<&Column> = None;
    let mut values: Vec<String> = Vec::new();
    for part in list.split(|t| t.is("OR")) {
        let [Token::Name(name, _), rest @ ..] = part else { return None };
        let this = is_column(name)?;
        if column.is_some_and(|c| c.name != this.name) {
            return None;
        }
        column = Some(this);
        match rest {
            [is, null] if is.is("IS") && null.is("NULL") => {}
            [Token::Symbol('='), Token::Symbol('='), value @ ..] | [Token::Symbol('='), value @ ..] => values.push(literal(value)?),
            [is_in, Token::Symbol('('), items @ .., Token::Symbol(')')] if is_in.is("IN") => {
                for item in items.split(|t| *t == Token::Symbol(',')) {
                    // (A NULL in the list lets every value through.)
                    values.push(literal(item)?);
                }
            }
            _ => return None,
        }
    }
    column.filter(|_| !values.is_empty()).map(|c| (c.name.clone(), values))
}

/// The expression of a generated column in a CREATE TABLE statement.
fn generated_expression(sql: &str, column: &str) -> Option<String> {
    let all = tokens(sql);
    let mut depth = 0;
    // At the start of a definition in the outermost parentheses, and in the column's.
    let (mut start, mut inside) = (false, false);
    let mut from = None;
    for (i, (token, at)) in all.iter().enumerate() {
        match token {
            Token::Symbol('(') => {
                depth += 1;
                start = depth == 1;
                if inside && depth == 2 && from.is_none() && i > 0 && all[i - 1].0.is("AS") {
                    from = Some(at.end);
                }
            }
            Token::Symbol(')') => {
                depth -= 1;
                if let (1, Some(from)) = (depth, from) {
                    return Some(sql[from..at.start].trim().to_owned());
                }
            }
            Token::Symbol(',') if depth == 1 => (start, inside) = (true, false),
            Token::Name(name, _) if start => {
                (start, inside) = (false, name.eq_ignore_ascii_case(column));
            }
            _ => start = false,
        }
    }
    None
}

fn text(v: &Value) -> String {
    v.to_text().unwrap_or_default()
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        _ => 0,
    }
}

impl Engine for SqliteEngine {
    fn server_info(&mut self) -> Result<ServerInfo> {
        let t0 = Instant::now();
        let v: String = self.conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).map_err(map_err)?;
        Ok(ServerInfo { version: format!("SQLite {v}"), latency: t0.elapsed() })
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(SqliteInterrupt(self.conn.get_interrupt_handle()))
    }

    fn settle(&mut self) {}

    fn query(&mut self, q: &livingstone_core::driver::Query) -> Result<Rows> {
        let mut stmt = self.prepare_bound(q)?;
        let columns = meta(&stmt);
        let n = columns.len();
        let mut rows = stmt.raw_query();
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(map_err)? {
            out.push((0..n).map(|i| value(r.get_ref(i).expect("index in range"), None)).collect());
        }
        Ok(Rows { columns, rows: out })
    }

    fn execute(&mut self, q: &livingstone_core::driver::Query) -> Result<u64> {
        let mut stmt = self.prepare_bound(q)?;
        stmt.raw_execute().map(|n| n as u64).map_err(map_err)
    }

    fn run_user(&mut self, sql: &str, limits: Limits) -> Result<Output> {
        let before = self.conn.total_changes();
        let mut stmt = self.conn.prepare(sql).map_err(map_err)?;
        if stmt.column_count() == 0 {
            stmt.raw_execute().map_err(map_err)?;
            drop(stmt);
            return Ok(Output::Affected { rows: self.conn.total_changes() - before });
        }
        let columns = meta(&stmt);
        let n = columns.len();
        let mut rows = stmt.raw_query();
        let mut out = Vec::new();
        let mut more_available = false;
        while let Some(r) = rows.next().map_err(map_err)? {
            if out.len() == limits.max_rows {
                // Stop stepping: SQLite computes rows lazily, and DML with RETURNING has
                // already applied all changes on the first step.
                more_available = true;
                break;
            }
            out.push((0..n).map(|i| value(r.get_ref(i).expect("index in range"), Some(limits.cell_limit))).collect());
        }
        Ok(Output::Rows { rows: Rows { columns, rows: out }, more_available })
    }

    fn tx_status(&mut self) -> Result<TxStatus> {
        Ok(if self.conn.is_autocommit() { TxStatus::Idle } else { TxStatus::InTransaction })
    }

    fn drain_notices(&mut self) -> Vec<Notice> {
        Vec::new()
    }

    fn catalog(&mut self) -> Result<Vec<SchemaSummary>> {
        let rows = self.rows(
            "SELECT name, type FROM sqlite_schema WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            &[],
        )?;
        let relations = rows
            .into_iter()
            .map(|r| {
                let name = text(&r[0]);
                RelationSummary {
                    kind: if text(&r[1]) == "view" { RelationKind::View } else { RelationKind::Table },
                    row_estimate: None,
                    size_bytes: None, // takes a scan of the file: see table_sizes
                    table: TableRef::new(None, &name),
                }
            })
            .collect();
        Ok(vec![SchemaSummary { name: "main".into(), relations }])
    }

    /// dbstat (compiled into the bundled build) reads every page of the file.
    fn table_sizes(&mut self) -> Result<Vec<(TableRef, u64)>> {
        let rows = self.rows("SELECT name, SUM(pgsize) FROM dbstat GROUP BY name", &[])?;
        Ok(rows.iter().map(|r| (TableRef::new(None, &text(&r[0])), int(&r[1]) as u64)).collect())
    }

    fn table_detail(&mut self, table: &TableRef) -> Result<TableDetail> {
        let name = table.name.as_str();
        let kind = self.relation_kind(name)?;
        let cols = self.rows(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1) WHERE hidden IN (0, 2, 3) ORDER BY cid",
            &[name],
        )?;
        // A primary key can hold NULLs in SQLite, except INTEGER PRIMARY KEY (it is the
        // rowid) and in WITHOUT ROWID and STRICT tables.
        let options = self.rows("SELECT wr, strict FROM pragma_table_list(?1) WHERE schema = 'main'", &[name])?;
        let null_free = options.first().is_some_and(|r| int(&r[0]) == 1 || int(&r[1]) == 1);
        let keys = cols.iter().filter(|r| int(&r[4]) > 0).count();
        let create_sql = self
            .rows("SELECT sql FROM sqlite_schema WHERE name = ?1", &[name])?
            .first()
            .and_then(|r| r[0].to_text())
            .unwrap_or_default();
        let mut pk: Vec<(i64, String)> = Vec::new();
        let columns = cols
            .iter()
            .map(|r| {
                let decl = text(&r[1]);
                if int(&r[4]) > 0 {
                    pk.push((int(&r[4]), text(&r[0])));
                }
                let rowid = keys == 1 && decl.eq_ignore_ascii_case("integer");
                let generated = match int(&r[5]) {
                    2 => Some("virtual"),
                    3 => Some("stored"),
                    _ => None,
                };
                Column {
                    name: text(&r[0]),
                    class: class_of(&decl),
                    nullable: int(&r[2]) == 0 && (int(&r[4]) == 0 || !(null_free || rowid)),
                    type_name: decl,
                    default: match generated {
                        Some(how) => Some(format!("generated always as ({}) {how}", generated_expression(&create_sql, &text(&r[0])).unwrap_or_else(|| "…".into()))),
                        None => r[3].to_text(),
                    },
                    comment: None,
                    enum_values: vec![],
                }
            })
            .collect();
        pk.sort();
        let pk: Vec<String> = pk.into_iter().map(|(_, n)| n).collect();
        let mut columns: Vec<Column> = columns;
        let checks = check_constraints(&create_sql);
        for (name, values) in checks.iter().filter_map(|c| allowed_values(&c.expression, &columns)).collect::<Vec<_>>() {
            if let Some(c) = columns.iter_mut().find(|c| c.name == name && c.enum_values.is_empty()) {
                c.enum_values = values;
            }
        }

        let mut indexes = Vec::new();
        for r in self.rows("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)", &[name])? {
            let idx_name = text(&r[0]);
            let columns = self
                .rows("SELECT name FROM pragma_index_info(?1) ORDER BY seqno", &[&idx_name])?
                .iter()
                .map(|c| c[0].to_text().unwrap_or_else(|| "<expression>".into()))
                .collect();
            let sql = self
                .rows("SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1", &[&idx_name])?
                .first()
                .and_then(|r| r[0].to_text());
            let predicate = if int(&r[3]) == 1 {
                sql.as_deref().and_then(|s| {
                    let upper = s.to_ascii_uppercase();
                    upper.rfind(" WHERE ").map(|i| s[i + 7..].trim().to_owned())
                })
            } else {
                None
            };
            indexes.push(Index {
                name: idx_name,
                columns,
                unique: int(&r[1]) == 1,
                primary: text(&r[2]) == "pk",
                predicate,
                method: None,
                definition: sql,
            });
        }

        let references = self.foreign_keys(name)?;
        let mut referenced_by = Vec::new();
        for t in self.rows("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'", &[])? {
            let other = text(&t[0]);
            referenced_by.extend(self.foreign_keys(&other)?.into_iter().filter(|fk| fk.to.name == name));
        }
        let mut detail = TableDetail::new(TableRef::new(None, name), kind, columns, &pk, indexes, references, referenced_by)?;
        detail.checks = checks;
        detail.triggers = self
            .rows("SELECT name, sql FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = ?1 ORDER BY name", &[name])?
            .iter()
            .map(|r| Trigger { name: text(&r[0]), definition: text(&r[1]) })
            .collect();
        Ok(detail)
    }

    fn table_ddl(&mut self, table: &TableRef) -> Result<String> {
        let rows = self.rows(
            "SELECT sql FROM sqlite_schema WHERE tbl_name = ?1 AND sql IS NOT NULL ORDER BY type <> 'table', type <> 'view', name",
            &[&table.name],
        )?;
        if rows.is_empty() {
            return Err(DbError::new(ErrorKind::Sql, format!("no such table: {}", table.name)));
        }
        Ok(rows.iter().map(|r| format!("{};", text(&r[0]))).collect::<Vec<_>>().join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_check_constraints() {
        let sql = "CREATE TABLE t (a INT CHECK (a > 0), -- CHECK (no)
                   \"check (x)\" TEXT DEFAULT 'CHECK (it''s)', /* CHECK (no) */
                   CONSTRAINT \"sum ok\" CHECK (length(b) < (1 + 2) AND b <> ')'), constraint k check(é = 1))";
        let found: Vec<_> = check_constraints(sql).into_iter().map(|c| (c.name, c.expression)).collect();
        assert_eq!(
            found,
            [
                (None, "a > 0".to_string()),
                (Some("sum ok".into()), "length(b) < (1 + 2) AND b <> ')'".into()),
                (Some("k".into()), "é = 1".into()),
            ]
        );
        assert!(check_constraints("CREATE TABLE t (a CHECK (a > 0").len() <= 1, "cut off: no panic");
    }

    fn columns(names: &[&str]) -> Vec<Column> {
        names
            .iter()
            .map(|n| Column { name: n.to_string(), type_name: "TEXT".into(), class: TypeClass::Text, nullable: true, default: None, comment: None, enum_values: vec![] })
            .collect()
    }

    #[test]
    fn a_check_lists_values_only_when_nothing_else_is_allowed() {
        let columns = columns(&["status", "kind", "n"]);
        let of = |check: &str| allowed_values(check, &columns).map(|(c, v)| format!("{c}: {}", v.join("|")));
        let some = |s: &str| Some(s.to_string());
        assert_eq!(of("status IN ('paid', 'it''s', 'résumé')"), some("status: paid|it's|résumé"));
        assert_eq!(of("(\"kind\" in ('a','b'))"), some("kind: a|b"));
        assert_eq!(of("status IS NULL OR status IN ('a', /* no */ 'b')"), some("status: a|b"));
        assert_eq!(of("(status IN ('a')) "), some("status: a"));
        assert_eq!(of("[kind] = 'a' OR `kind` == 'b'"), some("kind: a|b"));
        assert_eq!(of("n IN (0, 1, -2)"), some("n: 0|1|-2"));
        // Double quotes: a text, unless a column has that name.
        assert_eq!(of("kind IN (\"a\", \"b\")"), some("kind: a|b"));
        assert_eq!(of("kind IN (\"a\", \"status\")"), None);
        for more in [
            "status IN ('a','b') OR length(status) > 3",
            "status IN ('a','b') OR kind = 'x'",
            "status IN ('a', NULL)",
            "status NOT IN ('a','b')",
            "status IN ('a') AND n > 1",
            "lower(status) IN ('a')",
            "status IN ('a') COLLATE NOCASE",
            "(status) IN ('a') OR (n) > 1",
            "status IS NULL",
            "length(status) <= 5",
        ] {
            assert_eq!(of(more), None, "{more}");
        }
    }

    #[test]
    fn finds_the_expression_of_a_generated_column() {
        let sql = "CREATE TABLE t (a INT CHECK (a > 0), -- full AS (no)
                   full TEXT GENERATED ALWAYS AS (a || ',' || (b)) STORED, b DECIMAL(10,2), \"c d\" AS (b * 2))";
        assert_eq!(generated_expression(sql, "full").as_deref(), Some("a || ',' || (b)"));
        assert_eq!(generated_expression(sql, "c d").as_deref(), Some("b * 2"));
        assert_eq!(generated_expression(sql, "b"), None);
    }

    #[test]
    fn hex_digits_become_bytes() {
        assert_eq!(unhex("X'00FF10'"), [0, 255, 16]);
    }
}
