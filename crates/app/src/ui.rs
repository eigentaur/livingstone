//! Small shared pieces: window options, label colours, cell rendering, errors.

use db::{DbError, Preview, TypeClass, Value};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{RopeExt as _, h_flex, v_flex};
use gpui_kit::component::input::{Editor, EditorState, GutterColumn, InputHitArea};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
#[allow(unused_imports)]
use gpui_kit::component::Disableable as _;
#[allow(unused_imports)]
use gpui_kit::prelude::FluentBuilder as _;

/// Development aid: with LIVINGSTONE_BACKGROUND=1 the app never activates itself and its
/// windows are never put on screen (test runs and screenshots don't interrupt the person
/// at the computer).
pub fn background() -> bool {
    crate::dev_var_os("LIVINGSTONE_BACKGROUND").is_some()
}

/// Development aid: LIVINGSTONE_BEHIND=1 (tools/dev.sh, after a rebuild while another app
/// is in use) opens the windows behind the others, until the app is brought forward.
#[cfg(target_os = "macos")]
pub fn behind() -> bool {
    use objc2_app_kit::NSApplication;
    crate::dev_var_os("LIVINGSTONE_BEHIND").is_some() && objc2::MainThreadMarker::new().is_some_and(|mtm| !NSApplication::sharedApplication(mtm).isActive())
}
#[cfg(not(target_os = "macos"))]
pub fn behind() -> bool {
    false
}

pub fn window_options(title: impl Into<SharedString>, w: f32, h: f32, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), ..Default::default() }),
        focus: !background(),
        // Hidden until `show_window`, which turns off the macOS fade first.
        show: false,
        ..Default::default()
    }
}

/// Show a window opened with [`window_options`]: at once, without macOS's fade in
/// (or out, when it closes). Call from the window's build closure.
pub fn show_window(window: &mut Window) {
    #[cfg(target_os = "macos")]
    if let Some(ns_window) = no_window_animation(window)
        && behind()
    {
        return ns_window.orderBack(None);
    }
    if !background() {
        window.activate_window();
    }
}

#[cfg(target_os = "macos")]
fn no_window_animation(window: &Window) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    use objc2_app_kit::{NSView, NSWindowAnimationBehavior};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: GPUI's macOS window handle is its content NSView, alive as long as
    // the window, and this runs on the main thread.
    let view = unsafe { &*(handle.ns_view.as_ptr() as *const NSView) };
    let ns_window = view.window()?;
    ns_window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    Some(ns_window)
}

/// Background and text colour for staged (not yet committed) edits.
/// Row tints, quiet and (for the current or a picked row) deeper: a new row is green,
/// one marked for deletion red. Painted over the selection's blue, so they always show.
pub fn new_row_colors() -> (Hsla, Hsla) {
    if dark() { (rgb(0x18291e).into(), rgb(0x1f3a29).into()) } else { (rgb(0xeaf6ed).into(), rgb(0xd2ecd9).into()) }
}

pub fn deleted_row_colors() -> (Hsla, Hsla) {
    if dark() { (rgb(0x341b1e).into(), rgb(0x4a2226).into()) } else { (rgb(0xfdecec).into(), rgb(0xf7cfcf).into()) }
}

/// The accent as text, an icon or a thin line. In dark mode it is brighter than behind
/// white text (`primary`): each has to be readable against what it is on.
pub fn accent(cx: &App) -> Hsla {
    if dark() { rgb(0x0a84ff).into() } else { cx.theme().primary }
}

/// How much larger than the default the text is. For widths that have to hold text.
pub fn text_scale(cx: &App) -> f32 {
    cx.theme().font_size / px(DEFAULT_TEXT_SIZE)
}

/// The grid's columns follow the text size when it is changed.
pub fn refit_columns<D: gpui_kit::component::table::TableDelegate, T: 'static>(grid: &Entity<gpui_kit::component::table::TableState<D>>, cx: &mut Context<T>) -> Subscription {
    let (grid, mut size) = (grid.downgrade(), cx.theme().font_size);
    cx.observe_global::<gpui_kit::component::Theme>(move |_, cx| {
        let now = cx.theme().font_size;
        if std::mem::replace(&mut size, now) != now {
            let _ = grid.update(cx, |g, cx| g.refresh(cx));
        }
    })
}

/// Rows picked with V, ⇧ or ⌘: a stronger blue than the current row's tint.
pub fn picked_color(cx: &App) -> Hsla {
    cx.theme().primary.opacity(0.17)
}

pub fn pending_colors() -> (Hsla, Hsla) {
    if dark() { (rgb(0x3a2f12).into(), rgb(0xf5cf72).into()) } else { (rgb(0xfff1c7).into(), rgb(0x7a4f00).into()) }
}

pub enum CellKind {
    Null,
    Plain,
    Truncated,
}

/// How a value is drawn in a grid cell: single line, NULL and truncation marked, and of
/// bytes only how many.
pub fn cell_text(v: &Value) -> (SharedString, CellKind) {
    let one_line = |s: &str| -> String {
        let s: String = s.chars().take(300).collect();
        s.replace(['\n', '\r', '\t'], " ")
    };
    match v {
        Value::Null => ("NULL".into(), CellKind::Null),
        Value::Truncated(t) => {
            let p = match &t.preview {
                Preview::Text(s) => one_line(s),
                Preview::Bytes(b) => return (human_bytes(t.total_len.max(b.len() as u64)).into(), CellKind::Truncated),
            };
            (format!("{p}…").into(), CellKind::Truncated)
        }
        Value::Bytes(b) => (human_bytes(b.len() as u64).into(), CellKind::Truncated),
        other => (one_line(&other.to_text().unwrap_or_default()).into(), CellKind::Plain),
    }
}

pub fn is_numeric(class: TypeClass) -> bool {
    matches!(class, TypeClass::Integer | TypeClass::Float | TypeClass::Numeric)
}

/// TRUE or FALSE for a boolean. SQLite has none: what a BOOLEAN column holds there, 1 and
/// 0, is shown as it is.
pub fn bool_text(v: &Value) -> Option<&'static str> {
    match v {
        Value::Bool(true) => Some("TRUE"),
        Value::Bool(false) => Some("FALSE"),
        _ => None,
    }
}

/// Default column width: compact, by type, and wide enough for the name in the
/// header (bold 13 px, plus the sort arrow and cell padding). The type isn't in
/// the header; it shows on hover.
pub fn column_width(class: TypeClass, name: &str) -> Pixels {
    let by_type: f32 = match class {
        TypeClass::Bool => 64.,
        TypeClass::Integer => 72.,
        TypeClass::Float | TypeClass::Numeric => 96.,
        TypeClass::Temporal => 170.,
        TypeClass::Uuid => 290.,
        TypeClass::Text | TypeClass::Json | TypeClass::Other => 180.,
        TypeClass::Bytes => 110.,
    };
    let for_name = name.chars().count() as f32 * 7.8 + 16. + 18. + 4.;
    px(by_type.max(for_name).ceil())
}

/// The widest of `texts` as a grid cell draws them (the theme's font, text_sm),
/// for fitting a column on a double-click of its edge. `None` without any text.
/// Capped at 800 pt, so one huge value doesn't make the column absurd.
pub fn widest_cell_text(texts: impl IntoIterator<Item = SharedString>, window: &mut Window, cx: &App) -> Option<Pixels> {
    let theme = cx.theme();
    let font = Font {
        family: theme.font_family.clone(),
        features: Default::default(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    };
    let size = rems(0.875).to_pixels(window.rem_size());
    let color = theme.foreground;
    texts
        .into_iter()
        .filter(|t| !t.is_empty())
        .map(|t| {
            let run = TextRun { len: t.len(), font: font.clone(), color, background_color: None, underline: None, strikethrough: None };
            window.text_system().shape_line(t, size, &[run], None).width
        })
        .max()
        .map(|w| w.min(px(800.)))
}

/// A column's width fitted to its values: room for the widest of `widest_chars`
/// characters, never narrower than the header's name, never wider than 320 pt
/// (longer text ends in "…"; the record view shows all of it). Pure.
pub fn fitted_width(class: TypeClass, name: &str, widest_chars: usize) -> Pixels {
    let for_name = name.chars().count() as f32 * 7.8 + 16. + 18. + 4.;
    let per_char = if is_numeric(class) { 8.0 } else { 7.4 };
    let for_values = widest_chars as f32 * per_char + 18. + 8.;
    px(for_name.max(for_values).clamp(48., 320.).ceil())
}

/// Put column indices in table order, or A–Z by name (case-insensitive, table order
/// breaking ties) when `alphabetical`.
pub fn order_columns(indices: &mut [usize], names: &[&str], alphabetical: bool) {
    if alphabetical {
        indices.sort_by_cached_key(|&i| (names[i].to_lowercase(), i));
    } else {
        indices.sort_unstable();
    }
}

/// Corners. Small: what sits inside something else (keycaps, menu items, a tinted value).
pub const RADIUS_SMALL: Pixels = px(4.);
/// Controls, rows, and boxes in the page: the kit's own, which its buttons and fields have.
pub const RADIUS: Pixels = px(6.);
/// What floats over the page (dialogs, menus, panels, ⌘K): the kit's own for dialogs.
pub const RADIUS_PANEL: Pixels = px(8.);

/// The mark of a change, in its colour.
pub fn swatch(color: Hsla) -> Div {
    div().flex_none().size(px(9.)).rounded(px(3.)).bg(color)
}

/// A button that stays on or off (SQL): filled when on, like Run and Save, plain when off. (A "selected" outline button turns grey, which reads
/// as disabled.)
pub fn toggle(button: gpui_kit::component::button::Button, on: bool) -> gpui_kit::component::button::Button {
    use gpui_kit::component::button::ButtonVariants as _;
    if on { button.primary() } else { button.ghost() }
}

/// A Copy button floating over the top-right corner of a text view (JSON, DDL), as on a code block: over the text, not part of it, so selecting
/// the text never takes it along. Clear of the scrollbar, and below the editor's
/// search bar while that is open (`searching`). Give it the click.
pub fn floating_copy(button: gpui_kit::component::button::Button, searching: bool, cx: &App) -> impl IntoElement {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::ButtonVariants as _;
    let theme = cx.theme();
    div()
        .absolute()
        .top(px(if searching { 60. } else { 14. }))
        .right(px(22.))
        .rounded(RADIUS)
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .shadow_sm()
        .child(button.xsmall().ghost().icon(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Copy)).label("Copy"))
}

/// The record view's width, shared by every table tab in every window and kept
/// between launches (it suits the screen, not the table).
struct RecordWidth(Pixels);
impl Global for RecordWidth {}

pub const RECORD_WIDTH_RANGE: std::ops::Range<f32> = 240.0..900.0;
const RECORD_WIDTH_DEFAULT: f32 = 340.;

/// `prefs.json` beside the connections file.
fn prefs_path() -> Option<std::path::PathBuf> {
    Some(crate::connections::config_store().path().parent()?.join("prefs.json"))
}

type Prefs = serde_json::Map<String, serde_json::Value>;

fn read_prefs() -> Prefs {
    prefs_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Set one preference, keeping the others in the file.
fn write_pref(key: &str, value: serde_json::Value) {
    let Some(path) = prefs_path() else { return };
    let mut prefs = read_prefs();
    if prefs.get(key) == Some(&value) {
        return;
    }
    prefs.insert(key.into(), value);
    if let Ok(text) = serde_json::to_string_pretty(&prefs) {
        let _ = std::fs::write(path, text);
    }
}

/// On/off settings (the Settings window), cached so hot paths (every keystroke)
/// don't read the prefs file. Kept between launches.
#[derive(Default)]
struct Flags(std::collections::HashMap<&'static str, bool>);
impl Global for Flags {}

#[derive(Default)]
struct Texts(std::collections::HashMap<&'static str, String>);
impl Global for Texts {}

/// A text preference (cached like [`flag`]).
pub fn pref_text(key: &'static str, default: &str, cx: &mut App) -> String {
    if let Some(v) = cx.try_global::<Texts>().and_then(|t| t.0.get(key)) {
        return v.clone();
    }
    let v = read_prefs().get(key).and_then(|v| v.as_str()).unwrap_or(default).to_owned();
    cx.default_global::<Texts>().0.insert(key, v.clone());
    v
}

pub fn set_pref_text(key: &'static str, value: String, cx: &mut App) {
    write_pref(key, value.clone().into());
    cx.default_global::<Texts>().0.insert(key, value);
    cx.refresh_windows();
}

pub fn flag(key: &'static str, default: bool, cx: &mut App) -> bool {
    if let Some(on) = cx.try_global::<Flags>().and_then(|f| f.0.get(key)) {
        return *on;
    }
    let on = read_prefs().get(key).and_then(|v| v.as_bool()).unwrap_or(default);
    cx.default_global::<Flags>().0.insert(key, on);
    on
}

pub fn set_flag(key: &'static str, on: bool, cx: &mut App) {
    cx.default_global::<Flags>().0.insert(key, on);
    write_pref(key, on.into());
    cx.refresh_windows();
}

/// Appearance: "light", "dark" or "system" (follow the Mac).
pub const APPEARANCE: &str = "appearance";
pub const APPEARANCES: [&str; 3] = ["light", "dark", "system"];

/// Whether the theme is dark now. A plain flag, for the few colours chosen outside
/// the theme (staged cells, new and deleted rows, menus), whose callers have no `cx`.
static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn dark() -> bool {
    DARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// The chosen appearance's index in [`APPEARANCES`]. LIVINGSTONE_THEME=dark or light
/// overrides it (development aid, for snapshots).
pub fn appearance(cx: &mut App) -> usize {
    let pref = crate::dev_var("LIVINGSTONE_THEME").ok().filter(|t| APPEARANCES.contains(&t.as_str())).unwrap_or_else(|| pref_text(APPEARANCE, "system", cx));
    APPEARANCES.iter().position(|a| *a == pref).unwrap_or(2)
}

pub fn set_appearance(ix: usize, cx: &mut App) {
    set_pref_text(APPEARANCE, APPEARANCES[ix].to_string(), cx);
    apply_appearance(cx);
    crate::set_menus(cx);
}

/// The button for it in a window's bar: its icon is the choice, a click offers the three.
pub fn appearance_button(cx: &mut App) -> gpui_kit::component::button::Button {
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::component::{Icon, Sizable as _};
    let icon = ["icons/sun.svg", "icons/moon.svg", crate::assets::CONTRAST_ICON][appearance(cx)];
    Button::new("appearance").small().ghost().icon(Icon::empty().path(icon)).tooltip(if crate::WEB { "Light, dark or as your system" } else { "Light, dark or as the Mac" }).on_click(|ev: &ClickEvent, window, cx| {
        let current = appearance(cx);
        let menu = ["Light", "Dark", "System"].into_iter().enumerate().fold(crate::mac_menu::Menu::new(), |menu, (ix, name)| {
            menu.item(name, move |_, cx| set_appearance(ix, cx)).checked(ix == current)
        });
        let at = ev.position();
        window.defer(cx, move |window, cx| crate::mac_menu::open(menu, at, window, cx));
    })
}

/// Tell AppKit (title bars, the menu bar, About and save panels) and then the theme.
pub fn apply_appearance(cx: &mut App) {
    set_app_appearance(appearance(cx));
    apply_theme(cx);
}

/// The Mac's appearance changed: follow it, if Appearance is System.
pub fn follow_system_appearance(cx: &mut App) {
    if appearance(cx) == 2 {
        apply_theme(cx);
    }
}

/// The theme for the chosen appearance (or the Mac's), and our colours over it.
fn apply_theme(cx: &mut App) {
    use gpui_kit::component::{Theme, ThemeMode};
    let dark = match appearance(cx) {
        0 => false,
        1 => true,
        _ => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
    };
    let unchanged = cx.try_global::<Theme>().is_some_and(|t| t.mode.is_dark() == dark) && dark == self::dark();
    DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
    if unchanged && cx.try_global::<ThemeApplied>().is_some() {
        return;
    }
    cx.set_global(ThemeApplied);
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    // macOS's control blue. White text on it has to be readable, so in dark mode it is
    // a step darker than AppKit's (`accent` is that one).
    let (blue, hover, active): (Hsla, Hsla, Hsla) =
        if dark { (rgb(0x0070e0).into(), rgb(0x0067cf).into(), rgb(0x005bb8).into()) } else { (rgb(0x2f6fe0).into(), rgb(0x2a63ca).into(), rgb(0x2457b3).into()) };
    if dark {
        Theme::update(cx, |t| {
            mac_dark(&mut t.colors);
            // The SQL editor takes its colours from the highlighting theme: the same
            // grey as the grid, not its near-black.
            let mut h = (*t.highlight_theme).clone();
            h.style.editor_background = Some(rgb(0x1e1e1e).into());
            h.style.editor_gutter_background = Some(rgb(0x1e1e1e).into());
            h.style.editor_active_line = Some(rgb(0x262628).into());
            h.style.editor_foreground = Some(rgb(0xe5e5e5).into());
            t.highlight_theme = std::sync::Arc::new(h);
        });
    }
    Theme::update(cx, |t| {
        let c = &mut t.colors;
        // The current grid row: a faint blue, as the current cell carries a ring and
        // rows picked with V, ⇧ or ⌘ a stronger blue (picked_color).
        c.table_active = if dark { rgb(0x1f3048) } else { rgb(0xedf3fe) }.into();
        c.table_active_border = if dark { rgb(0x0a84ff).into() } else { blue };
        // The accent: primary buttons (Connect, Run, Commit), switches, checkboxes
        // and toggles that are on, in the blue of the sidebar's selected table,
        // as macOS colours its default buttons and controls.
        // The theme's own are too pale to read as text on white.
        if !dark {
            c.warning = rgb(0x805000).into();
            c.success = rgb(0x176536).into();
            c.danger = rgb(0x9f231d).into();
        }
        c.primary = blue;
        c.primary_hover = hover;
        c.primary_active = active;
        c.primary_foreground = rgb(0xffffff).into();
        c.button_primary = blue;
        c.button_primary_hover = hover;
        c.button_primary_active = active;
        c.button_primary_foreground = rgb(0xffffff).into();
        // A switch that's off: the grey track of macOS (`switch` is the off
        // colour, the on colour is `primary`), with a white thumb.
        c.switch = if dark { rgb(0x4a4a4e) } else { rgb(0xd5d5da) }.into();
        c.switch_thumb = rgb(0xffffff).into();
    });
    cx.refresh_windows();
}

/// macOS's dark greys over the theme's near-black: content #1e1e1e, sidebar and
/// bars a step lighter (as in Finder), text at 85% white, AppKit's secondary label
/// grey. Dark-mode users expect these, black and pure white glare.
fn mac_dark(c: &mut gpui_kit::component::ThemeColor) {
    let hex = |v: u32| -> Hsla { rgb(v).into() };
    let (content, chrome, raised, line, text, muted) = (hex(0x1e1e1e), hex(0x282828), hex(0x2c2c2e), hex(0x3a3a3a), hex(0xe5e5e5), hex(0x98989d));
    c.background = content;
    c.foreground = text;
    c.border = line;
    c.input = hex(0x48484a);
    c.muted = raised;
    c.muted_foreground = muted;
    c.accent = hex(0x343436);
    c.accent_foreground = text;
    c.secondary = raised;
    c.secondary_hover = hex(0x363638);
    c.secondary_active = hex(0x3e3e40);
    c.secondary_foreground = text;
    c.button = raised;
    c.button_hover = hex(0x363638);
    c.button_active = hex(0x3e3e40);
    c.button_foreground = text;
    c.popover = hex(0x2c2c2e);
    c.popover_foreground = text;
    c.overlay = rgba(0x00000066).into();
    c.sidebar = chrome;
    c.sidebar_border = hex(0x161616);
    c.sidebar_foreground = text;
    c.sidebar_accent = hex(0x3a3a3c);
    c.sidebar_accent_foreground = text;
    c.title_bar = chrome;
    c.title_bar_border = hex(0x161616);
    c.tab_bar = chrome;
    c.tab_bar_segmented = raised;
    c.tab = chrome;
    c.tab_active = content;
    c.tab_foreground = muted;
    c.tab_active_foreground = text;
    c.table = content;
    c.table_even = content;
    c.table_head = content;
    c.table_head_foreground = muted;
    c.table_foot = chrome;
    c.table_foot_foreground = muted;
    c.table_hover = hex(0x252527);
    c.table_row_border = hex(0x2a2a2a);
    c.list = chrome;
    c.list_even = chrome;
    c.list_head = chrome;
    c.list_hover = hex(0x323234);
    c.status_bar = chrome;
    c.status_bar_border = hex(0x161616);
    c.scrollbar = rgba(0x00000000).into();
    c.scrollbar_thumb = rgba(0xffffff40).into();
    c.scrollbar_thumb_hover = rgba(0xffffff66).into();
    c.selection = hex(0x3f638b);
    c.window_border = hex(0x161616);
    c.link = hex(0x419cff);
    c.link_hover = hex(0x5eabff);
    c.ring = hex(0x0a84ff);
    c.caret = text;
}

/// Set once the theme has been applied, so a repeat with no change is skipped.
struct ThemeApplied;
impl Global for ThemeApplied {}

/// The whole app's AppKit appearance: Aqua, Dark Aqua, or none (the Mac's).
#[cfg(target_os = "macos")]
fn set_app_appearance(ix: usize) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication};
    let Some(mtm) = MainThreadMarker::new() else { return };
    #[allow(unused_unsafe)]
    unsafe {
        let appearance = match ix {
            0 => NSAppearance::appearanceNamed(NSAppearanceNameAqua),
            1 => NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua),
            _ => None,
        };
        NSApplication::sharedApplication(mtm).setAppearance(appearance.as_deref());
    }
}
#[cfg(not(target_os = "macos"))]
fn set_app_appearance(_: usize) {}

/// macOS's segmented control: a grey track, and the chosen segment raised (white
/// in light mode, a lighter grey in dark). (track, raised)
pub fn segment_colors() -> (Hsla, Hsla) {
    if dark() { (rgb(0x353537).into(), rgb(0x5f5f63).into()) } else { (rgb(0xe8e8eb).into(), rgb(0xffffff).into()) }
}

/// A key drawn as a key cap.
pub fn keycap(key: &str, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .flex_none()
        .min_w(rems(1.5))
        .h(rems(1.375))
        .px(px(6.))
        .justify_center()
        .rounded(RADIUS_SMALL)
        .border_1()
        .border_color(theme.border)
        .bg(dialog_tint(cx))
        .text_xs()
        .text_color(theme.foreground)
        .child(key.to_string())
}
/// Run formats the SQL first (default on).
pub const FORMAT_ON_RUN: &str = "format_on_run";
/// Keywords get capitals as you type (default on).
pub const CAPITALIZE_KEYWORDS: &str = "capitalize_keywords";
/// Formatting puts every column and condition on its own line (default off:
/// compact, a clause per line while it fits).
pub const SQL_EXPANDED: &str = "sql_expanded";

pub fn sql_layout(cx: &mut App) -> db::SqlLayout {
    if flag(SQL_EXPANDED, false, cx) { db::SqlLayout::Expanded } else { db::SqlLayout::Compact }
}

/// Structure tabs show short type names (`timestamptz`) instead of Postgres's
/// full ones (`timestamp with time zone`). Default off.
pub fn short_types(cx: &mut App) -> bool {
    flag("short_types", false, cx)
}

pub fn set_short_types(on: bool, cx: &mut App) {
    set_flag("short_types", on, cx);
}

/// A connection's View settings for table grids, as last left: (columns A–Z, the
/// rest). Every new table tab of that connection starts with them.
/// The record sidebar beside a table's grid: shown (the default) or hidden (⌘I).
pub fn record_sidebar() -> bool {
    read_prefs().get("record_sidebar").and_then(|v| v.as_bool()).unwrap_or(true)
}

pub fn save_record_sidebar(on: bool) {
    write_pref("record_sidebar", serde_json::Value::Bool(on));
}

/// ⌘I (`json` false) or ⌘⇧I (`json` true) on a record that is `hidden` or showing
/// fields or JSON: show it in that form, switch to it, or hide it when it already
/// shows that form. The new (hidden, json), remembered for the next tab.
pub fn toggle_record(hidden: bool, showing_json: bool, json: bool) -> (bool, bool) {
    let next = if hidden || showing_json != json { (false, json) } else { (true, showing_json) };
    save_record_sidebar(!next.0);
    next
}

/// Right-click › View Record (as JSON): show it in that form, never hide it.
/// The new (hidden, json), remembered for the next tab.
pub fn show_record(json: bool) -> (bool, bool) {
    save_record_sidebar(true);
    (false, json)
}

pub fn saved_grid_view(connection: db::ConnectionId) -> (bool, crate::grid::GridView) {
    let prefs = read_prefs();
    let saved = prefs.get("grid_view").and_then(|v| v.get(connection.0.to_string()));
    let flag = |key: &str| saved.and_then(|v| v.get(key)).and_then(|v| v.as_bool()).unwrap_or(false);
    (flag("abc"), crate::grid::GridView { freeze_key: flag("freeze_key"), hide_empty: flag("hide_empty"), wrap: flag("wrap") })
}

pub fn save_grid_view(connection: db::ConnectionId, abc: bool, view: crate::grid::GridView) {
    let mut all = read_prefs().get("grid_view").and_then(|v| v.as_object().cloned()).unwrap_or_default();
    all.insert(
        connection.0.to_string(),
        serde_json::json!({ "abc": abc, "freeze_key": view.freeze_key, "hide_empty": view.hide_empty, "wrap": view.wrap }),
    );
    write_pref("grid_view", serde_json::Value::Object(all));
}

/// The columns pinned in a table's grid (by name), as last left.
pub fn saved_pins(connection: db::ConnectionId, table: &db::TableRef) -> Vec<String> {
    let key = pins_key(connection, table);
    read_prefs()
        .get("pinned")
        .and_then(|v| v.get(&key))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

pub fn save_pins(connection: db::ConnectionId, table: &db::TableRef, names: &[String]) {
    let mut all = read_prefs()
        .get("pinned")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let key = pins_key(connection, table);
    if names.is_empty() {
        all.remove(&key);
    } else {
        all.insert(key, serde_json::json!(names));
    }
    write_pref("pinned", serde_json::Value::Object(all));
}

fn pins_key(connection: db::ConnectionId, table: &db::TableRef) -> String {
    format!(
        "{}/{}.{}",
        connection.0,
        table.schema.as_deref().unwrap_or(""),
        table.name
    )
}

/// The connection window's last size, place and state (windowed, maximized or full
/// screen), if it still fits on a connected display. Not in background (test) runs,
/// which always open at the default size and never full screen.
pub fn saved_workspace_bounds(cx: &App) -> Option<WindowBounds> {
    if background() {
        return None;
    }
    let bounds = bounds_from_json(read_prefs().get("workspace_window")?)?;
    let b = match bounds {
        WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b,
    };
    cx.displays().iter().any(|d| d.bounds().intersects(&b)).then_some(bounds)
}

/// Window state as saved in prefs.json. Pure.
pub fn bounds_to_json(bounds: WindowBounds) -> serde_json::Value {
    let (state, b) = match bounds {
        WindowBounds::Windowed(b) => ("windowed", b),
        WindowBounds::Maximized(b) => ("maximized", b),
        WindowBounds::Fullscreen(b) => ("fullscreen", b),
    };
    let n = |p: Pixels| serde_json::Value::from(f32::from(p).round());
    serde_json::json!({ "state": state, "x": n(b.origin.x), "y": n(b.origin.y), "w": n(b.size.width), "h": n(b.size.height) })
}

/// The reverse of [`bounds_to_json`]; `None` for anything missing or too small to
/// be a usable window. Pure.
pub fn bounds_from_json(v: &serde_json::Value) -> Option<WindowBounds> {
    let num = |k: &str| v.get(k).and_then(|n| n.as_f64()).map(|n| px(n as f32));
    let b = Bounds::new(point(num("x")?, num("y")?), size(num("w")?, num("h")?));
    if b.size.width < px(400.) || b.size.height < px(300.) {
        return None;
    }
    Some(match v.get("state").and_then(|s| s.as_str()) {
        Some("fullscreen") => WindowBounds::Fullscreen(b),
        Some("maximized") => WindowBounds::Maximized(b),
        _ => WindowBounds::Windowed(b),
    })
}

pub fn save_workspace_bounds(bounds: WindowBounds) {
    if background() {
        return;
    }
    write_pref("workspace_window", bounds_to_json(bounds));
}

/// A remembered yes/no (sidebar sections and the like).
pub fn pref_bool(key: &str) -> Option<bool> {
    read_prefs().get(key).and_then(|v| v.as_bool())
}

pub fn set_pref_bool(key: &str, value: bool) {
    if !background() {
        write_pref(key, value.into());
    }
}

pub fn record_width(cx: &mut App) -> Pixels {
    if let Some(w) = cx.try_global::<RecordWidth>() {
        return w.0;
    }
    let saved = read_prefs()
        .get("record_width")
        .and_then(|v| v.as_f64())
        .map(|w| (w as f32).clamp(RECORD_WIDTH_RANGE.start, RECORD_WIDTH_RANGE.end));
    let w = px(saved.unwrap_or(RECORD_WIDTH_DEFAULT));
    cx.set_global(RecordWidth(w));
    w
}

pub fn set_record_width(w: Pixels, cx: &mut App) {
    let w = px(f32::from(w).round().clamp(RECORD_WIDTH_RANGE.start, RECORD_WIDTH_RANGE.end));
    if record_width(cx) == w {
        return;
    }
    cx.set_global(RecordWidth(w));
    write_pref("record_width", f32::from(w).into());
}

/// An editor whose line numbers select whole lines: a click takes its line, a drag every
/// line from there to the pointer, and ⇧-click those from the selection on. By itself the
/// kit goes from the start of one line to the start of another, and so misses the last.
pub fn with_line_select(id: &'static str, state: &Entity<EditorState>, editor: Editor, window: &mut Window, cx: &mut App) -> Div {
    // The line the drag began on.
    let from = window.use_keyed_state(id, cx, |_, _| None::<usize>);
    let extend = {
        let (from, state) = (from.clone(), state.clone());
        std::rc::Rc::new(move |position: Point<Pixels>, cx: &mut App| {
            let Some(from) = *from.read(cx) else { return };
            state.update(cx, |s, cx| {
                let to = s.text().offset_to_point(s.index_for_mouse_position(position).0).row;
                let lines = s.text().line_start_offset(from.min(to))..s.text().line_end_offset(from.max(to));
                s.set_selected_range_with_direction(lines, to < from, cx);
            });
        })
    };
    let (start, state) = (from.clone(), state.clone());
    let (on_down, on_move, on_up, on_up_out) = (extend.clone(), extend.clone(), extend.clone(), extend);
    let (moved, up, up_out) = (from.clone(), from.clone(), from);
    // The kit's own handlers come first: these put its selection right.
    div()
        .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
            let s = state.read(cx);
            let row = s.hit_test(ev.position).filter(|hit| match hit.area {
                InputHitArea::Gutter { column, .. } => column != Some(GutterColumn::FoldIcons) && !ev.modifiers.alt,
                _ => false,
            });
            let row = row.and_then(|hit| hit.row).map(|row| {
                // The kit has just stretched the selection from its other end to this line.
                let marked = s.selected_range();
                let (first, last) = (s.text().offset_to_point(marked.start).row, s.text().offset_to_point(marked.end).row);
                match ev.modifiers.shift {
                    true if row == last => first,
                    true => last,
                    false => row,
                }
            });
            start.update(cx, |from, _| *from = row);
            on_down(ev.position, cx);
        })
        .on_mouse_move(move |ev, _, cx| match ev.pressed_button {
            Some(MouseButton::Left) => on_move(ev.position, cx),
            _ => moved.update(cx, |from, _| *from = None),
        })
        .on_mouse_up(MouseButton::Left, move |ev, _, cx| {
            on_up(ev.position, cx);
            up.update(cx, |from, _| *from = None);
        })
        .on_mouse_up_out(MouseButton::Left, move |ev, _, cx| {
            on_up_out(ev.position, cx);
            up_out.update(cx, |from, _| *from = None);
        })
        .child(editor)
}

/// Messages come up at the bottom, over the rows: in a corner they would cover the record's
/// title, or Save.
pub fn place_notifications(cx: &mut App) {
    let settings = &mut gpui_kit::component::Theme::global_mut(cx).notification;
    settings.placement = Anchor::BottomCenter;
    settings.margins.bottom = px(44. + 12.);
}

pub fn notify_error(err: &DbError, window: &mut Window, cx: &mut App) {
    let mut msg = err.message.clone();
    if let Some(d) = &err.detail {
        msg.push_str(&format!("\n{d}"));
    }
    window.push_notification(Notification::error(msg), cx);
}

pub fn notify_ok(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::success(msg), cx);
}

/// A message with an Undo button. Goes by itself, like the others.
pub fn notify_undo(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App, undo: impl Fn(&mut Window, &mut App) + 'static) {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::Button;
    struct Undoable;
    let undo = std::rc::Rc::new(undo);
    let note = Notification::new().id::<Undoable>().message(msg).action(move |_, _, cx| {
        let undo = undo.clone();
        Button::new("undo").small().label("Undo").on_click(cx.listener(move |note, _, window, cx| {
            note.dismiss(window, cx);
            let undo = undo.clone();
            window.defer(cx, move |window, cx| undo(window, cx));
        }))
    });
    window.push_notification(note.autohide(true), cx);
}

/// `text` on one line, at most `max` characters of it. Pure.
pub fn one_line(text: &str, max: usize) -> String {
    let mut line = String::new();
    let mut n = 0;
    for word in text.split_whitespace() {
        for c in (n > 0).then_some(' ').into_iter().chain(word.chars()) {
            if n == max {
                return line + "…";
            }
            line.push(c);
            n += 1;
        }
    }
    line
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

pub fn human_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// A JSON string literal.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A cell as JSON: numbers and booleans native, NULL as `null`, everything else
/// (including exact numerics like pg `numeric`) as strings so nothing loses precision.
pub fn json_value(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) | Value::Real(f) if f.is_finite() => v.to_text().unwrap_or_default(),
        other => json_string(&other.to_text().unwrap_or_default()),
    }
}

/// `{ "key": value, ... }`, one key per line, values already JSON.
pub fn json_object(entries: &[(String, String)]) -> String {
    if entries.is_empty() {
        return "{}".into();
    }
    let body: Vec<String> = entries.iter().map(|(k, v)| format!("  {}: {v}", json_string(k))).collect();
    format!("{{\n{}\n}}", body.join(",\n"))
}

/// Where a top-level entry ("key": value, value over as many lines as it takes)
/// sits in JSON laid out by [`json_object`]: from the start of its line to the end
/// of its value. Pure.
pub fn json_entry_range(text: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let start = text.find(&format!("\n  {}: ", json_string(key)))? + 1;
    // The next top-level entry starts a line with exactly two spaces and a quote;
    // nested values are indented further.
    let end = text[start..].find("\n  \"").map(|i| start + i).or_else(|| text.rfind("\n}"))?;
    let end = if text[..end].ends_with(',') { end - 1 } else { end };
    Some(start..end)
}

/// Give the app its icon in the Dock and ⌘-Tab. A bundled Livingstone.app gets it from its
/// Info.plist; a bare binary (cargo run, tools/dev.sh) would show the generic "exec"
/// icon, so set it at runtime from an embedded copy.
#[cfg(target_os = "macos")]
pub fn set_app_icon() {
    use objc2::{AllocAnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    const ICON: &[u8] = include_bytes!("../../../assets/brand/livingstone-icon-512.png");
    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(ICON);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else { return };
    #[allow(unused_unsafe)]
    unsafe {
        NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image));
    }
}

/// The classic macOS About panel (Livingstone › About Livingstone): icon, name, version,
/// credits and copyright. Everything is passed in, so it is right for the bare
/// binary too, which has no bundle for AppKit to read them from.
#[cfg(target_os = "macos")]
pub fn show_about() {
    use objc2::AllocAnyThread as _;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
        NSAboutPanelOptionCredits, NSAboutPanelOptionVersion, NSApplication, NSColor, NSFont, NSFontAttributeName,
        NSForegroundColorAttributeName, NSImage, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSTextAlignment,
    };
    use objc2_foundation::{NSAttributedString, NSData, NSDictionary, NSString};
    const ICON: &[u8] = include_bytes!("../../../assets/brand/livingstone-icon-512.png");
    let Some(mtm) = MainThreadMarker::new() else { return };
    fn obj<T: objc2::Message>(r: Retained<T>) -> Retained<AnyObject> {
        // SAFETY: every Objective-C object is an AnyObject.
        unsafe { Retained::cast_unchecked(r) }
    }
    let mut keys: Vec<&NSString> = Vec::new();
    let mut values: Vec<Retained<AnyObject>> = Vec::new();
    let copyright = NSString::from_str("Copyright");
    // SAFETY: AppKit's option-key constants are immutable NSStrings.
    unsafe {
        keys.push(NSAboutPanelOptionApplicationName);
        values.push(obj(NSString::from_str("Livingstone")));
        keys.push(NSAboutPanelOptionApplicationVersion);
        values.push(obj(NSString::from_str(env!("CARGO_PKG_VERSION"))));
        // In brackets after the version: the build (commit count · commit), see build.rs.
        keys.push(NSAboutPanelOptionVersion);
        values.push(obj(NSString::from_str(env!("LIVINGSTONE_BUILD"))));
        // Credits in the small grey type of a classic About panel.
        let centred = NSMutableParagraphStyle::new();
        centred.setAlignment(NSTextAlignment::Center);
        let attrs = NSDictionary::from_retained_objects(
            &[NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName],
            &[obj(NSFont::systemFontOfSize(11.)), obj(NSColor::secondaryLabelColor()), obj(centred)],
        );
        keys.push(NSAboutPanelOptionCredits);
        values.push(obj(NSAttributedString::new_with_attributes(
            &NSString::from_str("A Postgres and SQLite client for the Mac.\nBuilt with Rust and GPUI."),
            &attrs,
        )));
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON)) {
            keys.push(NSAboutPanelOptionApplicationIcon);
            values.push(obj(image));
        }
    }
    keys.push(&copyright);
    values.push(obj(NSString::from_str("© 2026 Philip Prophet")));
    let options = NSDictionary::from_retained_objects(&keys, &values);
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: the dictionary holds only the documented About-panel keys and types.
    unsafe { app.orderFrontStandardAboutPanelWithOptions(&options) };
}

#[cfg(not(target_os = "macos"))]
pub fn show_about() {}

#[cfg(not(target_os = "macos"))]
pub fn set_app_icon() {}

/// Development aid (LIVINGSTONE_SNAP=out.png, `--features shots`, see tools/snap.sh): once
/// the window has settled, draw it off-screen, save it as a PNG and quit. Works
/// while the window is behind other apps (where GPUI stops presenting frames), so it
/// never needs to come to the front. `which` is "workspace" or "connections";
/// LIVINGSTONE_SNAP_WINDOW picks one (default workspace), LIVINGSTONE_SNAP_DELAY sets the wait (ms).
/// Development aid: the workspace's last drawn state, printed with a snapshot.
#[cfg(feature = "shots")]
pub struct DevState(pub String);
#[cfg(feature = "shots")]
impl Global for DevState {}

pub fn snap_when_ready(handle: AnyWindowHandle, which: &str, cx: &mut App) {
    #[cfg(feature = "shots")]
    {
        let Some(path) = crate::dev_var_os("LIVINGSTONE_SNAP") else { return };
        if crate::dev_var("LIVINGSTONE_SNAP_WINDOW").as_deref().unwrap_or("workspace") != which {
            return;
        }
        let delay = crate::dev_var("LIVINGSTONE_SNAP_DELAY").ok().and_then(|d| d.parse().ok()).unwrap_or(2500);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
            let image = handle.update(cx, |_, window, cx| {
                // Twice: a text box knows how tall it is only after the first, and a
                // window behind others has had none.
                window.draw(cx).clear(cx);
                window.refresh();
                window.draw(cx).clear(cx);
                window.render_to_image()
            });
            match image {
                Ok(Ok(img)) => match img.save(&path) {
                    Ok(()) if cx.update(|cx| cx.has_global::<DevState>()) => {
                        let state = cx.update(|cx| cx.global::<DevState>().0.clone());
                        eprintln!("state: {state}");
                        eprintln!("snap: {}", std::path::Path::new(&path).display());
                    }
                    Ok(()) => eprintln!("snap: {}", std::path::Path::new(&path).display()),
                    Err(e) => eprintln!("snap: save failed: {e}"),
                },
                Ok(Err(e)) => eprintln!("snap: render failed: {e}"),
                // Closed already (Connections closes on connect): a window opened
                // later takes the snapshot.
                Err(_) => return,
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
    #[cfg(not(feature = "shots"))]
    let _ = (handle, which, cx);
}

/// One field in a record view (table and query tabs share it). The label sits on
/// the panel's 12 px edge; the pending-edit tint and the clicked-column marker (a
/// 2 px blue bar in the gutter) extend 6 px into the margin so they don't push it.
pub fn record_field(edited: bool, marked: bool) -> Div {
    let (yellow, _) = pending_colors();
    let mark: Hsla = if dark() { rgb(0x0a84ff) } else { rgb(0x2f6fe0) }.into();
    v_flex()
        .relative()
        .gap(px(2.))
        .mx(px(-6.))
        .px(px(6.))
        .py(px(3.))
        .rounded(RADIUS)
        .when(edited, |v| v.bg(yellow))
        .when(marked, |v| v.child(div().absolute().left_0().top(px(4.)).bottom(px(4.)).w(px(2.)).rounded_full().bg(mark)))
}

/// Between two fields of a record.
pub const RECORD_GAP: Pixels = px(4.);

/// The line over a field's value: its name, and at the right its type. As tall with
/// buttons in it as without.
pub fn record_label(cx: &App) -> Div {
    h_flex().h(px(16.)).justify_between().text_xs().text_color(cx.theme().muted_foreground)
}

/// Behind an error's text. Solid, as it can lie over other text.
pub fn danger_bg(cx: &App) -> Hsla {
    cx.theme().background.blend(cx.theme().danger.opacity(0.1))
}

/// Behind a read-only value in a record: flat, on a faint grey, not a text box.
pub fn readonly_bg() -> Hsla {
    if dark() { white().opacity(0.06) } else { black().opacity(0.045) }
}

/// The items of a bar that fit, taking the room that is left: one that doesn't is
/// gone, not cut short. (One line of a wrapping row. The empty first item keeps
/// that line when not even one fits.)
pub fn fitting(items: impl IntoIterator<Item = AnyElement>) -> Div {
    let line = px(26.);
    h_flex()
        .flex_1()
        .min_w_0()
        .h(line)
        .flex_wrap()
        .content_start()
        .overflow_hidden()
        .child(div().h(line))
        .children(items.into_iter().map(move |i| h_flex().flex_none().h(line).mr_4().child(i)))
}

/// The first of `forms` there is room for, widest first, or the last. In a bar it gives
/// way to what doesn't shrink (`flex_none`), down to the width of the last. `shrink`: how
/// soon it does, next to others that shrink.
pub fn widest_that_fits(forms: Vec<AnyElement>, shrink: f32) -> impl IntoElement {
    WidestThatFits { forms, shrink }
}

struct WidestThatFits {
    forms: Vec<AnyElement>,
    shrink: f32,
}

impl Element for WidestThatFits {
    /// The width each form needs.
    type RequestLayoutState = Vec<Pixels>;
    /// Which one is shown.
    type PrepaintState = usize;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, Vec<Pixels>) {
        let room = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let sizes: Vec<_> = self.forms.iter_mut().map(|f| f.layout_as_root(room, window, cx)).collect();
        let widths: Vec<Pixels> = sizes.iter().map(|s| s.width).collect();
        let (widest, least) = (widths.first().copied().unwrap_or_default(), widths.last().copied().unwrap_or_default());
        let height = sizes.iter().map(|s| s.height).max().unwrap_or_default();
        let style = Style {
            size: size(widest.into(), height.into()),
            min_size: size(least.min(widest).into(), Length::Auto),
            flex_shrink: self.shrink,
            ..Default::default()
        };
        (window.request_layout(style, None, cx), widths)
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, widths: &mut Vec<Pixels>, window: &mut Window, cx: &mut App) -> usize {
        // (Laid out in whole pixels: half of one short is a rounding.)
        let ix = widths.iter().position(|w| bounds.size.width + px(0.5) >= *w).unwrap_or(widths.len().saturating_sub(1));
        let Some(shown) = self.forms.get_mut(ix) else { return ix };
        let height = shown.layout_as_root(size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx).height;
        shown.prepaint_at(bounds.origin + point(px(0.), (bounds.size.height - height) / 2.), window, cx);
        ix
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut Vec<Pixels>, ix: &mut usize, window: &mut Window, cx: &mut App) {
        if let Some(shown) = self.forms.get_mut(*ix) {
            shown.paint(window, cx);
        }
    }
}

/// What picking a view in a [`view_switcher`] does.
/// A small choice of one (Fields / JSON), drawn like `view_switcher`. The kit's own
/// segmented tabs draw the chosen one darker than its track in dark mode. Its unstyled
/// ones, used here, still give the arrow keys, Enter and Tab.
pub fn small_switcher(id: &'static str, labels: &[&'static str], chosen: usize, text_xs: bool, pick: impl Fn(&usize, &mut Window, &mut App) + 'static, cx: &App) -> base::Tabs {
    let (fg, muted, ring) = (cx.theme().foreground, cx.theme().muted_foreground, cx.theme().ring);
    let (track, raised) = segment_colors();
    let pick = std::rc::Rc::new(pick);
    base::Tabs::new(id)
        .flex()
        .flex_none()
        .items_center()
        .p(px(2.))
        .gap(px(2.))
        .rounded(RADIUS)
        .bg(track)
        .children(labels.iter().enumerate().map(|(ix, label)| {
            let on = ix == chosen;
            let pick = pick.clone();
            base::Tab::new(ix)
                .selected(on)
                .accessibility_label(*label)
                .flex_none()
                .h(if text_xs { rems(1.) } else { rems(1.25) })
                .px_2()
                .rounded(RADIUS_SMALL)
                .map(|t| if text_xs { t.text_xs() } else { t.text_sm() })
                .whitespace_nowrap()
                .text_color(if on { fg } else { muted })
                .when(on, |t| t.bg(raised).shadow_xs())
                .when(!on, |t| t.hover(|s| s.text_color(fg)))
                .focus_visible(|s| s.shadow(vec![BoxShadow { color: ring, offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: true }]))
                .child(*label)
                .on_click(move |_, window, cx| pick(&ix, window, cx))
        }))
}

pub type PickFn = std::rc::Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A row of views where exactly one is chosen (Content / Structure / DDL): a macOS
/// segmented control, grey track with the chosen view raised in white.
pub fn view_switcher(labels: &[&'static str], hints: &[&'static str], chosen: usize, pick: PickFn, cx: &App) -> AnyElement {
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let (track, raised) = segment_colors();
    h_flex()
        .p(px(3.))
        .gap(px(2.))
        .rounded(RADIUS)
        .bg(track)
        .children(labels.iter().enumerate().map(|(ix, label)| {
            let on = ix == chosen;
            let pick = pick.clone();
            div()
                .id(("view", ix))
                .px_3()
                .py(px(3.))
                .rounded(RADIUS_SMALL)
                .when(on, |d| d.bg(raised).shadow_xs().text_color(fg).font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.text_color(muted).hover(|s| s.text_color(fg)))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_1()
                .child(*label)
                .children(hints.get(ix).and_then(|k| hint(k, cx)))
                .on_click(move |_, window, cx| pick(ix, window, cx))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Value, fitted_width, json_entry_range, json_object, json_string, json_value};
    use gpui_kit::px;

    #[test]
    fn finds_a_json_entry_including_a_value_over_several_lines() {
        let text = json_object(&[
            ("id".into(), "1".into()),
            ("meta".into(), "{\n    \"a\": 1,\n    \"b\": 2\n  }".into()),
            ("name".into(), "\"x\"".into()),
        ]);
        let entry = |k: &str| json_entry_range(&text, k).map(|r| &text[r]);
        assert_eq!(entry("id"), Some("  \"id\": 1"));
        assert_eq!(entry("meta"), Some("  \"meta\": {\n    \"a\": 1,\n    \"b\": 2\n  }"));
        assert_eq!(entry("name"), Some("  \"name\": \"x\""));
        assert_eq!(entry("a"), None);
    }

    #[test]
    fn columns_fit_their_values_within_limits() {
        use db::TypeClass;
        // Short values: as narrow as the header's name allows.
        let status = fitted_width(TypeClass::Text, "status", 7);
        assert!(f32::from(status) < 100., "{status:?}");
        assert!(fitted_width(TypeClass::Text, "a_very_long_column_name", 2) > fitted_width(TypeClass::Text, "x", 2));
        // Long text stops at the cap; the record view shows the rest.
        assert_eq!(fitted_width(TypeClass::Text, "body", 300), px(320.));
    }

    #[test]
    fn columns_order_alphabetically_or_by_table() {
        let names = ["id", "Status", "created_at", "amount"];
        let mut ix = vec![0, 1, 2, 3];
        super::order_columns(&mut ix, &names, true);
        assert_eq!(ix, [3, 2, 0, 1]);
        super::order_columns(&mut ix, &names, false);
        assert_eq!(ix, [0, 1, 2, 3]);
    }

    #[test]
    fn json_keeps_types_and_escapes() {
        assert_eq!(json_string("a\"b\n"), "\"a\\\"b\\n\"");
        assert_eq!(json_value(&Value::Null), "null");
        assert_eq!(json_value(&Value::Int(3)), "3");
        assert_eq!(json_value(&Value::Text("12.30".into())), "\"12.30\"", "exact numerics stay strings");
        assert_eq!(
            json_object(&[("id".into(), "1".into()), ("note".into(), "null".into())]),
            "{\n  \"id\": 1,\n  \"note\": null\n}"
        );
    }
}

#[cfg(test)]
mod window_state_tests {
    use super::{bounds_from_json, bounds_to_json};
    use gpui_kit::{Bounds, WindowBounds, point, px, size};

    #[test]
    fn window_state_round_trips() {
        let b = Bounds::new(point(px(40.), px(60.)), size(px(1500.), px(900.)));
        for wb in [WindowBounds::Windowed(b), WindowBounds::Maximized(b), WindowBounds::Fullscreen(b)] {
            assert_eq!(bounds_from_json(&bounds_to_json(wb)), Some(wb));
        }
    }

    #[test]
    fn unusable_saved_state_is_ignored() {
        assert_eq!(bounds_from_json(&serde_json::json!({ "state": "windowed", "x": 0, "y": 0, "w": 50, "h": 50 })), None);
        assert_eq!(bounds_from_json(&serde_json::json!({ "x": 0 })), None);
    }
}

/// Keep `flag` (a field of the view) in step with whether `editor`'s search bar
/// is open, re-rendering the view only when that changes.
pub fn watch_search<V: 'static>(
    editor: &Entity<gpui_kit::component::input::EditorState>,
    flag: fn(&mut V) -> &mut bool,
    cx: &mut Context<V>,
) -> Subscription {
    cx.observe(editor, move |this, editor, cx| {
        let open = editor.read(cx).search_session().open;
        let field = flag(this);
        if *field != open {
            *field = open;
            cx.notify();
        }
    })
}

/// The text size (⌘+, ⌘−, ⌘0): the base font size in points, kept in the prefs.
/// Rows per table: all (more as you scroll) or a page of this many. Picked
/// under a table, and kept for the tables opened after it.
pub const ROW_LIMIT: &str = "row_limit";
pub const ROW_LIMITS: [Option<u64>; 5] = [None, Some(100), Some(500), Some(1000), Some(5000)];

pub fn default_row_limit(cx: &mut App) -> Option<u64> {
    pref_text(ROW_LIMIT, "all", cx).parse().ok()
}

pub fn set_default_row_limit(limit: Option<u64>, cx: &mut App) {
    set_pref_text(ROW_LIMIT, limit.map_or("all".into(), |n| n.to_string()), cx);
}

/// What went wrong, where something else would have been: the message, what may help, and
/// what to do about it.
pub fn error_box(message: impl Into<SharedString>, hint: Option<String>, action: Option<gpui_kit::component::button::Button>, cx: &App) -> Div {
    use gpui_kit::component::Sizable as _;
    let theme = cx.theme();
    h_flex()
        .w_full()
        .max_w(px(680.))
        .items_start()
        .gap_2p5()
        .p_3()
        .rounded(RADIUS)
        .border_1()
        .border_color(theme.danger.opacity(0.22))
        .bg(theme.danger.opacity(0.06))
        // As high as a line of the message, so it sits in the middle of the first.
        .child(h_flex().flex_none().h(rems(1.25)).child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::CircleX).small().text_color(theme.danger)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .text_sm()
                .line_height(rems(1.25))
                .child(div().text_color(theme.foreground).child(message.into()))
                .children(hint.map(|h| div().text_color(theme.muted_foreground).child(h)))
                .children(action.map(|b| h_flex().pt_2().child(b))),
        )
}

/// The bar at the top of a panel that opens from a button.
pub fn panel_head(cx: &App) -> Div {
    h_flex().gap_2().px_2().py_2().border_b_1().border_color(cx.theme().border).rounded_t(RADIUS_PANEL).bg(dialog_tint(cx))
}

/// The bar at the bottom of one.
pub fn panel_foot(cx: &App) -> Div {
    h_flex().gap_1().px_2().py_1p5().border_t_1().border_color(cx.theme().border).rounded_b(RADIUS_PANEL).bg(dialog_tint(cx))
}

/// The space around what a dialog says.
const DIALOG_PAD: Pixels = px(20.);

/// What every dialog has: room around it, and in dark a grey lighter than the window.
pub fn dialog_style<D: Styled>(dialog: D, cx: &App) -> D {
    dialog.p(DIALOG_PAD).bg(cx.theme().popover)
}

/// The tint of a dialog's button bar, a table's heading and a value's box.
fn dialog_tint(cx: &App) -> Hsla {
    cx.theme().foreground.opacity(0.035)
}

/// The bar with a dialog's buttons. The first child is at the right, and has the
/// keyboard. After a [`dialog_gap`], they are at the left.
pub fn dialog_buttons(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .flex_row_reverse()
        .gap_2()
        .mx(-DIALOG_PAD)
        .mb(-DIALOG_PAD)
        .px(DIALOG_PAD)
        .py_3()
        .border_t_1()
        .border_color(theme.border)
        .rounded_b(RADIUS_PANEL)
        .bg(dialog_tint(cx))
}

/// Keeps the button that loses something away from the others, as macOS does.
pub fn dialog_gap() -> Div {
    div().flex_1()
}

/// A button of a dialog.
pub fn dialog_button(id: &'static str, label: impl Into<SharedString>) -> gpui_kit::component::button::Button {
    gpui_kit::component::button::Button::new(id).label(label).h(rems(1.75)).px_3().text_sm()
}

/// The outline around a list or a table in a dialog.
pub fn dialog_box(cx: &App) -> Div {
    v_flex().mt_2().border_1().border_color(cx.theme().border).rounded(RADIUS).text_sm().text_color(cx.theme().foreground)
}

/// One thing a question is about: "#3 total", 98, 9.
#[derive(Clone)]
pub struct AskLine {
    /// The colour of the change, as in the list of changes.
    pub mark: Option<Hsla>,
    pub what: String,
    pub was: Option<String>,
    pub now: String,
}

/// Those things in a list, the values at the right. `more`: how many aren't shown.
pub fn ask_lines(lines: &[AskLine], more: usize, cx: &App) -> Div {
    let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
    let row = move |i: usize| h_flex().gap_2().px_3().py_1p5().when(i > 0, |d| d.border_t_1().border_color(border));
    dialog_box(cx)
        .children(lines.iter().enumerate().map(|(i, line)| {
            let changed = line.was.is_some();
            row(i)
                .children(line.mark.map(swatch))
                .child(div().flex_1().min_w_0().truncate().child(line.what.clone()))
                .children(line.was.clone().map(|was| div().flex_none().max_w(px(130.)).truncate().text_color(muted).child(was)))
                .when(changed, |d| d.child(div().flex_none().text_color(muted).child("→")))
                .child(div().flex_none().max_w(px(if changed { 130. } else { 300. })).truncate().map(|d| if changed { d.font_weight(FontWeight::MEDIUM) } else { d.text_color(muted) }).child(line.now.clone()))
        }))
        .when(more > 0, |d| d.child(row(1).text_color(muted).child(format!("And {} more", crate::save_export::group_thousands(more)))))
}

/// The heading of a table in a dialog.
pub fn dialog_table_head(cx: &App) -> Div {
    h_flex().text_xs().text_color(cx.theme().muted_foreground).bg(dialog_tint(cx)).rounded_t(RADIUS)
}

/// Space on a cell: its whole value in a dialog, JSON laid out, NULL in italics. `of`:
/// which row it is in. Copy takes the value as it is stored.
pub fn quick_look(title: SharedString, of: SharedString, value: Option<String>, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::{Sizable as _, button::{Button, ButtonVariants as _}};
    let null = value.is_none();
    let stored = value.clone();
    let text = match value {
        Some(t) => serde_json::from_str::<serde_json::Value>(&t)
            .ok()
            .filter(|v| v.is_object() || v.is_array())
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or(t),
        None => "NULL".to_string(),
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let (muted, mono) = (cx.theme().muted_foreground, cx.theme().mono_font_family.clone());
        let (border, tint) = (cx.theme().border, dialog_tint(cx));
        dialog_style(dialog, cx)
            .width(px(640.))
            .centered()
            .overlay_closable(true)
            .title(
                h_flex()
                    .gap_2()
                    .child(div().min_w_0().truncate().child(title.clone()))
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::NORMAL).text_color(muted).child(of.clone()))
                    .children(stored.clone().map(|value| {
                        Button::new("copy-value").small().ghost().icon(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Copy)).label("Copy").on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                            notify_ok("Copied value", window, cx);
                        })
                    }))
                    // Our own ×: the kit's sits higher than this line.
                    .child(Button::new("close-value").small().ghost().icon(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Close)).accessibility_label("Close").on_click(|_, window, cx| window.close_dialog(cx))),
            )
            .close_button(false)
            .child(div().id("quick-look").mt_1().px_3().py_2p5().border_1().border_color(border).rounded(RADIUS).bg(tint).max_h(px(440.)).overflow_y_scroll().font_family(mono).text_sm().when(null, |d| d.italic().text_color(muted)).child(text.clone()))
    });
}

const TEXT_SIZE: &str = "text_size";
const TEXT_SIZES: [f32; 9] = [12., 13., 14., 15., 16., 17., 18., 20., 22.];
const DEFAULT_TEXT_SIZE: f32 = 16.;

/// Set the theme's font sizes from the prefs (everything sized in rems follows).
pub fn apply_text_size(cx: &mut App) {
    let size = pref_text(TEXT_SIZE, "16", cx).parse::<f32>().unwrap_or(DEFAULT_TEXT_SIZE);
    gpui_kit::component::Theme::global_mut(cx).font_size = px(size);
    gpui_kit::component::Theme::global_mut(cx).mono_font_size = px(size * 13. / 16.);
    cx.refresh_windows();
}

/// A size bigger (`step` 1), smaller (-1), or back to the default (0).
pub fn step_text_size(step: i32, cx: &mut App) {
    let now = pref_text(TEXT_SIZE, "16", cx).parse::<f32>().unwrap_or(DEFAULT_TEXT_SIZE);
    let at = TEXT_SIZES.iter().position(|s| *s >= now).unwrap_or(4) as i32;
    let next = match step {
        0 => DEFAULT_TEXT_SIZE,
        s => TEXT_SIZES[(at + s).clamp(0, TEXT_SIZES.len() as i32 - 1) as usize],
    };
    set_pref_text(TEXT_SIZE, next.to_string(), cx);
    apply_text_size(cx);
}

/// Shortcut hints: hold ⌘ on its own for a moment and small key badges show on the
/// panes and buttons they reach (as on iPad). Any key, or letting go, hides them.
#[derive(Default)]
struct Hints {
    shown: bool,
    /// Bumped by every change, so a pending timer knows it's stale.
    generation: u64,
}
impl Global for Hints {}

const HINT_DELAY: std::time::Duration = std::time::Duration::from_millis(700);

pub fn hints_shown(cx: &App) -> bool {
    cx.try_global::<Hints>().is_some_and(|h| h.shown) || crate::dev_var_os("LIVINGSTONE_HINTS").is_some()
}

/// For a window's root `on_modifiers_changed`.
pub fn hints_on_modifiers(ev: &ModifiersChangedEvent, _: &mut Window, cx: &mut App) {
    let m = ev.modifiers;
    let cmd_alone = m.platform && !m.shift && !m.alt && !m.control && !m.function;
    let hints = cx.default_global::<Hints>();
    hints.generation += 1;
    let generation = hints.generation;
    if !cmd_alone {
        return hide_hints(cx);
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(HINT_DELAY).await;
        // Letting go isn't always reported: not after ⌘Tab, nor to a dialog or a menu.
        // So look at the key itself for as long as the hints show.
        loop {
            let go_on = cx.update(|cx| {
                if cx.default_global::<Hints>().generation != generation {
                    return false;
                }
                if !cmd_held(cx) {
                    hide_hints(cx);
                    return false;
                }
                if !std::mem::replace(&mut cx.default_global::<Hints>().shown, true) {
                    cx.refresh_windows();
                }
                true
            });
            if !go_on {
                return;
            }
            cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
        }
    })
    .detach();
}

/// Whether ⌘ is down right now, with the app in front.
#[cfg(target_os = "macos")]
fn cmd_held(cx: &App) -> bool {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags};
    cx.active_window().is_some() && NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Command)
}
#[cfg(not(target_os = "macos"))]
fn cmd_held(_: &App) -> bool {
    true
}

/// For a window's root `capture_key_down`: a key with ⌘ held is a shortcut, not a
/// look at the hints.
pub fn hide_hints(cx: &mut App) {
    let hints = cx.default_global::<Hints>();
    hints.generation += 1;
    if std::mem::take(&mut hints.shown) {
        cx.refresh_windows();
    }
}

/// A key badge, while the hints show.
pub fn hint(keys: &str, cx: &App) -> Option<Div> {
    hints_shown(cx).then(|| {
        let theme = cx.theme();
        // Amber, so the badges stand out from the blue and grey UI.
        div()
            .flex_none()
            .px(px(4.))
            .py(px(1.))
            .rounded(RADIUS_SMALL)
            .bg(gpui_kit::rgb(0xFDE68A))
            .border_1()
            .border_color(gpui_kit::rgb(0xF5C542))
            .font_family(theme.mono_font_family.clone())
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(px(14.))
            .text_color(gpui_kit::rgb(0x5C3B00))
            .child(keys.to_string())
    })
}

/// `el` with its key badge over its bottom right corner, while the hints show.
pub fn with_hint(el: impl IntoElement, keys: &str, cx: &App) -> Div {
    div().relative().flex_none().child(el).children(hint(keys, cx).map(|b| div().absolute().right(px(-6.)).bottom(px(-8.)).child(b)))
}
