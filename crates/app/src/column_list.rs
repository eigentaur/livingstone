//! A searchable list of a table's columns, for picking one (the filter's column
//! menu). Typing narrows it, ↑/↓ move, Enter or a click picks.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The column at this index (into the table's columns) was picked.
pub struct Picked(pub usize);

pub struct ColumnList {
    /// (name, type) per table column, in table order.
    columns: Vec<(String, String)>,
    /// List A–Z instead of in table order (searches still rank name matches first).
    alphabetical: bool,
    /// The column currently chosen (marked with a check).
    current: Option<usize>,
    search: Entity<InputState>,
    /// Position in the matching list of the highlighted entry.
    highlight: usize,
    scroll: ScrollHandle,
    _sub: Subscription,
}

impl EventEmitter<Picked> for ColumnList {}

/// Indices of the columns whose name (or type) contains `needle`, name matches
/// first: case-insensitive, in table order within each group.
pub fn matching(columns: &[(String, String)], needle: &str) -> Vec<usize> {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return (0..columns.len()).collect();
    }
    let by_name = (0..columns.len()).filter(|&i| columns[i].0.to_lowercase().contains(&needle));
    let by_type = (0..columns.len()).filter(|&i| !columns[i].0.to_lowercase().contains(&needle) && columns[i].1.to_lowercase().contains(&needle));
    by_name.chain(by_type).collect()
}

impl ColumnList {
    pub fn new(columns: Vec<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search columns…"));
        let sub = cx.subscribe_in(&search, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => {
                this.reset_highlight(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick_highlighted(cx),
            _ => {}
        });
        Self { columns, alphabetical: false, current: None, search, highlight: 0, scroll: ScrollHandle::new(), _sub: sub }
    }

    /// Get ready to be shown for a row whose column is `current`: empty search,
    /// that column highlighted, keyboard in the search field.
    pub fn open(&mut self, current: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.current = Some(current);
        self.search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.reset_highlight(cx);
        cx.notify();
    }

    /// The best match while searching; the current column when not.
    fn reset_highlight(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        let current = self.current.and_then(|c| self.matches(cx).iter().position(|&i| i == c));
        self.highlight = if searching { 0 } else { current.unwrap_or(0) };
        self.scroll.scroll_to_item(self.highlight);
    }

    /// Development aid: type a search.
    pub fn set_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.reset_highlight(cx);
        cx.notify();
    }

    pub fn search_focus(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }

    fn matches(&self, cx: &App) -> Vec<usize> {
        let needle = self.search.read(cx).value();
        let mut out = matching(&self.columns, &needle);
        if needle.trim().is_empty() {
            let names: Vec<&str> = self.columns.iter().map(|c| c.0.as_str()).collect();
            crate::ui::order_columns(&mut out, &names, self.alphabetical);
        }
        out
    }

    pub fn set_alphabetical(&mut self, on: bool, cx: &mut Context<Self>) {
        self.alphabetical = on;
        cx.notify();
    }

    fn move_highlight(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.matches(cx).len();
        if n == 0 {
            return;
        }
        self.highlight = (self.highlight as isize + by).clamp(0, n as isize - 1) as usize;
        self.scroll.scroll_to_item(self.highlight);
        cx.notify();
    }

    fn pick_highlighted(&mut self, cx: &mut Context<Self>) {
        if let Some(&i) = self.matches(cx).get(self.highlight) {
            cx.emit(Picked(i));
        }
    }
}

impl Render for ColumnList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let matches = self.matches(cx);
        let theme = cx.theme();
        let (muted, hover, active) = (theme.muted_foreground, theme.list_hover, theme.list_active);
        let highlight = self.highlight.min(matches.len().saturating_sub(1));
        v_flex()
            .w(px(280.))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.move_highlight(-1, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.move_highlight(1, cx);
            }))
            .child(crate::ui::panel_head(cx).child(div().flex_1().child(Input::new(&self.search).small().cleanable(true))))
            .child(
                v_flex()
                    .id("column-list")
                    .track_scroll(&self.scroll)
                    .max_h(px(320.))
                    .p_1p5()
                    .overflow_y_scroll()
                    .children(matches.iter().enumerate().map(|(pos, &i)| {
                        let (name, type_name) = &self.columns[i];
                        h_flex()
                            .id(("column-item", i))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded(crate::ui::RADIUS)
                            .cursor_pointer()
                            .when(pos == highlight, |d| d.bg(active))
                            .when(pos != highlight, |d| d.hover(|s| s.bg(hover)))
                            .child(div().w(px(12.)).text_xs().child(if self.current == Some(i) { "✓" } else { "" }))
                            .child(div().flex_1().truncate().child(name.clone()))
                            .child(div().text_xs().text_color(muted).child(type_name.to_lowercase()))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Picked(i))))
                    }))
                    .when(matches.is_empty(), |v| v.child(div().px_2().py_1().text_xs().text_color(muted).child("No matching columns"))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::matching;

    fn cols() -> Vec<(String, String)> {
        [("id", "INTEGER"), ("customer_id", "INTEGER"), ("created_at", "TIMESTAMP"), ("notes", "TEXT"), ("Status", "TEXT")]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn empty_search_lists_all_in_table_order() {
        assert_eq!(matching(&cols(), " "), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn names_match_case_insensitively_then_types() {
        assert_eq!(matching(&cols(), "cre"), [2]);
        assert_eq!(matching(&cols(), "STAT"), [4]);
        assert_eq!(matching(&cols(), "id"), [0, 1]);
        // "text" is no column's name, so text-typed columns are listed.
        assert_eq!(matching(&cols(), "text"), [3, 4]);
        assert!(matching(&cols(), "zzz").is_empty());
    }
}
