//! Formatting SQL (the query editor formats on Run), with a check that the result
//! means the same as the original.
//!
//! The formatter (`sqlformat`) only re-spaces and capitalizes keywords, but it
//! doesn't know every dialect: it splits `E'\n'` into `E '\n'` and reformats the
//! inside of `$$ … $$` bodies. So its output is only taken when it differs from the
//! original in nothing but whitespace between tokens and the letter case of code.

/// How much the formatter breaks lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SqlLayout {
    /// Each clause on one line while it fits in 60 characters
    /// (`SELECT id, name` / `FROM t` / `WHERE a = 1 AND b = 2`).
    #[default]
    Compact,
    /// Every column and condition on a line of its own.
    Expanded,
}

/// `text` formatted, or `None` when formatting would change nothing or might
/// change what the SQL means. Pure.
pub fn format_sql(text: &str, layout: SqlLayout) -> Option<String> {
    // The formatter only re-spaces; keywords get capitals by the editor's own rules,
    // which know `status` or `name` are usually columns.
    let mut options = sqlformat::FormatOptions {
        uppercase: None,
        lines_between_queries: 2,
        dialect: sqlformat::Dialect::PostgreSql,
        ..Default::default()
    };
    if layout == SqlLayout::Compact {
        options.max_inline_top_level = Some(60);
        options.max_inline_arguments = Some(60);
        options.max_inline_block = 60;
        options.joins_as_top_level = true;
    }
    let formatted = crate::sql::capitalize_keywords(&sqlformat::format(text, &sqlformat::QueryParams::None, &options));
    (formatted != text && same_meaning(text, &formatted)).then_some(formatted)
}

/// Where the cursor at byte `cursor` of `before` lands in `after`, when the two differ
/// only in whitespace (and letter case): after as many non-whitespace characters,
/// and still right before the next one when it was right before it.
pub fn map_cursor(before: &str, cursor: usize, after: &str) -> usize {
    let cursor = cursor.min(before.len());
    let n = before[..cursor].chars().filter(|c| !c.is_whitespace()).count();
    let touching_next = before[cursor..].chars().next().is_some_and(|c| !c.is_whitespace());
    let mut seen = 0;
    for (i, c) in after.char_indices() {
        if seen == n && (!touching_next || !c.is_whitespace()) {
            return i;
        }
        if !c.is_whitespace() {
            seen += 1;
        }
    }
    after.len()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Gap {
    None,
    Space,
    Newline,
}

#[derive(PartialEq, Eq, Debug)]
enum Unit<'a> {
    /// One character of code, compared without letter case.
    Code(char),
    /// A string, quoted name or block comment: compared exactly.
    Literal(&'a str),
    /// A `--` comment (without its line break): compared exactly, and must
    /// still be followed by a line break.
    LineComment(&'a str),
}

/// The text as units, each with the whitespace before it.
fn units(text: &str) -> Vec<(Gap, Unit<'_>)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut gap = Gap::None;
    let mut i = 0;
    while i < b.len() {
        let c = text[i..].chars().next().unwrap_or(' ');
        if c.is_whitespace() {
            gap = if c == '\n' || gap == Gap::Newline { Gap::Newline } else { Gap::Space };
            i += c.len_utf8();
            continue;
        }
        let end = match c {
            '\'' | '"' | '`' => Some(quoted_end(b, i, c as u8)),
            '-' if b.get(i + 1) == Some(&b'-') => {
                let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                out.push((gap, Unit::LineComment(text[i..end].trim_end())));
                gap = Gap::None;
                i = end;
                continue;
            }
            '/' if b.get(i + 1) == Some(&b'*') => Some(text[i + 2..].find("*/").map_or(text.len(), |n| i + 2 + n + 2)),
            '$' => dollar_end(text, i),
            _ => None,
        };
        match end {
            Some(end) => {
                out.push((gap, Unit::Literal(&text[i..end])));
                i = end;
            }
            None => {
                out.push((gap, Unit::Code(c.to_ascii_lowercase())));
                i += c.len_utf8();
            }
        }
        gap = Gap::None;
    }
    out
}

/// The end of a quoted run starting at `start` (a doubled quote stays inside).
fn quoted_end(b: &[u8], start: usize, q: u8) -> usize {
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == q {
            if b.get(i + 1) == Some(&q) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

/// The end of a `$tag$ … $tag$` string starting at `start`, if one starts there
/// (`$1` doesn't).
fn dollar_end(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start + 1..];
    let tag_len = rest.find('$')?;
    let tag = &rest[..tag_len];
    if !tag.chars().all(|c| c.is_alphanumeric() || c == '_') || tag.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let open = &text[start..start + tag_len + 2];
    let body = start + open.len();
    Some(text[body..].find(open).map_or(text.len(), |n| body + n + open.len()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Quote,
    Op,
    /// Characters a space can't sit next to without risk: `.` `:` `$` `@` `#` `?`.
    Sticky,
    /// `(` `)` `,` `;` and block comments: spacing around them never matters.
    Free,
}

fn class(u: &Unit) -> Class {
    match u {
        Unit::Code(c) if c.is_alphanumeric() || *c == '_' => Class::Word,
        Unit::Code('.' | ':' | '$' | '@' | '#' | '?') => Class::Sticky,
        Unit::Code('(' | ')' | ',' | ';') => Class::Free,
        Unit::Code(_) => Class::Op,
        Unit::Literal(t) if t.starts_with("/*") => Class::Free,
        Unit::Literal(_) => Class::Quote,
        Unit::LineComment(_) => Class::Free,
    }
}

/// Could adding or removing whitespace between these two change the tokens?
fn spacing_matters(left: &Unit, right: &Unit) -> bool {
    use Class::*;
    matches!(
        (class(left), class(right)),
        (Sticky, _) | (_, Sticky) | (Word, Word) | (Op, Op) | (Word, Quote) | (Quote, Word) | (Quote, Quote)
    )
}

fn same_meaning(before: &str, after: &str) -> bool {
    let (a, b) = (units(before), units(after));
    if a.len() != b.len() {
        return false;
    }
    for i in 0..a.len() {
        let ((gap_a, unit_a), (gap_b, unit_b)) = (&a[i], &b[i]);
        if unit_a != unit_b {
            return false;
        }
        if i == 0 {
            continue;
        }
        let left = &a[i - 1].1;
        // A line comment ends at its line break: the next code must stay on a new line.
        if matches!(left, Unit::LineComment(_)) && *gap_b != Gap::Newline {
            return false;
        }
        if (*gap_a == Gap::None) != (*gap_b == Gap::None) && spacing_matters(left, unit_a) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_plain_sql_with_capital_keywords() {
        let out = format_sql("select id, name, status from customers where country = 'GB' order by id", SqlLayout::Expanded).unwrap();
        assert_eq!(out, "SELECT\n  id,\n  name,\n  status\nFROM\n  customers\nWHERE\n  country = 'GB'\nORDER BY\n  id");
    }

    #[test]
    fn compact_keeps_short_clauses_on_one_line() {
        let out = format_sql("select id, name, status from customers c join orders o on o.customer_id = c.id where country = 'GB' and total > 5 order by id limit 5", SqlLayout::Compact).unwrap();
        assert_eq!(
            out,
            "SELECT id, name, status\nFROM customers c\nJOIN orders o ON o.customer_id = c.id\nWHERE country = 'GB' AND total > 5\nORDER BY id\nLIMIT 5"
        );
        // Postgres placeholders don't stop the formatting.
        assert_eq!(format_sql("select * from t where a = $1 and b = 2", SqlLayout::Compact).unwrap(), "SELECT *\nFROM t\nWHERE a = $1 AND b = 2");
    }

    #[test]
    fn keeps_strings_comments_and_postgres_operators() {
        let out = format_sql("select a::int, b->>'x' from t -- note\nwhere c @> '{}'", SqlLayout::Compact).unwrap();
        assert!(out.contains("a::int"));
        assert!(out.contains("-- note\n"));
        assert!(out.contains("'{}'"));
    }

    #[test]
    fn refuses_when_the_meaning_could_change() {
        // The formatter splits the escape-string prefix off its string.
        assert_eq!(format_sql("select e'\\n' from t", SqlLayout::Compact), None);
        // It would reformat the function body inside the $$ string.
        assert_eq!(format_sql("create function f() returns int as $$ select  1 $$ language sql", SqlLayout::Compact), None);
    }

    #[test]
    fn already_formatted_is_left_alone() {
        for layout in [SqlLayout::Compact, SqlLayout::Expanded] {
            let once = format_sql("select id, name from t where a = 1 order by id", layout).unwrap();
            assert_eq!(format_sql(&once, layout), None);
        }
    }

    #[test]
    fn the_check_catches_merged_and_split_tokens() {
        assert!(same_meaning("select a  from t", "SELECT\n  a\nFROM t"));
        assert!(!same_meaning("select a from t", "select afrom t"));
        assert!(!same_meaning("select a::int", "select a: :int"));
        assert!(!same_meaning("select 1 -- x\n+ 2", "select 1 -- x + 2"));
        assert!(!same_meaning("select 'a  b'", "select 'a b'"));
    }

    #[test]
    fn the_cursor_stays_on_the_same_character() {
        let before = "select id from t";
        let after = "SELECT\n  id\nFROM\n  t";
        let at = before.find("from").unwrap();
        assert_eq!(&after[map_cursor(before, at, after)..], "FROM\n  t");
    }
}
