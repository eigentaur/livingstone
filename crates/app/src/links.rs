//! Foreign-key navigation: turning a row's key values into "open that table, filtered
//! to the matching rows".

use db::{Dialect, ForeignKey, TableDetail, TableRef, Value};

/// Where a foreign-key link leads: a table and a visible, editable WHERE clause.
#[derive(Clone, Debug, PartialEq)]
pub struct FkLink {
    pub table: TableRef,
    pub where_sql: String,
}

/// Emitted by a table tab when the user follows a link.
pub struct FollowLink(pub FkLink);

/// A value as a SQL literal, or `None` when it can't be matched exactly (NULL, bytes,
/// truncated previews). Strings are quoted; the database coerces them to the column type.
fn literal(dialect: Dialect, v: &Value) -> Option<String> {
    match v {
        Value::Null | Value::Bytes(_) | Value::Truncated(_) => None,
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) | Value::Real(f) if f.is_finite() => v.to_text(),
        Value::Float(_) | Value::Real(_) => None,
        Value::Bool(b) => Some(match dialect {
            Dialect::Postgres => b.to_string(),
            Dialect::Sqlite => (*b as u8).to_string(),
        }),
        Value::Text(s) => Some(format!("'{}'", s.replace('\'', "''"))),
    }
}

/// `"a" = 1 AND "b" = 'x'` for the given target columns and values.
fn where_eq(dialect: Dialect, columns: &[String], values: &[&Value]) -> Option<String> {
    if columns.is_empty() || columns.len() != values.len() {
        return None;
    }
    let parts = columns
        .iter()
        .zip(values)
        .map(|(c, v)| literal(dialect, v).map(|l| format!("{} = {l}", dialect.ident(c))))
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join(" AND "))
}

fn values_of<'a>(detail: &TableDetail, row: &'a [Value], names: &[String]) -> Option<Vec<&'a Value>> {
    names.iter().map(|n| detail.column(n).and_then(|c| row.get(c.get()))).collect()
}

/// Follow `fk` (declared on this table) from `row` to the referenced row.
pub fn outgoing(dialect: Dialect, detail: &TableDetail, fk: &ForeignKey, row: &[Value]) -> Option<FkLink> {
    let values = values_of(detail, row, &fk.from_columns)?;
    Some(FkLink { table: fk.to.clone(), where_sql: where_eq(dialect, &fk.to_columns, &values)? })
}

/// Follow `fk` (declared on another table, pointing here) backwards: the rows that
/// reference `row`.
pub fn incoming(dialect: Dialect, detail: &TableDetail, fk: &ForeignKey, row: &[Value]) -> Option<FkLink> {
    let values = values_of(detail, row, &fk.to_columns)?;
    Some(FkLink { table: fk.from.clone(), where_sql: where_eq(dialect, &fk.from_columns, &values)? })
}

/// For each column of `detail`, the index of an outgoing foreign key it belongs to.
pub fn fk_by_column(detail: &TableDetail) -> Vec<Option<usize>> {
    detail
        .columns()
        .iter()
        .map(|c| detail.references.iter().position(|fk| fk.from_columns.contains(&c.name)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_quote_and_escape() {
        assert_eq!(literal(Dialect::Postgres, &Value::Text("O'Brien".into())).as_deref(), Some("'O''Brien'"));
        assert_eq!(literal(Dialect::Sqlite, &Value::Int(7)).as_deref(), Some("7"));
        assert_eq!(literal(Dialect::Sqlite, &Value::Bool(true)).as_deref(), Some("1"));
        assert_eq!(literal(Dialect::Postgres, &Value::Null), None);
    }

    #[test]
    fn composite_keys_and_unmatchable_values() {
        let cols = vec!["a".to_string(), "b".to_string()];
        let (one, x, null) = (Value::Int(1), Value::Text("x".into()), Value::Null);
        assert_eq!(where_eq(Dialect::Postgres, &cols, &[&one, &x]).as_deref(), Some("\"a\" = 1 AND \"b\" = 'x'"));
        assert_eq!(where_eq(Dialect::Postgres, &cols, &[&one, &null]), None);
    }
}
