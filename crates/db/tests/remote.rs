//! SQLite on a server, with a stand-in `ssh` that runs the command here: the script, the
//! copy and the messages are the real ones. Needs `sqlite3`, which macOS has.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use db::{ConnectionId, ConnectionProfile, ErrorKind, ExecOptions, PasswordSource, SqliteTarget, StatementResult, Target};
use futures_executor::block_on;

mod support;
use support::fake_ssh;

fn profile(path: &Path) -> ConnectionProfile {
    writable(path, false)
}

fn writable(path: &Path, writes: bool) -> ConnectionProfile {
    let target = Target::Sqlite(SqliteTarget { path: path.into(), server: Some("mini".into()) });
    ConnectionProfile { id: ConnectionId::new(), name: "bills".into(), read_only: !writes, last_used: None, agents: false, target }
}

/// The first value of the last statement's result.
fn first(output: db::ScriptOutput) -> String {
    match output.statements.into_iter().last().unwrap().result {
        Ok(StatementResult::Rows { rows, .. }) => rows.rows[0][0].to_text().unwrap(),
        other => panic!("{other:?}"),
    }
}

/// Two connections to one server, and a program there that changes things too.
fn changes_go_to_the_server(dir: &Path) {
    let path = dir.join("live.db");
    let live = rusqlite::Connection::open(&path).unwrap();
    live.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t(n INTEGER PRIMARY KEY, s TEXT, r REAL, x); CREATE TABLE child(id INTEGER PRIMARY KEY, t REFERENCES t(n) ON DELETE CASCADE)").unwrap();
    // What is hard to get through a text protocol whole.
    let hard = ["it's\r\na 'b'\n", "\\u0041 \u{1b}[0m \t é 🦀", ".shell touch oops", "-- no\n.quit\n;", ""];
    for (n, s) in hard.iter().enumerate() {
        live.execute("INSERT INTO t VALUES (?1, ?2, ?3, x'00ff27')", rusqlite::params![n as i64 + 1, s, [0.1 + 0.2, 1. / 3., f64::MIN_POSITIVE, -1e300, 2.][n]]).unwrap();
    }
    live.execute_batch("INSERT INTO child VALUES (1, 5), (2, 5)").unwrap();
    let there = |sql: &str| live.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
    let session = block_on(db::connect(&writable(&path, true), PasswordSource::None)).unwrap();
    let table = block_on(session.table(db::TableRef::new(None, "t"))).unwrap();
    let column = |name: &str| table.column(name).unwrap();
    let rows = |session: &db::Session| block_on(session.browse(db::BrowseQuery::new(table.clone())).page(0..50)).unwrap().rows.rows;

    // Each value is still the same to the server's sqlite3, and what is written arrives
    // as it was typed.
    let mut edits = session.editor(table.clone()).unwrap();
    let seen = rows(&session);
    for (row, text) in seen.iter().zip(hard) {
        assert_eq!(row[1].to_text().unwrap(), text);
        edits.see(row);
        let key = db::RowRef::Existing(edits.key_of(row).unwrap());
        edits.set_cell(key.clone(), column("s"), db::CellInput::Text(format!("{text}!")));
        edits.set_cell(key.clone(), column("r"), db::CellInput::Text("0.30000000000000004".into()));
        edits.set_cell(key, column("x"), db::CellInput::Null);
    }
    let report = block_on(session.commit(edits.snapshot())).unwrap().saved().unwrap();
    assert_eq!(report.updated, 5);
    for (n, text) in hard.iter().enumerate() {
        assert_eq!(there(&format!("SELECT s FROM t WHERE n = {}", n + 1)), format!("{text}!"));
    }
    assert_eq!(there("SELECT group_concat(DISTINCT r = 0.1 + 0.2) || count(x) FROM t"), "10");
    assert_eq!(rows(&session)[1][1].to_text().unwrap(), format!("{}!", hard[1]));

    // The program there changed the cell since it was seen: nothing is overwritten.
    let mut edits = session.editor(table.clone()).unwrap();
    let row = rows(&session)[0].clone();
    edits.see(&row);
    edits.set_cell(db::RowRef::Existing(edits.key_of(&row).unwrap()), column("s"), db::CellInput::Text("mine".into()));
    live.execute_batch("UPDATE t SET s = 'theirs' WHERE n = 1").unwrap();
    let db::Committed::Changed(changed) = block_on(session.commit(edits.snapshot())).unwrap() else { panic!("saved over it") };
    assert_eq!(changed[0].now.to_text().unwrap(), "theirs");
    assert_eq!(there("SELECT s FROM t WHERE n = 1"), "theirs");

    // SQL: a write and then a read of it, on two connections.
    let (one, two) = (block_on(session.console()).unwrap(), block_on(session.console()).unwrap());
    let run = |c: &db::Console, sql: &str| block_on(c.run(sql, ExecOptions::default())).unwrap();
    let out = run(&one, "DELETE FROM t WHERE n = 5; SELECT count(*) FROM child");
    assert!(matches!(out.statements[0].result, Ok(StatementResult::Affected { rows: 3 })), "{:?}", out.statements[0]);
    assert_eq!(first(run(&two, "SELECT count(*) FROM t")), "4");
    assert_eq!(first(run(&one, "WITH a(b) AS (SELECT 7) INSERT INTO t(n, s) SELECT b, 'with' FROM a RETURNING s")), "with");
    // A transaction is the server's: seen inside it, not outside, and gone with ROLLBACK.
    let out = run(&one, "BEGIN; UPDATE t SET s = 'open' WHERE n = 7");
    assert_eq!(out.tx_status, db::TxStatus::InTransaction);
    assert_eq!(first(run(&one, "SELECT s FROM t WHERE n = 7")), "open");
    let empty = run(&one, "SELECT n, s FROM t WHERE n = 99").statements.remove(0).result;
    assert!(matches!(&empty, Ok(StatementResult::Rows { rows, .. }) if rows.columns.len() == 2 && rows.rows.is_empty()), "{empty:?}");
    assert_eq!(first(run(&two, "SELECT s FROM t WHERE n = 7")), "with");
    assert_eq!(run(&one, "ROLLBACK").tx_status, db::TxStatus::Idle);
    assert_eq!(first(run(&one, "SELECT s FROM t WHERE n = 7")), "with");

    // Errors are SQLite's, and commands to sqlite3 are not SQL.
    let error = |sql: &str| run(&one, sql).statements.pop().unwrap().result.unwrap_err().message;
    assert_eq!(error("INSERT INTO t(n) VALUES (7)"), "UNIQUE constraint failed: t.n");
    assert_eq!(error("DROP TABLE nope"), "no such table: nope");
    let oops = dir.join("oops");
    for sql in [format!(".shell touch {}", oops.display()), format!("DELETE FROM t WHERE 0 AND\n.shell touch {}", oops.display())] {
        assert!(error(&sql).contains("syntax error"), "{sql}");
    }
    assert!(!oops.exists());

    let running = || {
        let found = Command::new("pgrep").args(["-f", &format!("^sqlite3 .*{}", path.display())]).output().unwrap();
        String::from_utf8_lossy(&found.stdout).lines().count()
    };
    let before = running();
    // Cancelled while the server works on it, the connection goes on with a new sqlite3.
    let reply = one.run("CREATE TABLE big AS WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g) SELECT n FROM g", ExecOptions::default());
    let cancel = reply.cancel_handle();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        cancel.cancel();
    });
    let t0 = Instant::now();
    let stopped = block_on(reply).unwrap().statements.remove(0).result.unwrap_err();
    assert_eq!(stopped.kind, ErrorKind::Cancelled, "{stopped:?}");
    assert!(t0.elapsed() < Duration::from_secs(5));
    // And nothing goes on working on the server.
    while running() >= before && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(running() < before, "sqlite3 still runs");
    assert_eq!(first(run(&one, "UPDATE t SET s = 'after' WHERE n = 7; SELECT s FROM t WHERE n = 7")), "after");
    drop((one, two, session));
}

/// One test: it sets SHELL for the whole process.
#[test]
fn a_database_on_a_server() {
    let dir = tempfile::tempdir().unwrap();
    fake_ssh(dir.path());
    let tmp = dir.path().join("tmp");

    // A program has it open, and what it wrote last is only in the -wal file.
    let path = dir.path().join("it's a db.sqlite");
    let live = rusqlite::Connection::open(&path).unwrap();
    live.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; CREATE TABLE t(n INTEGER PRIMARY KEY, s TEXT); INSERT INTO t VALUES (1, 'one')").unwrap();

    let session = block_on(db::connect(&profile(&path), PasswordSource::None)).unwrap();
    let console = block_on(session.console()).unwrap();
    let run = |sql: &str| block_on(console.run(sql, ExecOptions::default())).unwrap();
    assert_eq!(first(run("SELECT count(*) FROM t")), "1");
    let refused = run("INSERT INTO t VALUES (9, 'x')").statements.remove(0).result;
    assert!(matches!(&refused, Err(e) if e.kind == ErrorKind::ReadOnly), "{refused:?}");

    // What the program does shows at once, new tables too.
    live.execute_batch("INSERT INTO t VALUES (2, 'two'); CREATE TABLE extra(x INTEGER)").unwrap();
    assert_eq!(first(run("SELECT count(*) FROM t")), "2");
    assert_eq!(block_on(session.catalog()).unwrap()[0].relations.len(), 2);
    let rows = |out: db::ScriptOutput| match out.statements.into_iter().last().unwrap().result.unwrap() {
        StatementResult::Rows { rows, more_available } => (rows, more_available),
        other => panic!("{other:?}"),
    };
    let (extra, _) = rows(run("SELECT x FROM extra"));
    assert_eq!((extra.columns[0].class, extra.rows.len()), (db::TypeClass::Integer, 0));
    // A long answer is cut off, not waited for.
    let few = ExecOptions { max_rows: 3, ..ExecOptions::default() };
    let t0 = Instant::now();
    let (some, more) = rows(block_on(console.run("WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g) SELECT n, 'it''s\n' FROM g", few)).unwrap());
    assert_eq!((some.rows.len(), more, some.columns[0].name.as_str()), (3, true, "n"));
    assert!(t0.elapsed() < Duration::from_secs(5));
    // In order, with names that two columns share, and what SELECT can't be around.
    let (two, _) = rows(run("SELECT n, n FROM t ORDER BY n DESC -- all\n;"));
    assert_eq!((two.rows[0][0].to_text().unwrap().as_str(), two.columns[1].name.as_str()), ("2", "n"));
    let (plan, _) = rows(run("EXPLAIN QUERY PLAN SELECT * FROM t"));
    assert!(plan.rows[0].last().unwrap().to_text().unwrap().contains('t'), "{plan:?}");
    assert_eq!(first(run("PRAGMA user_version")), "0");
    // Of long values only the start is sent, with how long they are.
    let short = ExecOptions { cell_limit: 10, ..ExecOptions::default() };
    let (long, _) = rows(block_on(console.run("SELECT zeroblob(300000000) b, printf('%.*c', 5000, 'é') || 'é', 'tiny', NULL, 1.5, 'exactly 10' FROM t LIMIT 1", short)).unwrap());
    let lengths: Vec<_> = long.rows[0].iter().map(|v| match v {
        db::Value::Truncated(t) => t.total_len.to_string(),
        v => format!("{:?}", v.to_text()),
    }).collect();
    assert_eq!(lengths[0], "300000000");
    assert!(lengths[1].parse::<u64>().is_ok_and(|n| n >= 5000), "{lengths:?}");
    assert_eq!(lengths[2..], ["Some(\"tiny\")", "None", "Some(\"1.5\")", "Some(\"exactly 10\")"]);
    // Each value is worked out once: it and its length belong together.
    let (random, _) = rows(block_on(console.run("SELECT CASE abs(random()) % 2 WHEN 0 THEN 'text' ELSE zeroblob(20) END FROM t, t a, t b, t c, t d, t e", short)).unwrap());
    assert_eq!(random.rows.len(), 64);
    assert!(random.rows.iter().all(|r| matches!(&r[0], db::Value::Truncated(t) if t.total_len == 20) || r[0].to_text().unwrap() == "text"), "{random:?}");
    // A column that was added since shows at once.
    live.execute_batch("ALTER TABLE extra ADD COLUMN y TEXT; INSERT INTO extra VALUES (1, 'new')").unwrap();
    let (extra, _) = rows(run("SELECT * FROM extra"));
    assert_eq!((extra.columns.len(), extra.rows[0][1].to_text().unwrap().as_str()), (2, "new"));

    // It logged in once for all of this. Without that login it makes a new one.
    let logins = || std::fs::read_to_string(dir.path().join("log")).unwrap().lines().count();
    assert_eq!(logins(), 1);
    let folder = || {
        let mine = format!("livingstone-{}-", std::process::id());
        let mut all: Vec<_> = std::fs::read_dir("/tmp").unwrap().map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&mine)).collect();
        all.sort();
        all
    };
    let one = folder();
    assert_eq!(one.len(), 1);
    assert!(Command::new("pkill").args(["-f", &format!("sleep 600 {}/s", one[0].display())]).status().unwrap().success());
    assert!(Command::new("pkill").args(["-f", &format!("^sqlite3 .*{}", path.display())]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(first(run("SELECT count(*) FROM t")), "2");
    assert_eq!(logins(), 2);

    // SQL stays inside the database, also when it only reads.
    let file = dir.path().join("written");
    let refused = run(&format!("SELECT writefile('{}', 'x')", file.display())).statements.remove(0).result.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Refused, "{refused:?}");
    assert!(!file.exists());
    let sizes: std::collections::HashMap<_, _> = block_on(session.table_sizes().unwrap()).unwrap().into_iter().collect();
    assert!(sizes.is_empty() || sizes[&db::TableRef::new(None, "t")] > 0);
    drop((console, session));
    let t0 = Instant::now();
    while !folder().is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?} is still there", folder());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);

    // What goes wrong is said in words.
    let failed = |p: ConnectionProfile| block_on(db::connect(&p, PasswordSource::None)).err().unwrap().message;
    let text = dir.path().join("notes.txt");
    std::fs::write(&text, "not a database, but long enough to look like one ".repeat(100)).unwrap();
    assert!(failed(profile(&text)).contains("not a database"), "{}", failed(profile(&text)));
    assert!(failed(profile(&dir.path().join("none.db"))).starts_with("There is no file"));
    std::fs::set_permissions(&text, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    assert!(failed(profile(&text)).contains("may not read"));
    let mut nowhere = profile(&path);
    nowhere.target = Target::Sqlite(SqliteTarget { path: path.clone(), server: Some("nowhere".into()) });
    assert_eq!(failed(nowhere), "ssh failed: Could not resolve hostname nowhere");

    changes_go_to_the_server(dir.path());

    // Cancel stops it at once.
    std::fs::write(dir.path().join("slow"), "").unwrap();
    let connecting = db::connect(&profile(&path), PasswordSource::None);
    let abort = connecting.abort_handle();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        abort.abort();
    });
    let t0 = Instant::now();
    assert_eq!(block_on(connecting).err().unwrap().kind, ErrorKind::Cancelled);
    assert!(t0.elapsed() < Duration::from_secs(3));
}
