//! The server's own `sqlite3`, kept running over SSH.
//!
//! It gets one statement at a time on its input, and answers in its `quote` mode: SQL
//! literals, which say exactly what a value is. After each statement it prints a mark on
//! both its outputs, so it is known where an answer ends. Works the same from 3.31
//! (2020) to 3.55.

use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{Read, Write as _};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use livingstone_core::driver::{Param, Query};
use livingstone_core::{Bytes, DbError, ErrorKind, Result, Value};

use crate::tunnel::{spawn_with_input, stop_child};

/// Whether something runs on the server, and whether it is to be given up.
#[derive(Default)]
pub(crate) struct Running {
    pub(crate) now: AtomicBool,
    pub(crate) stop: AtomicBool,
}

pub(crate) struct Live {
    /// Gone once it can't be relied on.
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    output: mpsc::Receiver<(Pipe, Vec<u8>)>,
    out: Vec<u8>,
    err: Vec<u8>,
    /// Starts every mark. Random, so no value in the database looks like one.
    mark: String,
    asked: u64,
    /// `total_changes()` after the last statement.
    total: i64,
    pub(crate) in_tx: bool,
    pub(crate) used: Instant,
    running: Arc<Running>,
}

#[derive(Clone, Copy, PartialEq)]
enum Pipe {
    Out,
    Err,
}

/// Why, and what came on both outputs.
pub(crate) type NoStart = (DbError, String, String);

pub(crate) struct Answer {
    /// The names of the columns; none when there are no rows.
    pub(crate) names: Vec<String>,
    pub(crate) rows: Vec<Vec<Value>>,
    /// Rows the statement itself changed, and with what went along (cascades, triggers).
    pub(crate) changes: u64,
    pub(crate) all_changes: u64,
}

impl Live {
    /// `command` starts `sqlite3` on the server. What was printed before its first
    /// answer comes along, or with the error, what was printed instead. `within`: how
    /// long that may take.
    pub(crate) fn start(command: &str, running: Arc<Running>, within: Option<Duration>) -> std::result::Result<(Self, String), Box<NoStart>> {
        let failed = |e: DbError| Box::new((e, String::new(), String::new()));
        let mut child = spawn_with_input(command, "ssh").map_err(failed)?;
        let (tx, output) = mpsc::channel();
        for (which, pipe) in [(Pipe::Out, child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>)), (Pipe::Err, child.stderr.take().map(|p| Box::new(p) as _))] {
            let (Some(mut pipe), tx) = (pipe, tx.clone()) else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                while let Ok(n @ 1..) = pipe.read(&mut buf) {
                    if tx.send((which, buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                let _ = tx.send((which, Vec::new()));
            });
        }
        let nonce = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let mut live = Self {
            stdin: child.stdin.take(),
            child: Some(child),
            output,
            out: Vec::new(),
            err: Vec::new(),
            mark: format!("livingstone{nonce:016x}"),
            asked: 0,
            total: 0,
            in_tx: false,
            used: Instant::now(),
            running,
        };
        live.send(".mode quote\n.explain off\n.headers off\n.timeout 5000\nPRAGMA foreign_keys = ON;\n").map_err(failed)?;
        // What a login script prints comes before the first mark, and goes with it.
        match live.exchange("SELECT 1", within) {
            Ok([before, counts, ..]) => {
                if let Some(Value::Int(n)) = parse(&counts).ok().and_then(|r| r.first()?.get(1).cloned()) {
                    live.total = n;
                }
                Ok((live, before))
            }
            Err(e) if e.kind == ErrorKind::Disconnected => {
                Err(Box::new((e, String::from_utf8_lossy(&live.out).into_owned(), String::from_utf8_lossy(&live.err).trim().to_owned())))
            }
            Err(e) => Err(failed(e)),
        }
    }

    /// Whether it still runs, and with `probe` whether it answers within that time.
    pub(crate) fn alive(&mut self, probe: Option<Duration>) -> bool {
        // `sqlite3` can be gone while the `ssh` to it isn't. (What comes between two
        // statements is what ROLLBACK said, nothing to keep.)
        let ended = std::iter::from_fn(|| self.output.try_recv().ok()).any(|(pipe, b)| pipe == Pipe::Out && b.is_empty());
        !ended && self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) && probe.is_none_or(|within| self.exchange("SELECT 1", Some(within)).is_ok())
    }

    /// What it said before it ended.
    pub(crate) fn last_words(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.err)
    }

    pub(crate) fn run(&mut self, q: &Query) -> Result<Answer> {
        let sql = one_line(&q.sql, &q.params)?;
        let [result, counts, error, _] = self.exchange(&sql, None)?;
        let counts = parse(&counts)?;
        let count = |i: usize| match counts.first().and_then(|r| r.get(i)) {
            Some(Value::Int(n)) => *n,
            _ => 0,
        };
        let all = count(1) - std::mem::replace(&mut self.total, count(1));
        if let Some(e) = error_in(&error) {
            return Err(e);
        }
        let mut rows = parse(&result)?;
        let names = names(&mut rows);
        Ok(Answer { names, rows, changes: count(0).max(0) as u64, all_changes: all.max(0) as u64 })
    }

    fn send(&mut self, text: &str) -> Result<()> {
        let sent = self.stdin.as_mut().is_some_and(|pipe| pipe.write_all(text.as_bytes()).and_then(|()| pipe.flush()).is_ok());
        if sent { Ok(()) } else { Err(DbError::disconnected()) }
    }

    /// Run one statement, from [`one_line`], and see whether a transaction is open after
    /// it. What it printed: its result, the counts of changes, its error, BEGIN's error.
    fn exchange(&mut self, sql: &str, within: Option<Duration>) -> Result<[String; 4]> {
        self.asked += 1;
        let (first, second) = (format!("{}a{}", self.mark, self.asked), format!("{}b{}", self.mark, self.asked));
        // An unknown command is the one thing that puts a mark in the errors. And only
        // BEGIN tells whether a transaction is open: then it is refused.
        let text = format!(".headers on\n{sql}\n;\n.headers off\n.print {first}\n.{first}\nSELECT changes(), total_changes();\nBEGIN;\n.print {second}\n.{second}\n");
        self.running.now.store(true, Ordering::SeqCst);
        let answer = self.send(&text).and_then(|()| self.receive(&first, &second, within));
        self.running.now.store(false, Ordering::SeqCst);
        self.running.stop.store(false, Ordering::SeqCst);
        self.used = Instant::now();
        if answer.is_err() {
            // Whatever it still does, nobody listens to it any more.
            self.in_tx = false;
            self.give_up();
        }
        let answer = answer?;
        self.in_tx = !answer[3].trim().is_empty();
        if !self.in_tx {
            // (Lost here, the next statement finds out.)
            let _ = self.send("ROLLBACK;\n");
        }
        Ok(answer)
    }

    /// What came on both outputs before the first mark, and between it and the second.
    fn receive(&mut self, first: &str, second: &str, within: Option<Duration>) -> Result<[String; 4]> {
        let deadline = within.map(|d| Instant::now() + d);
        // Looked for from here on, not from the start of a long answer each time.
        let mut from = [0usize; 2];
        let mut stopping = None;
        loop {
            let (out, err) = (find(&self.out, second, &mut from[0]), find(&self.err, second, &mut from[1]));
            if let (Some(out), Some(err)) = (out, err) {
                let text = |b: &mut Vec<u8>, (at, end): (usize, usize)| {
                    let taken: Vec<u8> = b.drain(..end).collect();
                    String::from_utf8_lossy(&taken[..at]).into_owned()
                };
                let (out, err) = (text(&mut self.out, out), text(&mut self.err, err));
                let cut = |s: &str| {
                    let (a, rest) = s.split_once(first).unwrap_or((s, ""));
                    let b = rest.split_once('\n').map_or("", |(_, b)| b);
                    (a.to_owned(), b.to_owned())
                };
                let ((result, counts), (error, begin)) = (cut(&out), cut(&err));
                // The errors' last line is the one the mark is in.
                let whole = |s: String| s.rsplit_once('\n').map_or(String::new(), |(s, _)| s.to_owned());
                return Ok([result, counts, whole(error), whole(begin)]);
            }
            // Stopping it costs the connection, so not for what is done in a moment.
            if self.running.stop.load(Ordering::SeqCst) && stopping.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(250) {
                return Err(DbError::cancelled());
            }
            match self.output.recv_timeout(Duration::from_millis(20)) {
                // It ended. Its last words may still be on their way.
                Ok((Pipe::Out, b)) if b.is_empty() => {
                    while let Ok((Pipe::Err, b @ [_, ..])) = self.output.recv_timeout(Duration::from_millis(300)).as_ref().map(|(p, b)| (*p, b.as_slice())) {
                        self.err.extend(b);
                    }
                    return Err(DbError::disconnected());
                }
                Ok((Pipe::Out, b)) => self.out.extend(b),
                Ok((Pipe::Err, b)) => self.err.extend(b),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(DbError::disconnected()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if deadline.is_some_and(|d| Instant::now() > d) {
                        return Err(DbError::disconnected());
                    }
                }
            }
        }
    }
}

impl Live {
    /// `sqlite3` ends with its input, which rolls back what is open.
    fn give_up(&mut self) {
        self.stdin = None;
        if let Some(child) = self.child.take() {
            stop_child(child);
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Where `mark` is in `buf` and where its line ends, once all of that has come.
fn find(buf: &[u8], mark: &str, from: &mut usize) -> Option<(usize, usize)> {
    let start = (*from).min(buf.len());
    let at = buf[start..].windows(mark.len()).position(|w| w == mark.as_bytes()).map(|i| start + i);
    let Some(at) = at else {
        *from = buf.len().saturating_sub(mark.len());
        return None;
    };
    *from = at;
    buf[at..].iter().position(|b| *b == b'\n').map(|i| (at, at + i + 1))
}

/// Takes the first row, which has the columns' names.
fn names(rows: &mut Vec<Vec<Value>>) -> Vec<String> {
    if rows.is_empty() { Vec::new() } else { rows.remove(0).iter().map(|v| v.to_text().unwrap_or_default()).collect() }
}

/// The error in what `sqlite3` printed: `Runtime error near line 3: UNIQUE constraint
/// failed: t.a (19)`, and lines that point at where, which start with spaces.
fn error_in(text: &str) -> Option<DbError> {
    let line = text.lines().find(|l| !l.trim().is_empty() && !l.starts_with(' '))?;
    let message = match line.split_once("near line ").and_then(|(_, rest)| rest.split_once(": ")) {
        Some((_, message)) => message,
        None => line.strip_prefix("Error: ").unwrap_or(line),
    };
    let message = match message.rsplit_once(" (") {
        Some((message, code)) if code.strip_suffix(')').is_some_and(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit())) => message,
        _ => message,
    };
    let kind = if message.contains("readonly database") { ErrorKind::ReadOnly } else { ErrorKind::Sql };
    let mut e = DbError::new(kind, message);
    if message.contains("constraint failed") {
        e.code = Some("ConstraintViolation".into());
    }
    if message == "database is locked" {
        e.hint = Some("Another program on the server is writing to it. Try again in a moment.".into());
    }
    if message.starts_with("unable to open database file") {
        e.hint = Some("SQLite keeps files next to the database while it works. Your user on the server may not write to that folder.".into());
    }
    Some(e)
}

/// A statement as `sqlite3` can take it from its input: on one line, without comments,
/// with its parameters written into it. Refused when it would leave `sqlite3` waiting
/// for more, or isn't SQL: a line that starts with a dot is a command to `sqlite3`.
pub(crate) fn one_line(sql: &str, params: &[Param]) -> Result<String> {
    let bad = |m: &str| Err(DbError::new(ErrorKind::Sql, m));
    if sql.contains('\0') {
        return bad("the SQL has a zero byte in it");
    }
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(c) = rest.chars().next() {
        let quoted = match c {
            '\'' | '"' | '`' => Some(c),
            '[' => Some(']'),
            _ => None,
        };
        if let Some(close) = quoted {
            // A doubled quote ends one part and starts the next, which comes to the same.
            let Some(end) = rest[1..].find(close).map(|i| i + 2) else { return bad("a quote isn't closed") };
            let part = &rest[..end];
            // `sqlite3` drops the CR of a CR LF.
            out.push_str(&if c == '\'' { part.replace('\r', "'||char(13)||'") } else { part.to_owned() });
            rest = &rest[end..];
        } else if rest.starts_with("--") {
            rest = rest.find('\n').map_or("", |i| &rest[i..]);
        } else if rest.starts_with("/*") {
            rest = rest[2..].find("*/").map_or("", |i| &rest[i + 4..]);
            out.push(' ');
        } else if c == '?' && !params.is_empty() {
            let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
            let param = rest[1..1 + digits].parse::<usize>().ok().and_then(|n| params.get(n.checked_sub(1)?));
            let Some(param) = param else { return Err(DbError::new(ErrorKind::Internal, "a parameter is missing")) };
            out.push_str(&literal(param)?);
            rest = &rest[1 + digits..];
        } else {
            out.push(if c.is_whitespace() { ' ' } else { c });
            rest = &rest[c.len_utf8()..];
        }
    }
    let out = out.trim();
    if !out.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(DbError::new(ErrorKind::Sql, format!("near \"{}\": syntax error", out.chars().next().unwrap_or(' '))));
    }
    if !livingstone_sqlite::is_complete(&format!("{out}\n;")) {
        return bad("incomplete input");
    }
    Ok(out.to_owned())
}

fn literal(param: &Param) -> Result<String> {
    Ok(match param {
        Param::Blob(hex) => hex.clone(),
        Param::Text(t) => text_literal(t)?,
        Param::Number(t) => match (t.trim().parse::<i64>(), t.trim().parse::<f64>()) {
            // Its digits alone would be a REAL.
            (Ok(i64::MIN), _) => "(-9223372036854775807 - 1)".into(),
            (Ok(n), _) => format!("({n})"),
            (_, Ok(f)) if f.is_infinite() => if f > 0. { "9e999".into() } else { "(-9e999)".into() },
            (_, Ok(f)) if f.is_finite() => format!("({f:?})"),
            _ => text_literal(t)?,
        },
    })
}

fn text_literal(t: &str) -> Result<String> {
    if t.contains('\0') {
        return Err(DbError::new(ErrorKind::Sql, "A text with a zero byte can't be saved over SSH."));
    }
    let quoted = format!("'{}'", t.replace('\'', "''"));
    Ok(if t.contains(['\r', '\n']) { format!("({})", quoted.replace('\r', "'||char(13)||'").replace('\n', "'||char(10)||'")) } else { quoted })
}

/// Rows in `sqlite3`'s quote mode: literals with commas between, a row to a line.
fn parse(text: &str) -> Result<Vec<Vec<Value>>> {
    let strange = |at: &str| DbError::new(ErrorKind::Internal, format!("sqlite3 on the server answered something unexpected: {}", at.chars().take(80).collect::<String>()));
    let mut rows = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut row = Vec::new();
        loop {
            let (value, after) = parse_value(rest).ok_or_else(|| strange(rest))?;
            row.push(value);
            rest = after;
            match rest.strip_prefix(',') {
                Some(more) => rest = more,
                None => break,
            }
        }
        rest = rest.strip_prefix('\r').unwrap_or(rest).strip_prefix('\n').ok_or_else(|| strange(rest))?;
        rows.push(row);
    }
    Ok(rows)
}

fn parse_value(s: &str) -> Option<(Value, &str)> {
    if let Some(rest) = s.strip_prefix("unistr(") {
        let (text, rest) = quoted(rest)?;
        return Some((Value::Text(unescape(&text)?), rest.strip_prefix(')')?));
    }
    if s.starts_with('\'') {
        return quoted(s).map(|(t, rest)| (Value::Text(t), rest));
    }
    if let Some(rest) = s.strip_prefix(['x', 'X']) {
        let (hex, rest) = quoted(rest)?;
        let bytes = hex.as_bytes().chunks(2).map(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 16).ok()).collect::<Option<Vec<u8>>>()?;
        return Some((Value::Bytes(Bytes::Blob(bytes)), rest));
    }
    let end = s.find([',', '\n', '\r']).unwrap_or(s.len());
    let (word, rest) = s.split_at(end);
    let value = match word {
        "NULL" => Value::Null,
        "Inf" => Value::Real(f64::INFINITY),
        "-Inf" => Value::Real(f64::NEG_INFINITY),
        _ if word.starts_with(|c: char| c == '-' || c == '.' || c.is_ascii_digit()) => match word.parse::<i64>() {
            Ok(n) => Value::Int(n),
            Err(_) => Value::Real(word.parse().ok()?),
        },
        _ => return None,
    };
    Some((value, rest))
}

/// The text in the single quotes `s` starts with, and what comes after.
fn quoted(s: &str) -> Option<(String, &str)> {
    let mut rest = s.strip_prefix('\'')?;
    let mut out = String::new();
    loop {
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix('\'') {
            Some(more) => {
                out.push('\'');
                rest = more;
            }
            None => return Some((out, rest)),
        }
    }
}

/// `unistr()`'s escapes, which newer versions write control characters with.
fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(more) = rest.strip_prefix('\\') {
            out.push('\\');
            rest = more;
            continue;
        }
        let (skip, digits) = match rest.as_bytes().first()? {
            b'u' => (1, 4),
            b'U' => (1, 8),
            b'+' => (1, 6),
            _ => (0, 4),
        };
        out.push(char::from_u32(u32::from_str_radix(rest.get(skip..skip + digits)?, 16).ok()?)?);
        rest = &rest[skip + digits..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_on_one_line() {
        let line = |s: &str| one_line(s, &[]).map_err(|e| e.message);
        assert_eq!(line("-- first\nSELECT 1, /* two */\n '--' , \"a\nb\"\n").unwrap(), "SELECT 1,    '--' , \"a\nb\"");
        assert_eq!(line("SELECT 'it''s\r\nso'").unwrap(), "SELECT 'it''s'||char(13)||'\nso'");
        // Commands to sqlite3 itself.
        for s in [".shell ls", "\n\n.shell ls", "-- x\n.shell ls", "/* x */.shell ls", "#x", ""] {
            assert!(line(s).unwrap_err().contains("syntax error"), "{s}");
        }
        assert!(!line("SELECT 1\n.shell ls").unwrap().contains('\n'));
        // It would wait for the rest.
        for s in ["SELECT 'a", "SELECT [a", "CREATE TRIGGER x AFTER INSERT ON t BEGIN SELECT 1;"] {
            assert!(line(s).is_err(), "{s}");
        }
        assert!(line("CREATE TRIGGER x AFTER INSERT ON t BEGIN SELECT 1; END").is_ok());
        let q = one_line("UPDATE t SET \"?1\" = ?1, b = ?2 WHERE c = ?3 AND d = ?4", &[Param::Text("it's\n".into()), Param::Number("-9223372036854775808".into()), Param::Blob("X'01'".into()), Param::Number("0.1".into())]).unwrap();
        assert_eq!(q, "UPDATE t SET \"?1\" = ('it''s'||char(10)||''), b = (-9223372036854775807 - 1) WHERE c = X'01' AND d = (0.1)");
    }

    #[test]
    fn answers_in_quote_mode() {
        let rows = parse("'a','b c'\n1,unistr('x''y\\u000d\\u000az\\\\')\nX'01ff',-Inf\nNULL,2.5\n'two\nlines, ''so''',-3\n").unwrap();
        assert_eq!(rows[1], [Value::Int(1), Value::Text("x'y\r\nz\\".into())]);
        assert_eq!(rows[2], [Value::Bytes(Bytes::Blob(vec![1, 255])), Value::Real(f64::NEG_INFINITY)]);
        assert_eq!(rows[3], [Value::Null, Value::Real(2.5)]);
        assert_eq!(rows[4], [Value::Text("two\nlines, 'so'".into()), Value::Int(-3)]);
        assert!(parse("Error\n").is_err());
        let e = error_in("Runtime error near line 3: UNIQUE constraint failed: t.a (19)\n").unwrap();
        assert_eq!((e.message.as_str(), e.code.is_some()), ("UNIQUE constraint failed: t.a", true));
        assert_eq!(error_in("Parse error near line 1: near \".\": syntax error\n  .x\n  ^--- error here").unwrap().message, "near \".\": syntax error");
        assert!(error_in("\n").is_none());
    }
}
