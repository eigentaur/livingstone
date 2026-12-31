//! Right-click menus drawn to look like macOS's own: system-sized rows, a
//! full-width blue highlight, ⌘-style shortcuts on the right, Esc/arrows/Enter.
//!
//! A menu is plain data ([`Menu`]), built when the click happens. That keeps
//! the drawing in this one file, so it could later hand the same data to a
//! real `NSMenu` instead.
//!
//! One menu is open at a time, app-wide. Each window's root view draws it with
//! [`overlay`]; only the window it was opened in shows it.

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

actions!(mac_menu, [MenuUp, MenuDown, MenuConfirm, MenuCancel]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", MenuUp, Some(CONTEXT)),
        KeyBinding::new("down", MenuDown, Some(CONTEXT)),
        KeyBinding::new("enter", MenuConfirm, Some(CONTEXT)),
        KeyBinding::new("space", MenuConfirm, Some(CONTEXT)),
        KeyBinding::new("escape", MenuCancel, Some(CONTEXT)),
    ]);
}

const CONTEXT: &str = "MacMenu";

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

enum Entry {
    /// `checked`: Some for an on/off item (a ✓ when on).
    Item { label: SharedString, enabled: bool, run: Run, key: Option<Box<dyn Action>>, checked: Option<bool> },
    Separator,
    /// A section heading, like "Move to" above a list of places.
    Label(SharedString),
    /// A line explaining the item above it, lined up with that item's text.
    Note(SharedString),
}

enum Run {
    Action(Box<dyn Action>),
    Handler(Handler),
}

/// What a right-click shows. Items either dispatch an action (on the menu's
/// target, see [`Menu::target`]) or run a closure.
#[derive(Default)]
pub struct Menu {
    entries: Vec<Entry>,
    target: Option<FocusHandle>,
    /// A pop-up of values: opens with the checked one highlighted.
    popup: bool,
}

impl Menu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn action(self, label: impl Into<SharedString>, action: impl Action) -> Self {
        self.action_if(label, action, true)
    }

    pub fn action_if(mut self, label: impl Into<SharedString>, action: impl Action, enabled: bool) -> Self {
        self.entries.push(Entry::Item { label: label.into(), enabled, run: Run::Action(Box::new(action)), key: None, checked: None });
        self
    }

    pub fn item(mut self, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.entries.push(Entry::Item { label: label.into(), enabled: true, run: Run::Handler(Rc::new(run)), key: None, checked: None });
        self
    }

    /// Show `action`'s shortcut on the last item: the key that does the same
    /// thing from the keyboard, when that's a sibling action.
    pub fn shortcut_of(mut self, action: impl Action) -> Self {
        if let Some(Entry::Item { key, .. }) = self.entries.last_mut() {
            *key = Some(Box::new(action));
        }
        self
    }

    /// A pop-up of values (a boolean's or enum's), not a menu of commands: it opens
    /// with the checked value highlighted, so ↑/↓ start from it, as on macOS.
    pub fn popup(mut self) -> Self {
        self.popup = true;
        self
    }

    /// `f(self)` when `on`, else self unchanged: a step in the chain only some menus take.
    pub fn map_if(self, on: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if on { f(self) } else { self }
    }

    /// Make the last item an on/off one, with a ✓ when on (as in a View menu).
    pub fn checked(mut self, on: bool) -> Self {
        if let Some(Entry::Item { checked, .. }) = self.entries.last_mut() {
            *checked = Some(on);
        }
        self
    }

    pub fn label(mut self, text: impl Into<SharedString>) -> Self {
        self.entries.push(Entry::Label(text.into()));
        self
    }

    /// A line under the last item that says what it does.
    pub fn note(mut self, text: impl Into<SharedString>) -> Self {
        self.entries.push(Entry::Note(text.into()));
        self
    }

    pub fn separator(mut self) -> Self {
        if matches!(self.entries.last(), Some(Entry::Item { .. })) {
            self.entries.push(Entry::Separator);
        }
        self
    }

    /// Where actions go (and where their shortcuts are looked up). Without one,
    /// whatever had the keyboard when the menu opened.
    pub fn target(mut self, handle: FocusHandle) -> Self {
        self.target = Some(handle);
        self
    }

    fn is_empty(&self) -> bool {
        !self.entries.iter().any(|e| matches!(e, Entry::Item { .. }))
    }
}

struct Open {
    window: AnyWindowHandle,
    at: Point<Pixels>,
    entries: Vec<Entry>,
    shortcuts: Vec<Option<String>>,
    target: Option<FocusHandle>,
    restore: Option<FocusHandle>,
    focus: FocusHandle,
    selected: Option<usize>,
}

#[derive(Default)]
struct State(Option<Open>);
impl Global for State {}

pub trait MacContextMenu: InteractiveElement + Sized {
    /// Show `build`'s menu on right-click. It's built after the click has been
    /// handled everywhere else, so state set by other right-click listeners
    /// (which row, which column) is already in place.
    fn mac_menu(self, build: impl Fn(&mut Window, &mut App) -> Menu + 'static) -> Self {
        let build = Rc::new(build);
        self.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            let (build, at) = (build.clone(), ev.position);
            window.defer(cx, move |window, cx| open(build(window, cx), at, window, cx));
        })
    }
}

impl<E: InteractiveElement> MacContextMenu for E {}

pub fn open(menu: Menu, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    if menu.is_empty() {
        return;
    }
    let restore = window.focused(cx);
    let lookup = menu.target.clone().or_else(|| restore.clone());
    let shortcuts = menu
        .entries
        .iter()
        .map(|e| match e {
            Entry::Item { key: Some(a), .. } | Entry::Item { run: Run::Action(a), .. } => shortcut(a.as_ref(), lookup.as_ref(), window, cx),
            Entry::Item { .. } | Entry::Separator | Entry::Label(_) | Entry::Note(_) => None,
        })
        .collect();
    let selected = if menu.popup { menu.entries.iter().position(|e| matches!(e, Entry::Item { checked: Some(true), enabled: true, .. })) } else { None };
    let focus = cx.focus_handle();
    focus.focus(window, cx);
    cx.default_global::<State>().0 = Some(Open {
        window: window.window_handle(),
        at,
        entries: menu.entries,
        shortcuts,
        target: menu.target,
        restore,
        focus,
        selected,
    });
    window.refresh();
}

fn shortcut(action: &dyn Action, target: Option<&FocusHandle>, window: &Window, cx: &App) -> Option<String> {
    let binding = match target {
        Some(t) => window.highest_precedence_binding_for_action_in(action, t),
        None => None,
    }
    .or_else(|| window.highest_precedence_binding_for_action_in_context(action, KeyContext::default()));
    let key = match binding {
        Some(b) => b.keystrokes().first().cloned(),
        // Not drawn yet (a menu on results that just came in), or bound only in a
        // context: the action's own key, as the shortcut sheet shows it.
        None => cx.key_bindings().borrow().bindings_for_action(action).next().and_then(|b| b.keystrokes().first().cloned()),
    }?;
    Some(crate::shortcuts::mac_key(key.modifiers(), key.key()))
}

/// A menu is up, in any window.
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<State>().is_some_and(|s| s.0.is_some())
}

fn close(window: &mut Window, cx: &mut App) -> Option<Open> {
    let open = is_open(cx).then(|| cx.global_mut::<State>().0.take()).flatten()?;
    if let Some(restore) = &open.restore {
        restore.focus(window, cx);
    }
    window.refresh();
    Some(open)
}

fn activate(ix: usize, window: &mut Window, cx: &mut App) {
    let Some(mut open) = close(window, cx) else { return };
    let Some(Entry::Item { enabled: true, run, .. }) = open.entries.get_mut(ix).map(|e| std::mem::replace(e, Entry::Separator)) else {
        return;
    };
    match run {
        Run::Handler(f) => f(window, cx),
        Run::Action(action) => match open.target.or(open.restore) {
            Some(t) => t.dispatch_action(action.as_ref(), window, cx),
            None => window.dispatch_action(action, cx),
        },
    }
}

fn step(down: bool, window: &mut Window, cx: &mut App) {
    let Some(open) = cx.try_global::<State>().and_then(|s| s.0.as_ref()) else { return };
    let enabled: Vec<usize> = open
        .entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| matches!(e, Entry::Item { enabled: true, .. }).then_some(i))
        .collect();
    let next = next_selection(&enabled, open.selected, down);
    if let Some(o) = cx.global_mut::<State>().0.as_mut() {
        o.selected = next;
    }
    window.refresh();
}

/// The next enabled item from `current`, wrapping like a Mac menu. Pure.
fn next_selection(enabled: &[usize], current: Option<usize>, down: bool) -> Option<usize> {
    let pos = current.and_then(|c| enabled.iter().position(|&i| i == c));
    let n = enabled.len();
    if n == 0 {
        return None;
    }
    let i = match (pos, down) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(p), true) => (p + 1) % n,
        (Some(p), false) => (p + n - 1) % n,
    };
    Some(enabled[i])
}

/// The pointer came to item `ix` (`over`) or left it. Moving down, the item below hears
/// first that it came: the one it left may only clear a highlight that is still its own.
fn hover(ix: usize, over: bool, window: &mut Window, cx: &mut App) {
    if let Some(open) = cx.default_global::<State>().0.as_mut()
        && (open.selected == Some(ix)) != over
    {
        open.selected = over.then_some(ix);
        window.refresh();
    }
}

// macOS menu colours, light or dark.
fn panel_bg() -> Hsla {
    if crate::ui::dark() { rgba(0x2c2c2eff) } else { rgba(0xf6f6f6ff) }.into()
}
fn highlight() -> Hsla {
    rgb(0x0a6be4).into()
}

/// The open menu, if it belongs to this window. Put it last in the root view.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<State>()?.0.as_ref()?;
    if open.window != window.window_handle() {
        return None;
    }
    // Text and lines: black on light, white on dark, at macOS's strengths.
    let ink = |alpha: u32| -> Hsla { rgba(if crate::ui::dark() { 0xffffff00 } else { 0x00000000 } | alpha).into() };
    let (label, secondary, disabled, line) = (ink(0xe0), ink(0x80), ink(0x40), ink(0x1a));
    // With any on/off item, every item leaves room for the ✓ (as macOS does).
    let checks = open.entries.iter().any(|e| matches!(e, Entry::Item { checked: Some(_), .. }));
    let rows = open.entries.iter().enumerate().map(|(ix, entry)| match entry {
        Entry::Label(text) => div()
            .h(px(20.))
            .px(px(9.))
            .flex()
            .items_center()
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(secondary)
            .child(text.clone())
            .into_any_element(),
        // Indented as far as an item's text: its padding, and the ✓ column if any.
        Entry::Note(text) => div()
            .pl(px(9.) + if checks { px(16.) } else { px(0.) })
            .pr(px(9.))
            .pb(px(4.))
            .mt(px(-2.))
            .text_size(px(11.))
            .whitespace_nowrap()
            .text_color(secondary)
            .child(text.clone())
            .into_any_element(),
        Entry::Separator => div().h(px(11.)).px(px(10.)).flex().items_center().child(div().h(px(1.)).w_full().bg(line)).into_any_element(),
        Entry::Item { label: text, enabled, checked, .. } => {
            let on = open.selected == Some(ix) && *enabled;
            let (fg, key_fg) = match (on, *enabled) {
                (true, _) => (white(), white()),
                (false, true) => (label, secondary),
                (false, false) => (disabled, disabled),
            };
            let enabled = *enabled;
            h_flex_row()
                .id(("mac-menu-item", ix))
                .h(px(22.))
                .px(px(9.))
                .gap(px(24.))
                .rounded(crate::ui::RADIUS_SMALL)
                .text_color(fg)
                .when(on, |d| d.bg(highlight()))
                .child(
                    h_flex_row()
                        .flex_1()
                        .when(checks, |d| d.child(div().w(px(16.)).flex_none().child(if *checked == Some(true) { "✓" } else { "" })))
                        .child(div().whitespace_nowrap().child(text.clone())),
                )
                .children(open.shortcuts[ix].clone().map(|k| div().text_color(key_fg).child(k)))
                .on_hover(move |hovered, window, cx| hover(ix, *hovered && enabled, window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(enabled, |d| d.on_click(move |_, window, cx| activate(ix, window, cx)))
                .into_any_element()
        }
    });
    let panel = div()
        .id("mac-menu")
        .key_context(CONTEXT)
        .track_focus(&open.focus)
        .on_action(|_: &MenuUp, window, cx| step(false, window, cx))
        .on_action(|_: &MenuDown, window, cx| step(true, window, cx))
        .on_action(|_: &MenuCancel, window, cx| {
            close(window, cx);
        })
        .on_action(|_: &MenuConfirm, window, cx| {
            if let Some(ix) = cx.try_global::<State>().and_then(|s| s.0.as_ref()).and_then(|o| o.selected) {
                activate(ix, window, cx);
            }
        })
        .on_mouse_down_out(|_, window, cx| {
            close(window, cx);
        })
        .occlude()
        .flex()
        .flex_col()
        .min_w(px(180.))
        .p(px(5.))
        .bg(panel_bg())
        .rounded(crate::ui::RADIUS_PANEL)
        .border_1()
        .border_color(rgba(0x00000024))
        .shadow(vec![
            BoxShadow { color: rgba(0x00000033).into(), offset: point(px(0.), px(8.)), blur_radius: px(24.), spread_radius: px(0.), inset: false },
            BoxShadow { color: rgba(0x0000001f).into(), offset: point(px(0.), px(1.)), blur_radius: px(3.), spread_radius: px(0.), inset: false },
        ])
        .text_size(px(13.))
        .line_height(px(16.))
        .children(rows);
    Some(
        deferred(anchored().position(open.at + point(px(1.), px(1.))).snap_to_window_with_margin(px(6.)).child(panel))
            .with_priority(100)
            .into_any_element(),
    )
}

fn h_flex_row() -> Div {
    div().flex().flex_row().items_center()
}

#[cfg(test)]
mod tests {
    use super::next_selection;

    #[test]
    fn arrows_skip_to_enabled_items_and_wrap() {
        let enabled = [0, 2, 5];
        assert_eq!(next_selection(&enabled, None, true), Some(0));
        assert_eq!(next_selection(&enabled, None, false), Some(5));
        assert_eq!(next_selection(&enabled, Some(2), true), Some(5));
        assert_eq!(next_selection(&enabled, Some(5), true), Some(0));
        assert_eq!(next_selection(&enabled, Some(0), false), Some(5));
        assert_eq!(next_selection(&[], None, true), None);
    }
}
