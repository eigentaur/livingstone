//! Help › Keyboard Shortcuts (⌘/, or ? outside a text field): the app's keys in a
//! dialog over the window: one list under headings, and a search field over it. The keys
//! come from the keymap, so the sheet can't drift from what the keys really do. Esc
//! closes it.

use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui;

/// What a line of the sheet shows for its keys.
enum Key {
    /// The first key bound to this action.
    Bound(Box<dyn Action>),
    /// Keys the app reads itself, not through the keymap.
    Fixed(&'static str),
}

fn bound(action: impl Action) -> Key {
    Key::Bound(Box::new(action))
}

type Line = (&'static str, Vec<Key>);

fn sections() -> Vec<(&'static str, Vec<Line>)> {
    use crate::*;
    use gpui_kit::component::input;
    vec![
        (
            "Go to",
            vec![
                ("Anything, by name", vec![bound(OpenPalette)]),
                ("Connections", vec![bound(ShowConnections)]),
                ("Tables", vec![bound(FocusTables)]),
                ("Queries", vec![bound(FocusQueries)]),
                ("Open tab", vec![bound(FocusTab)]),
                ("Record", vec![bound(FocusRecord)]),
                ("Pane above, below, left, right", vec![Key::Fixed("⌥⌘↑ ⌥⌘↓ ⌥⌘← ⌥⌘→")]),
                ("Back, forward", vec![bound(GoBack), bound(GoForward)]),
                ("Next, previous tab", vec![bound(NextTab), bound(PrevTab)]),
            ],
        ),
        (
            "Rows",
            vec![
                ("Move", vec![Key::Fixed("↑ ↓ ← →")]),
                ("First, last row", vec![bound(FirstRow), bound(LastRow)]),
                ("First, last column", vec![bound(FirstColumn), bound(LastColumn)]),
                ("Next, previous page", vec![bound(NextPage), bound(PrevPage)]),
                ("Select more rows", vec![bound(ExtendUp), bound(ExtendDown)]),
                ("Filter", vec![bound(FocusFilter)]),
                ("Follow a link", vec![bound(OpenLink)]),
                ("Show the whole value", vec![Key::Fixed("Space")]),
                ("Hide the column", vec![bound(HideCurrentColumn)]),
                ("Reload", vec![bound(Reload)]),
            ],
        ),
        (
            "Editing",
            vec![
                ("Edit the cell", vec![bound(EditCell)]),
                ("Next, previous field of the record", vec![bound(NextField), bound(PrevField)]),
                ("Clear the cell", vec![bound(ClearCells)]),
                ("Copy, paste", vec![bound(input::Copy), bound(input::Paste)]),
                ("Duplicate rows", vec![bound(DuplicateSelectedRows)]),
                ("Delete rows", vec![bound(DeleteSelectedRows)]),
                ("Undo, redo", vec![bound(input::Undo), bound(input::Redo)]),
                ("Save changes", vec![bound(Commit)]),
            ],
        ),
        (
            "Query",
            vec![
                ("New query", vec![bound(NewQuery)]),
                ("Run", vec![bound(Run)]),
                ("Cancel", vec![bound(CancelQuery)]),
                ("Suggest names and keywords", vec![bound(input::ShowCompletions)]),
                ("Find in the results", vec![bound(Find)]),
                ("Save to Queries", vec![bound(SaveQuery)]),
                ("Switch between SQL and results", vec![Key::Fixed("Esc")]),
            ],
        ),
        (
            "View",
            vec![
                ("Rows, schema, definition", vec![bound(ShowContent), bound(ShowStructure), bound(ShowDdl)]),
                ("Show or hide the record", vec![bound(ToggleRecord)]),
                ("Show the record as JSON", vec![bound(ToggleRecordJson)]),
                ("Show or hide the sidebar", vec![bound(ToggleSidebar)]),
                ("Close, reopen a tab", vec![bound(CloseTab), bound(ReopenTab)]),
                ("Bigger, smaller text", vec![bound(TextBigger), bound(TextSmaller)]),
                ("Full screen", vec![bound(ToggleFullScreen)]),
            ],
        ),
    ]
}

/// Whether every word typed begins a word of the line: of what it does, its section, or
/// its keys, as signs (⌘S) or by name (cmd s).
fn found(query: &str, section: &str, what: &str, keys: &str) -> bool {
    const NAMES: [(char, &str); 13] = [
        ('⌘', " cmd command "),
        ('⌥', " option alt "),
        ('⇧', " shift "),
        ('⌃', " ctrl control "),
        ('↩', " return enter "),
        ('⇥', " tab "),
        ('⌫', " backspace delete "),
        ('⌦', " delete "),
        ('↑', " up arrow "),
        ('↓', " down arrow "),
        ('←', " left arrow "),
        ('→', " right arrow "),
        ('−', " minus "),
    ];
    let named: String = keys.chars().map(|c| NAMES.iter().find(|(sign, _)| *sign == c).map_or_else(|| c.to_string(), |(_, name)| name.to_string())).collect();
    let text = format!("{section} {what} {keys} {named}").to_lowercase();
    query.to_lowercase().split_whitespace().all(|q| text.split(|c: char| c.is_whitespace() || c == ',').any(|word| word.starts_with(q)))
}

/// `action`'s first key, as on a Mac menu: ⌥⌘→.
fn key_text(action: &dyn Action, cx: &App) -> Option<String> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let binding = keymap.bindings_for_action(action).next()?;
    Some(binding.keystrokes().iter().map(|k| mac_key(k.modifiers(), k.key())).collect::<Vec<_>>().join(" "))
}

/// Mac symbols whatever the platform, so the browser demo reads the same.
pub(crate) fn mac_key(m: &Modifiers, key: &str) -> String {
    let mut s = String::new();
    for (on, sym) in [(m.control, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.platform, "⌘")] {
        if on {
            s.push_str(sym);
        }
    }
    s.push_str(match key {
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        "enter" => "↩",
        "tab" => "⇥",
        "escape" => "Esc",
        "backspace" => "⌫",
        "delete" => "⌦",
        "space" => "Space",
        k if k.chars().count() == 1 => return s + &k.to_uppercase(),
        k => k,
    });
    s
}

pub fn open(window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    let sheet = cx.new(|cx| Sheet::new(window, cx));
    let input = sheet.read(cx).input.clone();
    window.open_dialog(cx, move |dialog, _, cx| dialog.p_0().bg(cx.theme().popover).width(px(520.)).centered().close_button(false).overlay_closable(true).child(sheet.clone()));
    // After the dialog, which takes the keyboard as it opens.
    window.defer(cx, move |window, cx| input.update(cx, |s, cx| s.focus(window, cx)));
}

struct Sheet {
    input: Entity<InputState>,
    scroll: ScrollHandle,
    _sub: Subscription,
}

impl Sheet {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search shortcuts…"));
        let sub = cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        });
        Self { input, scroll: ScrollHandle::new(), _sub: sub }
    }

    /// ↑/↓ in the search field scroll the list.
    fn scroll_by(&self, by: Pixels, cx: &mut Context<Self>) {
        let y = (self.scroll.offset().y - by).clamp(-self.scroll.max_offset().y, px(0.));
        self.scroll.set_offset(point(px(0.), y));
        cx.notify();
    }
}

impl Render for Sheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One height, so the dialog stays put while a search shortens the list.
        let height = (window.viewport_size().height - window.rem_size() * 6. - px(80.)).clamp(px(120.), px(480.));
        let query = self.input.read(cx).value().to_string();
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let mut groups = Vec::new();
        for (name, lines) in sections() {
            let lines: Vec<_> = lines
                .into_iter()
                .filter_map(|(what, keys)| {
                    let keys: Vec<String> = keys
                        .iter()
                        .filter_map(|k| match k {
                            Key::Bound(a) => key_text(a.as_ref(), cx),
                            Key::Fixed(t) => Some(t.to_string()),
                        })
                        .collect();
                    let keys = keys.join(" ");
                    found(&query, name, what, &keys).then_some((what, keys))
                })
                .collect();
            if lines.is_empty() {
                continue;
            }
            groups.push(
                v_flex()
                    .flex_none()
                    .child(div().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(name.to_uppercase()))
                    .children(lines.into_iter().enumerate().map(|(ix, (what, keys))| {
                        h_flex()
                            .gap_4()
                            .py(px(5.))
                            .when(ix > 0, |d| d.border_t_1().border_color(border.opacity(0.6)))
                            .child(div().flex_1().min_w_0().child(what))
                            .child(h_flex().gap_1().flex_none().children(keys.split(' ').map(|k| ui::keycap(k, cx))))
                    })),
            );
        }
        let none = groups.is_empty();
        v_flex()
            .text_sm()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.scroll_by(px(-60.), cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.scroll_by(px(60.), cx);
                cx.stop_propagation();
            }))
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
                    .id("shortcut-keys")
                    .track_scroll(&self.scroll)
                    .h(height)
                    .overflow_y_scroll()
                    .px_5()
                    .py_4()
                    .gap_5()
                    .children(groups)
                    .when(none, |d| d.child(div().text_color(muted).child("No matches"))),
            )
            .child(ui::panel_foot(cx).px_5().py_2().text_xs().text_color(muted).child("Hold ⌘ to see the keys on the buttons"))
    }
}

#[cfg(test)]
mod tests {
    use super::found;

    #[test]
    fn finds_by_what_it_does_its_section_or_its_keys() {
        let save = |q| found(q, "Editing", "Save changes", "⌘S");
        assert!(["", "sav", "changes save", "edit", "⌘s", "cmd s", "command"].into_iter().all(save));
        assert!(!["ave", "shift", "save rows"].into_iter().any(save));
        assert!(found("shift tab", "Go to", "Next, previous tab", "⌃⇥ ⌃⇧⇥"));
    }
}
