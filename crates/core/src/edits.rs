//! Staged inline edits. `TableEditor` is UI-owned state; `Session::commit` applies an
//! immutable snapshot of it in ONE transaction.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::browse::{self, key_match, keys_match};
use crate::catalog::{ColumnIdx, TableDetail};
use crate::error::{DbError, ErrorKind, Result};
use crate::sql::{Dialect, Param, Query, QueryBuilder, sqlite_param};
use crate::value::Value;

/// Why a relation cannot be edited; the UI shows it as the reason the grid is read-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotEditable {
    ReadOnlyConnection,
    NoPrimaryKey,
    NotATable,
}

impl fmt::Display for NotEditable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NotEditable::ReadOnlyConnection => "connection is read-only",
            NotEditable::NoPrimaryKey => "table has no primary key or unique NOT NULL key",
            NotEditable::NotATable => "only tables can be edited",
        })
    }
}

impl std::error::Error for NotEditable {}

/// Primary-key values of an existing row, in PK column order.
#[derive(Clone, Debug, PartialEq)]
pub struct RowKey(pub Vec<Value>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NewRowId(u32);

#[derive(Clone, Debug, PartialEq)]
pub enum RowRef {
    Existing(RowKey),
    New(NewRowId),
}

/// What the user put in a cell. `Null` and `Text("")` are different edits.
#[derive(Clone, Debug, PartialEq)]
pub enum CellInput {
    Null,
    Text(String),
    /// The column default (inserts; pg updates).
    Default,
}

/// `now` is what the user saw. As text too: a NaN isn't equal to itself. Of a long value
/// a page has only its start and its length, so that is what is compared (unless it was
/// read in full, see `plan_checks`).
fn same(seen: &Value, now: &Value) -> bool {
    let whole = |v: &Value| !matches!(v, Value::Truncated(_));
    seen == now || (whole(seen) && whole(now) && seen.to_text() == now.to_text())
}

#[derive(Clone, Debug, PartialEq)]
struct Staged {
    input: CellInput,
    generation: u64,
    /// What the cell held when the user began to change it: a commit first checks that
    /// it still does, so nobody else's change is overwritten unseen. `None`: not
    /// checked (a new row, or a cell this editor has itself just saved).
    seen: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
enum RowEdit {
    Update(BTreeMap<ColumnIdx, Staged>),
    /// With the row as the user saw it, by column.
    Delete(u64, Option<Vec<Value>>),
}

/// The capability to stage edits on one table of one writable session.
///
/// Only `Session::editor` constructs it, after checking the session is writable and the
/// relation is a table with a primary key: holding one *is* the permission. Re-editing a
/// cell overwrites it (idempotent); deleting a row supersedes its cell edits.
#[derive(Clone, Debug)]
pub struct TableEditor {
    session: u64,
    detail: Arc<TableDetail>,
    pk: Vec<ColumnIdx>,
    rows: Vec<(RowKey, RowEdit)>,
    inserts: BTreeMap<NewRowId, BTreeMap<ColumnIdx, Staged>>,
    next_new: u32,
    generation: u64,
    /// The row being edited, as it was fetched (see [`Self::see`]).
    looking_at: Option<(RowKey, Vec<Value>)>,
}

/// Immutable, `Send` snapshot of pending edits. Only obtainable from an editor.
#[derive(Clone, Debug)]
pub struct EditBatch {
    pub(crate) session: u64,
    detail: Arc<TableDetail>,
    pk: Vec<ColumnIdx>,
    generation: u64,
    rows: Vec<(RowKey, RowEdit)>,
    inserts: BTreeMap<NewRowId, BTreeMap<ColumnIdx, Staged>>,
}

impl EditBatch {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.inserts.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitReport {
    pub updated: u64,
    pub inserted: u64,
    pub deleted: u64,
}

/// How a commit ended, when nothing went wrong.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub enum Committed {
    Saved(CommitReport),
    /// NOTHING was saved: these cells hold something else than when the user began to
    /// change them. To save over them anyway, `TableEditor::accept` and commit again.
    Changed(Vec<ChangedCell>),
    /// NOTHING was saved: the change to this row can't be, for this reason.
    Refused(RowRef, DbError),
}

impl Committed {
    pub fn saved(self) -> Option<CommitReport> {
        match self {
            Committed::Saved(r) => Some(r),
            Committed::Changed(_) | Committed::Refused(..) => None,
        }
    }
}

/// One staged change, for people to read.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedChange {
    pub row: RowRef,
    pub what: ChangeKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChangeKind {
    /// `before`: what the user saw in the cell, where known.
    Edited { column: ColumnIdx, before: Option<Value>, after: CellInput },
    Deleted,
    /// A new row, with the cells that are filled in.
    Added(Vec<(ColumnIdx, CellInput)>),
}

/// A cell someone else changed under a staged edit.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangedCell {
    pub row: RowKey,
    pub column: ColumnIdx,
    /// When the user began to change it, and in the database now.
    pub seen: Value,
    pub now: Value,
    /// What the user set it to. `None`: the row is staged for deletion.
    pub yours: Option<CellInput>,
}

impl TableEditor {
    pub(crate) fn new(session: u64, detail: Arc<TableDetail>) -> Result<Self, NotEditable> {
        let pk = detail.row_key().ok_or(NotEditable::NoPrimaryKey)?.to_vec();
        Ok(Self { session, detail, pk, rows: Vec::new(), inserts: BTreeMap::new(), next_new: 0, generation: 0, looking_at: None })
    }

    pub fn detail(&self) -> &Arc<TableDetail> {
        &self.detail
    }

    /// The key of a grid row (`row` in `detail.columns()` order). Fails if a key cell is
    /// NULL or truncated, which would match the wrong row.
    pub fn key_of(&self, row: &[Value]) -> Result<RowKey> {
        self.pk
            .iter()
            .map(|c| match row.get(c.get()) {
                None => Err(DbError::new(ErrorKind::Internal, "row is shorter than the table")),
                Some(Value::Null | Value::Truncated(_)) => {
                    Err(DbError::new(ErrorKind::Internal, "primary key cell is NULL or truncated"))
                }
                Some(v) => Ok(v.clone()),
            })
            .collect::<Result<Vec<_>>>()
            .map(RowKey)
    }

    /// Before staging a change to a fetched row: the row as it is on screen (in
    /// `detail.columns()` order). The commit checks that what is changed still holds it.
    pub fn see(&mut self, row: &[Value]) {
        self.looking_at = self.key_of(row).ok().map(|key| (key, row.to_vec()));
    }

    fn bump(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Stage a cell. Editing a PK column is allowed (the UPDATE matches the original key).
    /// Ignored for rows staged for deletion.
    pub fn set_cell(&mut self, row: RowRef, column: ColumnIdx, input: CellInput) {
        let generation = self.bump();
        let seen = match (&row, &self.looking_at) {
            (RowRef::Existing(key), Some((k, cells))) if k == key => cells.get(column.get()).cloned(),
            _ => None,
        };
        let mut staged = Staged { input, generation, seen };
        match row {
            RowRef::New(id) => {
                if let Some(cells) = self.inserts.get_mut(&id) {
                    staged.seen = cells.get(&column).and_then(|before| before.seen.clone());
                    cells.insert(column, staged);
                }
            }
            RowRef::Existing(key) => match self.rows.iter_mut().find(|(k, _)| *k == key) {
                Some((_, RowEdit::Update(cells))) => {
                    // Changed again: what counts is what it held before the first change.
                    if let Some(before) = cells.get(&column) {
                        staged.seen = before.seen.clone();
                    }
                    cells.insert(column, staged);
                }
                Some((_, RowEdit::Delete(..))) => {}
                None => self.rows.push((key, RowEdit::Update(BTreeMap::from([(column, staged)])))),
            },
        }
    }

    /// Stage a cell of a new row that is a copy of one holding `original`. In SQLite the
    /// copy then gets the type that one had, where a column takes any.
    pub fn copy_cell(&mut self, id: NewRowId, column: ColumnIdx, input: CellInput, original: Option<&Value>) {
        self.set_cell(RowRef::New(id), column, input);
        if let Some(staged) = self.inserts.get_mut(&id).and_then(|cells| cells.get_mut(&column)) {
            staged.seen = original.cloned();
        }
    }

    pub fn revert_cell(&mut self, row: &RowRef, column: ColumnIdx) {
        self.bump();
        match row {
            RowRef::New(id) => {
                if let Some(cells) = self.inserts.get_mut(id) {
                    cells.remove(&column);
                }
            }
            RowRef::Existing(key) => {
                if let Some((_, RowEdit::Update(cells))) = self.rows.iter_mut().find(|(k, _)| k == key) {
                    cells.remove(&column);
                }
                self.prune();
            }
        }
    }

    pub fn insert_row(&mut self) -> NewRowId {
        let id = NewRowId(self.next_new);
        self.next_new += 1;
        self.bump();
        self.inserts.insert(id, BTreeMap::new());
        id
    }

    /// Existing rows are staged for deletion (superseding cell edits); new rows are
    /// simply dropped. Idempotent.
    pub fn delete_row(&mut self, row: RowRef) {
        let generation = self.bump();
        match row {
            RowRef::New(id) => {
                self.inserts.remove(&id);
            }
            RowRef::Existing(key) => {
                let seen = self.looking_at.as_ref().filter(|(k, _)| *k == key).map(|(_, cells)| cells.clone());
                match self.rows.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, edit @ RowEdit::Update(_))) => *edit = RowEdit::Delete(generation, seen),
                    Some((_, RowEdit::Delete(..))) => {}
                    None => self.rows.push((key, RowEdit::Delete(generation, seen))),
                }
            }
        }
    }

    pub fn undelete_row(&mut self, key: &RowKey) {
        self.bump();
        self.rows.retain(|(k, e)| !(k == key && matches!(e, RowEdit::Delete(..))));
    }

    pub fn discard(&mut self) {
        self.bump();
        self.rows.clear();
        self.inserts.clear();
    }

    pub fn is_dirty(&self) -> bool {
        !(self.rows.is_empty() && self.inserts.is_empty())
    }

    /// Pending changes by kind: (edited cells, rows to delete, new rows).
    pub fn pending_kinds(&self) -> (usize, usize, usize) {
        let mut kinds = (0, 0, self.inserts.len());
        for (_, e) in &self.rows {
            match e {
                RowEdit::Update(c) => kinds.0 += c.len(),
                RowEdit::Delete(..) => kinds.1 += 1,
            }
        }
        kinds
    }

    /// Every staged change, the newest first, as in the history. A new row counts from its
    /// last filled-in cell, and one without any is the newest: it is being filled in.
    pub fn changes(&self) -> Vec<StagedChange> {
        let mut out = Vec::new();
        for (key, edit) in &self.rows {
            let row = RowRef::Existing(key.clone());
            match edit {
                RowEdit::Delete(when, _) => out.push((*when, StagedChange { row, what: ChangeKind::Deleted })),
                RowEdit::Update(cells) => out.extend(cells.iter().map(|(c, s)| {
                    let what = ChangeKind::Edited { column: *c, before: s.seen.clone(), after: s.input.clone() };
                    (s.generation, StagedChange { row: row.clone(), what })
                })),
            }
        }
        out.extend(self.inserts.iter().map(|(id, cells)| {
            let when = cells.values().map(|s| s.generation).max().unwrap_or(u64::MAX);
            let what = ChangeKind::Added(cells.iter().map(|(c, s)| (*c, s.input.clone())).collect());
            (when, StagedChange { row: RowRef::New(*id), what })
        }));
        out.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
        out.into_iter().map(|(_, change)| change).collect()
    }

    /// Take one of [`Self::changes`] back.
    pub fn revert(&mut self, change: &StagedChange) {
        match (&change.row, &change.what) {
            (row, ChangeKind::Edited { column, .. }) => self.revert_cell(row, *column),
            (RowRef::Existing(key), _) => self.undelete_row(key),
            (row @ RowRef::New(_), _) => self.delete_row(row.clone()),
        }
    }

    /// Number of pending changes (cells + deletions + new rows), for the footer.
    pub fn pending_count(&self) -> usize {
        let rows: usize = self
            .rows
            .iter()
            .map(|(_, e)| match e {
                RowEdit::Update(c) => c.len(),
                RowEdit::Delete(..) => 1,
            })
            .sum();
        rows + self.inserts.len()
    }

    /// What the grid draws over a fetched cell.
    pub fn pending(&self, row: &RowRef, column: ColumnIdx) -> Option<&CellInput> {
        match row {
            RowRef::New(id) => self.inserts.get(id)?.get(&column).map(|s| &s.input),
            RowRef::Existing(key) => match self.rows.iter().find(|(k, _)| k == key) {
                Some((_, RowEdit::Update(cells))) => cells.get(&column).map(|s| &s.input),
                _ => None,
            },
        }
    }

    pub fn is_deleted(&self, key: &RowKey) -> bool {
        self.rows.iter().any(|(k, e)| k == key && matches!(e, RowEdit::Delete(..)))
    }

    pub fn new_rows(&self) -> impl Iterator<Item = NewRowId> + '_ {
        self.inserts.keys().copied()
    }

    /// Cheap owned snapshot for `Session::commit`. The editor keeps accepting edits while
    /// the commit runs.
    pub fn snapshot(&self) -> EditBatch {
        EditBatch {
            session: self.session,
            detail: self.detail.clone(),
            pk: self.pk.clone(),
            generation: self.generation,
            rows: self.rows.clone(),
            inserts: self.inserts.clone(),
        }
    }

    /// After a successful commit of `batch`: drop exactly what the batch contained and
    /// what has not changed since. Edits made during the commit survive. Idempotent. On
    /// commit *failure* do nothing: the transaction rolled back, everything is pending.
    ///
    /// Cells typed into a *new* row after the snapshot are dropped with it (that row now
    /// exists in the table; edit it there).
    pub fn acknowledge(&mut self, batch: &EditBatch) {
        if batch.session != self.session {
            return;
        }
        let g = batch.generation;
        for (key, edit) in &mut self.rows {
            if let RowEdit::Update(cells) = edit {
                cells.retain(|_, s| s.generation > g);
                // Changed again while it was being saved: it now holds what the batch
                // wrote, not what was seen before.
                if let Some((_, RowEdit::Update(saved))) = batch.rows.iter().find(|(k, _)| k == key) {
                    for (c, s) in cells {
                        if saved.contains_key(c) {
                            s.seen = None;
                        }
                    }
                }
            }
        }
        self.rows.retain(|(_, e)| !matches!(e, RowEdit::Delete(dg, _) if *dg <= g));
        for id in batch.inserts.keys() {
            self.inserts.remove(id);
        }
        self.prune();
    }

    /// The user has seen what others put in these cells and saves over it all the same.
    /// Changed once more before that commit, they are reported again.
    pub fn accept(&mut self, changed: &[ChangedCell]) {
        for c in changed {
            let seen = match self.rows.iter_mut().find(|(k, _)| *k == c.row) {
                Some((_, RowEdit::Update(cells))) => cells.get_mut(&c.column).and_then(|s| s.seen.as_mut()),
                Some((_, RowEdit::Delete(_, seen))) => seen.as_mut().and_then(|row| row.get_mut(c.column.get())),
                None => None,
            };
            if let Some(seen) = seen {
                *seen = c.now.clone();
            }
        }
    }

    fn prune(&mut self) {
        self.rows.retain(|(_, e)| !matches!(e, RowEdit::Update(c) if c.is_empty()));
    }

    /// Bumped by every change, so a caller can tell cheaply that something changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The staged edits alone, to put back later (undo).
    pub fn state(&self) -> EditState {
        EditState { rows: self.rows.clone(), inserts: self.inserts.clone() }
    }

    /// Put back staged edits from [`Self::state`]. New-row ids are never reused.
    pub fn restore(&mut self, state: &EditState) {
        self.bump();
        self.rows = state.rows.clone();
        self.inserts = state.inserts.clone();
        let next = state.inserts.keys().map(|id| id.0 + 1).max().unwrap_or(0);
        self.next_new = self.next_new.max(next);
    }
}

/// A copy of an editor's staged edits (see [`TableEditor::state`]).
#[derive(Clone, Debug, Default)]
pub struct EditState {
    rows: Vec<(RowKey, RowEdit)>,
    inserts: BTreeMap<NewRowId, BTreeMap<ColumnIdx, Staged>>,
}

impl EditState {
    /// The same edits (what each cell is set to, which rows go), however and in
    /// whatever order they were made.
    pub fn same_edits(&self, other: &EditState) -> bool {
        let inputs = |cells: &BTreeMap<ColumnIdx, Staged>| cells.iter().map(|(c, s)| (*c, s.input.clone())).collect::<Vec<_>>();
        let rows = |s: &EditState| {
            let mut v: Vec<_> = s
                .rows
                .iter()
                .map(|(k, e)| (format!("{k:?}"), match e {
                    RowEdit::Update(c) => Some(inputs(c)),
                    RowEdit::Delete(..) => None,
                }))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let inserts = |s: &EditState| s.inserts.iter().map(|(id, c)| (*id, inputs(c))).collect::<Vec<_>>();
        rows(self) == rows(other) && inserts(self) == inserts(other)
    }

    /// Number of pending changes (cells + deletions + new rows).
    pub fn count(&self) -> usize {
        let rows: usize = self
            .rows
            .iter()
            .map(|(_, e)| match e {
                RowEdit::Update(c) => c.len(),
                RowEdit::Delete(..) => 1,
            })
            .sum();
        rows + self.inserts.len()
    }
}

/// The statements a commit of `batch` runs, in order, each value written in as a
/// literal. For people to read: the commit itself sends the values as parameters.
pub fn preview_commit(dialect: Dialect, batch: &EditBatch) -> Result<Vec<String>> {
    Ok(plan_commit(dialect, batch)?.into_iter().map(|s| inline_params(dialect, &s.query)).collect())
}

/// `q` with its placeholders replaced by literals. From the last down, so $1 never
/// matches the start of $10. A Postgres cast stays: `$1::text::bigint` reads `'7'::bigint`.
fn inline_params(dialect: Dialect, q: &Query) -> String {
    let mut sql = q.sql.clone();
    for (i, p) in q.params.iter().enumerate().rev() {
        let n = i + 1;
        let lit = match p {
            Param::Text(t) => format!("'{}'", t.replace('\'', "''")),
            Param::Number(t) | Param::Blob(t) => t.clone(),
        };
        sql = match dialect {
            Dialect::Postgres => sql.replace(&format!("${n}::text::"), &format!("{lit}::")).replace(&format!("${n}"), &lit),
            Dialect::Sqlite => sql.replace(&format!("?{n}"), &lit),
        };
    }
    sql
}

/// A look at one changed row before a commit writes anything.
pub(crate) struct Check<'a> {
    pub plan: browse::PagePlan,
    pub key: &'a RowKey,
    cells: Vec<(ColumnIdx, &'a Value, Option<&'a CellInput>)>,
}

impl Check<'_> {
    /// The cells that hold something else than the user saw (and than the user wants).
    pub fn changed(&self, raw: &[Vec<Value>]) -> Result<Vec<ChangedCell>> {
        let rows = self.plan.fold(raw).rows;
        let Some(row) = rows.first() else {
            return Err(DbError::new(ErrorKind::Conflict, "The row is gone, or its key has changed. Undo your change to it, then save again."));
        };
        let wanted = |input: Option<&CellInput>, now: &Value| match input {
            Some(CellInput::Null) => now.is_null(),
            Some(CellInput::Text(t)) => !matches!(now, Value::Truncated(_)) && now.to_text().as_ref() == Some(t),
            _ => false,
        };
        Ok(self
            .cells
            .iter()
            .zip(row)
            .filter(|((_, seen, input), now)| !same(seen, now) && !wanted(*input, now))
            .map(|((column, seen, input), now)| ChangedCell {
                row: self.key.clone(),
                column: *column,
                seen: (*seen).clone(),
                now: now.clone(),
                yours: input.cloned(),
            })
            .collect())
    }
}

/// Pure. The rows to look at before `batch` is written: of an updated row the changed
/// cells, of a deleted one all of them.
pub(crate) fn plan_checks(dialect: Dialect, batch: &EditBatch) -> Result<Vec<Check<'_>>> {
    let mut out = Vec::new();
    for (key, edit) in &batch.rows {
        let (cells, lock): (Vec<_>, bool) = match edit {
            RowEdit::Update(cells) => (cells.iter().filter_map(|(c, s)| Some((*c, s.seen.as_ref()?, Some(&s.input)))).collect(), true),
            // Not locked: that takes the right to update, and deleting may be all one has.
            RowEdit::Delete(_, seen) => (batch.detail.column_indices().zip(seen.iter().flatten()).map(|(c, s)| (c, s, None)).collect(), false),
        };
        if cells.is_empty() {
            continue;
        }
        // A value longer than a preview was read in full: so it is compared in full.
        let whole = |v: &Value| matches!(v, Value::Text(t) if t.chars().count() > browse::PREVIEW_LEN as usize);
        let columns: Vec<_> = cells.iter().map(|(c, seen, _)| (*c, whole(seen))).collect();
        out.push(Check { plan: browse::row_plan(dialect, &batch.detail, &batch.pk, key, &columns, lock)?, key, cells });
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditKind {
    Delete,
    Update,
    Insert,
}

/// Rows one statement takes at most: databases limit the parameters.
const STATEMENT_ROWS: usize = 1000;

/// One statement of a commit. It must affect exactly `rows`: several for a DELETE, or
/// an UPDATE that gives them the same values.
#[derive(Clone, Debug)]
pub(crate) struct Step {
    pub query: Query,
    pub kind: EditKind,
    pub rows: Vec<RowRef>,
}

/// Pure. One DELETE for all of `keys`.
pub(crate) fn plan_delete(dialect: Dialect, batch: &EditBatch, keys: &[&RowKey]) -> Result<Step> {
    let mut b = QueryBuilder::new(dialect);
    b.push("DELETE FROM ").push(&dialect.table(&batch.detail.table));
    finish_step(b, dialect, batch, EditKind::Delete, keys)
}

/// `… WHERE` these rows.
fn finish_step(mut b: QueryBuilder, dialect: Dialect, batch: &EditBatch, kind: EditKind, keys: &[&RowKey]) -> Result<Step> {
    b.push(" WHERE ");
    match keys {
        [key] => key_match(&mut b, dialect, &batch.detail, &batch.pk, key)?,
        _ => keys_match(&mut b, dialect, &batch.detail, &batch.pk, keys)?,
    }
    Ok(Step { query: b.finish(), kind, rows: keys.iter().map(|&k| RowRef::Existing(k.clone())).collect() })
}

/// Pure. `cells` into all of `keys`.
fn plan_update(dialect: Dialect, batch: &EditBatch, keys: &[&RowKey], cells: &BTreeMap<ColumnIdx, Staged>) -> Result<Step> {
    let d = &batch.detail;
    let mut b = QueryBuilder::new(dialect);
    b.push("UPDATE ").push(&dialect.table(&d.table)).push(" SET ");
    for (i, (&c, s)) in cells.iter().enumerate() {
        if i > 0 {
            b.push(", ");
        }
        b.ident(&d.column_at(c).name).push(" = ");
        match &s.input {
            CellInput::Null => {
                b.push("NULL");
            }
            CellInput::Text(t) => {
                match dialect {
                    Dialect::Postgres => b.param(t.as_str(), Some(&d.column_at(c).type_name)),
                    Dialect::Sqlite => b.bind(sqlite_param(d.column_at(c), s.seen.as_ref(), t)),
                };
            }
            CellInput::Default if dialect == Dialect::Postgres => {
                b.push("DEFAULT");
            }
            CellInput::Default => {
                return Err(DbError::new(ErrorKind::Refused, "SQLite cannot reset a column to its default in an UPDATE"));
            }
        }
    }
    finish_step(b, dialect, batch, EditKind::Update, keys)
}

/// Pure. What `step` does, to one of its rows only.
pub(crate) fn plan_one(dialect: Dialect, batch: &EditBatch, kind: EditKind, key: &RowKey) -> Result<Step> {
    match batch.rows.iter().find(|(k, _)| k == key) {
        Some((_, RowEdit::Update(cells))) if kind == EditKind::Update => plan_update(dialect, batch, &[key], cells),
        _ => plan_delete(dialect, batch, &[key]),
    }
}

/// Pure. DELETEs, then UPDATEs, then INSERTs (frees unique values before reuse), each
/// expected to touch exactly its rows. Rows are matched on their ORIGINAL key.
pub(crate) fn plan_commit(dialect: Dialect, batch: &EditBatch) -> Result<Vec<Step>> {
    let d = &batch.detail;
    let table = dialect.table(&d.table);
    let cast = |c: ColumnIdx| (dialect == Dialect::Postgres).then(|| d.column_at(c).type_name.as_str());
    let mut out = Vec::new();

    let deleted: Vec<_> = batch.rows.iter().filter(|(_, edit)| matches!(edit, RowEdit::Delete(..))).map(|(key, _)| key).collect();
    for keys in deleted.chunks(STATEMENT_ROWS) {
        out.push(plan_delete(dialect, batch, keys)?);
    }
    // Rows after each other that get the same values go together. Only those: the rest
    // keeps its order, in which one row may free a unique value for the next.
    let updated: Vec<_> = batch.rows.iter().filter_map(|(key, edit)| if let RowEdit::Update(cells) = edit { Some((key, cells)) } else { None }).filter(|(_, cells)| !cells.is_empty()).collect();
    let same = |a: &BTreeMap<ColumnIdx, Staged>, b: &BTreeMap<ColumnIdx, Staged>| a.len() == b.len() && a.iter().zip(b).all(|((c, s), (e, t))| {
            // (In SQLite the same text may go in as a number here and as text there.)
            let param = |s: &Staged| match &s.input {
                CellInput::Text(t) if dialect == Dialect::Sqlite => Some(sqlite_param(d.column_at(*c), s.seen.as_ref(), t)),
                _ => None,
            };
            c == e && s.input == t.input && param(s) == param(t)
        });
    for group in updated.chunk_by(|(_, a), (_, b)| same(a, b)) {
        for rows in group.chunks(STATEMENT_ROWS) {
            let keys: Vec<&RowKey> = rows.iter().map(|(key, _)| *key).collect();
            out.push(plan_update(dialect, batch, &keys, rows[0].1)?);
        }
    }
    for (id, cells) in &batch.inserts {
        let set: Vec<_> = cells.iter().filter(|(_, s)| s.input != CellInput::Default).collect();
        let mut b = QueryBuilder::new(dialect);
        b.push("INSERT INTO ").push(&table);
        if set.is_empty() {
            b.push(" DEFAULT VALUES");
        } else {
            let names: Vec<String> = set.iter().map(|(c, _)| dialect.ident(&d.column_at(**c).name)).collect();
            b.push(" (").push(&names.join(", ")).push(") VALUES (");
            for (i, &(&c, s)) in set.iter().enumerate() {
                if i > 0 {
                    b.push(", ");
                }
                match &s.input {
                    CellInput::Text(t) => {
                        match dialect {
                            Dialect::Postgres => b.param(t.as_str(), cast(c)),
                            Dialect::Sqlite => b.bind(sqlite_param(d.column_at(c), s.seen.as_ref(), t)),
                        };
                    }
                    _ => {
                        b.push("NULL");
                    }
                }
            }
            b.push(")");
        }
        out.push(Step { query: b.finish(), kind: EditKind::Insert, rows: vec![RowRef::New(*id)] });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::fixtures::orders;

    fn editor() -> TableEditor {
        TableEditor::new(1, Arc::new(orders())).unwrap()
    }
    fn key(i: i64) -> RowKey {
        RowKey(vec![Value::Int(i)])
    }
    fn col(e: &TableEditor, n: &str) -> ColumnIdx {
        e.detail().column(n).unwrap()
    }

    #[test]
    fn states_put_back_edits_and_compare_by_value() {
        let mut e = editor();
        let name = col(&e, "status");
        let empty = e.state();
        e.set_cell(RowRef::Existing(key(1)), name, CellInput::Text("a".into()));
        let one = e.state();
        let id = e.insert_row();
        e.delete_row(RowRef::Existing(key(2)));
        assert_eq!(e.state().count(), 3);
        e.restore(&one);
        assert!(e.state().same_edits(&one));
        assert_eq!(e.pending_count(), 1);
        // A new row made after the restore gets a fresh id.
        assert_ne!(e.insert_row(), id);
        e.restore(&empty);
        assert!(!e.is_dirty());
        // The same value staged twice (new generation) is the same edit.
        e.set_cell(RowRef::Existing(key(1)), name, CellInput::Text("a".into()));
        e.set_cell(RowRef::Existing(key(1)), name, CellInput::Text("a".into()));
        assert!(e.state().same_edits(&one));
    }

    #[test]
    fn re_editing_overwrites_and_delete_supersedes() {
        let mut e = editor();
        let note = col(&e, "note");
        e.set_cell(RowRef::Existing(key(1)), note, CellInput::Text("a".into()));
        e.set_cell(RowRef::Existing(key(1)), note, CellInput::Text("b".into()));
        assert_eq!(e.pending(&RowRef::Existing(key(1)), note), Some(&CellInput::Text("b".into())));
        assert_eq!(e.pending_count(), 1);
        e.delete_row(RowRef::Existing(key(1)));
        e.delete_row(RowRef::Existing(key(1)));
        assert!(e.is_deleted(&key(1)));
        assert_eq!(e.pending(&RowRef::Existing(key(1)), note), None);
        assert_eq!(e.pending_count(), 1);
    }

    #[test]
    fn plans_deletes_updates_inserts_with_null_distinct_from_empty() {
        let mut e = editor();
        let (note, status) = (col(&e, "note"), col(&e, "status"));
        e.set_cell(RowRef::Existing(key(2)), note, CellInput::Null);
        e.set_cell(RowRef::Existing(key(2)), status, CellInput::Text(String::new()));
        e.delete_row(RowRef::Existing(key(3)));
        let n = e.insert_row();
        e.set_cell(RowRef::New(n), note, CellInput::Text("hi".into()));
        e.insert_row(); // empty → DEFAULT VALUES
        let plan = plan_commit(Dialect::Postgres, &e.snapshot()).unwrap();
        let sql: Vec<&str> = plan.iter().map(|s| s.query.sql.as_str()).collect();
        assert_eq!(sql, [
            "DELETE FROM \"public\".\"orders\" WHERE \"id\" = $1::text::bigint",
            "UPDATE \"public\".\"orders\" SET \"status\" = $1::text::text, \"note\" = NULL WHERE \"id\" = $2::text::bigint",
            "INSERT INTO \"public\".\"orders\" (\"note\") VALUES ($1::text::text)",
            "INSERT INTO \"public\".\"orders\" DEFAULT VALUES",
        ]);
        assert_eq!(plan[1].query.params, vec![Param::Text(String::new()), Param::Text("2".into())]);
    }

    #[test]
    fn rows_are_deleted_together() {
        let mut e = editor();
        for i in 1..=STATEMENT_ROWS as i64 + 3 {
            e.delete_row(RowRef::Existing(key(i)));
        }
        let plan = plan_commit(Dialect::Postgres, &e.snapshot()).unwrap();
        assert_eq!(plan.iter().map(|s| s.rows.len()).collect::<Vec<_>>(), [STATEMENT_ROWS, 3]);
        assert_eq!(plan[1].query.sql, "DELETE FROM \"public\".\"orders\" WHERE \"id\" IN ($1::text::bigint, $2::text::bigint, $3::text::bigint)");
    }

    #[test]
    fn the_same_change_to_rows_after_each_other_is_one_update() {
        let mut e = editor();
        let (note, status) = (col(&e, "note"), col(&e, "status"));
        let text = |t: &str| CellInput::Text(t.into());
        for (i, value) in [(1, "paid"), (2, "paid"), (3, "shipped"), (4, "paid")] {
            e.set_cell(RowRef::Existing(key(i)), status, text(value));
        }
        // Another column as well: not the same change.
        e.set_cell(RowRef::Existing(key(5)), status, text("paid"));
        e.set_cell(RowRef::Existing(key(5)), note, CellInput::Null);
        assert_eq!(preview_commit(Dialect::Sqlite, &e.snapshot()).unwrap(), [
            "UPDATE \"public\".\"orders\" SET \"status\" = 'paid' WHERE \"id\" IN (1, 2)",
            "UPDATE \"public\".\"orders\" SET \"status\" = 'shipped' WHERE \"id\" = 3",
            "UPDATE \"public\".\"orders\" SET \"status\" = 'paid' WHERE \"id\" = 4",
            "UPDATE \"public\".\"orders\" SET \"status\" = 'paid', \"note\" = NULL WHERE \"id\" = 5",
        ]);
    }

    #[test]
    fn previews_the_commit_with_values_written_in() {
        let mut e = editor();
        let (note, status) = (col(&e, "note"), col(&e, "status"));
        e.set_cell(RowRef::Existing(key(2)), status, CellInput::Text("it's".into()));
        e.set_cell(RowRef::Existing(key(2)), note, CellInput::Null);
        e.delete_row(RowRef::Existing(key(3)));
        assert_eq!(e.pending_kinds(), (2, 1, 0));
        assert_eq!(preview_commit(Dialect::Postgres, &e.snapshot()).unwrap(), [
            "DELETE FROM \"public\".\"orders\" WHERE \"id\" = '3'::bigint",
            "UPDATE \"public\".\"orders\" SET \"status\" = 'it''s'::text, \"note\" = NULL WHERE \"id\" = '2'::bigint",
        ]);
    }

    #[test]
    fn acknowledge_keeps_edits_made_during_the_commit() {
        let mut e = editor();
        let note = col(&e, "note");
        e.set_cell(RowRef::Existing(key(1)), note, CellInput::Text("committed".into()));
        e.delete_row(RowRef::Existing(key(9)));
        let batch = e.snapshot();
        // while the commit runs:
        e.set_cell(RowRef::Existing(key(2)), note, CellInput::Text("later".into()));
        e.acknowledge(&batch);
        e.acknowledge(&batch); // idempotent
        assert_eq!(e.pending(&RowRef::Existing(key(1)), note), None);
        assert!(!e.is_deleted(&key(9)));
        assert_eq!(e.pending(&RowRef::Existing(key(2)), note), Some(&CellInput::Text("later".into())));
    }

    #[test]
    fn a_commit_checks_what_the_user_saw() {
        let mut e = editor();
        let (note, status) = (col(&e, "note"), col(&e, "status"));
        let mut row = vec![Value::Null; e.detail().columns().len()];
        row[0] = Value::Int(1);
        row[status.get()] = Value::Text("paid".into());
        let set = |e: &mut TableEditor, c, t: &str| e.set_cell(RowRef::Existing(key(1)), c, CellInput::Text(t.into()));
        e.see(&row);
        set(&mut e, status, "sent");
        // Loaded again with someone else's value: the first one seen still counts.
        row[status.get()] = Value::Text("lost".into());
        e.see(&row);
        set(&mut e, status, "sent!");

        let batch = e.snapshot();
        let checks = plan_checks(Dialect::Postgres, &batch).unwrap();
        assert_eq!(checks.len(), 1);
        assert!(checks[0].plan.query.sql.ends_with("WHERE \"id\" = $1::text::bigint FOR UPDATE"), "{}", checks[0].plan.query.sql);
        let raw = |t: &str| vec![vec![Value::Text(t.into()), Value::Int(t.len() as i64)]];
        assert_eq!(checks[0].changed(&raw("paid")).unwrap(), []);
        assert_eq!(checks[0].changed(&raw("sent!")).unwrap(), [], "already what the user wants");
        let changed = checks[0].changed(&raw("lost")).unwrap();
        assert_eq!((changed[0].seen.clone(), changed[0].now.clone()), (Value::Text("paid".into()), Value::Text("lost".into())));
        assert_eq!(checks[0].changed(&[]).unwrap_err().kind, ErrorKind::Conflict);

        // Accepted: that value is fine now, another is not.
        e.accept(&changed);
        let batch2 = e.snapshot();
        let checks = plan_checks(Dialect::Postgres, &batch2).unwrap();
        assert_eq!(checks[0].changed(&raw("lost")).unwrap(), []);
        assert_eq!(checks[0].changed(&raw("paid")).unwrap().len(), 1);

        // Typed on while saving: what was just saved is not someone else's change.
        set(&mut e, status, "later");
        set(&mut e, note, "x");
        e.acknowledge(&batch2);
        let batch = e.snapshot();
        let checks = plan_checks(Dialect::Postgres, &batch).unwrap();
        assert_eq!(checks[0].cells.iter().map(|c| c.0).collect::<Vec<_>>(), [note]);

        // A deletion looks at the whole row.
        e.discard();
        e.see(&row);
        e.delete_row(RowRef::Existing(key(1)));
        let batch = e.snapshot();
        assert_eq!(plan_checks(Dialect::Sqlite, &batch).unwrap()[0].cells.len(), row.len());
    }

    #[test]
    fn changes_are_listed_and_taken_back_one_by_one() {
        let mut e = editor();
        let (note, status) = (col(&e, "note"), col(&e, "status"));
        let mut row = vec![Value::Null; e.detail().columns().len()];
        (row[0], row[status.get()]) = (Value::Int(1), Value::Text("paid".into()));
        e.see(&row);
        e.set_cell(RowRef::Existing(key(1)), status, CellInput::Text("sent".into()));
        e.delete_row(RowRef::Existing(key(2)));
        let new = e.insert_row();
        e.set_cell(RowRef::New(new), note, CellInput::Null);
        let changes = e.changes();
        assert_eq!(changes.iter().map(|c| c.what.clone()).collect::<Vec<_>>(), [
            ChangeKind::Added(vec![(note, CellInput::Null)]),
            ChangeKind::Deleted,
            ChangeKind::Edited { column: status, before: Some(Value::Text("paid".into())), after: CellInput::Text("sent".into()) },
        ]);
        // Changed again: the newest now.
        e.set_cell(RowRef::Existing(key(1)), status, CellInput::Text("lost".into()));
        let changes = e.changes();
        assert_eq!(changes[0].row, RowRef::Existing(key(1)));
        for (n, c) in changes.iter().enumerate() {
            e.revert(c);
            assert_eq!(e.pending_count(), changes.len() - n - 1);
        }
    }

    #[test]
    fn nan_is_no_change_and_long_values_compare_by_start_and_length() {
        assert!(same(&Value::Float(f64::NAN), &Value::Float(f64::NAN)));
        assert!(!same(&Value::Null, &Value::Text(String::new())));
        let cut = |s: &str, n| Value::truncate_text(s.into(), n);
        assert!(!same(&cut("abc", 2), &cut("abcd", 2)));
    }

    #[test]
    fn key_of_rejects_truncated_or_null_keys() {
        let e = editor();
        assert!(e.key_of(&[Value::Null]).is_err());
        assert_eq!(e.key_of(&[Value::Int(5)]).unwrap(), key(5));
    }

    #[test]
    fn sqlite_update_to_default_is_refused() {
        let mut e = editor();
        e.set_cell(RowRef::Existing(key(1)), col(&e, "note"), CellInput::Default);
        assert_eq!(plan_commit(Dialect::Sqlite, &e.snapshot()).unwrap_err().kind, ErrorKind::Refused);
    }
}
