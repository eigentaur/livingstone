//! Table browsing: the query value the UI edits, and the pure SQL generation for pages,
//! counts and single cells. Paging *state* (keyset anchors) lives in the worker.

use std::sync::Arc;

use crate::catalog::{ColumnIdx, RelationKind, TableDetail};
use crate::edits::RowKey;
use crate::error::{DbError, ErrorKind, Result};
use crate::sql::{Dialect, Query, QueryBuilder};
use crate::value::{ColumnMeta, Preview, Rows, Truncated, TypeClass, Value};

/// Max characters (pg) / chars-or-bytes (sqlite) of a large value sent to the grid.
pub(crate) const PREVIEW_LEN: u32 = 512;

/// What the user is looking at: table + filter chips + raw WHERE + sort.
///
/// Invariant: every `ColumnIdx` inside is valid for `detail`, because the only way in is
/// through methods that resolve names against it.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowseQuery {
    detail: Arc<TableDetail>,
    filters: Vec<Filter>,
    /// Rows match when any filter does (OR), not all of them (AND).
    match_any: bool,
    raw_where: Option<String>,
    sort: Vec<SortKey>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub column: ColumnIdx,
    pub op: FilterOp,
}

/// Operands are the text the user typed; they are bound as text parameters and cast to
/// the column type by the server, so the UI never parses types.
#[derive(Clone, Debug, PartialEq)]
pub enum FilterOp {
    Eq(String),
    /// Null-aware: `status is not 'cancelled'` keeps NULL rows.
    NotEq(String),
    Lt(String),
    Lte(String),
    Gt(String),
    Gte(String),
    /// Case-insensitive substring match on the text rendering.
    Contains(String),
    StartsWith(String),
    In(Vec<String>),
    IsNull,
    IsNotNull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKey {
    pub column: ColumnIdx,
    pub dir: SortDir,
}

impl BrowseQuery {
    pub fn new(detail: Arc<TableDetail>) -> Self {
        Self { detail, filters: Vec::new(), match_any: false, raw_where: None, sort: Vec::new() }
    }

    pub fn detail(&self) -> &Arc<TableDetail> {
        &self.detail
    }
    pub fn filters(&self) -> &[Filter] {
        &self.filters
    }
    pub fn sort_keys(&self) -> &[SortKey] {
        &self.sort
    }
    pub fn raw_where_sql(&self) -> Option<&str> {
        self.raw_where.as_deref()
    }

    /// Adds a filter chip. Unknown column → `ErrorKind::Refused`.
    pub fn filter(mut self, column: &str, op: FilterOp) -> Result<Self> {
        let column = self.resolve(column)?;
        self.filters.push(Filter { column, op });
        Ok(self)
    }

    /// Drops every filter (the raw WHERE and the sort stay).
    pub fn clear_filters(mut self) -> Self {
        self.filters.clear();
        self
    }

    /// Whether rows must match any filter rather than all of them.
    pub fn match_any(mut self, any: bool) -> Self {
        self.match_any = any;
        self
    }

    pub fn matches_any(&self) -> bool {
        self.match_any
    }

    pub fn remove_filter(mut self, i: usize) -> Self {
        if i < self.filters.len() {
            self.filters.remove(i);
        }
        self
    }

    /// The escape hatch: ANDed with the chips, inside parentheses, not parsed by core.
    pub fn raw_where(mut self, sql: Option<String>) -> Self {
        self.raw_where = sql.filter(|s| !s.trim().is_empty());
        self
    }

    /// Replaces the sort with a single column (click on a header).
    pub fn sort(mut self, column: &str, dir: SortDir) -> Result<Self> {
        let column = self.resolve(column)?;
        self.sort = vec![SortKey { column, dir }];
        Ok(self)
    }

    /// Adds a secondary sort column (shift-click). Re-sorting a column replaces its key.
    pub fn then_sort(mut self, column: &str, dir: SortDir) -> Result<Self> {
        let column = self.resolve(column)?;
        self.sort.retain(|k| k.column != column);
        self.sort.push(SortKey { column, dir });
        Ok(self)
    }

    pub fn clear_sort(mut self) -> Self {
        self.sort.clear();
        self
    }

    fn resolve(&self, name: &str) -> Result<ColumnIdx> {
        self.detail
            .column(name)
            .ok_or_else(|| DbError::new(ErrorKind::Refused, format!("{} has no column {name:?}", self.detail.table.name)))
    }
}

/// Where a page starts. The worker chooses; callers only ask for row ranges.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageStart {
    /// Random access. O(offset) on the server.
    Offset(u64),
    /// Continue after the row whose order key is `key`, then skip `skip` rows.
    After { key: Vec<Value>, skip: u64 },
}

/// How one table column is projected and decoded.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fold {
    /// Raw column `i` is the value.
    Plain(usize),
    /// Raw columns `(preview, byte_len)`; see [`PagePlan::fold`].
    Preview(usize, usize),
}

/// A page SELECT and everything needed to decode its raw result.
#[derive(Clone, Debug)]
pub(crate) struct PagePlan {
    pub query: Query,
    folds: Vec<Fold>,
    /// Raw column holding each order-key value, when keyset paging is possible.
    order_raw: Option<Vec<usize>>,
    columns: Arc<[ColumnMeta]>,
}

impl PagePlan {
    /// True when anchors can be taken from this browse's pages.
    pub fn keyset_capable(&self) -> bool {
        self.order_raw.is_some()
    }

    /// Order-key values of a raw row (for anchors).
    pub fn order_key(&self, raw_row: &[Value]) -> Option<Vec<Value>> {
        // (Nothing compares with NULL: the next page is then read by its offset.)
        self.order_raw.as_ref().map(|idx| idx.iter().map(|&i| raw_row[i].clone()).collect::<Vec<_>>()).filter(|key| !key.iter().any(Value::is_null))
    }

    /// Raw driver rows → grid rows. A preview pair becomes the plain value when the
    /// whole value fit, `Value::Truncated` otherwise. Core owns both the projection and
    /// its decoding, so drivers never learn what a preview is.
    pub fn fold(&self, raw: &[Vec<Value>]) -> Rows {
        let rows = raw
            .iter()
            .map(|r| {
                self.folds
                    .iter()
                    .map(|f| match *f {
                        Fold::Plain(i) => r[i].clone(),
                        Fold::Preview(p, l) => fold_preview(&r[p], &r[l]),
                    })
                    .collect()
            })
            .collect();
        Rows { columns: self.columns.clone(), rows }
    }
}

fn fold_preview(preview: &Value, len: &Value) -> Value {
    let total = match len {
        Value::Int(n) if *n >= 0 => *n as u64,
        _ => return preview.clone(), // NULL value, or a non-text value in sqlite
    };
    let (shown, p) = match preview {
        Value::Text(s) => (s.len() as u64, Preview::Text(s.clone())),
        Value::Bytes(b) => (b.len() as u64, Preview::Bytes(b.clone())),
        other => return other.clone(),
    };
    if total > shown { Value::Truncated(Truncated { preview: p, total_len: total }) } else { preview.clone() }
}

/// Grid column metadata for a detail.
pub(crate) fn column_meta(detail: &TableDetail) -> Arc<[ColumnMeta]> {
    detail
        .columns()
        .iter()
        .map(|c| ColumnMeta { name: c.name.clone(), type_name: c.type_name.clone(), class: c.class })
        .collect()
}

/// A column's full value as an expression the engine can decode.
/// pg: native for bool/integers/floats/bytea, `::text` for everything else.
fn plain_expr(dialect: Dialect, ident: &str, class: TypeClass) -> String {
    match (dialect, class) {
        (Dialect::Postgres, TypeClass::Bool | TypeClass::Integer | TypeClass::Float | TypeClass::Bytes) => ident.to_owned(),
        (Dialect::Postgres, _) => format!("{ident}::text"),
        (Dialect::Sqlite, _) => ident.to_owned(),
    }
}

/// `(preview, byte_length)` expressions for a possibly-large column, or `None` when the
/// column is always projected plain.
fn preview_exprs(dialect: Dialect, ident: &str, class: TypeClass) -> Option<(String, String)> {
    let n = PREVIEW_LEN;
    match dialect {
        Dialect::Postgres => match class {
            TypeClass::Bytes => Some((format!("substring({ident} from 1 for {n})"), format!("octet_length({ident})"))),
            TypeClass::Text | TypeClass::Json | TypeClass::Other => {
                Some((format!("left({ident}::text, {n})"), format!("octet_length({ident}::text)")))
            }
            _ => None,
        },
        // Dynamic typing: any column may hold text or blobs.
        Dialect::Sqlite => Some((
            format!("CASE WHEN typeof({ident}) IN ('text','blob') THEN substr({ident}, 1, {n}) ELSE {ident} END"),
            format!("CASE WHEN typeof({ident}) IN ('text','blob') THEN length(CAST({ident} AS BLOB)) END"),
        )),
    }
}

struct OrderCol {
    expr: String,
    dir: SortDir,
    column: Option<ColumnIdx>,
}

/// The total order of a browse: user sort, then PK (or the physical row id for tables
/// without one, so OFFSET pages never overlap or skip).
///
/// Column references are qualified with the table: an unqualified `ORDER BY "total"`
/// would bind to the *output* column `"total"::text` in pg and sort as text.
fn order_cols(dialect: Dialect, q: &BrowseQuery) -> Vec<OrderCol> {
    let d = &q.detail;
    let table = dialect.table(&d.table);
    let qualified = |name: &str| format!("{table}.{}", dialect.ident(name));
    let mut out: Vec<OrderCol> = q
        .sort
        .iter()
        .map(|k| OrderCol { expr: qualified(&d.column_at(k.column).name), dir: k.dir, column: Some(k.column) })
        .collect();
    match d.row_key() {
        Some(pk) => {
            for &c in pk {
                if !q.sort.iter().any(|k| k.column == c) {
                    out.push(OrderCol { expr: qualified(&d.column_at(c).name), dir: SortDir::Asc, column: Some(c) });
                }
            }
        }
        None if d.kind == RelationKind::Table => {
            let rid = match dialect {
                Dialect::Postgres => "ctid",
                Dialect::Sqlite => "rowid",
            };
            out.push(OrderCol { expr: format!("{table}.{rid}"), dir: SortDir::Asc, column: None });
        }
        None => {}
    }
    out
}

/// Pure. `SELECT <projection> FROM t WHERE <chips> AND (<raw>) [AND <keyset>]
/// ORDER BY <total order> LIMIT n [OFFSET m]`.
pub(crate) fn page_plan(dialect: Dialect, q: &BrowseQuery, start: &PageStart, limit: u32) -> PagePlan {
    let d = &q.detail;
    let mut projections: Vec<String> = Vec::new();
    let mut folds = Vec::new();
    for idx in d.column_indices() {
        let col = d.column_at(idx);
        let ident = dialect.ident(&col.name);
        match preview_exprs(dialect, &ident, col.class).filter(|_| !d.is_key_column(idx)) {
            Some((p, l)) => {
                folds.push(Fold::Preview(projections.len(), projections.len() + 1));
                projections.push(p);
                projections.push(l);
            }
            None => {
                folds.push(Fold::Plain(projections.len()));
                projections.push(plain_expr(dialect, &ident, col.class));
            }
        }
    }

    // Keyset needs a PK, and non-null order columns we can read back in full. A SQLite
    // key can hold NULLs. They come first, so upwards only rows before the anchor are
    // left out by comparing with it (and a NULL is never an anchor, see the worker).
    let order = order_cols(dialect, q);
    let never_after = |o: &OrderCol, c: ColumnIdx| dialect == Dialect::Sqlite && o.dir == SortDir::Asc && d.is_key_column(c);
    let keyset_ok = d.row_key().is_some()
        && order.iter().all(|o| o.column.is_some_and(|c| !d.column_at(c).nullable || never_after(o, c)));
    let order_raw = keyset_ok.then(|| {
        order
            .iter()
            .map(|o| {
                let c = o.column.expect("checked above");
                match folds[c.get()] {
                    Fold::Plain(i) => i,
                    Fold::Preview(..) => {
                        projections.push(plain_expr(dialect, &o.expr, d.column_at(c).class));
                        projections.len() - 1
                    }
                }
            })
            .collect::<Vec<_>>()
    });

    let mut b = QueryBuilder::new(dialect);
    b.push("SELECT ").push(&projections.join(", ")).push(" FROM ").push(&dialect.table(&d.table));
    let mut conds: Vec<Cond> = Vec::new();
    let offset = match start {
        PageStart::Offset(n) => *n,
        PageStart::After { key, skip } => {
            if order_raw.is_some() && key.len() == order.len() {
                conds.push(Cond::Keyset(key.clone()));
            }
            *skip
        }
    };
    write_where(&mut b, dialect, q, &conds, &order);
    // A view without a key and without a user sort has nothing to order by.
    if !order.is_empty() {
        let order_sql: Vec<String> = order
            .iter()
            .map(|o| format!("{} {}", o.expr, if o.dir == SortDir::Asc { "ASC" } else { "DESC" }))
            .collect();
        b.push(" ORDER BY ").push(&order_sql.join(", "));
    }
    b.push(&format!(" LIMIT {limit}"));
    if offset > 0 {
        b.push(&format!(" OFFSET {offset}"));
    }
    PagePlan { query: b.finish(), folds, order_raw, columns: column_meta(d) }
}

/// Pure. Every row the browse shows, `columns` only, full values (no previews) and no
/// LIMIT, for export.
pub(crate) fn export_query(dialect: Dialect, q: &BrowseQuery, columns: &[ColumnIdx]) -> (Query, Arc<[ColumnMeta]>) {
    let d = &q.detail;
    let table = dialect.table(&d.table);
    let projections: Vec<String> = columns
        .iter()
        .map(|&c| {
            let col = d.column_at(c);
            plain_expr(dialect, &format!("{table}.{}", dialect.ident(&col.name)), col.class)
        })
        .collect();
    let mut b = QueryBuilder::new(dialect);
    b.push("SELECT ").push(&projections.join(", ")).push(" FROM ").push(&table);
    let order = order_cols(dialect, q);
    write_where(&mut b, dialect, q, &[], &order);
    if !order.is_empty() {
        let order_sql: Vec<String> = order.iter().map(|o| format!("{} {}", o.expr, if o.dir == SortDir::Asc { "ASC" } else { "DESC" })).collect();
        b.push(" ORDER BY ").push(&order_sql.join(", "));
    }
    let meta = column_meta(d);
    let meta: Arc<[ColumnMeta]> = columns.iter().map(|c| meta[c.get()].clone()).collect();
    (b.finish(), meta)
}

/// Pure. Exact `count(*)` under the same filters.
pub(crate) fn count_query(dialect: Dialect, q: &BrowseQuery) -> Query {
    let mut b = QueryBuilder::new(dialect);
    b.push("SELECT count(*) FROM ").push(&dialect.table(&q.detail.table));
    write_where(&mut b, dialect, q, &[], &[]);
    b.finish()
}

/// Pure. The full value of one cell, addressed by primary key.
pub(crate) fn cell_query(dialect: Dialect, detail: &TableDetail, key: &RowKey, column: ColumnIdx) -> Result<Query> {
    let pk = detail
        .row_key()
        .ok_or_else(|| DbError::new(ErrorKind::Refused, "table has no primary key or unique NOT NULL key"))?;
    let col = detail.column_at(column);
    let mut b = QueryBuilder::new(dialect);
    b.push("SELECT ")
        .push(&plain_expr(dialect, &dialect.ident(&col.name), col.class))
        .push(" FROM ")
        .push(&dialect.table(&detail.table))
        .push(" WHERE ");
    key_match(&mut b, dialect, detail, pk, key)?;
    Ok(b.finish())
}

/// Some cells of one row, each as a page has it or whole (`true`). `lock` keeps others
/// from changing the row until the transaction ends (SQLite: `BEGIN IMMEDIATE` does).
pub(crate) fn row_plan(dialect: Dialect, detail: &TableDetail, pk: &[ColumnIdx], key: &RowKey, cells: &[(ColumnIdx, bool)], lock: bool) -> Result<PagePlan> {
    let (mut exprs, mut folds) = (Vec::new(), Vec::new());
    for &(c, whole) in cells {
        let col = detail.column_at(c);
        let ident = dialect.ident(&col.name);
        match preview_exprs(dialect, &ident, col.class).filter(|_| !whole) {
            Some((preview, len)) => {
                folds.push(Fold::Preview(exprs.len(), exprs.len() + 1));
                exprs.extend([preview, len]);
            }
            None => {
                folds.push(Fold::Plain(exprs.len()));
                exprs.push(plain_expr(dialect, &ident, col.class));
            }
        }
    }
    let mut b = QueryBuilder::new(dialect);
    b.push("SELECT ").push(&exprs.join(", ")).push(" FROM ").push(&dialect.table(&detail.table)).push(" WHERE ");
    key_match(&mut b, dialect, detail, pk, key)?;
    if lock && dialect == Dialect::Postgres {
        b.push(" FOR UPDATE");
    }
    Ok(PagePlan { query: b.finish(), folds, order_raw: None, columns: Arc::from([]) })
}

/// `pk1 = $1 AND pk2 = $2` for a row key (shared with edit planning).
pub(crate) fn key_match(b: &mut QueryBuilder, dialect: Dialect, detail: &TableDetail, pk: &[ColumnIdx], key: &RowKey) -> Result<()> {
    for i in 0..pk.len() {
        if i > 0 {
            b.push(" AND ");
        }
        b.ident(&detail.column_at(pk[i]).name).push(" = ");
        key_param(b, dialect, detail, pk, key, i)?;
    }
    Ok(())
}

/// The rows of several keys: `pk IN ($1, $2)`, or `(pk1, pk2) IN (($1, $2), ($3, $4))`.
pub(crate) fn keys_match(b: &mut QueryBuilder, dialect: Dialect, detail: &TableDetail, pk: &[ColumnIdx], keys: &[&RowKey]) -> Result<()> {
    let names = pk.iter().map(|&c| dialect.ident(&detail.column_at(c).name)).collect::<Vec<_>>().join(", ");
    let several = pk.len() > 1;
    let (open, close) = if several { ("(", ")") } else { ("", "") };
    b.push(open).push(&names).push(close).push(" IN (");
    if several && dialect == Dialect::Sqlite {
        b.push("VALUES "); // SQLite takes a list of pairs only this way.
    }
    for (n, key) in keys.iter().enumerate() {
        b.push(if n > 0 { ", " } else { "" }).push(open);
        for i in 0..pk.len() {
            b.push(if i > 0 { ", " } else { "" });
            key_param(b, dialect, detail, pk, key, i)?;
        }
        b.push(close);
    }
    b.push(")");
    Ok(())
}

/// The `i`th value of a row key, as a parameter.
fn key_param(b: &mut QueryBuilder, dialect: Dialect, detail: &TableDetail, pk: &[ColumnIdx], key: &RowKey, i: usize) -> Result<()> {
    if key.0.len() != pk.len() {
        return Err(DbError::new(ErrorKind::Internal, "row key does not match the table's key"));
    }
    if matches!(key.0[i], Value::Null | Value::Truncated(_)) {
        return Err(DbError::new(ErrorKind::Internal, "primary key value is NULL or truncated"));
    }
    b.same_value(&key.0[i], cast(dialect, &detail.column_at(pk[i]).type_name));
    Ok(())
}

fn cast(dialect: Dialect, type_name: &str) -> Option<&str> {
    (dialect == Dialect::Postgres).then_some(type_name)
}

enum Cond {
    Keyset(Vec<Value>),
}

fn write_where(b: &mut QueryBuilder, dialect: Dialect, q: &BrowseQuery, extra: &[Cond], order: &[OrderCol]) {
    let d = &q.detail;
    let mut first = true;
    let mut and = |b: &mut QueryBuilder| {
        b.push(if first { " WHERE " } else { " AND " });
        first = false;
    };
    if q.match_any && q.filters.len() > 1 {
        and(b);
        b.push("(");
        for (i, f) in q.filters.iter().enumerate() {
            if i > 0 {
                b.push(" OR ");
            }
            write_filter(b, dialect, d, f);
        }
        b.push(")");
    } else {
        for f in &q.filters {
            and(b);
            write_filter(b, dialect, d, f);
        }
    }
    if let Some(raw) = &q.raw_where {
        and(b);
        // A comment at the end must not take the bracket with it.
        b.push("(").push(raw).push(if raw.contains("--") { "\n)" } else { ")" });
    }
    for c in extra {
        let Cond::Keyset(key) = c;
        and(b);
        write_keyset(b, dialect, d, order, key);
    }
}

fn write_filter(b: &mut QueryBuilder, dialect: Dialect, d: &TableDetail, f: &Filter) {
    let col = d.column_at(f.column);
    let ident = dialect.ident(&col.name);
    let ty = cast(dialect, &col.type_name);
    // `Other` too: in SQLite that is a column without a declared type, where a typed
    // 10 means the number 10 (pg sends every parameter as text and casts it anyway).
    // '10' in quotes is the text there, as in SQL.
    let numeric = matches!(col.class, TypeClass::Bool | TypeClass::Integer | TypeClass::Float | TypeClass::Numeric | TypeClass::Other);
    let any_type = dialect == Dialect::Sqlite && crate::sql::takes_any_type(&col.type_name);
    let value = |b: &mut QueryBuilder, v: &str| match crate::sql::quoted_text(v).filter(|_| any_type) {
        Some(text) => drop(b.param(text, ty)),
        None => drop(b.value(v, ty, numeric)),
    };
    let cmp = |b: &mut QueryBuilder, op: &str, v: &str| {
        b.push(&ident).push(op);
        value(b, v);
    };
    match &f.op {
        FilterOp::Eq(v) => cmp(b, " = ", v),
        FilterOp::NotEq(v) => cmp(b, if dialect == Dialect::Postgres { " IS DISTINCT FROM " } else { " IS NOT " }, v),
        FilterOp::Lt(v) => cmp(b, " < ", v),
        FilterOp::Lte(v) => cmp(b, " <= ", v),
        FilterOp::Gt(v) => cmp(b, " > ", v),
        FilterOp::Gte(v) => cmp(b, " >= ", v),
        FilterOp::Contains(v) | FilterOp::StartsWith(v) => {
            let (lhs, like) = match dialect {
                Dialect::Postgres => (format!("{ident}::text"), " ILIKE "),
                Dialect::Sqlite => (ident.clone(), " LIKE "),
            };
            b.push(&lhs).push(like);
            if matches!(f.op, FilterOp::Contains(_)) {
                b.push("'%' || ");
            }
            b.param(escape_like(v), None);
            b.push(" || '%' ESCAPE '\\'");
        }
        FilterOp::In(vs) if vs.is_empty() => {
            b.push("1 = 0");
        }
        FilterOp::In(vs) => {
            b.push(&ident).push(" IN (");
            for (i, v) in vs.iter().enumerate() {
                if i > 0 {
                    b.push(", ");
                }
                value(b, v);
            }
            b.push(")");
        }
        FilterOp::IsNull => {
            b.push(&ident).push(" IS NULL");
        }
        FilterOp::IsNotNull => {
            b.push(&ident).push(" IS NOT NULL");
        }
    }
}

fn escape_like(v: &str) -> String {
    v.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// `(a > $1) OR (a = $1 AND b < $2) OR ...` (direction per column). Only used when
/// every order column is non-null, so no NULL ordering cases arise.
fn write_keyset(b: &mut QueryBuilder, dialect: Dialect, d: &TableDetail, order: &[OrderCol], key: &[Value]) {
    b.push("(");
    for i in 0..order.len() {
        if i > 0 {
            b.push(" OR ");
        }
        b.push("(");
        for j in 0..=i {
            let o = &order[j];
            let col = d.column_at(o.column.expect("keyset requires real columns"));
            let op = if j < i {
                " = "
            } else if o.dir == SortDir::Asc {
                " > "
            } else {
                " < "
            };
            if j > 0 {
                b.push(" AND ");
            }
            b.push(&o.expr).push(op);
            b.same_value(&key[j], cast(dialect, &col.type_name));
        }
        b.push(")");
    }
    b.push(")");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::fixtures::orders;
    use crate::sql::Param;

    fn q() -> BrowseQuery {
        BrowseQuery::new(Arc::new(orders()))
    }

    #[test]
    fn unknown_columns_fail_when_building_the_query() {
        assert_eq!(q().filter("nope", FilterOp::IsNull).unwrap_err().kind, ErrorKind::Refused);
    }

    #[test]
    fn offset_page_has_total_order_previews_and_bound_params() {
        let query = q().filter("status", FilterOp::NotEq("cancelled".into())).unwrap().sort("created_at", SortDir::Desc).unwrap();
        let plan = page_plan(Dialect::Postgres, &query, &PageStart::Offset(200), 100);
        assert_eq!(
            plan.query.sql,
            "SELECT \"id\", left(\"status\"::text, 512), octet_length(\"status\"::text), \"total\"::text, \
             left(\"note\"::text, 512), octet_length(\"note\"::text), \"created_at\"::text \
             FROM \"public\".\"orders\" WHERE \"status\" IS DISTINCT FROM $1::text::text \
             ORDER BY \"public\".\"orders\".\"created_at\" DESC, \"public\".\"orders\".\"id\" ASC LIMIT 100 OFFSET 200"
        );
        assert_eq!(plan.query.params, vec![Param::Text("cancelled".into())]);
        assert!(plan.keyset_capable(), "created_at and id are NOT NULL");
    }

    #[test]
    fn keyset_page_expands_mixed_directions() {
        let query = q().sort("created_at", SortDir::Desc).unwrap();
        let start = PageStart::After { key: vec![Value::Text("2026-01-01".into()), Value::Int(7)], skip: 0 };
        let plan = page_plan(Dialect::Postgres, &query, &start, 50);
        assert!(plan.query.sql.contains(
            "WHERE ((\"public\".\"orders\".\"created_at\" < $1::text::timestamp with time zone) OR \
             (\"public\".\"orders\".\"created_at\" = $2::text::timestamp with time zone AND \"public\".\"orders\".\"id\" > $3::text::bigint))"
        ), "{}", plan.query.sql);
        assert!(plan.query.sql.ends_with("LIMIT 50"));
    }

    #[test]
    fn nullable_sort_column_disables_keyset() {
        let plan = page_plan(Dialect::Postgres, &q().sort("status", SortDir::Asc).unwrap(), &PageStart::Offset(0), 10);
        assert!(!plan.keyset_capable());
    }

    #[test]
    fn sorting_by_a_previewed_column_adds_a_hidden_full_projection() {
        let mut detail = orders();
        // make `note` NOT NULL so keyset applies
        let cols: Vec<_> = detail.columns().iter().cloned().map(|mut c| { if c.name == "note" { c.nullable = false; } c }).collect();
        detail = TableDetail::new(detail.table.clone(), detail.kind, cols, &["id".into()], vec![], vec![], vec![]).unwrap();
        let query = BrowseQuery::new(Arc::new(detail)).sort("note", SortDir::Asc).unwrap();
        let plan = page_plan(Dialect::Postgres, &query, &PageStart::Offset(0), 10);
        assert!(plan.query.sql.contains("\"created_at\"::text, \"public\".\"orders\".\"note\"::text FROM"), "{}", plan.query.sql);
        assert_eq!(plan.order_raw, Some(vec![7, 0]));
    }

    #[test]
    fn sqlite_projection_and_filters() {
        let query = q()
            .filter("note", FilterOp::Contains("50%_off".into())).unwrap()
            .filter("status", FilterOp::In(vec!["a".into(), "b".into()])).unwrap()
            .raw_where(Some("total > 3 or total < 1".into()));
        let plan = page_plan(Dialect::Sqlite, &query, &PageStart::Offset(0), 10);
        let sql = &plan.query.sql;
        assert!(sql.contains("CASE WHEN typeof(\"note\") IN ('text','blob') THEN substr(\"note\", 1, 512) ELSE \"note\" END"));
        assert!(sql.contains("WHERE \"note\" LIKE '%' || ?1 || '%' ESCAPE '\\' AND \"status\" IN (?2, ?3) AND (total > 3 or total < 1)"), "{sql}");
        assert_eq!(plan.query.params[0], Param::Text("50\\%\\_off".into()));
    }

    #[test]
    fn a_comment_in_the_sql_filter_leaves_the_bracket() {
        let query = q().raw_where(Some("total > 3\n-- big ones".into()));
        let sql = page_plan(Dialect::Sqlite, &query, &PageStart::Offset(0), 10).query.sql;
        assert!(sql.contains("WHERE (total > 3\n-- big ones\n)"), "{sql}");
    }

    #[test]
    fn fold_turns_preview_pairs_into_values() {
        let plan = page_plan(Dialect::Postgres, &q(), &PageStart::Offset(0), 10);
        let raw = vec![vec![
            Value::Int(1),
            Value::Text("short".into()), Value::Int(5),
            Value::Text("2.00".into()),
            Value::Text("abc".into()), Value::Int(9000),
            Value::Text("2026-01-01".into()),
        ]];
        let rows = plan.fold(&raw);
        assert_eq!(rows.rows[0][1], Value::Text("short".into()));
        assert_eq!(rows.rows[0][3], Value::Truncated(Truncated { preview: Preview::Text("abc".into()), total_len: 9000 }));
        assert_eq!(rows.columns.len(), 5);
        let raw_null = vec![vec![Value::Int(1), Value::Null, Value::Null, Value::Text("1".into()), Value::Null, Value::Null, Value::Text("x".into())]];
        assert_eq!(plan.fold(&raw_null).rows[0][1], Value::Null);
    }

    #[test]
    fn count_and_cell_queries() {
        let query = q().filter("status", FilterOp::IsNull).unwrap();
        assert_eq!(count_query(Dialect::Sqlite, &query).sql, "SELECT count(*) FROM \"public\".\"orders\" WHERE \"status\" IS NULL");
        let d = orders();
        let cell = cell_query(Dialect::Postgres, &d, &RowKey(vec![Value::Int(42)]), d.column("note").unwrap()).unwrap();
        assert_eq!(cell.sql, "SELECT \"note\"::text FROM \"public\".\"orders\" WHERE \"id\" = $1::text::bigint");
    }

    #[test]
    fn match_any_ors_the_filters_and_still_ands_the_raw_where() {
        let query = q()
            .filter("status", FilterOp::Eq("paid".into())).unwrap()
            .filter("total", FilterOp::Gt("100".into())).unwrap()
            .match_any(true)
            .raw_where(Some("note IS NULL".into()));
        assert_eq!(
            count_query(Dialect::Sqlite, &query).sql,
            "SELECT count(*) FROM \"public\".\"orders\" WHERE (\"status\" = ?1 OR \"total\" > ?2) AND (note IS NULL)"
        );
        // A single filter needs no parentheses.
        let one = q().filter("status", FilterOp::IsNull).unwrap().match_any(true);
        assert!(count_query(Dialect::Sqlite, &one).sql.ends_with("WHERE \"status\" IS NULL"));
    }

    #[test]
    fn export_selects_full_values_of_chosen_columns_in_browse_order() {
        let d = Arc::new(orders());
        let cols = [d.column("note").unwrap(), d.column("id").unwrap()];
        let query = BrowseQuery::new(d).filter("status", FilterOp::IsNotNull).unwrap().sort("total", SortDir::Desc).unwrap();
        let (sql, meta) = export_query(Dialect::Postgres, &query, &cols);
        assert_eq!(
            sql.sql,
            "SELECT \"public\".\"orders\".\"note\"::text, \"public\".\"orders\".\"id\" FROM \"public\".\"orders\" \
             WHERE \"status\" IS NOT NULL ORDER BY \"public\".\"orders\".\"total\" DESC, \"public\".\"orders\".\"id\" ASC"
        );
        assert_eq!(meta.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["note", "id"]);
    }

    #[test]
    fn numbers_compared_with_numeric_columns_are_sent_as_numbers() {
        let query = q()
            .filter("total", FilterOp::Gt("100".into())).unwrap()
            .filter("id", FilterOp::In(vec!["1".into(), "x".into()])).unwrap()
            .filter("status", FilterOp::Eq("5".into())).unwrap();
        let params = count_query(Dialect::Sqlite, &query).params;
        assert_eq!(
            params,
            vec![Param::Number("100".into()), Param::Number("1".into()), Param::Text("x".into()), Param::Text("5".into())],
            "text columns keep text, and so does a non-number"
        );
    }

    #[test]
    fn a_view_without_a_key_pages_without_order_by() {
        let d = orders();
        let view = TableDetail::new(d.table.clone(), RelationKind::View, d.columns().to_vec(), &[], vec![], vec![], vec![]).unwrap();
        let plan = page_plan(Dialect::Sqlite, &BrowseQuery::new(Arc::new(view)), &PageStart::Offset(0), 10);
        assert!(plan.query.sql.ends_with("FROM \"public\".\"orders\" LIMIT 10"), "{}", plan.query.sql);
    }
}
