//! livingstone-core: the UI-free database layer of livingstone.
//!
//! Every open connection is owned by a worker thread (see `worker`) that holds a
//! synchronous [`driver::Engine`] and all per-connection state. The app holds cheap,
//! cloneable handles ([`Session`], [`Console`], [`Browse`]) whose methods return
//! [`Reply`] futures that resolve on any executor. No async runtime type crosses this
//! boundary. Policy (SQL generation, read-only guards, edit transactions, paging,
//! statement splitting) lives here once; drivers only translate.
//!
//! The app should depend on the `db` facade crate, which re-exports everything here
//! except [`driver`].

mod browse;
mod catalog;
mod config;
mod edits;
mod error;
mod export;
mod reach;
mod saved;
mod session;
mod format;
mod sql;
mod value;
mod worker;

/// The contract driver crates implement. Not re-exported by the `db` facade.
pub mod driver;

/// Clocks that also work in the browser, where `std::time::Instant::now` panics.
pub mod time {
    #[cfg(not(target_family = "wasm"))]
    pub use std::time::{Instant, SystemTime, UNIX_EPOCH};
    #[cfg(target_family = "wasm")]
    pub use web_time::{Instant, SystemTime, UNIX_EPOCH};
}

pub use browse::{BrowseQuery, Filter, FilterOp, SortDir, SortKey};
pub use catalog::{
    Check, Column, ColumnIdx, ForeignKey, Index, RelationKind, RelationSummary, SchemaSummary,
    ServerInfo, TableDetail, TableRef, Trigger,
};
pub use config::{
    Config, ConfigStore, ConnectionId, ConnectionProfile,
    Password, PgTarget, SecretStore, SqliteTarget, SslMode, Target,
};
pub use edits::{CellInput, ChangeKind, ChangedCell, CommitReport, Committed, EditBatch, EditState, NewRowId, NotEditable, RowKey, RowRef, StagedChange, TableEditor, preview_commit};
pub use error::{DbError, ErrorKind, Result};
pub use export::{ExportFormat, export};
pub use session::{
    Access, Browse, CancelHandle, Console, ExecOptions, Notice, Page, Reply, ScriptOutput,
    Session, SessionInfo, StatementOutput, StatementResult, TxMode, TxStatus, open,
};
pub use reach::{Reach, ssh_login, ssh_script};
pub use saved::{OpenQueries, OpenQuery, QueryFolder, SavedQueries, SavedQuery, SavedQueryId, SavedQueryStore};
pub use format::{SqlLayout, format_sql, map_cursor};
pub use sql::{Dialect, split as split_script, is_number, only_reads, quoted_text, takes_any_type, agent_may_run, keyword_to_capitalize, pretty_create_table, short_type_name};
pub use value::{Bytes, ColumnMeta, Preview, Rows, Truncated, TypeClass, Value};
