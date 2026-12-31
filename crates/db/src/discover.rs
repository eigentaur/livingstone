//! What there is to go through, for the connection form's menus: the hosts named in
//! the SSH config and kubectl's contexts. Read on this Mac only, nothing is contacted.

use std::path::{Path, PathBuf};

/// The hosts `~/.ssh/config` names (patterns like `*.internal` left out), in order.
pub fn ssh_hosts() -> Vec<String> {
    let Some(dir) = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh")) else { return Vec::new() };
    let mut out = Vec::new();
    collect(&dir.join("config"), &dir, 0, &mut out);
    out
}

fn collect(file: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(file) else { return };
    for line in text.lines() {
        let line = line.trim();
        // "Host a b", "Host=a", "host a"
        let Some((key, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else { continue };
        let words = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=').split_whitespace().map(|w| w.trim_matches('"'));
        if key.eq_ignore_ascii_case("host") {
            for name in words.take_while(|w| !w.starts_with('#')) {
                if !name.contains(['*', '?', '!']) && !out.iter().any(|o| o == name) {
                    out.push(name.to_owned());
                }
            }
        } else if key.eq_ignore_ascii_case("include") && depth < 4 {
            for path in words.flat_map(|w| expand(w, dir)) {
                collect(&path, dir, depth + 1, out);
            }
        }
    }
}

/// An Include's files: `~` and relative paths as ssh takes them, `*` in the file name.
fn expand(word: &str, dir: &Path) -> Vec<PathBuf> {
    let path = match word.strip_prefix("~/") {
        Some(rest) => dir.parent().unwrap_or(dir).join(rest),
        None => dir.join(word),
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()).filter(|n| n.contains('*')) else { return vec![path] };
    let (head, tail) = name.split_once('*').unwrap_or((name, ""));
    let mut found: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap_or(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.len() >= head.len() + tail.len() && n.starts_with(head) && n.ends_with(tail)))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// kubectl's contexts, the current one first. Empty without kubectl. Blocking (it
/// starts the login shell, for its PATH).
pub fn kube_contexts() -> Vec<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let out = std::process::Command::new(shell)
        .args(["-l", "-c", "kubectl config current-context; echo; kubectl config get-contexts -o name"])
        .env("PATH", crate::tunnel::fallback_path())
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut names: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains(char::is_whitespace)) {
        if !names.iter().any(|n| n == line) {
            names.push(line.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_come_from_the_config_and_what_it_includes() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".ssh");
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(dir.join("config"), "Include conf.d/*.conf\nHost bastion  db-1 # jump\n  HostName 10.0.0.1\nhost=eq\nHost *.internal !x *\n\tUser me\nHost bastion\n").unwrap();
        std::fs::write(dir.join("conf.d/work.conf"), "Host \"work\"\n").unwrap();
        std::fs::write(dir.join("conf.d/ignored.txt"), "Host no\n").unwrap();
        let mut out = Vec::new();
        collect(&dir.join("config"), &dir, 0, &mut out);
        assert_eq!(out, ["work", "bastion", "db-1", "eq"]);
    }
}
