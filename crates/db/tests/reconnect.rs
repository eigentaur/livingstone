//! Losing a Postgres connection for real, directly and through a port-forward, and
//! carrying on. Needs `LIVINGSTONE_TEST_PG=host:port:user` (see engines.rs) and python3, for
//! a stand-in `kubectl` that, like the real one, takes every connection down with it.

use std::path::Path;
use std::time::{Duration, Instant};

use db::*;
use futures_executor::block_on;

/// One test at a time: the first ends every Livingstone connection on the server.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn target(reach: Option<Reach>) -> Option<PgTarget> {
    let spec = std::env::var("LIVINGSTONE_TEST_PG").ok()?;
    let mut it = spec.split(':');
    Some(PgTarget {
        host: it.next()?.into(),
        port: it.next()?.parse().ok()?,
        user: it.next()?.into(),
        database: "postgres".into(),
        ssl_mode: SslMode::Disable,
        reach,
        start_command: None,
    })
}

fn open(target: PgTarget) -> Result<Session> {
    let profile = ConnectionProfile { id: ConnectionId::new(), name: "t".into(), read_only: false, last_used: None, agents: false, target: Target::Postgres(target) };
    block_on(connect(&profile, PasswordSource::None))
}

fn run(c: &Console, sql: &str) -> Result<ScriptOutput> {
    block_on(c.run(sql, ExecOptions::default()))
}

fn first(out: &ScriptOutput) -> String {
    match &out.statements.last().unwrap().result {
        Ok(StatementResult::Rows { rows, .. }) => rows.rows[0][0].to_text().unwrap_or_default(),
        other => format!("{other:?}"),
    }
}

/// Everything a user does, with `cut` dropping the connection in between.
fn carries_on(s: &Session, table: &str, cut: impl Fn()) {
    let c = block_on(s.console()).unwrap();
    run(&c, &format!("DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id int PRIMARY KEY, a text); INSERT INTO {table} VALUES (1, 'x'), (2, 'y')")).unwrap();
    let detail = block_on(s.table(TableRef::new(Some("public"), table))).unwrap();
    let browse = s.browse(BrowseQuery::new(detail.clone()));
    assert_eq!(block_on(browse.page(0..10)).unwrap().rows.rows.len(), 2);

    // Browsing goes on, and what was edited but not saved is still there to save.
    let mut ed = s.editor(detail.clone()).unwrap();
    ed.set_cell(RowRef::Existing(RowKey(vec![Value::Int(1)])), detail.column("a").unwrap(), CellInput::Text("edited".into()));
    cut();
    assert_eq!(block_on(browse.page(0..10)).unwrap().rows.rows.len(), 2);
    cut();
    assert_eq!(block_on(s.commit(ed.snapshot())).unwrap().saved().unwrap().updated, 1);

    // A query tab: connects again and says so.
    cut();
    let out = run(&c, &format!("SELECT a FROM {table} WHERE id = 1")).unwrap();
    assert_eq!(first(&out), "edited");
    assert!(out.statements[0].notices.iter().any(|n| n.message.contains("temporary tables are gone")), "{:?}", out.statements[0].notices);

    // An open transaction is gone: said, not carried on with half of it.
    run(&c, &format!("BEGIN; DELETE FROM {table}")).unwrap();
    cut();
    let e = run(&c, &format!("DELETE FROM {table}; COMMIT")).unwrap_err();
    assert!(e.message.contains("rolled back"), "{e}");
    assert_eq!(first(&run(&c, &format!("SELECT count(*) FROM {table}")).unwrap()), "2");

    // Cut while it runs: never run again by itself.
    let slow = c.run(format!("UPDATE {table} SET a = a || '!' FROM pg_sleep(1.5) WHERE id = 2"), ExecOptions::default());
    std::thread::sleep(Duration::from_millis(400));
    cut();
    let out = block_on(slow).unwrap();
    assert!(matches!(&out.statements[0].result, Err(e) if e.kind == ErrorKind::Disconnected && e.message.contains("may or may not")), "{:?}", out.statements[0].result);
    run(&c, &format!("DROP TABLE {table}")).unwrap();
}

#[test]
fn the_server_hangs_up() {
    let _serial = serial();
    let Some(t) = target(None) else { return };
    let s = open(t.clone()).unwrap();
    let admin = open(t).unwrap();
    let killer = block_on(admin.console()).unwrap();
    let mine = first(&run(&killer, "SELECT pg_backend_pid()").unwrap());
    carries_on(&s, "reconnect_direct", || {
        run(&killer, &format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = 'Livingstone' AND pid <> {mine}")).unwrap();
        std::thread::sleep(Duration::from_millis(150));
    });
}

/// A "login shell" that finds the stand-in kubectl first.
fn fake_kubectl(dir: &Path, idle: f32) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-kubectl.py"), bin.join("kubectl")).unwrap();
    let shell = dir.join("shell");
    std::fs::write(&shell, format!("#!/bin/sh\nPATH={}:$PATH KUBE_IDLE={idle} FAKE_KUBECTL_DIR={} exec /bin/sh -c \"$3\"\n", bin.display(), dir.display())).unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: this file's port-forward test is the only one that reads or sets it.
    unsafe { std::env::set_var("SHELL", &shell) };
}

fn forwards(dir: &Path) -> Vec<(i32, String)> {
    std::fs::read_to_string(dir.join("log")).unwrap_or_default().lines().filter_map(|l| l.split_once(' ').map(|(p, a)| (p.parse().unwrap(), a.to_owned()))).collect()
}

fn signal(pid: i32, what: &str) {
    std::process::Command::new("kill").args([what, &pid.to_string()]).status().unwrap();
}

#[test]
fn a_port_forward_dies() {
    let _serial = serial();
    let kube = Reach::Kubernetes { resource: "svc/pg".into(), namespace: "data".into(), context: String::new() };
    let Some(t) = target(Some(kube)) else { return };
    let dir = tempfile::tempdir().unwrap();
    fake_kubectl(dir.path(), 0.);
    let s = open(t.clone()).unwrap();
    assert!(forwards(dir.path())[0].1.contains("--namespace=data -- svc/pg"), "{:?}", forwards(dir.path()));
    // The pod is replaced: kubectl quits, and so does every connection through it.
    carries_on(&s, "reconnect_forward", || {
        signal(forwards(dir.path()).last().unwrap().0, "-KILL");
        std::thread::sleep(Duration::from_millis(200));
    });
    assert!(forwards(dir.path()).len() >= 5);
    drop(s);

    // Dropped for being idle, with nobody looking.
    let dir = tempfile::tempdir().unwrap();
    fake_kubectl(dir.path(), 0.6);
    let s = open(t).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    block_on(s.catalog()).unwrap();
    assert_eq!(forwards(dir.path()).len(), 2);
}

/// The worst kind: the forward runs, nothing comes through, nobody hangs up. As after
/// the Mac slept. Takes a minute: `cargo test -p livingstone-db --test reconnect -- --ignored`.
#[test]
#[ignore]
fn a_forward_goes_silent() {
    let _serial = serial();
    let kube = Reach::Kubernetes { resource: "svc/pg".into(), namespace: String::new(), context: String::new() };
    let Some(t) = target(Some(kube)) else { return };
    let dir = tempfile::tempdir().unwrap();
    fake_kubectl(dir.path(), 0.);
    let s = open(t).unwrap();
    signal(forwards(dir.path())[0].0, "-STOP");
    std::thread::sleep(Duration::from_secs(50));
    let t0 = Instant::now();
    block_on(s.catalog()).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(25), "{:?}", t0.elapsed());
    assert_eq!(forwards(dir.path()).len(), 2);
}
