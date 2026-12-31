//! What the Help menu opens in the browser. Report a Bug and Suggest an Improvement: a
//! new issue on GitHub. The forms are in `.github/ISSUE_TEMPLATE`. What a report needs
//! about the app is filled in. Nothing about connections or databases is, and nothing is
//! sent from here. Star Livingstone: the project on GitHub. Open Source Licenses: a page
//! that comes with the app.

use gpui_kit::App;

const NEW_ISSUE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new");

pub fn report_bug(cx: &mut App) {
    let version = format!("{} ({})", env!("CARGO_PKG_VERSION"), env!("LIVINGSTONE_BUILD"));
    open(issue_url("bug.yml", &[("version", &version), ("macos", &system())]), cx);
}

pub fn suggest(cx: &mut App) {
    open(issue_url("idea.yml", &[]), cx);
}

/// The project on GitHub, where the star is.
pub fn star(cx: &mut App) {
    open(env!("CARGO_PKG_REPOSITORY").into(), cx);
}

/// The page tools/licenses.py makes: in the app's Resources, or beside the demo's page. A
/// binary outside an app has none, and shows the source instead.
pub fn licenses(cx: &mut App) {
    if crate::WEB {
        return open("licenses.html".into(), cx);
    }
    let page = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/Licenses.html"))).filter(|p| p.exists());
    let url = page.map_or_else(|| env!("CARGO_PKG_REPOSITORY").to_string(), |p| format!("file://{}", encode(&p.to_string_lossy()).replace("%2F", "/")));
    open(url, cx);
}

fn open(url: String, cx: &mut App) {
    crate::trace(&format!("open {url}"));
    // Never a browser over someone's work while testing.
    if !crate::ui::background() {
        cx.open_url(&url);
    }
}

/// "Version 27.0 (Build 27A123)", or nothing in the browser.
fn system() -> String {
    #[cfg(target_os = "macos")]
    return objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersionString().to_string();
    #[cfg(not(target_os = "macos"))]
    String::new()
}

/// A new issue from a form, with some of its fields (by id) filled in. Pure.
fn issue_url(form: &str, fields: &[(&str, &str)]) -> String {
    let mut url = format!("{NEW_ISSUE}?template={form}");
    for (id, value) in fields.iter().filter(|(_, v)| !v.is_empty()) {
        url.push_str(&format!("&{id}={}", encode(value)));
    }
    url
}

/// Percent-encoded for a URL. Pure.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{NEW_ISSUE, issue_url};

    #[test]
    fn a_report_fills_in_the_form() {
        assert!(NEW_ISSUE.starts_with("https://github.com/"));
        let url = issue_url("bug.yml", &[("version", "0.1.0 (12 · ab&c)"), ("macos", "")]);
        assert_eq!(url, format!("{NEW_ISSUE}?template=bug.yml&version=0.1.0%20%2812%20%C2%B7%20ab%26c%29"));
    }
}
