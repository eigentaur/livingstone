//! One column over several selected rows, for the record: the value they share, or how
//! many different ones there are.

use std::collections::HashSet;

use db::{CellInput, Value};

/// Different values are counted up to here, then it's "100+ values".
const COUNT_MAX: usize = 100;

/// What a cell holds, as far as the record can compare it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cell {
    Text(String),
    Null,
    /// A new row's untouched cell, which takes the column's default.
    Default,
    /// Longer than what was fetched, or binary: not compared.
    Long,
}

impl Cell {
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Null => Cell::Null,
            Value::Truncated(_) | Value::Bytes(_) => Cell::Long,
            v => v.to_text().map_or(Cell::Null, Cell::Text),
        }
    }

    pub fn staged(input: &CellInput) -> Self {
        match input {
            CellInput::Text(t) => Cell::Text(t.clone()),
            CellInput::Null => Cell::Null,
            CellInput::Default => Cell::Default,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shared {
    Same(Cell),
    /// How many different values, at most [`COUNT_MAX`].
    Mixed(usize),
    /// Some are too long to compare.
    Long,
}

/// Stops as soon as it knows, so a column that is different in every row is cheap.
pub fn shared(mut cells: impl Iterator<Item = Cell>) -> Shared {
    let Some(first) = cells.next() else { return Shared::Same(Cell::Null) };
    if first == Cell::Long {
        return Shared::Long;
    }
    let mut others = HashSet::new();
    for cell in cells {
        if cell == Cell::Long {
            return Shared::Long;
        }
        if cell != first {
            others.insert(cell);
            if others.len() + 1 >= COUNT_MAX {
                break;
            }
        }
    }
    if others.is_empty() { Shared::Same(first) } else { Shared::Mixed(others.len() + 1) }
}

impl Shared {
    /// The text to show, and what stands in its place when there is none.
    pub fn show(&self) -> (String, String) {
        match self {
            Shared::Same(Cell::Text(t)) => (t.clone(), String::new()),
            Shared::Same(Cell::Default) => (String::new(), "DEFAULT".into()),
            Shared::Same(_) => (String::new(), "NULL".into()),
            Shared::Mixed(n) if *n >= COUNT_MAX => (String::new(), format!("{COUNT_MAX}+ different values")),
            Shared::Mixed(n) => (String::new(), format!("{n} different values")),
            Shared::Long => (String::new(), "long values".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(values: &[Value]) -> Shared {
        shared(values.iter().map(Cell::of))
    }

    #[test]
    fn a_value_is_shared_or_counted() {
        let text = |t: &str| Value::Text(t.into());
        assert_eq!(of(&[Value::Int(5), Value::Int(5)]), Shared::Same(Cell::Text("5".into())));
        assert_eq!(of(&[Value::Null, Value::Null]).show(), (String::new(), "NULL".into()));
        // NULL and an empty text are two values.
        assert_eq!(of(&[Value::Null, text(""), text("a"), text("a")]), Shared::Mixed(3));
        assert_eq!(of(&[text("a"), Value::Bytes(db::Bytes::Bytea(vec![1]))]), Shared::Long);
        let many: Vec<Value> = (0..500).map(Value::Int).collect();
        assert_eq!(of(&many).show().1, "100+ different values");
    }
}
