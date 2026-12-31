//! Copy-as for selections. Pure.

use crate::value::{ColumnMeta, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Tab-separated, header row, NULL as empty. Pastes cleanly into spreadsheets.
    Tsv,
    /// RFC 4180, header row, NULL as empty.
    Csv,
    /// Array of objects; NULL as `null`, numbers and booleans native.
    Json,
}

/// Render `rows` (each with `columns.len()` cells). Truncated cells render as their
/// preview followed by `…`; the app should fetch full values first if it needs them.
pub fn export(format: ExportFormat, columns: &[ColumnMeta], rows: &[Vec<Value>]) -> String {
    match format {
        ExportFormat::Tsv => delimited(columns, rows, '\t', tsv_field),
        ExportFormat::Csv => delimited(columns, rows, ',', csv_field),
        ExportFormat::Json => json(columns, rows),
    }
}

fn delimited(columns: &[ColumnMeta], rows: &[Vec<Value>], sep: char, field: fn(&str) -> String) -> String {
    let mut out = String::new();
    let header: Vec<String> = columns.iter().map(|c| field(&c.name)).collect();
    out.push_str(&header.join(&sep.to_string()));
    for row in rows {
        out.push('\n');
        let cells: Vec<String> = row.iter().map(|v| v.to_text().map(|t| field(&t)).unwrap_or_default()).collect();
        out.push_str(&cells.join(&sep.to_string()));
    }
    out
}

fn tsv_field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_owned() }
}

fn json(columns: &[ColumnMeta], rows: &[Vec<Value>]) -> String {
    let mut out = String::from("[");
    for (i, row) in rows.iter().enumerate() {
        out.push_str(if i == 0 { "\n  {" } else { ",\n  {" });
        for (j, (c, v)) in columns.iter().zip(row).enumerate() {
            if j > 0 {
                out.push_str(", ");
            }
            out.push_str(&json_string(&c.name));
            out.push_str(": ");
            out.push_str(&match v {
                Value::Null => "null".into(),
                Value::Bool(b) => b.to_string(),
                Value::Int(n) => n.to_string(),
                Value::Float(f) | Value::Real(f) if f.is_finite() => v.to_text().unwrap_or_default(),
                other => json_string(&other.to_text().unwrap_or_default()),
            });
        }
        out.push('}');
    }
    out.push_str(if rows.is_empty() { "]" } else { "\n]" });
    out
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::TypeClass;

    fn cols() -> Vec<ColumnMeta> {
        ["id", "name", "note"].iter().map(|n| ColumnMeta { name: (*n).into(), type_name: "t".into(), class: TypeClass::Text }).collect()
    }
    fn rows() -> Vec<Vec<Value>> {
        vec![vec![Value::Int(1), Value::Text("a,\"b\"".into()), Value::Null], vec![Value::Int(2), Value::Text(String::new()), Value::Bool(true)]]
    }

    #[test]
    fn csv_quotes_and_null_is_empty() {
        assert_eq!(export(ExportFormat::Csv, &cols(), &rows()), "id,name,note\n1,\"a,\"\"b\"\"\",\n2,,true");
    }

    #[test]
    fn tsv_flattens_tabs() {
        let r = vec![vec![Value::Int(1), Value::Text("a\tb".into()), Value::Null]];
        assert_eq!(export(ExportFormat::Tsv, &cols(), &r), "id\tname\tnote\n1\ta b\t");
    }

    #[test]
    fn json_keeps_types_and_null_vs_empty() {
        assert_eq!(
            export(ExportFormat::Json, &cols(), &rows()),
            "[\n  {\"id\": 1, \"name\": \"a,\\\"b\\\"\", \"note\": null},\n  {\"id\": 2, \"name\": \"\", \"note\": true}\n]"
        );
    }
}
