//! Export rows to a file: the Export button's menu, the save panel, and writing the
//! file off the UI thread. Formatting itself is core's [`db::export`].

use std::future::Future;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
use std::rc::Rc;

use db::{DbError, ExportFormat, Rows};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;

pub type PickFormat = Rc<dyn Fn(ExportFormat, &mut Window, &mut App)>;

/// The Export menu: CSV and JSON cover it (tab-separated is left to Copy).
const FORMATS: [(ExportFormat, &str); 2] = [(ExportFormat::Csv, "CSV…"), (ExportFormat::Json, "JSON…")];

fn extension(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Csv => "csv",
        ExportFormat::Tsv => "tsv",
        ExportFormat::Json => "json",
    }
}

/// An "Export" button whose menu offers the formats.
/// `scope`: what will be in the file, said above the formats.
/// `rows`: how many picked rows it exports ("Export 3 Rows"), 0 for all of them.
pub fn button(id: &'static str, tooltip: &'static str, rows: usize, disabled: bool, scope: Vec<String>, pick: PickFormat) -> impl IntoElement {
    let label = match rows {
        0 => "Export".to_string(),
        1 => "Export 1 Row".to_string(),
        n => format!("Export {n} Rows"),
    };
    let b = Button::new(id).ghost().label(label).tooltip(tooltip).disabled(disabled).small();
    // At the bottom right of the window: the menu opens upwards.
    b.dropdown_menu_with_anchor(gpui_kit::Anchor::BottomRight, move |menu, _, _| {
        let menu = scope.iter().fold(menu, |menu, line| menu.label(line.clone()));
        FORMATS.iter().fold(menu, |menu, &(format, label)| {
            let pick = pick.clone();
            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| pick(format, window, cx)))
        })
    })
}

/// Ask where to save `name.<ext>`, then fetch the rows and write them there. The rows
/// are only fetched once a file is chosen, so cancelling costs nothing.
pub fn save<F>(name: &str, format: ExportFormat, rows: impl FnOnce() -> F + 'static, note: Option<String>, window: &mut Window, cx: &mut App)
where
    F: Future<Output = db::Result<Rows>> + 'static,
{
    // A page can't ask where to save: the browser downloads the file instead.
    #[cfg(target_family = "wasm")]
    {
        let file_name = format!("{}.{}", safe_file_name(name), extension(format));
        window
            .spawn(cx, async move |cx| {
                let result = rows().await.map_err(|e: DbError| e.message).map(|rows| {
                    crate::web::download(&file_name, &db::export(format, &rows.columns, &rows.rows));
                    rows.rows.len()
                });
                let _ = cx.update(|window, cx| report(result, &file_name, note.as_deref(), window, cx));
            })
            .detach();
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let dir = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads")).filter(|d| d.is_dir()).unwrap_or_else(|| PathBuf::from("."));
        let file_name = format!("{}.{}", safe_file_name(name), extension(format));
        let chosen = cx.prompt_for_new_path(&dir, Some(&file_name));
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(path))) = chosen.await else { return };
                let result: Result<usize, String> = async {
                    let rows = rows().await.map_err(|e: DbError| e.message)?;
                    let count = rows.rows.len();
                    let text = db::export(format, &rows.columns, &rows.rows);
                    let target = path.clone();
                    cx.background_executor()
                        .spawn(async move { std::fs::write(&target, text) })
                        .await
                        .map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
                    Ok(count)
                }
                .await;
                let _ = cx.update(|window, cx| {
                    let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    report(result, &shown, note.as_deref(), window, cx);
                });
            })
            .detach();
    }
}

/// Say how the export went: rows written to `file`, or why not.
fn report(result: Result<usize, String>, file: &str, note: Option<&str>, window: &mut Window, cx: &mut App) {
    let n = match result {
        Ok(n) => n,
        Err(e) => return window.push_notification(Notification::error(e), cx),
    };
    let rows = if n == 1 { "1 row".to_string() } else { format!("{} rows", group_thousands(n)) };
    let msg = match note {
        Some(note) => format!("Exported {rows} to {file}. {note}"),
        None => format!("Exported {rows} to {file}"),
    };
    window.push_notification(Notification::success(msg), cx);
}

/// A table or tab name as a file name: path separators and the like become `_`.
fn safe_file_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' }).collect();
    let s = s.trim().trim_start_matches('.').to_string();
    if s.is_empty() { "export".into() } else { s }
}

/// "12,345" for 12345.
pub fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{group_thousands, safe_file_name};

    #[test]
    fn file_names_are_safe() {
        assert_eq!(safe_file_name("orders"), "orders");
        assert_eq!(safe_file_name("../etc/passwd"), "_etc_passwd");
        assert_eq!(safe_file_name("Query 1"), "Query 1");
        assert_eq!(safe_file_name("///"), "___");
        assert_eq!(safe_file_name(""), "export");
    }

    #[test]
    fn counts_read_easily() {
        assert_eq!(group_thousands(7), "7");
        assert_eq!(group_thousands(50000), "50,000");
        assert_eq!(group_thousands(1234567), "1,234,567");
    }
}
