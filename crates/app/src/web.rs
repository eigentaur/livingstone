//! The browser build (tools/web.sh): Livingstone opened on a demo SQLite database that is
//! built into the page. No Connections window, no Postgres, nothing saved.

use std::borrow::Cow;

use db::{ConnectionId, ConnectionProfile, PasswordSource, SqliteTarget, Target};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The demo database, chosen by tools/web.sh.
const DEMO: &[u8] = include_bytes!(env!("LIVINGSTONE_WEB_DB"));
/// Its name in SQLite's memory VFS, and in the window.
const DEMO_FILE: &str = "shop.sqlite";
/// The demo's connection (as in demo/config.toml): its saved queries and pinned
/// columns belong to this id.
const DEMO_ID: &str = "33333333-3333-4333-8333-333333333333";
/// Its saved queries, kept in memory while the page is open.
const DEMO_QUERIES: &str = include_str!("../web/saved-queries.toml");

mod icons {
    include!(concat!(env!("OUT_DIR"), "/web_icons.rs"));
}

/// A kit icon built into the page (build.rs).
pub fn icon(path: &str) -> Option<&'static [u8]> {
    icons::ICONS.iter().find(|(p, _)| *p == path).map(|(_, svg)| *svg)
}

pub fn saved_store() -> db::SavedQueryStore {
    let queries = db::SavedQueryStore::parse(DEMO_QUERIES).unwrap_or_default();
    db::SavedQueryStore::in_memory(queries)
}

/// A page has no system fonts, so the app brings its own, all SIL OFL (licences
/// beside them). Inter stands in for the Mac's SF Pro, which may not be put on the
/// web, in the weights the app draws. The kit's monospace fallbacks end at Lilex,
/// and Noto Sans Symbols 2 draws key symbols the others lack. tools/web-fonts.py
/// makes these files.
const FONTS: [&[u8]; 6] = [
    include_bytes!("../web/fonts/Inter-Regular.ttf"),
    include_bytes!("../web/fonts/Inter-Medium.ttf"),
    include_bytes!("../web/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../web/fonts/Inter-Italic.ttf"),
    include_bytes!("../web/fonts/Lilex.ttf"),
    include_bytes!("../web/fonts/NotoSansSymbols2.ttf"),
];

pub fn application() -> Application {
    platform::web_init();
    let backend = if livingstone_webgl() { web::WebBackendPreference::WebGl } else { web::WebBackendPreference::Auto };
    platform::application_with_web_backend(backend)
}

/// The kit leaves SQL out of its browser highlighting; the grammar builds fine
/// here, so register it as the kit does on the Mac.
pub fn add_sql_highlighting() {
    use gpui_kit::component::highlighter::{GrammarConfig, LanguageRegistry};
    let config = GrammarConfig::new("sql", tree_sitter_sequel::LANGUAGE.into(), vec![], tree_sitter_sequel::HIGHLIGHTS_QUERY, "", "");
    LanguageRegistry::singleton().register("sql", &config);
}

pub fn add_fonts(cx: &mut App) {
    if let Err(e) = cx.text_system().add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect()) {
        log(&format!("fonts: {e:#}"));
    }
    let theme = gpui_kit::component::Theme::global_mut(cx);
    theme.font_family = "Inter".into();
    theme.mono_font_family = "Lilex".into();
}

pub fn open_demo(cx: &mut App) {
    if let Err(e) = db::load_in_memory(DEMO_FILE, DEMO) {
        return log(&format!("demo database: {e}"));
    }
    let profile = ConnectionProfile {
        id: DEMO_ID.parse().map(ConnectionId).unwrap_or_else(|_| ConnectionId::new()),
        name: "Shop".into(),
        read_only: false,
        last_used: None,
        agents: false,
        target: Target::Sqlite(SqliteTarget { path: DEMO_FILE.into(), server: None }),
    };
    let connecting = db::connect(&profile, PasswordSource::None);
    cx.spawn(async move |cx| match connecting.await {
        Ok(session) => cx.update(|cx| crate::workspace::open(session, profile, cx)),
        Err(e) => log(&format!("demo database: {e}")),
    })
    .detach();
}

/// A query parameter of the page's URL.
pub fn url_param(name: &str) -> Option<String> {
    livingstone_param(name)
}

pub fn log(message: &str) {
    web_log(message);
}

#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn web_log(message: &str);

    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneWebGl)]
    fn livingstone_webgl() -> bool;

    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneParam)]
    fn livingstone_param(name: &str) -> Option<String>;

    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneCanFullscreen)]
    fn can_fullscreen() -> bool;
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneFullscreen)]
    fn is_fullscreen() -> bool;
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneToggleFullscreen)]
    fn toggle_fullscreen();
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneCanCaptureKeys)]
    fn can_capture_keys() -> bool;
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneKeysCaptured)]
    fn keys_captured() -> bool;
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneToggleKeys)]
    fn toggle_keys();
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneDownload)]
    fn web_download(name: &str, text: &str);
    #[wasm_bindgen(js_namespace = globalThis, js_name = livingstoneQuit)]
    fn web_quit();
}

/// Hand the browser a file to download (an export).
pub fn download(name: &str, text: &str) {
    web_download(name, text);
}

/// Close the demo: its tab if the browser lets the page close it, otherwise the
/// page says the demo has ended and offers to start it again.
pub fn quit() {
    web_quit();
}

/// The header's page buttons (index.html does the work): full screen, and whether
/// keys the browser keeps for itself, such as ⌘W and Esc, go to the app instead.
/// Browsers allow that only in full screen, so capturing them enters it.
pub fn header_buttons<V: 'static>(cx: &Context<V>) -> impl IntoElement {
    let full = is_fullscreen();
    let captured = keys_captured();
    h_flex()
        // As between the header's own buttons.
        .gap_2()
        .when(can_capture_keys(), |h| {
            h.child(
                Button::new("web-keys")
                    .small()
                    .ghost()
                    .selected(captured)
                    .icon(Icon::empty().path(if captured { "icons/keyboard.svg" } else { "icons/keyboard-off.svg" }))
                    .tooltip(if captured { "Give ⌘T, ⌘W and the like back to the browser" } else { "Let the app have ⌘T, ⌘W and the like (full screen)" })
                    .on_click(cx.listener(|_, _, _, cx| {
                        toggle_keys();
                        cx.notify();
                    })),
            )
        })
        .when(can_fullscreen(), |h| {
            h.child(
                Button::new("web-fullscreen")
                    .small()
                    .ghost()
                    .icon(Icon::empty().path(if full { "icons/minimize.svg" } else { "icons/maximize.svg" }))
                    .tooltip(if full { "Leave full screen" } else { "Full screen" })
                    .on_click(|_, _, _| toggle_fullscreen()),
            )
        })
}
