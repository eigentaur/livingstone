//! A stand-in `ssh` that runs the command here, for tests of SQLite on a server. What it
//! runs is real, so it needs `sqlite3`, which macOS has.

use std::path::Path;

fn executable(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Make the login shell one that finds the stand-in first. In `dir`: `log` gets a line
/// for each login, `slow` makes them wait, `tmp` is the server's temporary folder.
pub fn fake_ssh(dir: &Path) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    // As a server does: a greeting first, then the command.
    executable(
        &bin.join("ssh"),
        "#!/bin/sh\nwhile [ \"$1\" != -- ]; do case $1 in -N) login=1;; -S) socket=$2;; esac; shift; done\n[ \"$2\" = mini ] || { echo 'ssh: Could not resolve hostname nowhere' >&2; exit 255; }\n[ -f \"$FAKE_SSH/slow\" ] && sleep 30\n[ \"$login\" ] && { echo \"$2\" >> \"$FAKE_SSH/log\"; : > \"$socket\"; exec sh -c 'while :; do sleep 1; done' \"sleep 600 $socket\"; }\n[ -e \"$socket\" ] || { echo 'not logged in' >&2; exit 255; }\necho 'Welcome to mini'\nexec /bin/sh -c \"$3\"\n",
    );
    let shell = dir.join("shell");
    executable(&shell, &format!("#!/bin/sh\nexport PATH={}:$PATH FAKE_SSH={} TMPDIR={}\nexec /bin/sh -c \"$3\"\n", bin.display(), dir.display(), dir.join("tmp").display()));
    // SAFETY: called once in a test program, before anything reads it.
    unsafe { std::env::set_var("SHELL", &shell) };
}
