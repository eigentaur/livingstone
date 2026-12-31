//! The contract driver crates implement. The app never sees it (the `db` facade does
//! not re-export it).
//!
//! An [`Engine`] is **synchronous** and lives on its connection's worker thread. A driver
//! built on an async client (tokio-postgres) blocks the worker on a runtime private to
//! the driver crate; the worker is a dedicated thread, so that is free. Engines only
//! translate: values, catalogs, errors. All policy (SQL generation, read-only guards,
//! edit transactions, paging, statement splitting) is core's.

use std::sync::Arc;
use std::time::Duration;

use crate::catalog::{SchemaSummary, ServerInfo, TableDetail, TableRef};
use crate::error::Result;
use crate::session::{Access, TxStatus};
use crate::sql::Dialect;
pub use crate::sql::{Param, Query};
use crate::value::Rows;

/// Opens connections. Shared (`Arc`) because each SQL-editor tab opens another
/// connection to the same target. Runs on the new worker thread, so it may block (DNS,
/// TLS, keychain prompts).
pub trait Connector: Send + Sync + 'static {
    fn dialect(&self) -> Dialect;

    /// `Access::ReadOnly` must be enforced by the database itself here (pg startup option
    /// `default_transaction_read_only=on`; SQLite `SQLITE_OPEN_READ_ONLY` + `query_only`).
    /// Core adds its own guards on top.
    fn connect(&self, access: Access) -> Result<Box<dyn Engine>>;

    /// Ask the server something this often while nothing else is going on, so what is
    /// in between (a Kubernetes port-forward, a firewall) doesn't drop the connection
    /// for being idle. `None`: no need.
    fn keepalive(&self) -> Option<Duration> {
        None
    }
}

/// Interrupts whatever the engine is running *right now*.
/// Contract: never blocks; callable from any thread (the UI's included).
pub trait Interrupt: Send + Sync + 'static {
    fn interrupt(&self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Keep at most this many rows; read and discard the rest without buffering them.
    pub max_rows: usize,
    /// Text/bytes longer than this many bytes become `Value::Truncated`.
    pub cell_limit: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Rows { rows: Rows, more_available: bool },
    /// Statements without a result set. `rows`: affected rows where reported.
    Affected { rows: u64 },
}

pub use crate::session::Notice;

pub trait Engine: Send {
    fn server_info(&mut self) -> Result<ServerInfo>;

    /// Whether the connection still works. `probe`: ask the server, waiting at most
    /// that long. `None`: only what is known already, without a round trip. Once
    /// false, always false. Must not disturb an open transaction.
    fn alive(&mut self, _probe: Option<Duration>) -> bool {
        true
    }

    /// A handle that interrupts the running statement (see [`Interrupt`]).
    fn interrupter(&self) -> Arc<dyn Interrupt>;

    /// Called by the worker after an interrupt fired, before the next command. Must not
    /// return until no stale interrupt can hit a later statement (pg: wait for the cancel
    /// request to finish, then round-trip an empty query). May be a no-op.
    fn settle(&mut self);

    /// A core-generated, bounded read. Values decoded natively (bool, integers, floats,
    /// bytes) or as text, with NO truncation (core projects previews itself).
    fn query(&mut self, q: &Query) -> Result<Rows>;

    /// A core-generated statement without a result set (BEGIN, edit statements, ...).
    /// Returns the affected row count.
    fn execute(&mut self, q: &Query) -> Result<u64>;

    /// One user statement, verbatim. Error positions are byte offsets into `sql`.
    fn run_user(&mut self, sql: &str, limits: Limits) -> Result<Output>;

    /// The connection's real transaction state. The single source of truth for it.
    fn tx_status(&mut self) -> Result<TxStatus>;

    /// Notices raised since the last call (pg NOTICE/WARNING; empty for SQLite).
    fn drain_notices(&mut self) -> Vec<Notice>;

    /// Must be quick: the first table page waits behind it. Sizes that take a scan are
    /// left `None` here and answered by [`Engine::table_sizes`].
    fn catalog(&mut self) -> Result<Vec<SchemaSummary>>;
    /// Table sizes in bytes that `catalog` left out. May be slow: runs on a connection
    /// of its own (see `Session::table_sizes`).
    fn table_sizes(&mut self) -> Result<Vec<(TableRef, u64)>> {
        Ok(Vec::new())
    }
    fn table_detail(&mut self, table: &TableRef) -> Result<TableDetail>;
    fn table_ddl(&mut self, table: &TableRef) -> Result<String>;
}
