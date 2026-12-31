//! The worker: one OS thread per connection. It owns the `Engine` and every piece of
//! per-connection state (browse anchors, transaction mode), so nothing here needs a lock
//! except the cancel bookkeeping in `Shared`. Private to core.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::time::{Instant, SystemTime};

use futures_channel::oneshot;

use crate::browse::{self, BrowseQuery, PageStart};
use crate::catalog::{ColumnIdx, SchemaSummary, TableDetail, TableRef};
use crate::driver::{Connector, Engine, Limits, Output};
use crate::edits::{self, ChangedCell, CommitReport, Committed, EditBatch, EditKind, RowKey, RowRef};
use crate::error::{DbError, ErrorKind, Result};
use crate::session::{
    Access, ExecOptions, Handle, Notice, Page, Reply, ScriptOutput, SessionInfo, Shared, StatementOutput,
    StatementResult, TxMode, TxStatus, next_id,
};
use crate::sql::{self, Dialect, Query, StatementClass};
use crate::value::{Rows, Value};

type Tx<T> = oneshot::Sender<Result<T>>;

/// Max rows per page request.
const MAX_PAGE: u64 = 10_000;
/// The row whose change could not be saved, and why.
type Refusal = Box<(RowRef, DbError)>;
/// Use a keyset anchor plus OFFSET when the gap from the anchor is at most this.
const MAX_SKIP: u64 = 2_000;
const MAX_ANCHORS: usize = 4_096;

/// Unused for this long, a connection is asked whether it still works before it is
/// used: a Mac that slept or changed networks doesn't hear that it was dropped.
const PROBE_AFTER: Duration = Duration::from_secs(45);
/// How long that may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Envelope {
    pub(crate) state: Arc<crate::session::CmdState>,
    pub(crate) cmd: Command,
}

/// Every request a handle can make. Handles are the only constructors.
pub(crate) enum Command {
    Catalog(Tx<Vec<SchemaSummary>>),
    Sizes(Tx<Vec<(TableRef, u64)>>),
    Table(TableRef, Tx<Arc<TableDetail>>),
    Ddl(TableRef, Tx<String>),
    Page { browse: u64, query: Arc<BrowseQuery>, range: Range<u64>, reply: Tx<Page> },
    Count { query: Arc<BrowseQuery>, reply: Tx<u64> },
    Export { query: Arc<BrowseQuery>, columns: Vec<ColumnIdx>, reply: Tx<Rows> },
    CloseBrowse(u64),
    Cell { detail: Arc<TableDetail>, key: RowKey, column: ColumnIdx, reply: Tx<Value> },
    Commit(EditBatch, Tx<Committed>),
    Run { script: String, opts: ExecOptions, reply: Tx<ScriptOutput> },
    SetMode(TxMode, Tx<()>),
    EndTx(bool, Tx<TxStatus>),
    Status(Tx<TxStatus>),
}

impl Command {
    /// Answer with `e` without running.
    fn fail(self, e: DbError) {
        match self {
            Command::Catalog(r) => drop(r.send(Err(e))),
            Command::Sizes(r) => drop(r.send(Err(e))),
            Command::Table(_, r) => drop(r.send(Err(e))),
            Command::Ddl(_, r) => drop(r.send(Err(e))),
            Command::Page { reply, .. } => drop(reply.send(Err(e))),
            Command::Count { reply, .. } => drop(reply.send(Err(e))),
            Command::Export { reply, .. } => drop(reply.send(Err(e))),
            Command::CloseBrowse(_) => {}
            Command::Cell { reply, .. } => drop(reply.send(Err(e))),
            Command::Commit(_, r) => drop(r.send(Err(e))),
            Command::Run { reply, .. } => drop(reply.send(Err(e))),
            Command::SetMode(_, r) => drop(r.send(Err(e))),
            Command::EndTx(_, r) => drop(r.send(Err(e))),
            Command::Status(r) => drop(r.send(Err(e))),
        }
    }
}

/// Spawn a connection's worker. `make` turns the plumbing into the handle type the
/// caller wants (`Session` or `Console`); it runs on the worker thread once connected.
pub(crate) fn spawn<T: Send + 'static>(
    name: String,
    access: Access,
    connector: Arc<dyn Connector>,
    make: impl FnOnce(Handle) -> T + Send + 'static,
) -> Reply<T> {
    let (tx, rx) = oneshot::channel();
    #[cfg(not(target_family = "wasm"))]
    let thread_label = name.clone();
    let start = move || -> Option<(Worker, mpsc::Receiver<Envelope>)> {
        let mut engine = match connector.connect(access) {
            Ok(e) => e,
            Err(e) => {
                let _ = tx.send(Err(e));
                return None;
            }
        };
        let server = match engine.server_info() {
            Ok(s) => s,
            Err(e) => {
                let _ = tx.send(Err(e));
                return None;
            }
        };
        let shared = Arc::new(Shared {
            running: Mutex::new(None),
            interrupted: Default::default(),
            interrupt: Mutex::new(engine.interrupter()),
        });
        let info = Arc::new(SessionInfo { id: next_id(), name, access, dialect: connector.dialect(), server });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let handle = Handle { info: info.clone(), commands: cmd_tx, shared: shared.clone() };
        if tx.send(Ok(make(handle))).is_err() {
            return None; // caller gave up; dropping the handle ends the worker
        }
        let worker = Worker {
            engine,
            connector,
            info,
            shared,
            mode: TxMode::AutoCommit,
            browses: HashMap::new(),
            used: SystemTime::now(),
            in_tx: false,
            ran: false,
            lost: false,
            reconnected: false,
        };
        Some((worker, cmd_rx))
    };
    #[cfg(not(target_family = "wasm"))]
    {
        let thread_name = format!("db:{thread_label}");
        // If the thread cannot spawn, the closure (and `tx`) drop: the Reply resolves
        // `Disconnected`.
        let _ = std::thread::Builder::new().name(thread_name).spawn(move || {
            if let Some((worker, commands)) = start() {
                worker.run(commands);
            }
        });
    }
    #[cfg(target_family = "wasm")]
    if let Some(worker) = start() {
        inline::adopt(worker);
    }
    Reply::detached(rx)
}

/// The browser build has no threads: each worker lives here, on the one thread, and
/// runs a command as soon as it is sent (`Handle::send` calls `pump`). Replies are
/// ready by the time anyone awaits them.
#[cfg(target_family = "wasm")]
pub(crate) mod inline {
    use std::cell::RefCell;
    use std::sync::mpsc::{self, TryRecvError};

    use super::{Envelope, Worker};

    thread_local! {
        static WORKERS: RefCell<Vec<(Worker, mpsc::Receiver<Envelope>)>> = const { RefCell::new(Vec::new()) };
        static PUMPING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    pub(super) fn adopt(worker: (Worker, mpsc::Receiver<Envelope>)) {
        WORKERS.with(|w| w.borrow_mut().push(worker));
        pump();
    }

    /// Run every waiting command, on every worker, until none is left. Re-entrant
    /// calls (a command that sends another) return at once: the outer loop runs it.
    pub(crate) fn pump() {
        if PUMPING.with(|p| p.replace(true)) {
            return;
        }
        loop {
            // Take the workers out while they run, so a command may adopt a new one.
            let mut workers = WORKERS.with(|w| std::mem::take(&mut *w.borrow_mut()));
            let mut ran = false;
            let mut kept = Vec::with_capacity(workers.len());
            for (mut worker, commands) in workers.drain(..) {
                loop {
                    match commands.try_recv() {
                        Ok(envelope) => {
                            worker.handle(envelope);
                            ran = true;
                        }
                        Err(TryRecvError::Empty) => {
                            kept.push((worker, commands));
                            break;
                        }
                        Err(TryRecvError::Disconnected) => {
                            worker.finish();
                            break;
                        }
                    }
                }
            }
            WORKERS.with(|w| {
                let mut w = w.borrow_mut();
                kept.append(&mut w);
                *w = kept;
            });
            if !ran {
                break;
            }
        }
        PUMPING.with(|p| p.set(false));
    }
}

struct BrowseState {
    /// Row offset → order key of the row just before it.
    anchors: BTreeMap<u64, Vec<Value>>,
}

struct Worker {
    engine: Box<dyn Engine>,
    /// Opens the connection again when it was lost.
    connector: Arc<dyn Connector>,
    info: Arc<SessionInfo>,
    shared: Arc<Shared>,
    mode: TxMode,
    browses: HashMap<u64, BrowseState>,
    /// When the server last answered. Wall-clock time: a Mac asleep counts.
    used: SystemTime,
    /// A transaction was left open: losing the connection loses its changes.
    in_tx: bool,
    /// The user has run SQL on this connection, so it may have had settings.
    ran: bool,
    /// The server said the connection is over, whatever the engine knows yet.
    lost: bool,
    /// Reconnected since: the next script says so.
    reconnected: bool,
}

impl Worker {
    #[cfg(not(target_family = "wasm"))]
    fn run(mut self, commands: mpsc::Receiver<Envelope>) {
        let every = self.connector.keepalive();
        loop {
            let next = match every {
                Some(d) => commands.recv_timeout(d),
                None => commands.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(envelope) => self.handle(envelope),
                // Found dead, it stays so until it is needed: reconnecting unasked could
                // open a sign-in page out of nowhere.
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.engine.alive(None) && self.engine.alive(Some(PROBE_TIMEOUT)) {
                        self.used = SystemTime::now();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.finish();
    }

    /// Before a command: a connection that works, reconnecting if it was lost.
    fn revive(&mut self) -> Result<()> {
        let idle = self.used.elapsed().is_ok_and(|d| d > PROBE_AFTER);
        if !self.lost && self.engine.alive(idle.then_some(PROBE_TIMEOUT)) {
            return Ok(());
        }
        let lost_tx = std::mem::take(&mut self.in_tx);
        self.reconnect()?;
        if lost_tx {
            // Whatever comes next was meant for that transaction.
            return Err(DbError::new(
                ErrorKind::Disconnected,
                "The connection was lost, and its open transaction was rolled back. It is connected again, so you can start over.",
            ));
        }
        Ok(())
    }

    /// A new connection in place of the lost one. Everything else (paging, unsaved
    /// edits, the commit mode) is kept on this side and carries on.
    fn reconnect(&mut self) -> Result<()> {
        let mut engine = self.connector.connect(self.info.access)?;
        *self.shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()) = engine.interrupter();
        std::mem::swap(&mut self.engine, &mut engine);
        self.lost = false;
        self.used = SystemTime::now();
        self.reconnected = self.ran;
        Ok(())
    }

    /// Whether this failure means the connection is gone.
    fn gone<T>(&mut self, out: &Result<T>) -> bool {
        self.lost |= matches!(out, Err(e) if e.kind == ErrorKind::Disconnected) || !self.engine.alive(None);
        self.lost && out.is_err()
    }

    /// Run something that only reads. If the connection is lost under it, reconnect
    /// and run it once more. Writes and the user's SQL never go through here: those
    /// may have been carried out.
    fn read<T>(&mut self, f: impl Fn(&mut Self) -> Result<T>) -> Result<T> {
        let out = f(self);
        if self.gone(&out) && !self.in_tx {
            self.reconnect()?;
            return f(self);
        }
        out
    }

    fn handle(&mut self, Envelope { state, cmd }: Envelope) {
        {
                // Checked under the same lock `CancelHandle::cancel` takes, so a cancel
                // either sees this command running or the command sees the cancel.
            let mut running = self.shared.running.lock().unwrap_or_else(|e| e.into_inner());
            if state.cancelled.load(Ordering::SeqCst) {
                drop(running);
                cmd.fail(DbError::cancelled());
                return;
            }
            if state.abandoned.load(Ordering::SeqCst) && !matches!(cmd, Command::CloseBrowse(_)) {
                return; // nobody is waiting for it
            }
            *running = Some(state.id);
        }
        let local = matches!(cmd, Command::CloseBrowse(_));
        match if local { Ok(()) } else { self.revive() } {
            Ok(()) => self.dispatch(cmd),
            Err(e) => cmd.fail(e),
        }
        if !local && !self.lost && self.engine.alive(None) {
            self.used = SystemTime::now();
        }
        *self.shared.running.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.settle_if_interrupted();
    }

    /// Last handle dropped: leave nothing half-done behind.
    fn finish(mut self) {
        if self.lost || !self.engine.alive(None) {
            return;
        }
        if !matches!(self.engine.tx_status(), Ok(TxStatus::Idle)) {
            let _ = self.engine.execute(&Query::raw("ROLLBACK"));
        }
    }

    fn settle_if_interrupted(&mut self) {
        if self.shared.interrupted.swap(false, Ordering::SeqCst) {
            self.engine.settle();
        }
    }

    fn dispatch(&mut self, cmd: Command) {
        match cmd {
            Command::Catalog(r) => drop(r.send(self.read(|w| w.guarded(|e| e.catalog())))),
            Command::Sizes(r) => drop(r.send(self.read(|w| w.guarded(|e| e.table_sizes())))),
            Command::Table(t, r) => drop(r.send(self.read(|w| w.guarded(|e| e.table_detail(&t))).map(Arc::new))),
            Command::Ddl(t, r) => drop(r.send(self.read(|w| w.guarded(|e| e.table_ddl(&t))))),
            Command::Page { browse, query, range, reply } => drop(reply.send(self.read(|w| w.page(browse, &query, range.clone())))),
            Command::Count { query, reply } => drop(reply.send(self.read(|w| w.count(&query)))),
            Command::Export { query, columns, reply } => {
                let (q, columns) = browse::export_query(self.dialect(), &query, &columns);
                drop(reply.send(self.read(|w| w.guarded(|e| e.query(&q))).map(|raw| Rows { columns, rows: raw.rows })));
            }
            Command::CloseBrowse(id) => {
                self.browses.remove(&id);
            }
            Command::Cell { detail, key, column, reply } => drop(reply.send(self.read(|w| w.cell(&detail, &key, column)))),
            Command::Commit(batch, r) => drop(r.send(self.commit(&batch))),
            Command::Run { script, opts, reply } => drop(reply.send(Ok(self.run_script(&script, opts)))),
            Command::SetMode(m, r) => drop(r.send(self.set_mode(m))),
            Command::EndTx(commit, r) => drop(r.send(self.end_tx(commit))),
            Command::Status(r) => drop(r.send(self.engine.tx_status())),
        }
    }

    fn dialect(&self) -> Dialect {
        self.info.dialect
    }

    /// On read-only pg connections, run `f` inside `BEGIN READ ONLY … ROLLBACK`. The
    /// rollback also undoes any `set_config(...)` that tried to lift read-only.
    /// (SQLite is opened read-only by the engine, which cannot be undone.)
    fn guarded<T>(&mut self, f: impl FnOnce(&mut dyn Engine) -> Result<T>) -> Result<T> {
        if self.info.access == Access::ReadWrite || self.dialect() != Dialect::Postgres {
            return f(&mut *self.engine);
        }
        self.engine.execute(&Query::raw("BEGIN READ ONLY"))?;
        let out = f(&mut *self.engine);
        self.settle_if_interrupted();
        let rollback = self.engine.execute(&Query::raw("ROLLBACK"));
        let v = out?;
        rollback?;
        Ok(v)
    }

    fn page(&mut self, id: u64, query: &BrowseQuery, range: Range<u64>) -> Result<Page> {
        let limit = range.end.saturating_sub(range.start).min(MAX_PAGE) as u32;
        let anchors = &self.browses.entry(id).or_insert_with(|| BrowseState { anchors: BTreeMap::new() }).anchors;
        let start = match anchors.range(..=range.start).next_back() {
            Some((&at, key)) if range.start > 0 && range.start - at <= MAX_SKIP => {
                PageStart::After { key: key.clone(), skip: range.start - at }
            }
            _ => PageStart::Offset(range.start),
        };
        let plan = browse::page_plan(self.dialect(), query, &start, limit);
        if limit == 0 {
            return Ok(Page { offset: range.start, rows: plan.fold(&[]) });
        }
        let raw = self.guarded(|e| e.query(&plan.query))?;
        if let (Some(last), true) = (raw.rows.last(), plan.keyset_capable()) {
            let state = self.browses.get_mut(&id).expect("inserted above");
            if state.anchors.len() >= MAX_ANCHORS {
                state.anchors.clear();
            }
            if let Some(key) = plan.order_key(last) {
                state.anchors.insert(range.start + raw.rows.len() as u64, key);
            }
        }
        Ok(Page { offset: range.start, rows: plan.fold(&raw.rows) })
    }

    fn count(&mut self, query: &BrowseQuery) -> Result<u64> {
        let q = browse::count_query(self.dialect(), query);
        let rows = self.guarded(|e| e.query(&q))?;
        match rows.rows.first().and_then(|r| r.first()) {
            Some(Value::Int(n)) if *n >= 0 => Ok(*n as u64),
            other => Err(DbError::new(ErrorKind::Internal, format!("count returned {other:?}"))),
        }
    }

    fn cell(&mut self, detail: &TableDetail, key: &RowKey, column: ColumnIdx) -> Result<Value> {
        let q = browse::cell_query(self.dialect(), detail, key, column)?;
        let rows = self.guarded(|e| e.query(&q))?;
        rows.rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next())
            .ok_or_else(|| DbError::new(ErrorKind::Conflict, "the row no longer exists"))
    }

    fn commit(&mut self, batch: &EditBatch) -> Result<Committed> {
        if batch.session != self.info.id {
            return Err(DbError::new(ErrorKind::Internal, "edit batch belongs to another session"));
        }
        if self.info.access == Access::ReadOnly {
            return Err(DbError::new(ErrorKind::ReadOnly, "connection is read-only"));
        }
        let plan = edits::plan_commit(self.dialect(), batch)?;
        if plan.is_empty() {
            return Ok(Committed::Saved(CommitReport::default()));
        }
        let checks = edits::plan_checks(self.dialect(), batch)?;
        if self.engine.tx_status()? != TxStatus::Idle {
            return Err(DbError::new(ErrorKind::Refused, "a transaction is already open on this connection"));
        }
        // SQLite: nobody else writes between looking at the rows and changing them.
        self.engine.execute(&Query::raw(if self.dialect() == Dialect::Sqlite { "BEGIN IMMEDIATE" } else { "BEGIN" }))?;
        match self.check(&checks).and_then(|changed| if changed.is_empty() { self.apply(batch, &plan).map(Committed::Saved) } else { Ok(Committed::Changed(changed)) }) {
            Ok(changed @ (Committed::Changed(_) | Committed::Refused(..))) => {
                let _ = self.engine.execute(&Query::raw("ROLLBACK"));
                Ok(changed)
            }
            Ok(saved) => match self.engine.execute(&Query::raw("COMMIT")) {
                Ok(_) => Ok(saved),
                // The one moment that can't be known: COMMIT was sent, no answer came.
                Err(e) if self.gone::<()>(&Err(e.clone())) => Err(DbError::new(
                    ErrorKind::Disconnected,
                    "The connection was lost while committing, so the changes may or may not be saved. Reload the table to see before you save again.",
                )),
                Err(e) => {
                    let _ = self.engine.execute(&Query::raw("ROLLBACK"));
                    Err(e)
                }
            },
            Err(refused) if self.gone::<()>(&Err(refused.1.clone())) => {
                Err(DbError::new(ErrorKind::Disconnected, "The connection was lost before the changes were saved. Nothing was saved. Save again to reconnect."))
            }
            Err(refused) => {
                let (row, e) = *refused;
                self.settle_if_interrupted();
                let _ = self.engine.execute(&Query::raw("ROLLBACK"));
                if e.kind == ErrorKind::Cancelled { Err(e) } else { Ok(Committed::Refused(row, e)) }
            }
        }
    }

    /// What others changed under the staged edits, all of it, before anything is written.
    fn check(&mut self, checks: &[edits::Check]) -> Result<Vec<ChangedCell>, Refusal> {
        let mut changed = Vec::new();
        for c in checks {
            let of_row = self.engine.query(&c.plan.query).and_then(|raw| c.changed(&raw.rows));
            changed.extend(of_row.map_err(|e| Box::new((RowRef::Existing(c.key.clone()), e)))?);
        }
        Ok(changed)
    }

    fn apply(&mut self, batch: &EditBatch, plan: &[edits::Step]) -> Result<CommitReport, Refusal> {
        let mut report = CommitReport::default();
        for step in plan {
            match &step.rows[..] {
                [row] => self.apply_step(step).map_err(|e| Box::new((row.clone(), e)))?,
                rows => self.apply_many(batch, step, rows)?,
            }
            let n = step.rows.len() as u64;
            match step.kind {
                EditKind::Delete => report.deleted += n,
                EditKind::Update => report.updated += n,
                EditKind::Insert => report.inserted += n,
            }
        }
        Ok(report)
    }

    fn apply_step(&mut self, step: &edits::Step) -> Result<()> {
        let got = self.engine.execute(&step.query)?;
        let rows = step.rows.len() as u64;
        if got != rows {
            let meant = if rows == 1 { "one".to_string() } else { rows.to_string() };
            return Err(DbError::new(ErrorKind::Conflict, format!("This would change {got} rows instead of {meant}. The row may have been changed or deleted elsewhere.")));
        }
        Ok(())
    }

    /// `step`, or nothing of it if it fails. The transaction stays usable.
    fn try_step(&mut self, step: &edits::Step) -> Result<()> {
        self.engine.execute(&Query::raw("SAVEPOINT livingstone"))?;
        let out = self.apply_step(step);
        let over = matches!(&out, Err(e) if e.kind == ErrorKind::Cancelled) || self.gone(&out);
        if !over {
            if out.is_err() {
                self.engine.execute(&Query::raw("ROLLBACK TO SAVEPOINT livingstone"))?;
            }
            self.engine.execute(&Query::raw("RELEASE SAVEPOINT livingstone"))?;
        }
        out
    }

    /// Change or delete several rows with one statement. The database doesn't say which row it
    /// refused, so then they go one by one, to name it. A row others refer to may go
    /// after those: the refused ones are tried again for as long as that helps.
    fn apply_many(&mut self, batch: &EditBatch, step: &edits::Step, rows: &[RowRef]) -> Result<(), Refusal> {
        let over = |w: &mut Self, e: &DbError| e.kind == ErrorKind::Cancelled || w.gone::<()>(&Err(e.clone()));
        let Err(e) = self.try_step(step) else { return Ok(()) };
        if over(self, &e) {
            return Err(Box::new((rows[0].clone(), e)));
        }
        let mut left = rows.to_vec();
        loop {
            let mut refused = Vec::new();
            // From the last: replies tend to come after what they reply to, and SQLite
            // doesn't count the rows that go along with another (ON DELETE CASCADE).
            for row in left.iter().rev() {
                let RowRef::Existing(key) = row else { continue };
                let one = edits::plan_one(self.dialect(), batch, step.kind, key).and_then(|s| self.try_step(&s));
                let Err(e) = one else { continue };
                if over(self, &e) {
                    return Err(Box::new((row.clone(), e)));
                }
                refused.push((row.clone(), e));
            }
            if refused.is_empty() {
                return Ok(());
            }
            refused.reverse();
            if refused.len() == left.len() {
                // Rather what the database said than a row that went along with another.
                let at = refused.iter().position(|(_, e)| e.kind != ErrorKind::Conflict).unwrap_or(0);
                return Err(Box::new(refused.swap_remove(at)));
            }
            left = refused.into_iter().map(|(row, _)| row).collect();
        }
    }

    fn run_script(&mut self, script: &str, opts: ExecOptions) -> ScriptOutput {
        let t0 = Instant::now();
        let mut statements = Vec::new();
        for span in sql::split(self.dialect(), script) {
            let s0 = Instant::now();
            let mut result = self.run_statement(&script[span.clone()], opts).map_err(|mut e| {
                e.position = e.position.map(|p| span.start + p);
                e
            });
            if self.gone(&result) {
                result = Err(DbError::new(
                    ErrorKind::Disconnected,
                    "The connection was lost while this ran, so it may or may not have taken effect. Check before you run it again. The next run reconnects.",
                ));
            }
            let failed = result.is_err();
            let mut notices = self.engine.drain_notices();
            if std::mem::take(&mut self.reconnected) {
                notices.insert(0, Notice { severity: "NOTE".into(), message: "The connection had been lost and is new: settings made with SET and temporary tables are gone.".into() });
            }
            statements.push(StatementOutput { span, elapsed: s0.elapsed(), notices, result });
            if failed {
                break;
            }
        }
        self.ran = true;
        // Lost: the server rolled back whatever was open.
        let tx_status = if !self.lost && self.engine.alive(None) { self.engine.tx_status().unwrap_or(TxStatus::Failed) } else { TxStatus::Idle };
        self.in_tx = tx_status != TxStatus::Idle;
        ScriptOutput { statements, tx_status, mode: self.mode, elapsed: t0.elapsed() }
    }

    fn run_statement(&mut self, text: &str, opts: ExecOptions) -> Result<StatementResult> {
        let class = sql::classify(text);
        if self.info.access == Access::ReadOnly && class == StatementClass::TransactionControl {
            return Err(DbError::new(ErrorKind::Refused, "transaction control is disabled on read-only connections"));
        }
        if self.mode == TxMode::Manual && class != StatementClass::TransactionControl && self.engine.tx_status()? == TxStatus::Idle {
            self.engine.execute(&Query::raw("BEGIN"))?;
        }
        let limits = Limits { max_rows: opts.max_rows, cell_limit: opts.cell_limit };
        let out = self.guarded(|e| e.run_user(text, limits));
        if matches!(&out, Err(e) if e.kind == ErrorKind::Cancelled) {
            self.settle_if_interrupted();
        }
        Ok(match out? {
            Output::Rows { rows, more_available } => StatementResult::Rows { rows, more_available },
            Output::Affected { rows } => StatementResult::Affected { rows },
        })
    }

    fn set_mode(&mut self, mode: TxMode) -> Result<()> {
        if mode == self.mode {
            return Ok(());
        }
        if mode == TxMode::Manual && self.info.access == Access::ReadOnly {
            return Err(DbError::new(ErrorKind::Refused, "read-only connections run every statement on its own"));
        }
        if mode == TxMode::AutoCommit && self.engine.tx_status()? != TxStatus::Idle {
            return Err(DbError::new(ErrorKind::Refused, "commit or roll back the open transaction first"));
        }
        self.mode = mode;
        Ok(())
    }

    fn end_tx(&mut self, commit: bool) -> Result<TxStatus> {
        if self.engine.tx_status()? == TxStatus::Idle {
            return Ok(TxStatus::Idle);
        }
        let done = self.engine.execute(&Query::raw(if commit { "COMMIT" } else { "ROLLBACK" }));
        if self.gone(&done) {
            self.in_tx = false;
            return Err(DbError::new(
                ErrorKind::Disconnected,
                if commit { "The connection was lost while committing, so the changes may or may not be saved. Check before you make them again." } else { "The connection was lost, which rolled the transaction back." },
            ));
        }
        done?;
        let status = self.engine.tx_status()?;
        self.in_tx = status != TxStatus::Idle;
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::fixtures::orders;
    use crate::catalog::ServerInfo;
    use crate::driver::Interrupt;
    use crate::edits::{CellInput, RowRef};
    use crate::session::{Session, open};
    use crate::value::Rows;
    use futures_executor::block_on;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    /// A scriptable engine: records every statement, can block, can be interrupted.
    #[derive(Clone)]
    struct Fake {
        dialect: Dialect,
        log: Arc<Mutex<Vec<String>>>,
        /// Queries containing "SLOW" wait here until released or interrupted.
        gate: Arc<Mutex<Option<Receiver<()>>>>,
        interrupted: Arc<AtomicBool>,
        affected: Arc<Mutex<u64>>,
        in_tx: Arc<Mutex<bool>>,
        /// The connection this one is: dead once `cut` reaches it.
        nth: usize,
        opened: Arc<std::sync::atomic::AtomicUsize>,
        cut: Arc<std::sync::atomic::AtomicUsize>,
        /// Cut the connection when a statement containing this arrives.
        cut_on: Arc<Mutex<Option<&'static str>>>,
        keepalive: Option<Duration>,
    }

    impl Fake {
        fn connections(&self) -> usize {
            self.opened.load(Ordering::SeqCst)
        }
        fn dead(&self) -> bool {
            self.nth <= self.cut.load(Ordering::SeqCst)
        }
        /// Drop every connection opened so far.
        fn cut_now(&self) {
            self.cut.store(self.opened.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        fn new(dialect: Dialect) -> (Self, Sender<()>) {
            let (tx, rx) = channel();
            let f = Fake {
                dialect,
                log: Default::default(),
                gate: Arc::new(Mutex::new(Some(rx))),
                interrupted: Default::default(),
                affected: Arc::new(Mutex::new(1)),
                in_tx: Default::default(),
                nth: 0,
                opened: Default::default(),
                cut: Default::default(),
                cut_on: Default::default(),
                keepalive: None,
            };
            (f, tx)
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        fn record(&self, s: &str) -> Result<()> {
            if self.dead() {
                return Err(DbError::disconnected());
            }
            self.log.lock().unwrap().push(s.to_owned());
            let cut = self.cut_on.lock().unwrap().is_some_and(|c| s.contains(c));
            if cut {
                *self.cut_on.lock().unwrap() = None;
                self.cut_now();
                return Err(DbError::disconnected());
            }
            let upper = s.to_ascii_uppercase();
            if upper.starts_with("BEGIN") {
                *self.in_tx.lock().unwrap() = true;
            } else if upper == "COMMIT" || upper == "ROLLBACK" {
                *self.in_tx.lock().unwrap() = false;
            }
            if s.contains("SLOW") {
                let gate = self.gate.lock().unwrap();
                let rx = gate.as_ref().unwrap();
                loop {
                    if self.interrupted.swap(false, Ordering::SeqCst) {
                        return Err(DbError::cancelled());
                    }
                    if rx.recv_timeout(Duration::from_millis(5)).is_ok() {
                        break;
                    }
                }
            }
            Ok(())
        }
    }

    struct FakeInterrupt(Arc<AtomicBool>);
    impl Interrupt for FakeInterrupt {
        fn interrupt(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl Connector for Fake {
        fn dialect(&self) -> Dialect {
            self.dialect
        }
        fn connect(&self, _: Access) -> Result<Box<dyn Engine>> {
            let nth = self.opened.fetch_add(1, Ordering::SeqCst) + 1;
            *self.in_tx.lock().unwrap() = false;
            Ok(Box::new(Fake { nth, ..self.clone() }))
        }
        fn keepalive(&self) -> Option<Duration> {
            self.keepalive
        }
    }

    impl Engine for Fake {
        fn alive(&mut self, probe: Option<Duration>) -> bool {
            if probe.is_some() && !self.dead() {
                self.log.lock().unwrap().push("<probe>".into());
            }
            !self.dead()
        }
        fn server_info(&mut self) -> Result<ServerInfo> {
            Ok(ServerInfo { version: "fake".into(), latency: Duration::ZERO })
        }
        fn interrupter(&self) -> Arc<dyn Interrupt> {
            Arc::new(FakeInterrupt(self.interrupted.clone()))
        }
        fn settle(&mut self) {
            self.log.lock().unwrap().push("<settle>".into());
        }
        fn query(&mut self, q: &Query) -> Result<Rows> {
            self.record(&q.sql)?;
            // One page row of `orders` in raw (projected) shape: id + preview pairs.
            let row = vec![
                Value::Int(7),
                Value::Text("paid".into()), Value::Int(4),
                Value::Text("9.99".into()),
                Value::Null, Value::Null,
                Value::Text("2026-01-01 00:00:00+00".into()),
            ];
            Ok(Rows { columns: Arc::from(vec![]), rows: if q.sql.starts_with("SELECT count") { vec![vec![Value::Int(3)]] } else { vec![row] } })
        }
        fn execute(&mut self, q: &Query) -> Result<u64> {
            self.record(&q.sql)?;
            Ok(*self.affected.lock().unwrap())
        }
        fn run_user(&mut self, sql: &str, _: Limits) -> Result<Output> {
            self.record(sql)?;
            if sql.contains("bad") {
                let mut e = DbError::new(ErrorKind::Sql, "syntax error");
                e.position = Some(0);
                return Err(e);
            }
            Ok(Output::Affected { rows: 0 })
        }
        fn tx_status(&mut self) -> Result<TxStatus> {
            Ok(if *self.in_tx.lock().unwrap() { TxStatus::InTransaction } else { TxStatus::Idle })
        }
        fn drain_notices(&mut self) -> Vec<crate::session::Notice> {
            vec![]
        }
        fn catalog(&mut self) -> Result<Vec<SchemaSummary>> {
            self.record("<catalog>")?;
            Ok(vec![])
        }
        fn table_sizes(&mut self) -> Result<Vec<(TableRef, u64)>> {
            self.record("<sizes SLOW>")?;
            Ok(vec![(TableRef::new(None, "orders"), 42)])
        }
        fn table_detail(&mut self, _: &TableRef) -> Result<TableDetail> {
            Ok(orders())
        }
        fn table_ddl(&mut self, _: &TableRef) -> Result<String> {
            Ok(String::new())
        }
    }

    fn session(dialect: Dialect, access: Access) -> (Session, Fake, Sender<()>) {
        let (fake, release) = Fake::new(dialect);
        let s = block_on(open("t", access, Arc::new(fake.clone()))).unwrap();
        (s, fake, release)
    }

    fn wait_until(mut f: impl FnMut() -> bool) {
        for _ in 0..400 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition not reached");
    }

    #[test]
    fn dropped_replies_are_skipped_but_awaited_ones_run_in_order() {
        let (s, fake, release) = session(Dialect::Postgres, Access::ReadWrite);
        let detail = block_on(s.table(TableRef::new(None, "orders"))).unwrap();
        let slow = s.browse(BrowseQuery::new(detail.clone()).raw_where(Some("SLOW".into())));
        let first = slow.page(0..10);
        wait_until(|| fake.log().iter().any(|l| l.contains("SLOW")));
        let skipped = s.catalog();
        drop(skipped); // scrolled away before it started
        let kept = s.catalog();
        release.send(()).unwrap();
        block_on(first).unwrap();
        block_on(kept).unwrap();
        assert_eq!(fake.log().iter().filter(|l| *l == "<catalog>").count(), 1);
    }

    #[test]
    fn a_lost_connection_is_opened_again_for_the_next_read() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadWrite);
        fake.cut_now();
        block_on(s.catalog()).unwrap();
        assert_eq!((fake.connections(), fake.log()), (2, vec!["<catalog>".into()]), "found out before");
        *fake.cut_on.lock().unwrap() = Some("<catalog>");
        block_on(s.catalog()).unwrap();
        assert_eq!((fake.connections(), fake.log().len()), (3, 3), "found out while reading: read again");
    }

    #[test]
    fn unsaved_edits_survive_a_reconnect_and_a_failed_commit_is_not_repeated() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadWrite);
        let detail = block_on(s.table(TableRef::new(None, "orders"))).unwrap();
        let mut ed = s.editor(detail.clone()).unwrap();
        ed.set_cell(RowRef::Existing(RowKey(vec![Value::Int(7)])), detail.column("status").unwrap(), CellInput::Text("x".into()));
        *fake.cut_on.lock().unwrap() = Some("UPDATE");
        let e = block_on(s.commit(ed.snapshot())).unwrap_err();
        assert!(e.kind == ErrorKind::Disconnected && e.message.contains("Nothing was saved"), "{e}");
        assert_eq!(fake.log().iter().filter(|l| l.contains("UPDATE")).count(), 1, "not tried again by itself");
        assert_eq!(block_on(s.commit(ed.snapshot())).unwrap().saved().unwrap().updated, 1, "the same edits, on a new connection");

        *fake.cut_on.lock().unwrap() = Some("COMMIT");
        let e = block_on(s.commit(ed.snapshot())).unwrap_err();
        assert!(e.message.contains("may or may not"), "{e}");
    }

    #[test]
    fn the_users_sql_never_runs_twice_and_a_lost_transaction_is_said() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadWrite);
        let c = block_on(s.console()).unwrap();
        let run = |sql: &str| block_on(c.run(sql, ExecOptions::default()));
        *fake.cut_on.lock().unwrap() = Some("insert");
        let out = run("insert into t values (1)").unwrap();
        assert!(matches!(&out.statements[0].result, Err(e) if e.kind == ErrorKind::Disconnected && e.message.contains("may or may not")));
        assert_eq!(out.tx_status, TxStatus::Idle);
        assert_eq!(fake.log().iter().filter(|l| l.contains("insert")).count(), 1);
        let out = run("select 1").unwrap();
        assert!(out.statements[0].result.is_ok());
        assert!(out.statements[0].notices[0].message.contains("temporary tables are gone"));
        assert!(run("select 1").unwrap().statements[0].notices.is_empty(), "said once");

        run("begin").unwrap();
        fake.cut_now();
        let e = run("update t set a = 1").unwrap_err();
        assert!(e.kind == ErrorKind::Disconnected && e.message.contains("rolled back"), "{e}");
        assert!(!fake.log().iter().any(|l| l.contains("update")), "meant for the lost transaction: not run");
        assert!(run("select 2").unwrap().statements[0].result.is_ok());
    }

    #[test]
    fn an_idle_connection_is_kept_awake_but_not_reopened_unasked() {
        let (mut fake, _r) = Fake::new(Dialect::Postgres);
        fake.keepalive = Some(Duration::from_millis(10));
        let s = block_on(open("t", Access::ReadWrite, Arc::new(fake.clone()))).unwrap();
        wait_until(|| fake.log().iter().filter(|l| *l == "<probe>").count() >= 3);
        fake.cut_now();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(fake.connections(), 1);
        block_on(s.catalog()).unwrap();
        assert_eq!(fake.connections(), 2);
    }

    #[test]
    fn cancel_interrupts_only_the_running_command_and_settles() {
        let (s, fake, _release) = session(Dialect::Postgres, Access::ReadWrite);
        let console = block_on(s.console()).unwrap();
        let reply = console.run("select SLOW; select 2", ExecOptions::default());
        let cancel = reply.cancel_handle();
        let next = console.status();
        wait_until(|| fake.log().iter().any(|l| l.contains("SLOW")));
        cancel.cancel();
        let out = block_on(reply).unwrap();
        assert_eq!(out.statements.len(), 1, "stops at the cancelled statement");
        assert_eq!(out.statements[0].result.as_ref().unwrap_err().kind, ErrorKind::Cancelled);
        assert_eq!(block_on(next).unwrap(), TxStatus::Idle, "the next command is unaffected");
        assert!(fake.log().contains(&"<settle>".to_string()));
        cancel.cancel(); // idempotent, after completion
    }

    #[test]
    fn a_slow_size_scan_holds_up_nothing_and_gives_way_to_writes() {
        let (s, fake, release) = session(Dialect::Sqlite, Access::ReadWrite);
        let scanning = || {
            let (s, seen) = (s.clone(), fake.log().len());
            let scan = std::thread::spawn(move || block_on(s.table_sizes().unwrap()));
            wait_until(|| fake.log()[seen..].iter().any(|l| l.contains("<sizes")));
            scan
        };
        // Other work on the session, and reading in a console, leave it running.
        let scan = scanning();
        block_on(s.catalog()).unwrap();
        let console = block_on(s.console()).unwrap();
        block_on(console.run("select 1", ExecOptions::default())).unwrap();
        release.send(()).unwrap();
        assert_eq!(scan.join().unwrap().unwrap(), [(TableRef::new(None, "orders"), 42)]);
        // A write in a console stops it (SQLite: it would lock the file).
        let scan = scanning();
        block_on(console.run("update t set a = 1", ExecOptions::default())).unwrap();
        assert_eq!(scan.join().unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        // So does committing edits.
        let scan = scanning();
        let detail = block_on(s.table(TableRef::new(None, "orders"))).unwrap();
        let mut ed = s.editor(detail).unwrap();
        ed.delete_row(RowRef::Existing(RowKey(vec![Value::Int(2)])));
        block_on(s.commit(ed.snapshot())).unwrap().saved().unwrap();
        assert_eq!(scan.join().unwrap().unwrap_err().kind, ErrorKind::Cancelled);
        // Postgres has the sizes in its catalog already.
        assert!(session(Dialect::Postgres, Access::ReadWrite).0.table_sizes().is_none());
    }

    #[test]
    fn cancelling_a_queued_command_skips_it() {
        let (s, fake, release) = session(Dialect::Sqlite, Access::ReadWrite);
        let console = block_on(s.console()).unwrap();
        let busy = console.run("SLOW", ExecOptions::default());
        wait_until(|| fake.log().iter().any(|l| l.contains("SLOW")));
        let queued = console.run("select 'never'", ExecOptions::default());
        queued.cancel_handle().cancel();
        release.send(()).unwrap();
        block_on(busy).unwrap();
        assert_eq!(block_on(queued).unwrap_err().kind, ErrorKind::Cancelled);
        assert!(!fake.log().iter().any(|l| l.contains("never")));
    }

    #[test]
    fn read_only_pg_wraps_every_statement_and_refuses_tx_control() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadOnly);
        block_on(s.catalog()).unwrap();
        assert_eq!(fake.log(), ["BEGIN READ ONLY", "<catalog>", "ROLLBACK"]);
        let console = block_on(s.console()).unwrap();
        let out = block_on(console.run("commit", ExecOptions::default())).unwrap();
        assert_eq!(out.statements[0].result.as_ref().unwrap_err().kind, ErrorKind::Refused);
        assert_eq!(block_on(console.set_mode(TxMode::Manual)).unwrap_err().kind, ErrorKind::Refused);
        let detail = block_on(s.table(TableRef::new(Some("public"), "orders"))).unwrap();
        assert_eq!(s.editor(detail).unwrap_err(), NotEditable::ReadOnlyConnection);
    }

    #[test]
    fn commit_runs_in_one_transaction_and_rolls_back_on_conflict() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadWrite);
        let detail = block_on(s.table(TableRef::new(Some("public"), "orders"))).unwrap();
        let mut ed = s.editor(detail.clone()).unwrap();
        let note = detail.column("note").unwrap();
        ed.set_cell(RowRef::Existing(RowKey(vec![Value::Int(1)])), note, CellInput::Text("x".into()));
        ed.delete_row(RowRef::Existing(RowKey(vec![Value::Int(2)])));
        let batch = ed.snapshot();
        let report = block_on(s.commit(batch.clone())).unwrap().saved().unwrap();
        assert_eq!((report.updated, report.deleted), (1, 1));
        let log = fake.log();
        assert_eq!(log.first().map(String::as_str), Some("BEGIN"));
        assert_eq!(log.last().map(String::as_str), Some("COMMIT"));

        *fake.affected.lock().unwrap() = 0; // someone else deleted the row
        let Committed::Refused(row, err) = block_on(s.commit(batch)).unwrap() else { panic!("saved") };
        assert_eq!((row, err.kind), (RowRef::Existing(RowKey(vec![Value::Int(2)])), ErrorKind::Conflict));
        assert_eq!(fake.log().last().map(String::as_str), Some("ROLLBACK"));
    }

    #[test]
    fn second_page_continues_from_a_keyset_anchor() {
        let (s, fake, _r) = session(Dialect::Postgres, Access::ReadWrite);
        let detail = block_on(s.table(TableRef::new(Some("public"), "orders"))).unwrap();
        let b = s.browse(BrowseQuery::new(detail));
        let p0 = block_on(b.page(0..1)).unwrap();
        assert_eq!(p0.rows.rows[0][1], Value::Text("paid".into()));
        block_on(b.page(1..2)).unwrap();
        let second = fake.log().last().cloned().unwrap();
        assert!(second.contains("WHERE ((\"public\".\"orders\".\"id\" > $1::text::bigint))") && !second.contains("OFFSET"), "{second}");
        block_on(b.page(5000..5001)).unwrap();
        assert!(fake.log().last().unwrap().ends_with("OFFSET 5000"), "far jumps use OFFSET");
    }

    #[test]
    fn manual_mode_opens_a_transaction_and_refuses_to_leave_it_open() {
        let (s, fake, _r) = session(Dialect::Sqlite, Access::ReadWrite);
        let c = block_on(s.console()).unwrap();
        block_on(c.set_mode(TxMode::Manual)).unwrap();
        let out = block_on(c.run("update t set a = 1; bad", ExecOptions::default())).unwrap();
        assert_eq!(fake.log()[..2], ["BEGIN".to_string(), "update t set a = 1".into()]);
        assert_eq!(out.statements.len(), 2);
        assert_eq!(out.statements[1].result.as_ref().unwrap_err().position, Some(20), "rebased onto the script");
        assert_eq!(out.tx_status, TxStatus::InTransaction);
        assert_eq!(block_on(c.set_mode(TxMode::AutoCommit)).unwrap_err().kind, ErrorKind::Refused);
        assert_eq!(block_on(c.end_tx(false)).unwrap(), TxStatus::Idle);
        block_on(c.set_mode(TxMode::AutoCommit)).unwrap();
    }

    #[test]
    fn replies_resolve_disconnected_when_the_connection_fails() {
        struct Broken;
        impl Connector for Broken {
            fn dialect(&self) -> Dialect {
                Dialect::Sqlite
            }
            fn connect(&self, _: Access) -> Result<Box<dyn Engine>> {
                Err(DbError::new(ErrorKind::Connect, "nope"))
            }
        }
        let err = block_on(open("x", Access::ReadWrite, Arc::new(Broken))).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Connect);
    }

    use crate::edits::NotEditable;
}
