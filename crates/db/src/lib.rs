//! The app's only database dependency.
//!
//! Re-exports the app-facing surface of `livingstone-core` (not its driver contract), picks
//! the engine from a profile's [`Target`], and owns keychain access. Swapping the UI
//! framework means rewriting views against this crate; nothing here changes.

use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::OnceLock;

pub use livingstone_core::time;
#[cfg(target_family = "wasm")]
pub use livingstone_sqlite::load_in_memory;
pub use livingstone_core::{
    Access, Browse, BrowseQuery, Bytes, CancelHandle, CellInput, Column, ColumnIdx, ColumnMeta,
    ChangeKind, ChangedCell, CommitReport, Committed, StagedChange, Config, ConfigStore, ConnectionId, ConnectionProfile, Console, DbError, Dialect,
    EditBatch, EditState, ErrorKind, ExecOptions, ExportFormat, Filter, FilterOp, ForeignKey, Index,
    NewRowId, NotEditable, Notice, Page, Password, PgTarget, Preview,
    RelationKind, RelationSummary, Reply, Result, RowKey, RowRef, Rows, SchemaSummary,
    Reach, ScriptOutput, SecretStore, ServerInfo, Session, SessionInfo, SortDir, SortKey, SqliteTarget,
    SslMode, StatementOutput, StatementResult, TableDetail, TableEditor, TableRef, Target,
    Truncated, TxMode, TxStatus, TypeClass, Value, export, format_sql, split_script, SqlLayout, is_number, quoted_text, takes_any_type, keyword_to_capitalize, only_reads, agent_may_run, map_cursor, short_type_name, pretty_create_table, SavedQueries, SavedQuery,
    OpenQueries, OpenQuery, SavedQueryId, SavedQueryStore, preview_commit,
};

use livingstone_core::driver::Connector;

#[cfg(not(target_family = "wasm"))]
mod tunnel;
#[cfg(not(target_family = "wasm"))]
pub use tunnel::{ASKPASS_SOCKET, PORT_PLACEHOLDER, Question, Tunnel, set_askpass};
#[cfg(not(target_family = "wasm"))]
mod discover;
#[cfg(not(target_family = "wasm"))]
pub use discover::{kube_contexts, ssh_hosts};
#[cfg(not(target_family = "wasm"))]
mod live;
#[cfg(not(target_family = "wasm"))]
mod remote;

/// Something started for a connection that can be told to give up. Never blocks.
trait Abortable: Send + Sync {
    fn abort(&self);
}
#[cfg(not(target_family = "wasm"))]
impl Abortable for Tunnel {
    fn abort(&self) {
        Tunnel::abort(self);
    }
}

#[cfg_attr(not(target_family = "wasm"), path = "keychain.rs")]
#[cfg_attr(target_family = "wasm", path = "keychain_web.rs")]
mod keychain;
pub use keychain::Keychain;

/// Where the password for a connection comes from.
pub enum PasswordSource {
    /// Look up the profile's id in the secret store (saved connections). Read on the
    /// connection's worker thread, since the keychain may prompt.
    Stored(Arc<dyn SecretStore>),
    /// Typed into the connection form and not saved yet (the Test button).
    Given(Password),
    None,
}

/// Open a connection for a saved profile. Resolves once connected (or failed);
/// [`Connecting::abort_handle`] cancels it.
pub fn connect(profile: &ConnectionProfile, password: PasswordSource) -> Connecting {
    let access = if profile.read_only { Access::ReadOnly } else { Access::ReadWrite };
    let (connector, tunnel) = connector(profile, password);
    Connecting { reply: livingstone_core::open(profile.name.clone(), access, connector), abort: Abort(tunnel) }
}

/// A connection being opened: a future of the session.
pub struct Connecting {
    reply: Reply<Session>,
    abort: Abort,
}

impl Connecting {
    pub fn abort_handle(&self) -> Abort {
        self.abort.clone()
    }
}

impl std::future::Future for Connecting {
    type Output = Result<Session>;
    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<Session>> {
        std::pin::Pin::new(&mut self.reply).poll(cx)
    }
}

/// Cancels a connection attempt: stops a tunnel or an `ssh` still being waited for.
/// The caller stops waiting itself and drops a session that arrives anyway (which
/// stops the command too). Holds the command only weakly: it never keeps it alive.
#[derive(Clone, Default)]
pub struct Abort(Option<std::sync::Weak<dyn Abortable>>);

impl Abort {
    pub fn abort(&self) {
        if let Some(started) = self.0.as_ref().and_then(std::sync::Weak::upgrade) {
            started.abort();
        }
    }
}

fn connector(profile: &ConnectionProfile, password: PasswordSource) -> (Arc<dyn Connector>, Option<std::sync::Weak<dyn Abortable>>) {
    match &profile.target {
        #[cfg(target_family = "wasm")]
        Target::Postgres(_) => {
            let _ = password;
            (Arc::new(Unavailable), None)
        }
        #[cfg(not(target_family = "wasm"))]
        Target::Postgres(t) => {
            // A start command (port-forward, tunnel) runs first, and the connection
            // goes where it makes the database reachable.
            let (tunnel, t) = match Tunnel::plan(t) {
                Some((tunnel, through)) => (Some(Arc::new(tunnel)), through),
                None => (None, t.clone()),
            };
            let id = profile.id;
            // Fetched at most once per session (consoles reconnect with it).
            let cache: Arc<OnceLock<Option<Password>>> = Arc::new(OnceLock::new());
            let lookup = move || -> Result<Option<Password>> {
                if let Some(p) = cache.get() {
                    return Ok(p.clone());
                }
                let p = match &password {
                    PasswordSource::Stored(store) => store.get(id)?,
                    PasswordSource::Given(p) => Some(p.clone()),
                    PasswordSource::None => None,
                };
                Ok(cache.get_or_init(|| p).clone())
            };
            let pg: Arc<dyn Connector> = Arc::new(livingstone_pg::PgConnector::new(t, lookup));
            match tunnel {
                Some(tunnel) => {
                    let weak: std::sync::Weak<dyn Abortable> = Arc::downgrade(&(tunnel.clone() as Arc<dyn Abortable>));
                    (Arc::new(Tunneled { inner: pg, tunnel }), Some(weak))
                }
                None => (pg, None),
            }
        }
        #[cfg(not(target_family = "wasm"))]
        Target::Sqlite(SqliteTarget { path, server: Some(server) }) => {
            let remote = Arc::new(remote::RemoteSqlite::new(server.clone(), path.to_string_lossy().into_owned()));
            let weak: std::sync::Weak<dyn Abortable> = Arc::downgrade(&(remote.clone() as Arc<dyn Abortable>));
            (Arc::new(remote::RemoteConnector(remote)), Some(weak))
        }
        Target::Sqlite(t) => (Arc::new(livingstone_sqlite::SqliteConnector::new(t.path.clone())), None),
    }
}

/// Postgres in the browser build: there is no way to reach a server.
#[cfg(target_family = "wasm")]
struct Unavailable;

#[cfg(target_family = "wasm")]
impl Connector for Unavailable {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn connect(&self, _: Access) -> Result<Box<dyn livingstone_core::driver::Engine>> {
        Err(DbError::new(ErrorKind::Connect, "Postgres is not available in the browser"))
    }
}

/// A connector that makes sure the tunnel is up before each connection (sessions
/// reconnect through here too, so one that died is started again). It stops when the
/// last session using it is gone.
#[cfg(not(target_family = "wasm"))]
struct Tunneled {
    inner: Arc<dyn Connector>,
    tunnel: Arc<Tunnel>,
}

#[cfg(not(target_family = "wasm"))]
impl Connector for Tunneled {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    fn connect(&self, access: Access) -> Result<Box<dyn livingstone_core::driver::Engine>> {
        let new = self.tunnel.ensure()?;
        let mut out = self.inner.connect(access);
        // It runs, yet the database can't be reached through it: it is stale. Once more
        // with a new one. (Not for a refused password, nor for one just started.)
        if !new && matches!(&out, Err(e) if e.kind == ErrorKind::Connect) {
            self.tunnel.drop_dead();
            self.tunnel.ensure()?;
            out = self.inner.connect(access);
        }
        out.map_err(|mut e| {
            if let (ErrorKind::Connect, Some(said)) = (e.kind, self.tunnel.said()) {
                e.message = format!("{}\n{said}", e.message);
            }
            e
        })
    }

    /// Port-forwards are dropped when idle, often after a few minutes.
    fn keepalive(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs(30))
    }
}

