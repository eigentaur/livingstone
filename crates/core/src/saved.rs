//! Saved SQL queries, per connection. They live in their own file next to
//! `config.toml` (`saved-queries.toml`): the Connections window rewrites the config
//! whole, so sharing that file would let one window's save drop the other's changes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{ConnectionId, write_atomic};
use crate::error::{DbError, ErrorKind, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SavedQueryId(pub uuid::Uuid);

impl SavedQueryId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for SavedQueryId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub id: SavedQueryId,
    pub connection: ConnectionId,
    pub name: String,
    pub sql: String,
    /// The folder it's filed in, by name; `None` is the top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// A named folder of a connection's saved queries. One level deep. Kept even
/// when empty, so a new folder can exist before anything is moved into it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueryFolder {
    pub connection: ConnectionId,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedQueries {
    #[serde(default, rename = "folder", skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<QueryFolder>,
    #[serde(default, rename = "query")]
    pub queries: Vec<SavedQuery>,
}

/// A query tab as it was left, saved or not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenQuery {
    /// The tab's own, for as long as it is open.
    pub id: SavedQueryId,
    pub connection: ConnectionId,
    pub title: String,
    /// The user named it (not "Query 1").
    #[serde(default)]
    pub named: bool,
    pub sql: String,
    /// The saved query it was opened from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<SavedQueryId>,
}

/// Every connection's open query tabs, in tab order (`open-queries.toml`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenQueries {
    #[serde(default, rename = "query")]
    pub queries: Vec<OpenQuery>,
}

impl SavedQueries {
    /// A connection's queries, by name (case-insensitive).
    pub fn for_connection(&self, connection: ConnectionId) -> Vec<&SavedQuery> {
        let mut list: Vec<&SavedQuery> = self.queries.iter().filter(|q| q.connection == connection).collect();
        list.sort_by_key(|q| q.name.to_lowercase());
        list
    }

    pub fn get(&self, id: SavedQueryId) -> Option<&SavedQuery> {
        self.queries.iter().find(|q| q.id == id)
    }

    pub fn get_mut(&mut self, id: SavedQueryId) -> Option<&mut SavedQuery> {
        self.queries.iter_mut().find(|q| q.id == id)
    }

    /// Replace the query with the same id, or add it.
    pub fn upsert(&mut self, query: SavedQuery) {
        match self.get_mut(query.id) {
            Some(q) => *q = query,
            None => self.queries.push(query),
        }
    }

    /// Idempotent.
    pub fn remove(&mut self, id: SavedQueryId) {
        self.queries.retain(|q| q.id != id);
    }

    /// A connection's queries directly in `folder` (`None`: the top level), by name.
    pub fn in_folder(&self, connection: ConnectionId, folder: Option<&str>) -> Vec<&SavedQuery> {
        let mut list: Vec<&SavedQuery> =
            self.queries.iter().filter(|q| q.connection == connection && q.folder.as_deref() == folder).collect();
        list.sort_by_key(|q| q.name.to_lowercase());
        list
    }

    /// A connection's folders, by name. Includes any a query names that the
    /// folder list lacks (a hand-edited file), so no query is ever hidden.
    pub fn folders_for(&self, connection: ConnectionId) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let listed = self.folders.iter().filter(|f| f.connection == connection).map(|f| &f.name);
        let used = self.queries.iter().filter(|q| q.connection == connection).filter_map(|q| q.folder.as_ref());
        for name in listed.chain(used) {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    fn folder_taken(&self, connection: ConnectionId, name: &str) -> bool {
        self.folders_for(connection).iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    /// Adds an empty folder named `base` (or `base 2`…) and returns its name.
    pub fn new_folder(&mut self, connection: ConnectionId, base: &str) -> String {
        let name = if self.folder_taken(connection, base) {
            (2..).map(|i| format!("{base} {i}")).find(|n| !self.folder_taken(connection, n)).expect("some number is free")
        } else {
            base.to_owned()
        };
        self.folders.push(QueryFolder { connection, name: name.clone() });
        name
    }

    /// Renames a folder and refiles its queries. False (and nothing changes)
    /// when `to` is blank or another folder already has that name.
    pub fn rename_folder(&mut self, connection: ConnectionId, from: &str, to: &str) -> bool {
        let to = to.trim();
        let clash = !to.eq_ignore_ascii_case(from) && self.folder_taken(connection, to);
        if to.is_empty() || clash {
            return false;
        }
        self.ensure_listed(connection, from);
        for f in self.folders.iter_mut().filter(|f| f.connection == connection && f.name == from) {
            f.name = to.to_owned();
        }
        for q in self.queries.iter_mut().filter(|q| q.connection == connection && q.folder.as_deref() == Some(from)) {
            q.folder = Some(to.to_owned());
        }
        true
    }

    /// Removes a folder. Its queries move to the top level, not away.
    pub fn remove_folder(&mut self, connection: ConnectionId, name: &str) {
        self.folders.retain(|f| !(f.connection == connection && f.name == name));
        for q in self.queries.iter_mut().filter(|q| q.connection == connection && q.folder.as_deref() == Some(name)) {
            q.folder = None;
        }
    }

    /// Files a query in `folder` (`None`: the top level).
    pub fn move_query(&mut self, id: SavedQueryId, folder: Option<&str>) {
        if let Some(q) = self.get_mut(id) {
            let connection = q.connection;
            q.folder = folder.map(str::to_owned);
            if let Some(f) = folder {
                self.ensure_listed(connection, f);
            }
        }
    }

    fn ensure_listed(&mut self, connection: ConnectionId, name: &str) {
        if !self.folders.iter().any(|f| f.connection == connection && f.name == name) {
            self.folders.push(QueryFolder { connection, name: name.to_owned() });
        }
    }

    /// `base`, or `base 2`, `base 3`… : the first name no query of this connection has.
    pub fn unique_name(&self, connection: ConnectionId, base: &str) -> String {
        let taken = |n: &str| self.queries.iter().any(|q| q.connection == connection && q.name.eq_ignore_ascii_case(n));
        if !taken(base) {
            return base.to_owned();
        }
        (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).expect("some number is free")
    }
}

/// File-backed saved queries. Blocking I/O, small file. Or, in the browser build,
/// kept in memory for as long as the page is open.
#[derive(Clone, Debug)]
pub struct SavedQueryStore {
    path: PathBuf,
    memory: Option<std::sync::Arc<std::sync::Mutex<SavedQueries>>>,
}

impl SavedQueryStore {
    /// `saved-queries.toml` in the same folder as the given config file.
    pub fn beside(config_path: &Path) -> Self {
        Self { path: config_path.parent().unwrap_or(Path::new(".")).join("saved-queries.toml"), memory: None }
    }

    /// No file: starts with `queries`, keeps what is saved until dropped.
    pub fn in_memory(queries: SavedQueries) -> Self {
        Self { path: PathBuf::from("saved-queries.toml"), memory: Some(std::sync::Arc::new(std::sync::Mutex::new(queries))) }
    }

    /// The `[[query]]` file format, read from text.
    pub fn parse(text: &str) -> Result<SavedQueries> {
        toml::from_str(text).map_err(|e| DbError::new(ErrorKind::Config, format!("saved queries: {e}")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file → empty. Malformed file → `ErrorKind::Config` (never overwritten silently).
    pub fn load(&self) -> Result<SavedQueries> {
        if let Some(memory) = &self.memory {
            return Ok(memory.lock().unwrap_or_else(|e| e.into_inner()).clone());
        }
        match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map_err(|e| DbError::new(ErrorKind::Config, format!("{}: {e}", self.path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SavedQueries::default()),
            Err(e) => Err(DbError::new(ErrorKind::Config, format!("{}: {e}", self.path.display()))),
        }
    }

    fn open_path(&self) -> PathBuf {
        self.path.with_file_name("open-queries.toml")
    }

    /// The query tabs left open. As [`load`](Self::load): missing is empty, malformed an error.
    pub fn load_open(&self) -> Result<OpenQueries> {
        if self.memory.is_some() {
            return Ok(OpenQueries::default());
        }
        let path = self.open_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).map_err(|e| DbError::new(ErrorKind::Config, format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(OpenQueries::default()),
            Err(e) => Err(DbError::new(ErrorKind::Config, format!("{}: {e}", path.display()))),
        }
    }

    /// In memory (the browser demo), nothing outlives the page anyway.
    pub fn save_open(&self, queries: &OpenQueries) -> Result<()> {
        if self.memory.is_some() {
            return Ok(());
        }
        let text = toml::to_string_pretty(queries).map_err(|e| DbError::new(ErrorKind::Internal, format!("serialize open queries: {e}")))?;
        write_atomic(&self.open_path(), &text)
    }

    pub fn save(&self, queries: &SavedQueries) -> Result<()> {
        if let Some(memory) = &self.memory {
            *memory.lock().unwrap_or_else(|e| e.into_inner()) = queries.clone();
            return Ok(());
        }
        let text = toml::to_string_pretty(queries).map_err(|e| DbError::new(ErrorKind::Internal, format!("serialize saved queries: {e}")))?;
        write_atomic(&self.path, &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(conn: ConnectionId, name: &str) -> SavedQuery {
        SavedQuery { id: SavedQueryId::new(), connection: conn, name: name.into(), sql: format!("select '{name}'"), folder: None }
    }

    fn names(list: Vec<&SavedQuery>) -> Vec<&str> {
        list.into_iter().map(|q| q.name.as_str()).collect()
    }

    #[test]
    fn open_queries_come_back_as_they_were_left() {
        let dir = tempfile::tempdir().unwrap();
        let store = SavedQueryStore::beside(&dir.path().join("config.toml"));
        assert_eq!(store.load_open().unwrap(), OpenQueries::default(), "no file yet");
        let open = OpenQueries {
            queries: vec![OpenQuery {
                id: SavedQueryId::new(),
                connection: ConnectionId::new(),
                title: "Query 1".into(),
                named: false,
                sql: "select 'a\\n' -- \"é\"\n\n  from t;\n".into(),
                saved: Some(SavedQueryId::new()),
            }],
        };
        store.save_open(&open).unwrap();
        assert_eq!(store.load_open().unwrap(), open);
        std::fs::write(dir.path().join("open-queries.toml"), "not toml [").unwrap();
        assert!(store.load_open().is_err());
    }

    #[test]
    fn folders_file_queries_and_keep_them_on_rename_and_removal() {
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        let mut s = SavedQueries::default();
        let (x, y) = (q(a, "x"), q(a, "y"));
        let (xid, yid) = (x.id, y.id);
        s.upsert(x);
        s.upsert(y);
        let reports = s.new_folder(a, "Reports");
        assert_eq!(s.new_folder(a, "reports"), "reports 2");
        assert_eq!(s.new_folder(b, "Reports"), "Reports");
        s.move_query(xid, Some(&reports));
        assert_eq!(names(s.in_folder(a, Some("Reports"))), ["x"]);
        assert_eq!(names(s.in_folder(a, None)), ["y"]);

        assert!(!s.rename_folder(a, "Reports", "Reports 2"), "taken, ignoring case");
        assert!(!s.rename_folder(a, "Reports", "  "));
        assert!(s.rename_folder(a, "Reports", "Monthly"));
        assert_eq!(s.folders_for(a), ["Monthly", "reports 2"]);
        assert_eq!(s.get(xid).unwrap().folder.as_deref(), Some("Monthly"));

        s.remove_folder(a, "Monthly");
        assert_eq!(s.folders_for(a), ["reports 2"]);
        assert_eq!(names(s.in_folder(a, None)), ["x", "y"]);
        assert_eq!(s.folders_for(b), ["Reports"]);
        let _ = yid;
    }

    #[test]
    fn a_folder_only_a_query_names_still_shows() {
        let a = ConnectionId::new();
        let mut s = SavedQueries::default();
        s.upsert(SavedQuery { folder: Some("Hand-edited".into()), ..q(a, "x") });
        assert_eq!(s.folders_for(a), ["Hand-edited"]);
        assert!(s.rename_folder(a, "Hand-edited", "Fixed"));
        assert_eq!(s.folders_for(a), ["Fixed"]);
    }

    #[test]
    fn files_without_folders_still_load() {
        let text = "[[query]]\nid = \"6f9619ff-8b86-d011-b42d-00cf4fc964ff\"\nconnection = \"6f9619ff-8b86-d011-b42d-00cf4fc964ff\"\nname = \"q\"\nsql = \"select 1\"\n";
        let s: SavedQueries = toml::from_str(text).unwrap();
        assert_eq!(s.queries[0].folder, None);
        assert!(s.folders.is_empty());
    }

    #[test]
    fn per_connection_sorted_and_unique_names() {
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        let mut s = SavedQueries::default();
        s.upsert(q(a, "beta"));
        s.upsert(q(a, "Alpha"));
        s.upsert(q(b, "Query"));
        assert_eq!(s.for_connection(a).iter().map(|q| q.name.as_str()).collect::<Vec<_>>(), ["Alpha", "beta"]);
        assert_eq!(s.unique_name(a, "Query"), "Query");
        assert_eq!(s.unique_name(b, "query"), "query 2");
        let id = s.for_connection(b)[0].id;
        s.remove(id);
        s.remove(id);
        assert!(s.for_connection(b).is_empty());
    }

    #[test]
    fn round_trips_through_its_file() {
        let dir = std::env::temp_dir().join(format!("livingstone-saved-{}", std::process::id()));
        let store = SavedQueryStore::beside(&dir.join("config.toml"));
        assert_eq!(store.load().unwrap(), SavedQueries::default());
        let mut s = SavedQueries::default();
        let c = ConnectionId::new();
        s.upsert(q(c, "multi\nline \"quoted\""));
        let f = s.new_folder(c, "Folder");
        let filed = q(c, "filed");
        let id = filed.id;
        s.upsert(filed);
        s.move_query(id, Some(&f));
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap(), s);
        let _ = std::fs::remove_dir_all(dir);
    }
}
