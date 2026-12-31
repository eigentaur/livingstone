//! The "Columns" popover: which columns a table's grid shows, and which are
//! pinned to its left edge.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;

/// Emitted whenever the choice changes: per table column, whether it's shown and
/// whether it's pinned (kept at the left while the grid scrolls sideways).
pub struct ColumnsChanged {
    pub visible: Vec<bool>,
    pub pinned: Vec<bool>,
}

pub struct ColumnPicker {
    /// (name, type) per table column, in table order.
    columns: Vec<(String, String)>,
    visible: Vec<bool>,
    pinned: Vec<bool>,
    /// List A–Z instead of in table order.
    alphabetical: bool,
    search: Entity<InputState>,
    _sub: Subscription,
}

impl EventEmitter<ColumnsChanged> for ColumnPicker {}

impl ColumnPicker {
    pub fn new(columns: Vec<(String, String)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search columns…"));
        let sub = cx.subscribe_in(&search, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        let visible = vec![true; columns.len()];
        let pinned = vec![false; columns.len()];
        Self { columns, visible, pinned, alphabetical: false, search, _sub: sub }
    }

    /// Hide columns by name (development aid: LIVINGSTONE_HIDE).
    pub fn hide(&mut self, names: &[&str], cx: &mut Context<Self>) {
        let idx: Vec<usize> = (0..self.columns.len()).filter(|&i| names.contains(&self.columns[i].0.as_str())).collect();
        self.set(&idx, false, cx);
    }

    /// The hidden columns' names, in table order.
    pub fn hidden_names(&self) -> Vec<String> {
        self.columns.iter().zip(&self.visible).filter(|(_, v)| !**v).map(|(c, _)| c.0.clone()).collect()
    }

    /// Hide one column (table position).
    pub fn hide_index(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.visible.get(i) == Some(&true) {
            self.set(&[i], false, cx);
        }
    }

    /// Pin or unpin a column (table position). A pinned column is shown.
    pub fn toggle_pin(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(on) = self.pinned.get(i).map(|p| !p) else { return };
        self.pinned[i] = on;
        if on {
            self.visible[i] = true;
        }
        self.changed(cx);
    }

    /// Pin these columns, by name (restoring a table's saved pins).
    pub fn set_pinned(&mut self, names: &[String], cx: &mut Context<Self>) {
        self.pinned = self.columns.iter().map(|c| names.contains(&c.0)).collect();
        self.changed(cx);
    }

    /// The pinned columns' names, in table order.
    pub fn pinned_names(&self) -> Vec<String> {
        self.columns.iter().zip(&self.pinned).filter(|(_, p)| **p).map(|(c, _)| c.0.clone()).collect()
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(ColumnsChanged { visible: self.visible.clone(), pinned: self.pinned.clone() });
        cx.notify();
    }

    pub fn show_all(&mut self, cx: &mut Context<Self>) {
        let all: Vec<usize> = (0..self.columns.len()).collect();
        self.set(&all, true, cx);
    }

    pub fn set_alphabetical(&mut self, on: bool, cx: &mut Context<Self>) {
        self.alphabetical = on;
        cx.notify();
    }

    pub fn shown_count(&self) -> usize {
        self.visible.iter().filter(|v| **v).count()
    }

    pub fn total(&self) -> usize {
        self.columns.len()
    }

    /// Indices of the columns matching the search (all when it's empty).
    fn matching(&self, cx: &App) -> Vec<usize> {
        let needle = self.search.read(cx).value().to_lowercase();
        let mut out: Vec<usize> = (0..self.columns.len())
            .filter(|&i| {
                needle.is_empty() || self.columns[i].0.to_lowercase().contains(&needle) || self.columns[i].1.to_lowercase().contains(&needle)
            })
            .collect();
        let names: Vec<&str> = self.columns.iter().map(|c| c.0.as_str()).collect();
        crate::ui::order_columns(&mut out, &names, self.alphabetical);
        out
    }

    fn set(&mut self, indices: &[usize], value: bool, cx: &mut Context<Self>) {
        for &i in indices {
            self.visible[i] = value;
            // Hiding a column unpins it.
            if !value {
                self.pinned[i] = false;
            }
        }
        self.changed(cx);
    }
}

impl Render for ColumnPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let matching = self.matching(cx);
        let searching = matching.len() != self.columns.len();
        let muted = cx.theme().muted_foreground;
        let (accent, faint, hover) = (crate::ui::accent(cx), muted.opacity(0.7), cx.theme().secondary_hover);
        let (all_label, none_label) = if searching { ("Show matching", "Hide matching") } else { ("All", "None") };
        let all = matching.clone();
        let none = matching.clone();
        v_flex()
            .w(px(300.))
            .child(crate::ui::panel_head(cx).child(div().flex_1().child(Input::new(&self.search).small().cleanable(true))))
            .child(
                v_flex()
                    .id("cols-list")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .children(matching.iter().map(|&i| {
                        let on = self.pinned[i];
                        h_flex()
                            .gap_2()
                            .child(
                                Checkbox::new(("col", i))
                                    .label(self.columns[i].0.clone())
                                    .checked(self.visible[i])
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| this.set(&[i], *checked, cx))),
                            )
                            .child(div().flex_1())
                            // Pin: keep it at the left while the grid scrolls sideways.
                            .child(
                                div()
                                    .id(("pin", i))
                                    .p_0p5()
                                    .rounded(crate::ui::RADIUS_SMALL)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(hover))
                                    .child(svg().path(if on { crate::assets::PIN_FILLED_ICON } else { crate::assets::PIN_ICON }).size(px(15.)).text_color(if on { accent } else { faint }))
                                    .tooltip(move |window, cx| Tooltip::new(if on { "Unpin" } else { "Pin to the left" }).build(window, cx))
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_pin(i, cx))),
                            )
                    }))
                    .when(matching.is_empty(), |v| v.child(div().text_xs().text_color(muted).child("No matching columns"))),
            )
            .child(
                crate::ui::panel_foot(cx)
                    .child(div().flex_1().pl_1().text_xs().text_color(muted).child(format!("{} of {} shown", self.shown_count(), self.total())))
                    .child(Button::new("cols-all").small().ghost().label(all_label).on_click(cx.listener(move |this, _, _, cx| this.set(&all, true, cx))))
                    .child(Button::new("cols-none").small().ghost().label(none_label).on_click(cx.listener(move |this, _, _, cx| this.set(&none, false, cx)))),
            )
    }
}
