//! ⌘K command palette: one search box over tables, open tabs, saved connections and
//! commands. The palette only filters and reports a pick; the workspace that opened it
//! carries the pick out.

use db::{ConnectionId, TableRef};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

/// What choosing an entry does.
pub enum Pick {
    Table(TableRef),
    Tab(usize),
    Connect(ConnectionId),
    Saved(db::SavedQueryId),
    Action(Box<dyn Action>),
}

pub struct Entry {
    /// The heading it is listed under while nothing is typed. Entries of one section
    /// come together.
    pub section: &'static str,
    /// "Table", "View", "Tab", "Connection": shown on the right among search results.
    pub kind: &'static str,
    pub icon: &'static str,
    pub title: String,
    pub detail: String,
    pub pick: Pick,
}

pub enum PaletteEvent {
    Picked(Pick),
    Dismissed,
}

pub struct Palette {
    input: Entity<InputState>,
    entries: Vec<Entry>,
    /// Indices into `entries`, best match first.
    shown: Vec<usize>,
    selected: usize,
    /// Nothing is typed: everything is listed, under headings.
    browsing: bool,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(entries: Vec<Entry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search tables, queries, connections and commands…"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => this.refilter(cx),
            InputEvent::PressEnter { .. } => this.confirm(cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let mut this = Self { input, entries, shown: Vec::new(), selected: 0, browsing: true, scroll: ScrollHandle::new(), _subs: vec![sub] };
        this.refilter(cx);
        this
    }

    /// Development aid (LIVINGSTONE_PALETTE): prefill the search box.
    pub fn set_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.set_value(query, window, cx));
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        self.browsing = query.trim().is_empty();
        let mut scored: Vec<(i32, usize)> =
            self.entries.iter().enumerate().filter_map(|(i, e)| score(&query, &e.title).map(|s| (s, i))).collect();
        // Stable: equal scores keep the entry order (tabs, tables, queries, connections, commands).
        scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        self.shown = scored.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, self.shown.len() as isize - 1) as usize;
        // (The first row's heading comes into view with it.)
        let headings = if self.selected == 0 { 0 } else { (0..=self.selected).filter(|&row| self.heading(row).is_some()).count() };
        self.scroll.scroll_to_item(self.selected + headings);
        cx.notify();
    }

    /// The heading above this row, if a section starts there.
    fn heading(&self, row: usize) -> Option<&'static str> {
        let section = |row: usize| self.shown.get(row).map(|&ix| self.entries[ix].section);
        let own = section(row).filter(|_| self.browsing)?;
        (row == 0 || section(row - 1) != Some(own)).then_some(own)
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(&ix) = self.shown.get(self.selected) else { return };
        let entry = self.entries.swap_remove(ix);
        cx.emit(PaletteEvent::Picked(entry.pick));
    }
}

/// Fuzzy match: every query character in order, case-insensitive. Higher is better:
/// a prefix or a run of consecutive characters beats scattered ones, and a match at
/// the start of a word (after `_`, `.`, space, `-`) beats one mid-word. `None` when
/// the query is not a subsequence. An empty query matches everything equally.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut qi, mut total, mut prev): (usize, i32, Option<usize>) = (0, 0, None);
    for (ti, &c) in t.iter().enumerate() {
        if qi == q.len() {
            break;
        }
        if c != q[qi] {
            continue;
        }
        let word_start = ti == 0 || matches!(t[ti - 1], '_' | '.' | ' ' | '-' | '/');
        total += 1;
        if prev == Some(ti.wrapping_sub(1)) {
            total += 8;
        }
        if word_start {
            total += 6;
        }
        if ti == 0 {
            total += 10;
        }
        prev = Some(ti);
        qi += 1;
    }
    // Shorter texts win ties: "orders" before "big_orders_archive".
    (qi == q.len()).then(|| total * 4 - t.len() as i32 / 4)
}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        // The highlight is the sidebar's and the menus': solid blue, white text.
        let (muted, sel_bg, sel_fg, border, bg) = (theme.muted_foreground, theme.primary, theme.primary_foreground, theme.border, theme.background);
        let rows = self.shown.iter().enumerate().flat_map(|(row, &ix)| {
            let e = &self.entries[ix];
            let selected = row == self.selected;
            let shortcut = match &e.pick {
                Pick::Action(a) => Kbd::global_binding_for_action(a.as_ref(), window).map(|k| k.appearance(false)),
                _ => None,
            };
            let faint = if selected { sel_fg.opacity(0.8) } else { muted };
            let about = match (&e.pick, self.browsing) {
                (Pick::Action(_), _) => String::new(),
                (_, true) if e.kind.ends_with("iew") => [e.kind, &e.detail].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · "),
                (_, true) => e.detail.clone(),
                (_, false) if e.detail.is_empty() => e.kind.into(),
                (_, false) => format!("{} · {}", e.kind, e.detail),
            };
            let heading = self.heading(row).map(|name| {
                div().flex_none().px_3().pb_1().pt(px(if row == 0 { 6. } else { 14. })).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(name.to_uppercase()).into_any_element()
            });
            let line = h_flex()
                .id(("palette-row", row))
                .flex_none()
                .h(px(32.))
                .px_3()
                .gap_2p5()
                .rounded(crate::ui::RADIUS)
                .when(selected, |d| d.bg(sel_bg).text_color(sel_fg))
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.selected != row {
                        this.selected = row;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = row;
                    this.confirm(cx);
                }))
                .child(Icon::empty().path(e.icon).size_4().flex_none().text_color(faint))
                .child(div().flex_1().min_w_0().truncate().child(e.title.clone()))
                .child(div().flex_shrink_0().max_w(px(300.)).truncate().text_xs().text_color(faint).child(about))
                .children(shortcut.map(|k| div().flex_shrink_0().text_xs().text_color(faint).child(k.text_color(faint))));
            heading.into_iter().chain([line.into_any_element()])
        });
        // Full-window scrim; clicking it closes the palette.
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            // Top-aligned: the box is as tall as its results, not stretched.
            .items_start()
            .pt(px(90.))
            .bg(hsla(0., 0., 0., 0.12))
            .id("palette-scrim")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismissed)))
            .child(
                v_flex()
                    .id("palette")
                    .key_context("CommandPalette")
                    // The search box would use ↑/↓/Esc itself; take them first.
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        this.step(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        this.step(1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                        cx.emit(PaletteEvent::Dismissed);
                        cx.stop_propagation();
                    }))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .w(px(600.))
                    .h_auto()
                    .occlude()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .rounded(crate::ui::RADIUS_PANEL)
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(border)
                            .child(Icon::new(gpui_kit::assets::IconName::Search).size_4().flex_none().text_color(muted))
                            .child(Input::new(&self.input).large().appearance(false)),
                    )
                    .child(
                        v_flex()
                            .id("palette-rows")
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .max_h(px(452.))
                            .p_1p5()
                            .children(rows)
                            .when(self.shown.is_empty(), |d| d.child(div().p_3().text_color(muted).child("No matches"))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn subsequence_required() {
        assert!(score("ord", "orders").is_some());
        assert!(score("sro", "orders").is_none());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn prefix_and_word_starts_rank_higher() {
        let s = |q, t| score(q, t).unwrap();
        assert!(s("ord", "orders") > s("ord", "big_orders"));
        assert!(s("bo", "big_orders") > s("bo", "about"));
        assert!(s("cust", "customers") > s("cust", "c_u_s_t"));
        assert!(s("orders", "orders") > s("orders", "orders_archive"));
    }
}
