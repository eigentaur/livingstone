//! Editing a row as JSON: what changed between the JSON the record view showed and
//! what the user typed, as cell edits. Pure.

use db::{CellInput, Dialect, TypeClass};
use serde_json::value::RawValue;

/// One column's change.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonEdit {
    /// Stage this value.
    Set(String, CellInput),
    /// Back to the fetched value: drop any staged edit.
    Revert(String),
}

/// One column as the record view knows it.
pub struct Shown<'a> {
    pub name: &'a str,
    /// The JSON shown for it (with any staged edit applied).
    pub shown: &'a str,
    /// The JSON of the fetched value.
    pub fetched: &'a str,
    /// Whether it can be edited here (not a cut-off or binary value).
    pub editable: bool,
}

/// The edits that turn `columns` into `edited`, a JSON object. Keys left out stay as
/// they are; a key that names no column, or a non-editable column changed, is an
/// error, so nothing is staged until the JSON says something that can be saved.
pub fn diff(dialect: Dialect, columns: &[Shown], edited: &str) -> Result<Vec<JsonEdit>, String> {
    let object: Vec<(String, &RawValue)> = parse_object(edited)?;
    let mut out = Vec::new();
    for (key, raw) in object {
        let Some(col) = columns.iter().find(|c| c.name == key) else {
            return Err(format!("There is no column \"{key}\""));
        };
        let value: serde_json::Value = serde_json::from_str(raw.get()).map_err(|e| e.to_string())?;
        if same(&value, col.shown) {
            continue;
        }
        if !col.editable {
            return Err(format!("\"{key}\" can't be edited here"));
        }
        if same(&value, col.fetched) {
            out.push(JsonEdit::Revert(key));
        } else {
            out.push(JsonEdit::Set(key, input(dialect, &value, raw)));
        }
    }
    Ok(out)
}

/// A staged edit as JSON, looking as it will once saved and fetched again: a number
/// in a number column (digits as typed), a boolean in a boolean one. Postgres
/// `numeric` stays a string, as `ui::json_value` shows it, and so does text that
/// isn't a number or boolean after all.
pub fn staged(dialect: Dialect, class: TypeClass, input: &CellInput) -> String {
    let text = match input {
        CellInput::Null => return "null".into(),
        CellInput::Default => return crate::ui::json_string("DEFAULT"),
        CellInput::Text(t) => t,
    };
    let bare = text.trim();
    let native = match (class, dialect) {
        (TypeClass::Integer | TypeClass::Float, _) | (TypeClass::Numeric | TypeClass::Bool, Dialect::Sqlite) => serde_json::from_str::<serde_json::Number>(bare).is_ok(),
        (TypeClass::Bool, Dialect::Postgres) => matches!(bare, "true" | "false"),
        _ => false,
    };
    if native { bare.into() } else { crate::ui::json_string(text) }
}

/// The top-level object's entries, in order. Duplicate keys are refused: which one
/// wins would be a guess.
fn parse_object(text: &str) -> Result<Vec<(String, &RawValue)>, String> {
    let raw: &RawValue = serde_json::from_str(text).map_err(describe)?;
    if !raw.get().trim_start().starts_with('{') {
        let what = match raw.get().trim_start().chars().next() {
            Some('[') => "a list",
            Some('"') => "a text",
            Some('t' | 'f') => "true or false",
            Some('n') => "null",
            _ => "a number",
        };
        return Err(format!("This is {what}, not a record: {{ \"column\": value, … }}"));
    }
    let Entries(entries) = serde_json::from_str(raw.get()).map_err(describe)?;
    let mut seen = std::collections::HashSet::new();
    if let Some((dup, _)) = entries.iter().find(|(k, _)| !seen.insert(k.as_str())) {
        return Err(format!("\"{dup}\" appears twice"));
    }
    Ok(entries)
}

/// A JSON object's entries in order, duplicates kept (a map would merge them).
struct Entries<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> serde::Deserialize<'de> for Entries<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for V<'a> {
            type Value = Entries<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Entries<'a>, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry::<String, &'de RawValue>()? {
                    out.push(entry);
                }
                Ok(Entries(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

fn describe(e: serde_json::Error) -> String {
    format!("Invalid JSON on line {}: {}", e.line(), strip_position(&e.to_string()))
}

/// serde's messages end in " at line L column C"; the line is said separately.
fn strip_position(msg: &str) -> &str {
    msg.split(" at line ").next().unwrap_or(msg)
}

fn same(value: &serde_json::Value, json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).is_ok_and(|v| v == *value)
}

/// What a JSON value stages: text as typed (numbers keep every digit), booleans the
/// way the database spells them, objects and arrays (json columns) as JSON text.
fn input(dialect: Dialect, value: &serde_json::Value, raw: &RawValue) -> CellInput {
    use serde_json::Value as J;
    match value {
        J::Null => CellInput::Null,
        J::String(s) => CellInput::Text(s.clone()),
        J::Bool(b) => CellInput::Text(
            match (dialect, b) {
                (Dialect::Postgres, true) => "true",
                (Dialect::Postgres, false) => "false",
                (Dialect::Sqlite, true) => "1",
                (Dialect::Sqlite, false) => "0",
            }
            .into(),
        ),
        J::Number(_) => CellInput::Text(raw.get().trim().to_string()),
        J::Array(_) | J::Object(_) => CellInput::Text(value.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{JsonEdit, Shown, diff, staged};
    use db::{CellInput, Dialect, TypeClass};

    #[test]
    fn staged_edits_look_as_they_will_once_saved() {
        use Dialect::{Postgres, Sqlite};
        let show = |d, class, t: &str| staged(d, class, &CellInput::Text(t.into()));
        for d in [Postgres, Sqlite] {
            assert_eq!(show(d, TypeClass::Integer, "3"), "3");
            assert_eq!(show(d, TypeClass::Integer, " -12 "), "-12");
            assert_eq!(show(d, TypeClass::Float, "4.50"), "4.50");
            assert_eq!(show(d, TypeClass::Integer, "abc"), "\"abc\"", "not a number: still valid JSON");
            assert_eq!(show(d, TypeClass::Integer, ""), "\"\"");
            assert_eq!(show(d, TypeClass::Float, "NaN"), "\"NaN\"");
            assert_eq!(show(d, TypeClass::Text, "3"), "\"3\"", "text stays text");
            assert_eq!(staged(d, TypeClass::Integer, &CellInput::Null), "null");
        }
        assert_eq!(show(Sqlite, TypeClass::Numeric, "13.9"), "13.9");
        assert_eq!(show(Postgres, TypeClass::Numeric, "13.90"), "\"13.90\"");
        assert_eq!(show(Sqlite, TypeClass::Bool, "0"), "0");
        assert_eq!(show(Postgres, TypeClass::Bool, "false"), "false");
    }

    fn cols() -> Vec<Shown<'static>> {
        vec![
            Shown { name: "id", shown: "7", fetched: "7", editable: true },
            Shown { name: "status", shown: "\"paid\"", fetched: "\"paid\"", editable: true },
            Shown { name: "total", shown: "\"12.50\"", fetched: "\"12.50\"", editable: true },
            Shown { name: "note", shown: "\"draft\"", fetched: "null", editable: true },
            Shown { name: "blob", shown: "\"\\\\x00ff…\"", fetched: "\"\\\\x00ff…\"", editable: false },
            Shown { name: "gift", shown: "false", fetched: "false", editable: true },
        ]
    }

    #[test]
    fn unchanged_json_stages_nothing() {
        let json = r#"{ "id": 7, "status": "paid", "total": "12.50", "note": "draft", "blob": "\\x00ff…", "gift": false }"#;
        assert_eq!(diff(Dialect::Postgres, &cols(), json), Ok(vec![]));
    }

    #[test]
    fn changes_become_cell_edits() {
        let json = r#"{ "status": "shipped", "total": 12.500000000000000001, "gift": true, "id": null }"#;
        assert_eq!(
            diff(Dialect::Postgres, &cols(), json),
            Ok(vec![
                JsonEdit::Set("status".into(), CellInput::Text("shipped".into())),
                JsonEdit::Set("total".into(), CellInput::Text("12.500000000000000001".into())),
                JsonEdit::Set("gift".into(), CellInput::Text("true".into())),
                JsonEdit::Set("id".into(), CellInput::Null),
            ])
        );
        assert_eq!(
            diff(Dialect::Sqlite, &cols(), r#"{ "gift": true }"#),
            Ok(vec![JsonEdit::Set("gift".into(), CellInput::Text("1".into()))])
        );
    }

    #[test]
    fn typing_the_fetched_value_back_reverts() {
        assert_eq!(diff(Dialect::Postgres, &cols(), r#"{ "note": null }"#), Ok(vec![JsonEdit::Revert("note".into())]));
    }

    #[test]
    fn json_values_are_stored_as_json_text() {
        assert_eq!(
            diff(Dialect::Postgres, &cols(), r#"{ "note": {"a": [1, 2]} }"#),
            Ok(vec![JsonEdit::Set("note".into(), CellInput::Text(r#"{"a":[1,2]}"#.into()))])
        );
    }

    #[test]
    fn mistakes_are_explained_and_stage_nothing() {
        assert_eq!(diff(Dialect::Postgres, &cols(), r#"{ "nope": 1 }"#), Err("There is no column \"nope\"".into()));
        assert_eq!(diff(Dialect::Postgres, &cols(), r#"{ "blob": "x" }"#), Err("\"blob\" can't be edited here".into()));
        assert_eq!(diff(Dialect::Postgres, &cols(), "[1]"), Err("This is a list, not a record: { \"column\": value, … }".into()));
        assert_eq!(diff(Dialect::Postgres, &cols(), "200"), Err("This is a number, not a record: { \"column\": value, … }".into()));
        assert_eq!(diff(Dialect::Postgres, &cols(), r#"{ "id": 1, "id": 2 }"#), Err("\"id\" appears twice".into()));
        let e = diff(Dialect::Postgres, &cols(), "{\n  \"id\": 7,\n}").unwrap_err();
        assert!(e.starts_with("Invalid JSON on line 3"), "{e}");
    }
}
