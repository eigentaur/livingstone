//! macOS: embed Info.plist into the executable's `__TEXT,__info_plist` section, so an
//! unbundled binary (`cargo run`, target/*/livingstone) reports the app's real name.
//!
//! Also stamps the build: `LIVINGSTONE_BUILD` is the commit count, the commit and
//! whether it had uncommitted changes ("12 · 7a5a5fb", "12 · 7a5a5fb modified"),
//! shown in About next to the version so a bug report names its exact build.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = format!("{}/Info.plist", std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{plist}");
    }
    // Re-stamp on a commit, a checkout or a change to any source.
    for path in ["../../.git/HEAD", "../../.git/index", "../../.git/refs", "src", "../core/src", "../db/src", "../pg/src"] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rustc-env=LIVINGSTONE_BUILD={}", build_stamp().unwrap_or_else(|| "dev".into()));
    if std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("wasm") {
        web_icons();
    }
}

/// The browser build: the kit would fetch its icons one by one; build them in
/// instead, as the Mac app has them. Its default set, plus every `icons/….svg` this
/// crate names. Writes `web_icons.rs`: a `(path, svg)` table for `web::icon`.
fn web_icons() {
    let dir = std::path::PathBuf::from(std::env::var("DEP_GPUI_KIT_DEFAULT_ICONS_ICONS_DIR").expect("gpui-kit-assets exports its icons folder"));
    let defaults = std::fs::read_to_string(dir.join("../../default-icons.txt")).unwrap_or_default();
    let mut paths: std::collections::BTreeSet<String> = defaults.lines().map(str::trim).filter(|l| l.ends_with(".svg")).map(String::from).collect();
    for entry in std::fs::read_dir("src").expect("src").flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        for (i, _) in text.match_indices("\"icons/") {
            if let Some(end) = text[i + 1..].find('"') {
                let path = &text[i + 1..i + 1 + end];
                if path.ends_with(".svg") && !path.contains(char::is_whitespace) {
                    paths.insert(path.to_string());
                }
            }
        }
    }
    let mut out = String::from("pub const ICONS: &[(&str, &[u8])] = &[\n");
    for path in &paths {
        let file = dir.join(path.trim_start_matches("icons/"));
        if file.exists() {
            out.push_str(&format!("    ({path:?}, include_bytes!({:?})),\n", file.display().to_string()));
        }
    }
    out.push_str("];\n");
    let dest = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo")).join("web_icons.rs");
    std::fs::write(dest, out).expect("write web_icons.rs");
}

fn build_stamp() -> Option<String> {
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let count = git(&["rev-list", "--count", "HEAD"])?;
    let commit = git(&["rev-parse", "--short", "HEAD"])?;
    let modified = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    Some(format!("{count} · {commit}{}", if modified { " modified" } else { "" }))
}
