//! App assets: GPUI Kit's default icon set, plus Lucide icons it lacks (ISC
//! licence), inlined: `arrow-up-right` (↗, the foreign-key link) and `eject`
//! (disconnect), `table`, `command`, `folder`, `folder-plus`, `database`, `lock` and
//! `pin` (tilted like a pushpin, outlined and filled), `history`, and the kit's
//! `undo-2` and `redo-2`.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub const LINK_ICON: &str = "icons/arrow-up-right.svg";

const ARROW_UP_RIGHT: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M7 7h10v10"/><path d="M7 17 17 7"/></svg>"#;

pub const EJECT_ICON: &str = "icons/eject.svg";
pub const FOLDER_ICON: &str = "icons/folder.svg";
pub const FOLDER_PLUS_ICON: &str = "icons/folder-plus.svg";
pub const DATABASE_ICON: &str = "icons/database.svg";
pub const LOCK_ICON: &str = "icons/lock.svg";
pub const PIN_ICON: &str = "icons/pin.svg";
pub const PIN_FILLED_ICON: &str = "icons/pin-filled.svg";
/// The kit's `panel-left` and `panel-right` with that side filled in: the panel is open.
pub const PANEL_LEFT_OPEN_ICON: &str = "icons/panel-left-filled.svg";
pub const PANEL_RIGHT_OPEN_ICON: &str = "icons/panel-right-filled.svg";
const PANEL_LEFT_OPEN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 3v18H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z" fill="currentColor" fill-opacity=".55" stroke="none"/><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/></svg>"#;
const PANEL_RIGHT_OPEN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4z" fill="currentColor" fill-opacity=".55" stroke="none"/><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/></svg>"#;
/// A half-filled circle: light or dark as the Mac is.
pub const CONTRAST_ICON: &str = "icons/contrast.svg";
const CONTRAST: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7a5 5 0 0 1 0 10z" fill="currentColor"/></svg>"#;
pub const TABLE_ICON: &str = "icons/table.svg";
const TABLE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v18"/><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 9h18"/><path d="M3 15h18"/></svg>"#;
pub const COMMAND_ICON: &str = "icons/command.svg";
const COMMAND: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3"/></svg>"#;
pub const HISTORY_ICON: &str = "icons/history.svg";
const HISTORY: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></svg>"#;

// Lucide "pin", tilted 45°.
const PIN_BODY: &str = r#"<path d="M12 17v5"/><path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>"#;

fn pin_svg(fill: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="{fill}" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><g transform="rotate(45 12 12)">{PIN_BODY}</g></svg>"#
    )
}

// Lucide "database" and "lock".
const DATABASE: &str = r#"<svg
  xmlns="http://www.w3.org/2000/svg"
  width="24"
  height="24"
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="2"
  stroke-linecap="round"
  stroke-linejoin="round"
>
  <ellipse cx="12" cy="5" rx="9" ry="3" />
  <path d="M3 5V19A9 3 0 0 0 21 19V5" />
  <path d="M3 12A9 3 0 0 0 21 12" />
</svg>"#;
const LOCK: &str = r#"<svg
  xmlns="http://www.w3.org/2000/svg"
  width="24"
  height="24"
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="2"
  stroke-linecap="round"
  stroke-linejoin="round"
>
  <rect width="18" height="11" x="3" y="11" rx="2" ry="2" />
  <path d="M7 11V7a5 5 0 0 1 10 0v4" />
</svg>"#;

// Lucide "folder" and "folder-plus".
const FOLDER: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg>"#;
const FOLDER_PLUS: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 10v6"/><path d="M9 13h6"/><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg>"#;

const EJECT: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 13a1 1 0 0 1-.72-1.695l7.257-7.668a2 2 0 0 1 2.926 0l7.256 7.668A1 1 0 0 1 20 13z"/><rect x="3" y="17" width="18" height="4" rx="1"/></svg>"#;

pub struct Assets;

/// The kit's own icons: built in, or in the browser fetched from ./assets/icons.
#[cfg(not(target_family = "wasm"))]
fn kit() -> &'static gpui_kit::assets::Assets {
    &gpui_kit::assets::Assets
}

#[cfg(target_family = "wasm")]
fn kit() -> &'static gpui_kit::assets::Assets {
    static KIT: std::sync::OnceLock<gpui_kit::assets::Assets> = std::sync::OnceLock::new();
    KIT.get_or_init(gpui_kit::assets::Assets::default)
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LINK_ICON {
            return Ok(Some(Cow::Borrowed(ARROW_UP_RIGHT.as_bytes())));
        }
        if path == EJECT_ICON {
            return Ok(Some(Cow::Borrowed(EJECT.as_bytes())));
        }
        if path == FOLDER_ICON {
            return Ok(Some(Cow::Borrowed(FOLDER.as_bytes())));
        }
        if path == FOLDER_PLUS_ICON {
            return Ok(Some(Cow::Borrowed(FOLDER_PLUS.as_bytes())));
        }
        if path == DATABASE_ICON {
            return Ok(Some(Cow::Borrowed(DATABASE.as_bytes())));
        }
        if path == LOCK_ICON {
            return Ok(Some(Cow::Borrowed(LOCK.as_bytes())));
        }
        if path == PANEL_LEFT_OPEN_ICON {
            return Ok(Some(Cow::Borrowed(PANEL_LEFT_OPEN.as_bytes())));
        }
        if path == PANEL_RIGHT_OPEN_ICON {
            return Ok(Some(Cow::Borrowed(PANEL_RIGHT_OPEN.as_bytes())));
        }
        if path == CONTRAST_ICON {
            return Ok(Some(Cow::Borrowed(CONTRAST.as_bytes())));
        }
        if path == TABLE_ICON {
            return Ok(Some(Cow::Borrowed(TABLE.as_bytes())));
        }
        if path == COMMAND_ICON {
            return Ok(Some(Cow::Borrowed(COMMAND.as_bytes())));
        }
        if path == HISTORY_ICON {
            return Ok(Some(Cow::Borrowed(HISTORY.as_bytes())));
        }
        if path == PIN_ICON {
            return Ok(Some(Cow::Owned(pin_svg("none").into_bytes())));
        }
        if path == PIN_FILLED_ICON {
            return Ok(Some(Cow::Owned(pin_svg("currentColor").into_bytes())));
        }
        #[cfg(target_family = "wasm")]
        if let Some(svg) = crate::web::icon(path) {
            return Ok(Some(Cow::Borrowed(svg)));
        }
        kit().load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = kit().list(path)?;
        for icon in [LINK_ICON, EJECT_ICON, FOLDER_ICON, FOLDER_PLUS_ICON, DATABASE_ICON, LOCK_ICON, PIN_ICON, PIN_FILLED_ICON, PANEL_LEFT_OPEN_ICON, PANEL_RIGHT_OPEN_ICON, CONTRAST_ICON, HISTORY_ICON, TABLE_ICON, COMMAND_ICON] {
            if icon.starts_with(path) {
                all.push(icon.into());
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::Assets;
    use gpui_kit::AssetSource;

    /// A missing icon draws nothing and says nothing.
    #[test]
    fn every_icon_the_app_names_is_there() {
        let mut missing = Vec::new();
        for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().flatten() {
            let text = std::fs::read_to_string(file.path()).unwrap_or_default();
            for path in text.split('"').filter(|s| s.starts_with("icons/") && s.ends_with(".svg")) {
                // The browser demo's own buttons: crates/app/build.rs builds those icons in.
                let web_only = path.starts_with("icons/keyboard");
                if !web_only && !matches!(Assets.load(path), Ok(Some(_))) {
                    missing.push(path.to_string());
                }
            }
        }
        assert!(missing.is_empty(), "no such icon: {missing:?}");
    }
}
