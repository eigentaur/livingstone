use std::sync::Arc;

/// One cell as the UI sees it. Owned, `Send`, no driver types.
///
/// * `Null` and `Text(String::new())` are distinct; nothing maps one to the other.
/// * Numeric, temporal, uuid, json, enum and array values arrive as `Text` in the
///   server's canonical rendering. [`ColumnMeta::class`] says how to align/format them.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// SQLite's REAL. Unlike Postgres it writes 2.0, never 2: that would be an integer.
    Real(f64),
    Text(String),
    Bytes(Bytes),
    /// A large value cut down for display. Fetch the whole value with `Session::cell`.
    /// Never produced for primary-key columns.
    Truncated(Truncated),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Truncated {
    pub preview: Preview,
    /// Full length in bytes.
    pub total_len: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    Text(String),
    Bytes(Bytes),
}

/// A binary value, and how its database writes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Bytes {
    /// Postgres: `\x01ff`.
    Bytea(Vec<u8>),
    /// SQLite: `X'01FF'`.
    Blob(Vec<u8>),
}

impl std::ops::Deref for Bytes {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        let (Bytes::Bytea(b) | Bytes::Blob(b)) = self;
        b
    }
}

impl std::fmt::Display for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Bytes::Bytea(b) => {
                f.write_str("\\x")?;
                b.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
            }
            Bytes::Blob(b) => {
                f.write_str("X'")?;
                b.iter().try_for_each(|byte| write!(f, "{byte:02X}"))?;
                f.write_str("'")
            }
        }
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Text rendering for display, export and round-tripping as a statement parameter.
    /// `None` for NULL.
    pub fn to_text(&self) -> Option<String> {
        Some(match self {
            Value::Null => return None,
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            // (Rust's own debug form: always a point or an exponent.)
            Value::Real(f) => format!("{f:?}"),
            Value::Text(s) => s.clone(),
            Value::Bytes(b) => b.to_string(),
            Value::Truncated(t) => match &t.preview {
                Preview::Text(s) => format!("{s}…"),
                Preview::Bytes(b) => format!("{b}…"),
            },
        })
    }

    /// Cut a text value to at most `limit` bytes (on a char boundary).
    pub fn truncate_text(s: String, limit: usize) -> Value {
        if s.len() <= limit {
            return Value::Text(s);
        }
        let total_len = s.len() as u64;
        let mut end = limit;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut s = s;
        s.truncate(end);
        Value::Truncated(Truncated { preview: Preview::Text(s), total_len })
    }

    pub fn truncate_bytes(mut b: Bytes, limit: usize) -> Value {
        if b.len() <= limit {
            return Value::Bytes(b);
        }
        let total_len = b.len() as u64;
        let (Bytes::Bytea(bytes) | Bytes::Blob(bytes)) = &mut b;
        bytes.truncate(limit);
        Value::Truncated(Truncated { preview: Preview::Bytes(b), total_len })
    }
}

/// How the UI should treat a column's values (alignment, formatting, editors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeClass {
    Bool,
    Integer,
    Float,
    Numeric,
    Text,
    Json,
    Bytes,
    Temporal,
    Uuid,
    Other,
}

impl TypeClass {
    /// Values of these classes can be large and are previewed in grids.
    pub fn is_large(self) -> bool {
        matches!(self, TypeClass::Text | TypeClass::Json | TypeClass::Bytes | TypeClass::Other)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMeta {
    pub name: String,
    /// Database type name as the server spells it (`int4`, `timestamptz`, `TEXT`).
    pub type_name: String,
    pub class: TypeClass,
}

/// A block of rows. Invariant: every row has `columns.len()` cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Rows {
    pub columns: Arc<[ColumnMeta]>,
    pub rows: Vec<Vec<Value>>,
}

impl Rows {
    pub fn empty(columns: Arc<[ColumnMeta]>) -> Self {
        Self { columns, rows: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_text_respects_char_boundaries() {
        let v = Value::truncate_text("héllo".into(), 2); // 'é' is 2 bytes at 1..3
        assert_eq!(v, Value::Truncated(Truncated { preview: Preview::Text("h".into()), total_len: 6 }));
        assert_eq!(Value::truncate_text("hi".into(), 2), Value::Text("hi".into()));
    }

    #[test]
    fn null_and_empty_are_distinct() {
        assert_eq!(Value::Null.to_text(), None);
        assert_eq!(Value::Text(String::new()).to_text(), Some(String::new()));
    }
}
