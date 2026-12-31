//! The app-facing handles: [`Session`] (browse connection), [`Console`] (one per SQL
//! editor tab, its own connection), [`Browse`] (one per grid), and [`Reply`].
//!
//! * Handles are cheap to clone, `Send + Sync`, and never block: every request is a
//!   message to the connection's worker thread, answered through a [`Reply`].
//! * Commands on one connection run in the order they were sent.
//! * Dropping a `Reply` means "no longer needed": the worker skips it if it has not
//!   started. To stop a command that is running, use its [`CancelHandle`].

use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_channel::oneshot;

use crate::browse::BrowseQuery;
use crate::catalog::{ColumnIdx, RelationKind, SchemaSummary, ServerInfo, TableDetail, TableRef};
use crate::driver::{Connector, Interrupt};
use crate::edits::{Committed, EditBatch, NotEditable, RowKey, TableEditor};
use crate::error::{DbError, Result};
use crate::sql::{self, Dialect};
use crate::value::{Rows, Value};
use crate::worker::{self, Command, Envelope};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    ReadOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxMode {
    /// Every statement commits on its own (unless the user types BEGIN).
    AutoCommit,
    /// The console opens a transaction before the first statement and leaves it open
    /// until `end_tx`.
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    Idle,
    InTransaction,
    /// pg: a statement failed inside the transaction; only ROLLBACK will do.
    Failed,
}

/// Facts fixed at connect time, readable without a round trip.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub id: u64,
    pub name: String,
    pub access: Access,
    pub dialect: Dialect,
    pub server: ServerInfo,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub severity: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecOptions {
    /// Rows kept per result set; the rest are read and discarded.
    pub max_rows: usize,
    /// Text/bytes longer than this many bytes are truncated in results.
    pub cell_limit: usize,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self { max_rows: 10_000, cell_limit: 4096 }
    }
}

/// Everything a console run produced. Execution stops at the first error.
#[derive(Clone, Debug)]
pub struct ScriptOutput {
    pub statements: Vec<StatementOutput>,
    pub tx_status: TxStatus,
    pub mode: TxMode,
    pub elapsed: Duration,
}

#[derive(Clone, Debug)]
pub struct StatementOutput {
    /// Byte range of the statement within the submitted script.
    pub span: Range<usize>,
    pub elapsed: Duration,
    pub notices: Vec<Notice>,
    /// Error positions are byte offsets into the whole script.
    pub result: Result<StatementResult>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StatementResult {
    Rows { rows: Rows, more_available: bool },
    Affected { rows: u64 },
}

/// One page of a browse. Fewer rows than requested means the end of the table.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub offset: u64,
    pub rows: Rows,
}

pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Per-connection state shared between handles and the worker, for cancel only.
pub(crate) struct Shared {
    /// Id of the command the worker is executing, if any.
    pub(crate) running: Mutex<Option<u64>>,
    /// Set when an interrupt fired; the worker then calls `Engine::settle`.
    pub(crate) interrupted: AtomicBool,
    /// Of the current connection: another one after a reconnect.
    pub(crate) interrupt: Mutex<Arc<dyn Interrupt>>,
}

/// Per-command flags.
pub(crate) struct CmdState {
    pub(crate) id: u64,
    pub(crate) cancelled: AtomicBool,
    pub(crate) abandoned: AtomicBool,
}

impl CmdState {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self { id: next_id(), cancelled: AtomicBool::new(false), abandoned: AtomicBool::new(false) })
    }
}

/// The plumbing every handle shares.
#[derive(Clone)]
pub(crate) struct Handle {
    pub(crate) info: Arc<SessionInfo>,
    pub(crate) commands: mpsc::Sender<Envelope>,
    pub(crate) shared: Arc<Shared>,
}

impl Handle {
    fn send<T>(&self, make: impl FnOnce(oneshot::Sender<Result<T>>) -> Command) -> Reply<T> {
        let (tx, rx) = oneshot::channel();
        let state = CmdState::new();
        // If the worker is gone, the envelope (and the sender in it) is dropped, so the
        // Reply resolves to `Disconnected`. No separate error path.
        let _ = self.commands.send(Envelope { state: state.clone(), cmd: make(tx) });
        #[cfg(target_family = "wasm")]
        crate::worker::inline::pump();
        Reply { rx, cancel: CancelHandle { state, shared: Some(self.shared.clone()) } }
    }
}

/// Open a connection. Spawns its worker thread and connects there (DNS, TLS and
/// keychain prompts never touch the caller's thread).
pub fn open(name: impl Into<String>, access: Access, connector: Arc<dyn Connector>) -> Reply<Session> {
    let c = connector.clone();
    worker::spawn(name.into(), access, connector, move |handle| Session { handle, connector: c, sizing: Sizing::default() })
}

/// A live browse connection: catalog, table pages, cells and edit commits. Cheap to
/// clone; the connection closes when the last clone (and its consoles' parent ref) drops.
#[derive(Clone)]
pub struct Session {
    handle: Handle,
    connector: Arc<dyn Connector>,
    sizing: Sizing,
}

/// The size scan in progress, if any (shared with consoles). On SQLite it holds a read
/// lock on the file, which can fail a write with "database is locked", so writes stop it.
#[derive(Clone, Default)]
struct Sizing(Arc<Mutex<Option<CancelHandle>>>);

impl Sizing {
    fn replace(&self, scan: Option<CancelHandle>) {
        let old = std::mem::replace(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()), scan);
        if let Some(old) = old {
            old.cancel();
        }
    }
}

/// Cancels its command when dropped (a no-op once the command finished).
struct CancelOnDrop(CancelHandle);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Session {
    pub fn info(&self) -> &SessionInfo {
        &self.handle.info
    }

    pub fn catalog(&self) -> Reply<Vec<SchemaSummary>> {
        self.handle.send(Command::Catalog)
    }

    /// The table sizes `catalog` leaves out because they take a scan of the whole file
    /// (SQLite); `None` when it has them all (Postgres). Read on a connection of its
    /// own, so nothing waits for it. `Err(Cancelled)` when a write needed the file.
    /// Dropping the future stops the scan.
    pub fn table_sizes(&self) -> Option<impl Future<Output = Result<Vec<(TableRef, u64)>>> + Send + 'static> {
        if self.handle.info.dialect != Dialect::Sqlite {
            return None;
        }
        let name = format!("{} (sizes)", self.handle.info.name);
        let connecting = worker::spawn(name, Access::ReadOnly, self.connector.clone(), |handle| handle);
        let sizing = self.sizing.clone();
        Some(async move {
            let handle = connecting.await?;
            let reply = handle.send(Command::Sizes);
            let _stop = CancelOnDrop(reply.cancel_handle());
            sizing.replace(Some(reply.cancel_handle()));
            reply.await
        })
    }

    /// Columns, keys, indexes and foreign keys; shared by browse queries and editors.
    pub fn table(&self, table: TableRef) -> Reply<Arc<TableDetail>> {
        self.handle.send(|reply| Command::Table(table, reply))
    }

    pub fn ddl(&self, table: TableRef) -> Reply<String> {
        self.handle.send(|reply| Command::Ddl(table, reply))
    }

    /// Start browsing. Cheap: no round trip. Paging state lives in the worker until the
    /// `Browse` is dropped. Changing filters or sort = a new `Browse`.
    pub fn browse(&self, query: BrowseQuery) -> Browse {
        Browse { handle: self.handle.clone(), id: next_id(), query: Arc::new(query) }
    }

    /// The untruncated value of one cell (inspector).
    pub fn cell(&self, detail: Arc<TableDetail>, key: RowKey, column: ColumnIdx) -> Reply<Value> {
        self.handle.send(|reply| Command::Cell { detail, key, column, reply })
    }

    /// The edit capability for a table, or the reason there is none.
    pub fn editor(&self, detail: Arc<TableDetail>) -> Result<TableEditor, NotEditable> {
        if self.handle.info.access == Access::ReadOnly {
            return Err(NotEditable::ReadOnlyConnection);
        }
        if detail.kind != RelationKind::Table {
            return Err(NotEditable::NotATable);
        }
        TableEditor::new(self.handle.info.id, detail)
    }

    /// Apply a batch in ONE transaction, all or nothing. On `Saved`,
    /// call `editor.acknowledge(&batch)`. On `Changed` (someone else changed the same
    /// cells), `Refused` and `Err` nothing was written and edits stay pending.
    /// A statement that does not touch exactly one row rolls everything back: `Refused`,
    /// with `ErrorKind::Conflict`.
    pub fn commit(&self, batch: EditBatch) -> Reply<Committed> {
        self.sizing.replace(None);
        self.handle.send(|reply| Command::Commit(batch, reply))
    }

    /// A read-only connection of its own for an agent's queries, whatever this
    /// connection allows: the database refuses writes, as for a read-only profile.
    pub fn agent_console(&self) -> Reply<Console> {
        let name = format!("{} (agent)", self.handle.info.name);
        worker::spawn(name, Access::ReadOnly, self.connector.clone(), |handle| Console { handle, sizing: Sizing::default() })
    }

    /// Open a new connection for one SQL editor tab, with its own transaction state.
    pub fn console(&self) -> Reply<Console> {
        let name = format!("{} (console)", self.handle.info.name);
        let sizing = self.sizing.clone();
        worker::spawn(name, self.handle.info.access, self.connector.clone(), |handle| Console { handle, sizing })
    }
}

/// A SQL-editor connection. Cheap to clone.
#[derive(Clone)]
pub struct Console {
    handle: Handle,
    sizing: Sizing,
}

impl Console {
    pub fn info(&self) -> &SessionInfo {
        &self.handle.info
    }

    /// Run a script of one or more statements.
    pub fn run(&self, script: impl Into<String>, opts: ExecOptions) -> Reply<ScriptOutput> {
        let script = script.into();
        if !sql::only_reads(self.handle.info.dialect, &script) {
            self.sizing.replace(None);
        }
        self.handle.send(|reply| Command::Run { script, opts, reply })
    }

    /// Idempotent. Refused: `Manual` on a read-only connection, and leaving `Manual`
    /// while a transaction is open (never an implicit commit or rollback).
    pub fn set_mode(&self, mode: TxMode) -> Reply<()> {
        self.handle.send(|reply| Command::SetMode(mode, reply))
    }

    /// Commit (`true`) or roll back the open transaction. No-op when idle.
    pub fn end_tx(&self, commit: bool) -> Reply<TxStatus> {
        self.handle.send(|reply| Command::EndTx(commit, reply))
    }

    pub fn status(&self) -> Reply<TxStatus> {
        self.handle.send(Command::Status)
    }
}

/// A live table browse, owned by one grid. Not `Clone`; dropping it frees the worker's
/// paging state.
pub struct Browse {
    handle: Handle,
    id: u64,
    query: Arc<BrowseQuery>,
}

impl Browse {
    pub fn query(&self) -> &BrowseQuery {
        &self.query
    }

    /// Rows `range` in the browse's total order. The worker continues from a known row
    /// (keyset) when it can, else uses OFFSET. At most 10 000 rows per page.
    pub fn page(&self, range: Range<u64>) -> Reply<Page> {
        let (browse, query) = (self.id, self.query.clone());
        self.handle.send(|reply| Command::Page { browse, query, range, reply })
    }

    /// Exact row count under the current filters. Potentially slow: show the estimate
    /// until it resolves; cancellable.
    pub fn count(&self) -> Reply<u64> {
        let query = self.query.clone();
        self.handle.send(|reply| Command::Count { query, reply })
    }

    /// Every row under this browse's filters and sort, `columns` only, with full
    /// (untruncated) values: for export.
    pub fn export(&self, columns: Vec<ColumnIdx>) -> Reply<Rows> {
        let query = self.query.clone();
        self.handle.send(|reply| Command::Export { query, columns, reply })
    }
}

impl Drop for Browse {
    fn drop(&mut self) {
        let _ = self.handle.commands.send(Envelope { state: CmdState::new(), cmd: Command::CloseBrowse(self.id) });
        #[cfg(target_family = "wasm")]
        crate::worker::inline::pump();
    }
}

/// A pending answer. A plain `Future`: resolves on any executor.
/// `Err(Disconnected)` if the connection died, `Err(Cancelled)` if cancelled.
#[must_use = "dropping a Reply skips the command if it has not started"]
pub struct Reply<T> {
    rx: oneshot::Receiver<Result<T>>,
    cancel: CancelHandle,
}

impl<T> Reply<T> {
    pub(crate) fn detached(rx: oneshot::Receiver<Result<T>>) -> Self {
        Self { rx, cancel: CancelHandle { state: CmdState::new(), shared: None } }
    }

    /// Interrupts this command from any thread, even after the Reply moved into a task.
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }
}

impl<T> Future for Reply<T> {
    type Output = Result<T>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<T>> {
        Pin::new(&mut self.rx).poll(cx).map(|r| r.unwrap_or_else(|_| Err(DbError::disconnected())))
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        self.cancel.state.abandoned.store(true, Ordering::SeqCst);
    }
}

/// Cancels exactly one command. Idempotent; a no-op once the command finished.
#[derive(Clone)]
pub struct CancelHandle {
    state: Arc<CmdState>,
    shared: Option<Arc<Shared>>,
}

impl CancelHandle {
    /// Queued → the worker skips it. Running → `Interrupt::interrupt()` (non-blocking).
    /// Never touches another command: the interrupt fires only while this command is
    /// the running one, checked under the lock the worker holds to switch commands.
    pub fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
        let Some(shared) = &self.shared else { return };
        let running = shared.running.lock().unwrap_or_else(|e| e.into_inner());
        if *running == Some(self.state.id) {
            shared.interrupted.store(true, Ordering::SeqCst);
            shared.interrupt.lock().unwrap_or_else(|e| e.into_inner()).interrupt();
        }
    }
}
