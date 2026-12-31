//! Saved connections and labels, persisted as TOML. Passwords are never stored here;
//! they live behind a [`SecretStore`] (the macOS keychain in the `db` facade).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{DbError, ErrorKind, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(pub uuid::Uuid);

impl ConnectionId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for ConnectionId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: ConnectionId,
    pub name: String,
    #[serde(default)]
    pub read_only: bool,
    /// When this connection was last opened (Unix seconds); the list shows the most
    /// recently used first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<u64>,
    /// Agents (MCP clients, through `livingstone mcp`) may use this connection while it is
    /// open. Off until the user turns it on in the connection's window.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agents: bool,
    pub target: Target,
}

/// One variant per driver. The `db` facade matches exhaustively, so adding a variant
/// fails the build until a driver handles it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "lowercase")]
pub enum Target {
    Postgres(PgTarget),
    Sqlite(SqliteTarget),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PgTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    #[serde(default)]
    pub ssl_mode: SslMode,
    /// Through what, when not directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<crate::Reach>,
    /// What [`Reach`](crate::Reach) replaced, for the ones it can't express: a command
    /// run before connecting and kept running while connected. `{port}` stands for a
    /// free local port, which is then connected to instead of `host`/`port`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_command: Option<String>,
}

impl PgTarget {
    /// A plain `ssh` or `kubectl` script as the setting that replaced it.
    fn modernize(&mut self) {
        if self.reach.is_none()
            && let Some((reach, host, port)) = self.start_command.as_deref().and_then(crate::Reach::from_script)
        {
            (self.reach, self.host, self.port, self.start_command) = (Some(reach), host, port, None);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SqliteTarget {
    pub path: PathBuf,
    /// The server the file is on, as for [`Reach::Ssh`](crate::Reach::Ssh). The path is
    /// that server's. `None`: on this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

impl SqliteTarget {
    /// `mini:/srv/app.db` (or `mini:~/app.db`, `me@mini:/srv/app.db`), as `scp` writes a
    /// file on a server: the server and the path. `None` for anything else.
    pub fn from_scp(text: &str) -> Option<(String, String)> {
        let (server, path) = text.trim().split_once(':')?;
        let server_ok = !server.is_empty() && !server.starts_with(['-', '~', '.']) && !server.contains(|c: char| c == '/' || c.is_whitespace());
        (server_ok && (path.starts_with('/') || path.starts_with("~/"))).then(|| (server.to_owned(), path.to_owned()))
    }
}

/// The whole config file. (Files from before labels were dropped may still have
/// `labels` and per-connection `label` keys: they are ignored, and gone after the
/// next save.)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub connections: Vec<ConnectionProfile>,
}

impl Config {
    /// Insert or replace by id. Idempotent.
    pub fn upsert_connection(&mut self, profile: ConnectionProfile) {
        match self.connections.iter_mut().find(|c| c.id == profile.id) {
            Some(slot) => *slot = profile,
            None => self.connections.push(profile),
        }
    }

    /// Idempotent. (The caller also deletes the keychain entry.)
    pub fn remove_connection(&mut self, id: ConnectionId) {
        self.connections.retain(|c| c.id != id);
    }

    pub fn connection(&self, id: ConnectionId) -> Option<&ConnectionProfile> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// Record that a connection was just opened. Idempotent per second.
    pub fn mark_used(&mut self, id: ConnectionId, unix_secs: u64) {
        if let Some(c) = self.connections.iter_mut().find(|c| c.id == id) {
            c.last_used = Some(unix_secs);
        }
    }

    /// Connections in display order: most recently used first, never-used ones after,
    /// otherwise in saved order.
    pub fn connections_by_recent(&self) -> Vec<&ConnectionProfile> {
        let mut list: Vec<&ConnectionProfile> = self.connections.iter().collect();
        list.sort_by_key(|c| std::cmp::Reverse(c.last_used));
        list
    }
}

/// File-backed config. Blocking I/O: call from a background task.
#[derive(Clone, Debug)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// `~/Library/Application Support/livingstone/config.toml`.
    pub fn default_location() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| DbError::new(ErrorKind::Config, "HOME is not set"))?;
        Ok(Self::at(PathBuf::from(home).join("Library/Application Support/livingstone/config.toml")))
    }

    pub fn at(path: impl AsRef<Path>) -> Self {
        Self { path: path.as_ref().to_owned() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file → `Config::default()`. Malformed file → `ErrorKind::Config`; the file
    /// is never silently overwritten.
    pub fn load(&self) -> Result<Config> {
        let mut config: Config = match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map_err(|e| DbError::new(ErrorKind::Config, format!("{}: {e}", self.path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(config_io(&self.path, e)),
        };
        for c in &mut config.connections {
            if let Target::Postgres(t) = &mut c.target {
                t.modernize();
            }
        }
        Ok(config)
    }

    /// Atomic: write a temp file next to it, fsync, rename over the original.
    pub fn save(&self, config: &Config) -> Result<()> {
        let text = toml::to_string_pretty(config)
            .map_err(|e| DbError::new(ErrorKind::Internal, format!("serialize config: {e}")))?;
        write_atomic(&self.path, &text)
    }
}

/// Write a file atomically: a temp file next to it, fsync, rename over the original.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| config_io(dir, e))?;
    let tmp = path.with_extension("toml.tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| config_io(&tmp, e))?;
    f.write_all(text.as_bytes()).map_err(|e| config_io(&tmp, e))?;
    f.sync_all().map_err(|e| config_io(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| config_io(path, e))
}

fn config_io(path: &Path, e: std::io::Error) -> DbError {
    DbError::new(ErrorKind::Config, format!("{}: {e}", path.display()))
}

/// A password. Deliberately not `Debug`/`Display`.
#[derive(Clone)]
pub struct Password(String);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Where connection passwords live. Implementations may block (keychain prompts), so
/// core only calls it on worker threads.
pub trait SecretStore: Send + Sync + 'static {
    fn get(&self, id: ConnectionId) -> Result<Option<Password>>;
    fn set(&self, id: ConnectionId, password: &Password) -> Result<()>;
    /// Idempotent: deleting a missing entry is Ok.
    fn delete(&self, id: ConnectionId) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Config {
        let mut c = Config::default();
        c.upsert_connection(ConnectionProfile {
            id: ConnectionId::new(),
            name: "shop".into(),
            read_only: true,
            last_used: Some(5),
            agents: true,
            target: Target::Postgres(PgTarget {
                host: "localhost".into(),
                port: 5432,
                user: "me".into(),
                database: "shop".into(),
                ssl_mode: SslMode::Disable,
                reach: None,
                start_command: None,
            }),
        });
        c.upsert_connection(ConnectionProfile {
            id: ConnectionId::new(),
            name: "app".into(),
            read_only: false,
            last_used: None,
            agents: false,
            target: Target::Sqlite(SqliteTarget { path: "/tmp/app.sqlite".into(), server: None }),
        });
        c
    }

    #[test]
    fn round_trips_through_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::at(dir.path().join("nested/config.toml"));
        assert_eq!(store.load().unwrap(), Config::default());
        let c = sample();
        store.save(&c).unwrap();
        assert_eq!(store.load().unwrap(), c);
    }

    #[test]
    fn files_on_servers_as_scp_writes_them() {
        let at = |s| SqliteTarget::from_scp(s).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(at("mini:/srv/app.db").as_deref(), Some("mini /srv/app.db"));
        assert_eq!(at(" me@mini:~/my app.db ").as_deref(), Some("me@mini ~/my app.db"));
        for local in ["/tmp/a:/b.db", "~/a.db", "a.db", "mini:app.db", "-oX:/a", ":/a", ""] {
            assert_eq!(at(local), None, "{local}");
        }
    }

    #[test]
    fn malformed_file_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "connections = 5").unwrap();
        assert_eq!(ConfigStore::at(&path).load().unwrap_err().kind, ErrorKind::Config);
    }

    #[test]
    fn most_recently_used_first_then_saved_order() {
        let mut c = sample();
        let (pg, lite) = (c.connections[0].id, c.connections[1].id);
        assert_eq!(c.connections_by_recent().iter().map(|p| p.id).collect::<Vec<_>>(), [pg, lite]);
        c.mark_used(lite, 10);
        assert_eq!(c.connections_by_recent().iter().map(|p| p.id).collect::<Vec<_>>(), [lite, pg]);
    }

    #[test]
    fn files_with_old_labels_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let old = r#"
[[labels]]
id = "6f1c1b0e-6a4f-4f7e-9d43-3f3a3b0c2d11"
name = "Local"
colour = "green"

[[connections]]
id = "1c9a8a52-2a59-4f6e-8a0b-6a6f5f2a9e01"
name = "app"
label = "6f1c1b0e-6a4f-4f7e-9d43-3f3a3b0c2d11"

[connections.target]
driver = "sqlite"
path = "/tmp/app.sqlite"
"#;
        std::fs::write(&path, old).unwrap();
        let c = ConfigStore::at(&path).load().unwrap();
        assert_eq!(c.connections.len(), 1);
        assert_eq!(c.connections[0].name, "app");
    }

}
