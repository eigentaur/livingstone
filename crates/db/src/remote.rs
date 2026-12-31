//! A SQLite database on a server, through the server's own `sqlite3` over SSH
//! ([`Live`]). Only the definitions of its tables are kept here ([`Definitions`]), and
//! fetched again when they changed: they are small, and describing a table takes many
//! questions. Rows always come from the server.
//!
//! Every connection has a `sqlite3` of its own, and all go over one [`Login`].

use std::os::unix::fs::DirBuilderExt as _;
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use livingstone_core::driver::{Connector, Engine, Interrupt, Limits, Notice, Output, Query};
use livingstone_core::{Access, ColumnMeta, DbError, Dialect, ErrorKind, Result, Rows, SchemaSummary, ServerInfo, TableDetail, TableRef, TxStatus, TypeClass, Value, ssh_login, ssh_script};
use livingstone_sqlite::Definitions;

use crate::live::{Answer, Live, Running, one_line};
use crate::tunnel::{collect, spawn, stop_child};

/// Runs on the server; `$1` is the database. See [`ssh_script`] for what it can't have.
/// What it can't do it says in its output, with a number for [`explain`]: Tailscale's
/// SSH, for one, doesn't pass a command's exit status on.
///
/// When its input ends, `sqlite3` ends, or is stopped if it is still at work: nobody
/// waits for that any more. Only by its own number: Tailscale's SSH runs every session
/// in one process group. When `sqlite3` ends first, so does the output. `-safe` (3.37) keeps SQL from starting programs and writing
/// files, see [`leaves_the_database`].
const SCRIPT: &str = r#"PATH=$PATH:/usr/local/bin:/opt/homebrew/bin; f=$1; no() { echo "livingstone-failed $1"; exit 1; }; case $f in "~/"*) f=$HOME/${f#??};; -*) f=./$f;; esac; [ -f "$f" ] || no 71; [ -r "$f" ] || no 72; command -v sqlite3 >/dev/null 2>&1 || no 73; CHECK t=$(mktemp -d) && mkfifo "$t/in" || no 75; s=; sqlite3 -init /dev/null -safe :memory: "select 1" </dev/null >/dev/null 2>&1 && s=-safe && echo livingstone-safe; sqlite3 -init /dev/null -batch $s OPTION "$f" <"$t/in" & p=$!; exec 4>"$t/in"; rm -rf "$t"; exec >&- 2>&-; cat >&4; exec 4>&-; for i in 1 2 3 4 5; do kill -0 $p 2>/dev/null || break; sleep 1; done; kill $p 2>/dev/null"#;

const FAILED: &str = "livingstone-failed ";
const OUTSIDE: &str = "SQL can't use other files or start programs on the server";
const SAFE: &str = "livingstone-safe";

pub(crate) struct RemoteSqlite {
    server: String,
    path: String,
    /// The first connection's, which the user can cancel.
    connecting: Arc<Running>,
    connected: AtomicBool,
    login: Mutex<Option<Arc<Login>>>,
}

/// An `ssh` that is logged in and does nothing else. What goes over it doesn't log in
/// again, so a password or a code is asked once, and a connection takes half the time.
struct Login {
    child: Mutex<Option<Child>>,
    /// The `ssh` ends when this closes, on quit and in a crash too.
    _stdin: Option<ChildStdin>,
    socket: String,
}

impl Login {
    fn new(server: &str, running: &Running) -> Result<Self> {
        static LAST: AtomicUsize = AtomicUsize::new(0);
        let fail = |message: String| DbError::new(ErrorKind::Connect, message);
        // (A socket's path has to be short, and $TMPDIR's isn't.)
        let folder = format!("/tmp/livingstone-{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::SeqCst));
        let command = ssh_login(server, &format!("{folder}/s")).map_err(fail)?;
        std::fs::DirBuilder::new().mode(0o700).create(&folder).map_err(|e| fail(format!("{folder}: {e}")))?;
        let mut child = spawn(&command, "ssh")?;
        let said = Arc::new(Mutex::new(String::new()));
        let errors = child.stderr.take().map(|pipe| {
            let said = said.clone();
            std::thread::spawn(move || collect(Box::new(pipe), &said))
        });
        let login = Self { _stdin: child.stdin.take(), child: Mutex::new(Some(child)), socket: format!("{folder}/s") };
        running.now.store(true, Ordering::SeqCst);
        let done = loop {
            if running.stop.load(Ordering::SeqCst) {
                break Err(DbError::cancelled());
            }
            if std::path::Path::new(&login.socket).exists() {
                break Ok(());
            }
            if !login.alive() {
                // Its last words may still be in the pipe.
                let until = Instant::now() + Duration::from_millis(500);
                while errors.as_ref().is_some_and(|e| !e.is_finished()) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let said = said.lock().map(|s| s.trim().to_owned()).unwrap_or_default();
                break Err(fail(ssh_failed(server, &said)));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        running.now.store(false, Ordering::SeqCst);
        done.map(|()| login)
    }

    fn alive(&self) -> bool {
        self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        if let Some(child) = self.child.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            stop_child(child);
        }
    }
}

fn ssh_failed(server: &str, said: &str) -> String {
    if said.is_empty() { format!("ssh couldn't start sqlite3 on {server}") } else { format!("ssh failed: {}", said.strip_prefix("ssh: ").unwrap_or(said)) }
}

impl RemoteSqlite {
    pub(crate) fn new(server: String, path: String) -> Self {
        Self { server, path, connecting: Arc::default(), connected: AtomicBool::new(false), login: Mutex::new(None) }
    }

    /// The login, and whether it is a new one. Not `lost`, over which nothing comes any more.
    fn login(&self, lost: Option<&Arc<Login>>, running: &Running) -> Result<(Arc<Login>, bool)> {
        // Whoever comes meanwhile waits for it.
        let mut login = self.login.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = login.as_ref().filter(|l| l.alive() && !lost.is_some_and(|lost| Arc::ptr_eq(l, lost))) {
            return Ok((l.clone(), false));
        }
        let new = Arc::new(Login::new(&self.server, running)?);
        *login = Some(new.clone());
        Ok((new, true))
    }
}

impl crate::Abortable for RemoteSqlite {
    fn abort(&self) {
        self.connecting.stop.store(true, Ordering::SeqCst);
    }
}

/// Its connections share it.
pub(crate) struct RemoteConnector(pub(crate) Arc<RemoteSqlite>);

impl Connector for RemoteConnector {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn connect(&self, access: Access) -> Result<Box<dyn Engine>> {
        let running = if self.0.connected.load(Ordering::SeqCst) { Arc::default() } else { self.0.connecting.clone() };
        let mut engine = RemoteEngine { remote: self.0.clone(), live: None, definitions: None, writes: access == Access::ReadWrite, running };
        engine.live()?;
        self.0.connected.store(true, Ordering::SeqCst);
        Ok(Box::new(engine))
    }
}

struct RemoteEngine {
    remote: Arc<RemoteSqlite>,
    live: Option<Server>,
    definitions: Option<Known>,
    writes: bool,
    running: Arc<Running>,
}

struct Server {
    live: Live,
    login: Arc<Login>,
    /// Its `sqlite3` keeps SQL inside the database.
    safe: bool,
    /// Older than 3.43: the last digits of a REAL can be off.
    rounds: bool,
}

struct Known {
    /// `PRAGMA schema_version`: another one after every change to them.
    version: Option<Value>,
    definitions: Definitions,
}

impl Interrupt for Running {
    fn interrupt(&self) {
        if self.now.load(Ordering::SeqCst) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }
}

/// After this long without a word, ask whether it is still there: the Mac may have slept.
const ASK_AFTER: Duration = Duration::from_secs(30);

impl RemoteEngine {
    fn in_tx(&self) -> bool {
        self.live.as_ref().is_some_and(|s| s.live.in_tx)
    }

    /// `sqlite3` on the server, started if it isn't running.
    fn live(&mut self) -> Result<&mut Server> {
        let mut lost = None;
        // In a transaction a lost one can't be replaced: that takes the error.
        if let Some(server) = &mut self.live
            && !server.live.in_tx
        {
            if !server.live.alive(None) {
                self.live = None;
            } else if server.live.used.elapsed() > ASK_AFTER && !server.live.alive(Some(Duration::from_secs(3))) {
                lost = self.live.take().map(|s| s.login);
            }
        }
        if self.live.is_none() {
            self.live = Some(self.start(lost)?);
            // The file can be another one by now.
            self.definitions = None;
        }
        Ok(self.live.as_mut().expect("started above"))
    }

    fn start(&self, lost: Option<Arc<Login>>) -> Result<Server> {
        let (login, new) = self.remote.login(lost.as_ref(), &self.running)?;
        // One that was there can be lost without knowing.
        let done = match self.start_over(login.clone(), (!new).then_some(Duration::from_secs(10))) {
            Err(e) if e.kind == ErrorKind::Disconnected && !new => self.start_over(self.remote.login(Some(&login), &self.running)?.0, None),
            done => done,
        };
        done.map_err(|e| if e.kind == ErrorKind::Disconnected { DbError::new(ErrorKind::Connect, e.message) } else { e })
    }

    /// `Err(Disconnected)` when `ssh` is why.
    fn start_over(&self, login: Arc<Login>, within: Option<Duration>) -> Result<Server> {
        let RemoteSqlite { server, path, .. } = &*self.remote;
        let script = if self.writes { SCRIPT.replace("CHECK", r#"[ -w "$f" ] || no 77;"#).replace("OPTION ", "") } else { SCRIPT.replace("CHECK ", "").replace("OPTION", "-readonly") };
        let command = ssh_script(server, &login.socket, &script, path).map_err(|e| DbError::new(ErrorKind::Connect, e))?;
        let (mut live, before) = Live::start(&command, self.running.clone(), within).map_err(|failed| {
            let (e, out, said) = *failed;
            if e.kind != ErrorKind::Disconnected {
                return e;
            }
            match out.lines().find_map(|l| l.strip_prefix(FAILED)?.trim().parse().ok()) {
                Some(n) => DbError::new(ErrorKind::Connect, explain(n, server, path, &said)),
                None => DbError::new(ErrorKind::Disconnected, ssh_failed(server, &said)),
            }
        })?;
        // Reads the file for the first time: it may not be a database.
        let answer = live.run(&Query::raw("SELECT sqlite_version(), count(*) FROM sqlite_master")).map_err(|mut e| {
            match e.kind {
                ErrorKind::Sql => e.message = format!("{path} on {server}: {}", e.message),
                ErrorKind::ReadOnly => e.message = format!("SQLite can't open {path} on {server} right now. It is in WAL mode and no program has it open, and then your user has to be able to write to its folder."),
                _ => return e,
            }
            e.kind = ErrorKind::Connect;
            e
        })?;
        let v = answer.rows.first().and_then(|r| r.first()?.to_text()).unwrap_or_default();
        let mut parts = v.split('.').filter_map(|n| n.parse::<u32>().ok());
        let rounds = (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) < (3, 43);
        Ok(Server { live, login, safe: before.lines().any(|l| l == SAFE), rounds })
    }

    /// Run it on the server.
    fn ask(&mut self, q: &Query) -> Result<Answer> {
        let was_in_tx = self.in_tx();
        let server = self.live()?;
        if !server.safe && leaves_the_database(&q.sql) {
            return Err(DbError::new(ErrorKind::Refused, OUTSIDE));
        }
        let mut answer = server.live.run(q);
        if server.rounds && let Ok(a) = &mut answer {
            a.rows.iter_mut().flatten().for_each(as_written);
        }
        // Then it ends itself.
        if matches!(&answer, Err(e) if e.kind == ErrorKind::Disconnected) && server.live.last_words().contains("in safe mode") {
            self.live = None;
            let more = if was_in_tx { ". The open transaction was rolled back." } else { "" };
            return Err(DbError::new(ErrorKind::Refused, format!("{OUTSIDE}{more}")));
        }
        if matches!(&answer, Err(e) if e.kind == ErrorKind::Cancelled) {
            self.live = None;
            let what = if was_in_tx { "Stopped, and the open transaction was rolled back." } else { "Stopped. If it was nearly done, the server may still have finished it." };
            return Err(DbError::new(ErrorKind::Cancelled, what));
        }
        answer
    }

    /// The definitions as they are now.
    fn definitions(&mut self) -> Result<&mut Definitions> {
        let version = self.ask(&Query::raw("PRAGMA schema_version"))?.rows.into_iter().next().and_then(|r| r.into_iter().next());
        if self.definitions.as_ref().is_some_and(|k| k.version == version) {
            return Ok(&mut self.definitions.as_mut().expect("just seen").definitions);
        }
        let a = self.ask(&Query::raw("SELECT type, name, sql FROM sqlite_master ORDER BY rowid"))?;
        let text = |v: &Value| v.to_text().unwrap_or_default();
        let schema: Vec<_> = a.rows.iter().filter_map(|r| Some((text(r.first()?), text(r.get(1)?), text(r.get(2)?)))).collect();
        let (definitions, missing) = Definitions::new(&schema)?;
        for name in missing {
            let q = Query::raw(format!("SELECT name, type FROM pragma_table_info('{}')", name.replace('\'', "''")));
            // One that even the server can't describe is left out.
            if let Ok(a) = self.ask(&q)
                && !a.rows.is_empty()
            {
                let columns: Vec<_> = a.rows.iter().filter_map(|r| Some((text(r.first()?), text(r.get(1)?)))).collect();
                definitions.stand_in(&name, &columns);
            }
        }
        Ok(&mut self.definitions.insert(Known { version, definitions }).definitions)
    }
}

impl Engine for RemoteEngine {
    fn server_info(&mut self) -> Result<ServerInfo> {
        let t0 = Instant::now();
        let a = self.ask(&Query::raw("SELECT sqlite_version()"))?;
        let version = a.rows.first().and_then(|r| r.first()?.to_text()).unwrap_or_default();
        Ok(ServerInfo { version: format!("SQLite {version}"), latency: t0.elapsed() })
    }

    /// Only a transaction is lost with the connection. Otherwise the next statement
    /// makes a new one.
    fn alive(&mut self, probe: Option<Duration>) -> bool {
        match &mut self.live {
            Some(server) if server.live.in_tx => server.live.alive(probe),
            _ => true,
        }
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        self.running.clone()
    }

    fn settle(&mut self) {
        self.running.stop.store(false, Ordering::SeqCst);
    }

    fn query(&mut self, q: &Query) -> Result<Rows> {
        let a = self.ask(q)?;
        Ok(Rows { columns: named(a.names, &a.rows), rows: a.rows })
    }

    fn execute(&mut self, q: &Query) -> Result<u64> {
        // Lost or cancelled, it was rolled back by that.
        if q.sql == "ROLLBACK" && !self.in_tx() {
            return Ok(0);
        }
        self.ask(q).map(|a| a.changes)
    }

    fn run_user(&mut self, sql: &str, limits: Limits) -> Result<Output> {
        // The definitions say what columns there will be and of what type, whether it
        // only reads, and where in it an error is. `sqlite3` says none of that.
        let here = self.definitions()?.check(sql);
        let line = match one_line(sql, &[]) {
            Ok(line) => line,
            Err(e) => return Err(here.err().unwrap_or(e)),
        };
        let Limits { max_rows, cell_limit, .. } = limits;
        // One row more than wanted says there are more, and the rest isn't sent.
        let some = |sql: &str| format!("SELECT * FROM ({}) LIMIT {}", sql.trim_end_matches([';', ' ']), max_rows.saturating_add(1));
        let starts = |words: &[&str]| words.iter().any(|w| line.get(..w.len()).is_some_and(|l| l.eq_ignore_ascii_case(w)) && !line[w.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_'));
        let (q, cut) = match &here {
            Ok((columns, true)) if starts(&["SELECT", "VALUES", "WITH"]) => {
                if columns.len() < 500 { (some_of_each(&some(&line), columns.len(), limits), true) } else { (some(&line), false) }
            }
            // The server has a function or a temporary table that isn't known here.
            Err(e) if e.message.starts_with("no such") && starts(&["SELECT", "VALUES"]) => (some(&line), false),
            _ => (line, false),
        };
        let a = self.ask(&Query::raw(q)).map_err(|mut e| {
            if let Err(here) = &here
                && here.message == e.message
            {
                (e.position, e.code) = (here.position, here.code.clone());
            }
            e
        })?;
        let columns = match here {
            Ok((columns, _)) if !columns.is_empty() => columns,
            _ if a.names.is_empty() => return Ok(Output::Affected { rows: a.all_changes }),
            _ => named(a.names, &a.rows),
        };
        let more_available = a.rows.len() > max_rows;
        let short = |v: Value| match v {
            Value::Text(t) => Value::truncate_text(t, cell_limit),
            Value::Bytes(b) => Value::truncate_bytes(b, cell_limit),
            other => other,
        };
        let whole = |row: Vec<Value>| -> Vec<Value> {
            if !cut {
                return row.into_iter().map(short).collect();
            }
            let mut row = row.into_iter();
            std::iter::from_fn(|| Some((row.next()?, row.next()?)))
                .map(|(v, length)| match (short(v), length) {
                    (Value::Truncated(mut t), Value::Int(n)) => {
                        t.total_len = n as u64;
                        Value::Truncated(t)
                    }
                    (v, _) => v,
                })
                .collect()
        };
        let rows = a.rows.into_iter().take(max_rows).map(whole).collect();
        Ok(Output::Rows { rows: Rows { columns, rows }, more_available })
    }

    fn tx_status(&mut self) -> Result<TxStatus> {
        Ok(if self.in_tx() { TxStatus::InTransaction } else { TxStatus::Idle })
    }

    fn drain_notices(&mut self) -> Vec<Notice> {
        Vec::new()
    }

    fn catalog(&mut self) -> Result<Vec<SchemaSummary>> {
        self.definitions()?.engine().catalog()
    }

    /// Not every `sqlite3` can tell. Then there are none.
    fn table_sizes(&mut self) -> Result<Vec<(TableRef, u64)>> {
        match self.ask(&Query::raw("SELECT name, sum(pgsize) FROM dbstat GROUP BY name")) {
            Ok(a) => Ok(a.rows.iter().filter_map(|r| match (r.first()?.to_text()?, r.get(1)?) {
                (name, Value::Int(n)) => Some((TableRef::new(None, &name), *n as u64)),
                _ => None,
            }).collect()),
            Err(e) if e.kind == ErrorKind::Sql => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn table_detail(&mut self, table: &TableRef) -> Result<TableDetail> {
        self.definitions()?.engine().table_detail(table)
    }

    fn table_ddl(&mut self, table: &TableRef) -> Result<String> {
        self.definitions()?.engine().table_ddl(table)
    }
}

/// The rows of `sql`, which has a LIMIT, with only the start of long texts and blobs, and
/// after each column how many bytes it is. The second LIMIT keeps SQLite from putting
/// the query's expressions in here, where they would be worked out four times.
fn some_of_each(sql: &str, columns: usize, limits: Limits) -> String {
    let names: Vec<String> = (0..columns).map(|i| format!("c{i}")).collect();
    let long = |c: &String| format!("typeof({c}) IN ('text','blob')");
    let each: Vec<String> = names.iter().map(|c| format!("CASE WHEN {0} THEN substr({c},1,{1}) ELSE {c} END,CASE WHEN {0} THEN length(CAST({c} AS BLOB)) END", long(c), limits.cell_limit + 1)).collect();
    format!("WITH r({}) AS ({sql}) SELECT {} FROM r LIMIT {}", names.join(","), each.join(","), limits.max_rows.saturating_add(1))
}

/// Columns known by name only: of the type their values have.
fn named(names: Vec<String>, rows: &[Vec<Value>]) -> Arc<[ColumnMeta]> {
    let class = |i: usize| match rows.iter().filter_map(|r| r.get(i)).find(|v| !v.is_null()) {
        Some(Value::Int(_)) => TypeClass::Integer,
        Some(Value::Real(_)) => TypeClass::Float,
        _ => TypeClass::Other,
    };
    names.into_iter().enumerate().map(|(i, name)| ColumnMeta { name, class: class(i), type_name: String::new() }).collect()
}

/// Before 3.43, `sqlite3` can print 88.1 as 88.099999999999994316. If a REAL is as good
/// as one with 15 digits, it was that one.
fn as_written(v: &mut Value) {
    if let Value::Real(r) = v
        && let Ok(short) = format!("{r:.14e}").parse::<f64>()
        && (short - *r).abs() <= r.abs() * 4e-16
    {
        *r = short;
    }
}

/// `sqlite3` adds functions to SQL that read and write files and start programs. Its
/// `-safe` turns them off, but older ones don't have that.
fn leaves_the_database(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    ["edit", "writefile", "readfile", "load_extension", "fsdir", "lsmode", "zipfile"].iter().any(|f| {
        sql.match_indices(f).any(|(i, _)| {
            let apart = !sql[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_');
            let after = sql[i + f.len()..].trim_start_matches(['"', '`', ']']);
            apart && (after.trim_start().starts_with('(') || after.trim_start().starts_with("/*") || after.trim_start().starts_with("--"))
        })
    }) || sql.trim_start().starts_with("attach") || (sql.trim_start().starts_with("vacuum") && sql.contains("into"))
}

/// What the script couldn't do, and what to do about it.
fn explain(number: u32, server: &str, path: &str, said: &str) -> String {
    match number {
        71 => format!("There is no file {path} on {server}"),
        72 => format!("Your user on {server} may not read {path}"),
        73 => format!("sqlite3 isn't installed on {server}. Livingstone reads the database through it. On Debian or Ubuntu: sudo apt install sqlite3"),
        77 => format!("Your user on {server} may read {path}, but not change it. Turn on Read-only to open it."),
        _ => format!("{server} has no room for a temporary file: {said}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_that_leaves_the_database() {
        for sql in ["SELECT writefile('a', 'b')", "select 1, \"Edit\" ('x', 'vi')", "SELECT load_extension/**/('x')", "ATTACH 'x' AS y"] {
            assert!(leaves_the_database(sql), "{sql}");
        }
        for sql in ["SELECT edit FROM t", "SELECT credit(1)", "SELECT edited (1)"] {
            assert!(!leaves_the_database(sql), "{sql}");
        }
    }

    #[test]
    fn reals_as_they_were_written() {
        let fixed = |r: f64| {
            let mut v = Value::Real(r);
            as_written(&mut v);
            v
        };
        assert_eq!(fixed(88.1_f64.next_up()), Value::Real(88.1));
        assert_eq!(fixed(1. / 3.), Value::Real(1. / 3.));
    }
}
