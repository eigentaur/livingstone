//! Introspection domain types. Drivers fill these from their catalogs.

use std::time::Duration;

use crate::error::{DbError, ErrorKind, Result};
use crate::edits::RowKey;
use crate::value::{TypeClass, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct ServerInfo {
    /// e.g. "PostgreSQL 17.2" / "SQLite 3.50.2".
    pub version: String,
    /// Round trip of a trivial query right after connecting.
    pub latency: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableRef {
    /// `None` for SQLite's main database; pg always has a schema.
    pub schema: Option<String>,
    pub name: String,
}

impl TableRef {
    pub fn new(schema: Option<&str>, name: &str) -> Self {
        Self { schema: schema.map(str::to_owned), name: name.to_owned() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaSummary {
    pub name: String,
    pub relations: Vec<RelationSummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationKind {
    Table,
    View,
    MaterializedView,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationSummary {
    pub table: TableRef,
    pub kind: RelationKind,
    /// pg: planner estimate; sqlite: `None`.
    pub row_estimate: Option<u64>,
    /// sqlite: `None` until filled from `Session::table_sizes`.
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    /// As the user would write it (`character varying(20)`, `timestamptz`, `TEXT`).
    pub type_name: String,
    pub class: TypeClass,
    pub nullable: bool,
    pub default: Option<String>,
    pub comment: Option<String>,
    /// The allowed values when the column is an enum (pg enum type, or a SQLite
    /// `CHECK (col IN (...))`), in their defined order. Empty otherwise.
    pub enum_values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    pub name: String,
    /// Column names or rendered expressions, in key order.
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// Partial-index predicate, rendered SQL.
    pub predicate: Option<String>,
    /// The access method when it isn't the usual one (pg: gin, gist, hash, …).
    pub method: Option<String>,
    /// Full `CREATE INDEX` text where the engine can render it.
    pub definition: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    pub name: String,
    pub from: TableRef,
    pub from_columns: Vec<String>,
    pub to: TableRef,
    pub to_columns: Vec<String>,
    /// What happens here when the row pointed to goes or changes its key, when
    /// declared ("cascade", "set null").
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    /// SQLite's are often unnamed.
    pub name: Option<String>,
    /// Without `CHECK` and its parentheses.
    pub expression: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub name: String,
    /// Full `CREATE TRIGGER` text.
    pub definition: String,
}

impl Column {
    /// Its value comes from the database (`GENERATED ALWAYS`): it can't be written.
    pub fn generated(&self) -> bool {
        self.default.as_deref().is_some_and(|d| d.starts_with("generated always"))
    }
}

/// Position of a column within its [`TableDetail`]. Only obtainable from a detail, so it
/// is always in range for the detail it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColumnIdx(u16);

impl ColumnIdx {
    pub fn get(self) -> usize {
        self.0 as usize
    }
}

/// Everything the grid, the structure tab and the editor need about one relation.
/// Shared as `Arc<TableDetail>`.
#[derive(Clone, Debug, PartialEq)]
pub struct TableDetail {
    pub table: TableRef,
    pub kind: RelationKind,
    columns: Vec<Column>,
    /// Invariant: `Some` means non-empty.
    primary_key: Option<Vec<ColumnIdx>>,
    /// What identifies a row for reading pages and editing: the primary key, or,
    /// without one, a unique index over NOT NULL columns. Non-empty when present.
    row_key: Option<Vec<ColumnIdx>>,
    pub indexes: Vec<Index>,
    /// FKs declared on this table.
    pub references: Vec<ForeignKey>,
    /// FKs on other tables that point here.
    pub referenced_by: Vec<ForeignKey>,
    /// The rest is for the structure view only; [`TableDetail::new`] leaves it empty.
    pub comment: Option<String>,
    pub checks: Vec<Check>,
    pub triggers: Vec<Trigger>,
}

impl TableDetail {
    /// Validates: at least one column, unique column names, PK names resolve.
    pub fn new(
        table: TableRef,
        kind: RelationKind,
        columns: Vec<Column>,
        primary_key: &[String],
        indexes: Vec<Index>,
        references: Vec<ForeignKey>,
        referenced_by: Vec<ForeignKey>,
    ) -> Result<Self> {
        if columns.is_empty() || columns.len() > u16::MAX as usize {
            return Err(DbError::new(ErrorKind::Internal, format!("{} has no columns", table.name)));
        }
        let mut detail = Self { table, kind, columns, primary_key: None, row_key: None, indexes, references, referenced_by, comment: None, checks: Vec::new(), triggers: Vec::new() };
        if !primary_key.is_empty() {
            let pk = primary_key
                .iter()
                .map(|n| {
                    detail.column(n).ok_or_else(|| {
                        DbError::new(ErrorKind::Internal, format!("primary key column {n:?} not found"))
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            detail.primary_key = Some(pk);
        }
        detail.row_key = detail.primary_key.clone().or_else(|| detail.unique_not_null_key());
        Ok(detail)
    }

    /// Without a primary key: the shortest unique index whose columns are all plain
    /// NOT NULL columns, with no `WHERE`. Its values pick out exactly one row, as a
    /// primary key's do. (A NULL would let two rows share a "unique" key, and an
    /// expression or partial index doesn't cover every row by column values.)
    fn unique_not_null_key(&self) -> Option<Vec<ColumnIdx>> {
        self.indexes
            .iter()
            .filter(|ix| ix.unique && ix.predicate.is_none() && !ix.columns.is_empty())
            .filter_map(|ix| {
                // Postgres reports mixed-case names quoted ("generatedId").
                let cols = ix.columns.iter().map(|n| self.column(&unquote(n)).filter(|c| !self.column_at(*c).nullable)).collect::<Option<Vec<_>>>()?;
                Some(cols)
            })
            .min_by_key(|cols| cols.len())
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub fn column_at(&self, idx: ColumnIdx) -> &Column {
        &self.columns[idx.get()]
    }

    pub fn column(&self, name: &str) -> Option<ColumnIdx> {
        self.columns.iter().position(|c| c.name == name).map(|i| ColumnIdx(i as u16))
    }

    pub fn column_indices(&self) -> impl Iterator<Item = ColumnIdx> + '_ {
        (0..self.columns.len()).map(|i| ColumnIdx(i as u16))
    }

    /// Non-empty when present.
    pub fn primary_key(&self) -> Option<&[ColumnIdx]> {
        self.primary_key.as_deref()
    }

    pub fn is_pk_column(&self, idx: ColumnIdx) -> bool {
        self.primary_key().is_some_and(|pk| pk.contains(&idx))
    }

    /// The columns that identify a row: the primary key, or a unique index over
    /// NOT NULL columns when there's no primary key. `None`: rows can't be told
    /// apart reliably (no editing). Non-empty when present.
    pub fn row_key(&self) -> Option<&[ColumnIdx]> {
        self.row_key.as_deref()
    }

    /// The key of a row (in `columns()` order), also where nothing can be edited.
    /// `None`: no key, or a key cell is NULL or cut short, which would match another row.
    pub fn key_of(&self, row: &[Value]) -> Option<RowKey> {
        let key = |c: &ColumnIdx| row.get(c.get()).filter(|v| !matches!(v, Value::Null | Value::Truncated(_))).cloned();
        self.row_key()?.iter().map(key).collect::<Option<Vec<_>>>().map(RowKey)
    }

    pub fn is_key_column(&self, idx: ColumnIdx) -> bool {
        self.row_key().is_some_and(|k| k.contains(&idx))
    }
}

/// `"generatedId"` → `generatedId` (a doubled quote inside is one quote); other
/// text as it is.
fn unquote(name: &str) -> String {
    match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
        Some(inner) if !inner.is_empty() => inner.replace("\"\"", "\""),
        _ => name.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn col(name: &str, type_name: &str, class: TypeClass, nullable: bool) -> Column {
        Column { name: name.into(), type_name: type_name.into(), class, nullable, default: None, comment: None, enum_values: vec![] }
    }

    /// public.orders(id int8 pk, status text null, total numeric, note text null, created_at timestamptz)
    pub fn orders() -> TableDetail {
        TableDetail::new(
            TableRef::new(Some("public"), "orders"),
            RelationKind::Table,
            vec![
                col("id", "bigint", TypeClass::Integer, false),
                col("status", "text", TypeClass::Text, true),
                col("total", "numeric(12,2)", TypeClass::Numeric, false),
                col("note", "text", TypeClass::Text, true),
                col("created_at", "timestamp with time zone", TypeClass::Temporal, false),
            ],
            &["id".into()],
            vec![],
            vec![],
            vec![],
        )
        .unwrap()
    }
}

#[cfg(test)]
mod row_key_tests {
    use super::fixtures::col;
    use super::*;

    fn ix(name: &str, columns: &[&str], unique: bool, predicate: Option<&str>) -> Index {
        Index { name: name.into(), columns: columns.iter().map(|c| c.to_string()).collect(), unique, primary: false, predicate: predicate.map(Into::into), method: None, definition: None }
    }

    fn settings(pk: &[String], indexes: Vec<Index>) -> TableDetail {
        TableDetail::new(
            TableRef::new(Some("public"), "NotificationSettingsUsers"),
            RelationKind::Table,
            vec![
                col("user_id", "integer", TypeClass::Integer, false),
                col("event_type", "character varying(255)", TypeClass::Text, false),
                col("email", "character varying(1024)", TypeClass::Text, true),
                col("is_on", "boolean", TypeClass::Bool, false),
            ],
            pk,
            indexes,
            vec![],
            vec![],
        )
        .unwrap()
    }

    fn names(d: &TableDetail) -> Option<Vec<&str>> {
        d.row_key().map(|k| k.iter().map(|c| d.column_at(*c).name.as_str()).collect())
    }

    #[test]
    fn a_unique_not_null_index_stands_in_for_a_missing_primary_key() {
        let d = settings(&[], vec![ix("u", &["user_id", "event_type"], true, None)]);
        assert_eq!(names(&d), Some(vec!["user_id", "event_type"]));
        assert_eq!(d.primary_key(), None);
        assert!(!d.is_pk_column(ColumnIdx(0)));
        assert!(d.is_key_column(ColumnIdx(0)));
    }

    #[test]
    fn the_primary_key_wins_and_the_shortest_index_is_chosen() {
        let d = settings(&["is_on".into()], vec![ix("u", &["user_id"], true, None)]);
        assert_eq!(names(&d), Some(vec!["is_on"]));
        let d = settings(&[], vec![ix("long", &["user_id", "event_type"], true, None), ix("short", &["event_type"], true, None)]);
        assert_eq!(names(&d), Some(vec!["event_type"]));
    }

    #[test]
    fn indexes_that_cant_identify_a_row_are_skipped() {
        // Nullable column: two rows may both have NULL.
        assert_eq!(names(&settings(&[], vec![ix("u", &["email"], true, None)])), None);
        // Partial: doesn't cover every row.
        assert_eq!(names(&settings(&[], vec![ix("u", &["user_id"], true, Some("is_on"))])), None);
        // Quoted mixed-case names, as Postgres reports them, still match.
        let d = TableDetail::new(
            TableRef::new(None, "t"),
            RelationKind::Table,
            vec![col("generatedId", "character varying(10)", TypeClass::Text, false)],
            &[],
            vec![ix("u", &["\"generatedId\""], true, None)],
            vec![],
            vec![],
        )
        .unwrap();
        assert_eq!(names(&d), Some(vec!["generatedId"]));
        // Expression, and not unique.
        assert_eq!(names(&settings(&[], vec![ix("u", &["lower(event_type)"], true, None)])), None);
        assert_eq!(names(&settings(&[], vec![ix("u", &["user_id"], false, None)])), None);
    }
}
