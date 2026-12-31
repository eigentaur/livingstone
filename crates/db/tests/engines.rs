//! End-to-end behaviour of the `db` facade against real databases.
//!
//! SQLite always runs (temp file), also as a file on a server, with a stand-in `ssh`. Postgres runs when `LIVINGSTONE_TEST_PG=host:port:user` is
//! set; each run creates and drops a fresh database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use db::*;
use futures_executor::block_on;

mod support;

struct Env {
    session: Session,
    profile: ConnectionProfile,
    dialect: Dialect,
    _guard: Option<Box<dyn std::any::Any>>,
}

fn setup_sql(dialect: Dialect) -> String {
    let (ident, bytes, ts_default, series) = match dialect {
        Dialect::Postgres => (
            "bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY",
            "bytea",
            "timestamptz NOT NULL DEFAULT now()",
            "INSERT INTO orders (customer_id, status, total, note, created_at)
             SELECT 1 + (g % 3), CASE WHEN g = 5 THEN NULL WHEN g % 10 = 0 THEN 'cancelled' ELSE 'paid' END,
                    g * 1.5, CASE WHEN g = 7 THEN repeat('x', 10000) END, timestamptz '2026-01-01' + g * interval '1 minute'
             FROM generate_series(1, 2500) g",
        ),
        Dialect::Sqlite => (
            "INTEGER PRIMARY KEY",
            "BLOB",
            "TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP",
            "WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g WHERE n < 2500)
             INSERT INTO orders (customer_id, status, total, note, created_at)
             SELECT 1 + (n % 3), CASE WHEN n = 5 THEN NULL WHEN n % 10 = 0 THEN 'cancelled' ELSE 'paid' END,
                    n * 1.5, CASE WHEN n = 7 THEN printf('%.*c', 10000, 'x') END, '2026-01-01 ' || n
             FROM g",
        ),
    };
    format!(
        "CREATE TABLE customers (id {ident}, email TEXT NOT NULL UNIQUE, name TEXT);
         CREATE TABLE orders (
            id {ident},
            customer_id BIGINT NOT NULL REFERENCES customers (id) ON DELETE RESTRICT,
            status TEXT,
            total NUMERIC(12,2) NOT NULL,
            note TEXT,
            data {bytes},
            created_at {ts_default}
         );
         CREATE INDEX orders_paid_idx ON orders (created_at) WHERE status = 'paid';
         CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
         CREATE TABLE nopk (a INTEGER, b TEXT);
         INSERT INTO customers (email, name) VALUES ('a@example.com', 'Ada'), ('b@example.com', NULL), ('c@example.com', 'Cy');
         {series};"
    )
}

fn sqlite_env(read_only: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.sqlite");
    std::fs::File::create(&path).unwrap();
    let rw = profile("t", false, Target::Sqlite(SqliteTarget { path: path.clone(), server: None }));
    let s = block_on(connect(&rw, PasswordSource::None)).unwrap();
    run_ok(&s, &setup_sql(Dialect::Sqlite));
    let profile = profile("t", read_only, Target::Sqlite(SqliteTarget { path, server: None }));
    let session = block_on(connect(&profile, PasswordSource::None)).unwrap();
    Env { session, profile, dialect: Dialect::Sqlite, _guard: Some(Box::new(dir)) }
}

/// The same database, reached as one on a server is.
fn ssh_env(read_only: bool) -> Env {
    static SSH: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| {
        let dir = tempfile::tempdir().unwrap();
        support::fake_ssh(dir.path());
        dir
    });
    std::sync::LazyLock::force(&SSH);
    let env = sqlite_env(read_only);
    let Target::Sqlite(t) = &env.profile.target else { unreachable!() };
    let profile = profile("t", read_only, Target::Sqlite(SqliteTarget { server: Some("mini".into()), ..t.clone() }));
    let session = block_on(connect(&profile, PasswordSource::None)).unwrap();
    Env { session, profile, ..env }
}

fn pg_target(database: &str) -> Option<PgTarget> {
    let spec = std::env::var("LIVINGSTONE_TEST_PG").ok()?;
    let mut it = spec.split(':');
    Some(PgTarget {
        host: it.next()?.into(),
        port: it.next()?.parse().ok()?,
        user: it.next()?.into(),
        database: database.into(),
        ssl_mode: SslMode::Disable,
        reach: None,
        start_command: None,
    })
}

struct DropDb(PgTarget, String);
impl Drop for DropDb {
    fn drop(&mut self) {
        let admin = profile("admin", false, Target::Postgres(self.0.clone()));
        if let Ok(s) = block_on(connect(&admin, PasswordSource::None)) {
            let c = block_on(s.console()).unwrap();
            let _ = block_on(c.run(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.1), ExecOptions::default()));
        }
    }
}

fn pg_env(read_only: bool) -> Option<Env> {
    let admin_t = pg_target("postgres")?;
    let name = format!("livingstone_test_{}", ConnectionId::new().0.simple());
    let admin = profile("admin", false, Target::Postgres(admin_t.clone()));
    let s = block_on(connect(&admin, PasswordSource::None)).expect("connect to LIVINGSTONE_TEST_PG");
    run_ok(&s, &format!("CREATE DATABASE {name}"));
    let guard = DropDb(admin_t, name.clone());
    let t = pg_target(&name)?;
    let rw = block_on(connect(&profile("t", false, Target::Postgres(t.clone())), PasswordSource::None)).unwrap();
    run_ok(&rw, &setup_sql(Dialect::Postgres));
    run_ok(&rw, "ANALYZE");
    drop(rw);
    let profile = profile("t", read_only, Target::Postgres(t));
    let session = block_on(connect(&profile, PasswordSource::None)).unwrap();
    Some(Env { session, profile, dialect: Dialect::Postgres, _guard: Some(Box::new(guard)) })
}

fn profile(name: &str, read_only: bool, target: Target) -> ConnectionProfile {
    ConnectionProfile { id: ConnectionId::new(), name: name.into(), read_only, last_used: None, agents: false, target }
}

fn run_ok(s: &Session, sql: &str) -> ScriptOutput {
    let c = block_on(s.console()).unwrap();
    let out = block_on(c.run(sql, ExecOptions::default())).unwrap();
    for st in &out.statements {
        if let Err(e) = &st.result {
            panic!("{} failed: {e:?}", &sql[st.span.clone()]);
        }
    }
    out
}

fn both(read_only: bool, f: impl Fn(&Env)) {
    f(&sqlite_env(read_only));
    f(&ssh_env(read_only));
    match pg_env(read_only) {
        Some(env) => f(&env),
        None => eprintln!("skipping Postgres (set LIVINGSTONE_TEST_PG=host:port:user)"),
    }
}

fn orders(env: &Env) -> TableRef {
    let schema = (env.dialect == Dialect::Postgres).then_some("public");
    TableRef::new(schema, "orders")
}

fn table(env: &Env, name: &str) -> Arc<TableDetail> {
    let schema = (env.dialect == Dialect::Postgres).then_some("public");
    block_on(env.session.table(TableRef::new(schema, name))).unwrap()
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        Value::Text(t) => t.parse().unwrap(),
        other => panic!("not an int: {other:?}"),
    }
}

#[test]
fn introspection() {
    both(false, |env| {
        let info = env.session.info();
        assert!(info.server.version.starts_with(if env.dialect == Dialect::Postgres { "PostgreSQL" } else { "SQLite" }));
        let catalog = block_on(env.session.catalog()).unwrap();
        let rels: Vec<_> = catalog[0].relations.iter().map(|r| (r.table.name.as_str(), r.kind)).collect();
        for want in [("orders", RelationKind::Table), ("customers", RelationKind::Table), ("big_orders", RelationKind::View)] {
            assert!(rels.contains(&want), "{rels:?}");
        }
        // Sizes: in the catalog (pg), or read separately because they take a scan (sqlite).
        let size = match env.session.table_sizes() {
            Some(sizes) => block_on(sizes).unwrap().into_iter().find(|(t, _)| *t == orders(env)).map(|(_, b)| b),
            None => catalog[0].relations.iter().find(|r| r.table == orders(env)).and_then(|r| r.size_bytes),
        };
        assert!(size.unwrap() > 10_000, "{size:?}");
        let o = table(env, "orders");
        assert_eq!(o.columns().len(), 7);
        assert_eq!(o.primary_key().unwrap().len(), 1);
        assert_eq!(o.column_at(o.primary_key().unwrap()[0]).name, "id");
        assert!(!o.column_at(o.column("total").unwrap()).nullable);
        assert_eq!(o.references.len(), 1);
        assert_eq!(o.references[0].to.name, "customers");
        assert_eq!(o.references[0].to_columns, ["id"]);
        assert_eq!(o.references[0].on_delete.as_deref(), Some("restrict"));
        let partial = o.indexes.iter().find(|i| i.name == "orders_paid_idx").unwrap();
        assert!(partial.predicate.as_deref().unwrap().contains("paid"), "{partial:?}");
        let c = table(env, "customers");
        assert_eq!(c.referenced_by.len(), 1);
        assert_eq!(c.referenced_by[0].from.name, "orders");
        let ddl = block_on(env.session.ddl(orders(env))).unwrap();
        assert!(ddl.contains("CREATE TABLE") && ddl.contains("orders_paid_idx"), "{ddl}");
    });
}

/// The DDL of an awkward Postgres table recreates it exactly, from nothing.
#[test]
fn pg_ddl_round_trips() {
    let Some(env) = pg_env(false) else { return eprintln!("skipping Postgres (set LIVINGSTONE_TEST_PG=host:port:user)") };
    run_ok(
        &env.session,
        r#"CREATE TYPE "tx State" AS ENUM ('new', 'it''s done');
           CREATE TYPE tag AS ENUM ('a', 'b');
           CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN new; END $$;
           CREATE TABLE "Tx" (
             id serial PRIMARY KEY, "order" int NOT NULL CHECK ("order" <> 0), state "tx State" NOT NULL DEFAULT 'new',
             tags tag[], "customerId" bigint REFERENCES customers (id) ON DELETE SET NULL ON UPDATE CASCADE,
             cents bigint GENERATED ALWAYS AS ("order" * 100) STORED, meta jsonb, "parentId" int REFERENCES "Tx" (id),
             CONSTRAINT "one Order" UNIQUE ("customerId", "order"));
           CREATE INDEX tx_meta ON "Tx" USING gin (meta);
           CREATE INDEX tx_open ON "Tx" ("order" DESC) WHERE state = 'new';
           CREATE TRIGGER touch BEFORE UPDATE ON "Tx" FOR EACH ROW EXECUTE FUNCTION touch();
           COMMENT ON TABLE "Tx" IS 'It''s a table';
           COMMENT ON COLUMN "Tx"."order" IS 'Sort';"#,
    );
    let d = table(&env, "Tx");
    assert_eq!(d.comment.as_deref(), Some("It's a table"));
    assert_eq!(d.checks.len(), 1);
    assert_eq!(d.triggers.len(), 1);
    assert!(d.indexes.iter().any(|i| i.method.as_deref() == Some("gin")));
    let fk = d.references.iter().find(|f| f.to.name == "customers").unwrap();
    assert_eq!((fk.on_delete.as_deref(), fk.on_update.as_deref()), (Some("set null"), Some("cascade")));
    let ddl = block_on(env.session.ddl(d.table.clone())).unwrap();
    assert!(ddl.contains("\n  id integer") && ddl.contains("\n  \"order\" integer"), "quoted only where needed: {ddl}");
    run_ok(&env.session, r#"DROP TABLE "Tx"; DROP TYPE "tx State", tag;"#);
    run_ok(&env.session, &ddl);
    assert_eq!(block_on(env.session.ddl(d.table.clone())).unwrap(), ddl);
    assert_eq!(*table(&env, "Tx"), *d);
}

#[test]
fn browsing_pages_filters_previews_and_cells() {
    both(false, |env| {
        let o = table(env, "orders");
        let b = env.session.browse(BrowseQuery::new(o.clone()));
        let p1 = block_on(b.page(0..1000)).unwrap();
        let p2 = block_on(b.page(1000..2000)).unwrap(); // keyset continuation
        let p3 = block_on(b.page(2400..2600)).unwrap(); // far jump, past the end
        assert_eq!((p1.rows.rows.len(), p2.rows.rows.len(), p3.rows.rows.len()), (1000, 1000, 100));
        assert_eq!(int(&p1.rows.rows[999][0]) + 1, int(&p2.rows.rows[0][0]));
        assert_eq!(int(&p3.rows.rows[99][0]), 2500);

        // large values are previewed server-side; the inspector gets the whole thing
        let note = o.column("note").unwrap();
        let row7 = &p1.rows.rows[6];
        match &row7[note.get()] {
            Value::Truncated(t) => assert_eq!(t.total_len, 10_000),
            other => panic!("expected a truncated note, got {other:?}"),
        }
        let editor = env.session.editor(o.clone()).unwrap();
        let full = block_on(env.session.cell(o.clone(), editor.key_of(row7).unwrap(), note)).unwrap();
        assert_eq!(full, Value::Text("x".repeat(10_000)));

        // NULL-aware "is not", count, descending sort
        let q = BrowseQuery::new(o.clone())
            .filter("status", FilterOp::NotEq("cancelled".into())).unwrap()
            .sort("total", SortDir::Desc).unwrap();
        let fb = env.session.browse(q);
        assert_eq!(block_on(fb.count()).unwrap(), 2250, "250 cancelled excluded, the NULL row kept");
        let top = block_on(fb.page(0..3)).unwrap();
        assert_eq!(int(&top.rows.rows[0][0]), 2499);
        let nulls = env.session.browse(BrowseQuery::new(o.clone()).filter("status", FilterOp::IsNull).unwrap());
        assert_eq!(block_on(nulls.count()).unwrap(), 1);
        let like = env.session.browse(BrowseQuery::new(table(env, "customers")).filter("email", FilterOp::StartsWith("B@".into())).unwrap());
        assert_eq!(block_on(like.count()).unwrap(), 1, "case-insensitive");
    });
}

#[test]
fn staged_edits_commit_atomically() {
    both(false, |env| {
        let o = table(env, "orders");
        let (note, status) = (o.column("note").unwrap(), o.column("status").unwrap());
        let key = |i: i64| RowKey(vec![Value::Int(i)]);
        let mut ed = env.session.editor(o.clone()).unwrap();
        ed.set_cell(RowRef::Existing(key(1)), note, CellInput::Text(String::new()));
        ed.set_cell(RowRef::Existing(key(1)), status, CellInput::Null);
        ed.delete_row(RowRef::Existing(key(2)));
        let new = ed.insert_row();
        ed.set_cell(RowRef::New(new), o.column("customer_id").unwrap(), CellInput::Text("3".into()));
        ed.set_cell(RowRef::New(new), o.column("total").unwrap(), CellInput::Text("9.50".into()));
        let batch = ed.snapshot();
        let report = block_on(env.session.commit(batch.clone())).unwrap().saved().unwrap();
        assert_eq!((report.updated, report.deleted, report.inserted), (1, 1, 1));
        ed.acknowledge(&batch);
        assert!(!ed.is_dirty());

        assert_eq!(block_on(env.session.cell(o.clone(), key(1), note)).unwrap(), Value::Text(String::new()), "empty string, not NULL");
        assert_eq!(block_on(env.session.cell(o.clone(), key(1), status)).unwrap(), Value::Null);
        assert_eq!(block_on(env.session.cell(o.clone(), key(2), note)).unwrap_err().kind, ErrorKind::Conflict, "row 2 is gone");
        let all = env.session.browse(BrowseQuery::new(o.clone()));
        assert_eq!(block_on(all.count()).unwrap(), 2500);

        // Replaying the batch: the delete now affects 0 rows → everything rolls back.
        let mut again = env.session.editor(o.clone()).unwrap();
        again.set_cell(RowRef::Existing(key(3)), note, CellInput::Text("should not stick".into()));
        again.delete_row(RowRef::Existing(key(2)));
        let refused = |ed: &TableEditor| match block_on(env.session.commit(ed.snapshot())).unwrap() {
            Committed::Refused(row, e) => (row, e.kind),
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(&again), (RowRef::Existing(key(2)), ErrorKind::Conflict));
        assert_eq!(block_on(env.session.cell(o.clone(), key(3), note)).unwrap(), Value::Null);
        assert!(again.is_dirty(), "failed commits leave edits pending");

        // A constraint violation is a SQL error, also rolled back.
        let mut bad = env.session.editor(o.clone()).unwrap();
        bad.set_cell(RowRef::Existing(key(4)), o.column("customer_id").unwrap(), CellInput::Text("999".into()));
        assert_eq!(refused(&bad), (RowRef::Existing(key(4)), ErrorKind::Sql));

        assert_eq!(env.session.editor(table(env, "nopk")).unwrap_err(), NotEditable::NoPrimaryKey);
        assert_eq!(env.session.editor(table(env, "big_orders")).unwrap_err(), NotEditable::NotATable);
    });
}

#[test]
fn rows_are_deleted_together_and_a_refusal_names_the_row() {
    both(false, |env| {
        run_ok(
            &env.session,
            "CREATE TABLE replies (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES replies (id));
             INSERT INTO replies VALUES (1, NULL), (2, 1), (3, 2), (4, NULL), (5, 4), (6, NULL), (7, 6);
             CREATE TABLE threads (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES threads (id) ON DELETE CASCADE);
             INSERT INTO threads VALUES (1, NULL), (2, 1), (3, 2), (4, NULL);
             CREATE TABLE pairs (a INTEGER, b TEXT, PRIMARY KEY (a, b));
             INSERT INTO pairs VALUES (1, 'x'), (1, 'y'), (2, 'x'), (2, 'y');
             CREATE TABLE tags (name TEXT PRIMARY KEY);
             INSERT INTO tags VALUES ('1'), ('it''s'), ('b');",
        );
        let id = |i: i64| RowKey(vec![Value::Int(i)]);
        let delete = |name: &str, keys: &[RowKey]| {
            let mut ed = env.session.editor(table(env, name)).unwrap();
            keys.iter().for_each(|k| ed.delete_row(RowRef::Existing(k.clone())));
            block_on(env.session.commit(ed.snapshot())).unwrap()
        };
        let left = |name: &str| block_on(env.session.browse(BrowseQuery::new(table(env, name))).count()).unwrap();

        // Row 4 has a reply that stays: nothing goes, and it is 4 that is named, not 1,
        // which only has to go after its replies.
        let Committed::Refused(row, e) = delete("replies", &[id(1), id(2), id(3), id(4)]) else { panic!("deleted") };
        assert_eq!((row, e.kind), (RowRef::Existing(id(4)), ErrorKind::Sql));
        assert_eq!(left("replies"), 7);
        // Someone else deleted one of them.
        let Committed::Refused(row, e) = delete("replies", &[id(3), id(99)]) else { panic!("deleted") };
        assert_eq!((row, e.kind), (RowRef::Existing(id(99)), ErrorKind::Conflict));
        assert_eq!(left("replies"), 7);
        // Rows that refer to each other go together, whichever comes first.
        assert_eq!(delete("replies", &[id(1), id(2), id(3)]).saved().unwrap().deleted, 3);
        assert_eq!(delete("replies", &[id(5), id(4)]).saved().unwrap().deleted, 2);
        assert_eq!(left("replies"), 2);
        assert_eq!(delete("threads", &[id(1), id(2), id(3)]).saved().unwrap().deleted, 3);
        assert_eq!(left("threads"), 1);

        // Exactly the pairs asked for, and keys that are text.
        let pair = |a, b: &str| RowKey(vec![Value::Int(a), Value::Text(b.into())]);
        assert_eq!(delete("pairs", &[pair(1, "x"), pair(2, "y")]).saved().unwrap().deleted, 2);
        assert_eq!(left("pairs"), 2);
        assert_eq!(delete("pairs", &[pair(1, "y"), pair(2, "x")]).saved().unwrap().deleted, 2);
        let tag = |t: &str| RowKey(vec![Value::Text(t.into())]);
        assert_eq!(delete("tags", &[tag("1"), tag("it's")]).saved().unwrap().deleted, 2);

        // More than one statement takes.
        let many: Vec<_> = (1..=2300).map(id).collect();
        assert_eq!(delete("orders", &many).saved().unwrap().deleted, 2300);
        assert_eq!(left("orders"), 200);
    });
}

#[test]
fn rows_are_changed_together_and_a_refusal_names_the_row() {
    both(false, |env| {
        run_ok(
            &env.session,
            "CREATE TABLE slots (a INTEGER, b TEXT, n INTEGER CHECK (n < 10 OR a <> 2), PRIMARY KEY (a, b));
             INSERT INTO slots VALUES (1, 'x', 1), (1, 'y', 1), (2, 'x', 1), (2, 'y', 1), (3, 'x', NULL);",
        );
        let slots = table(env, "slots");
        let n = slots.column("n").unwrap();
        let slot = |a, b: &str| RowKey(vec![Value::Int(a), Value::Text(b.into())]);
        let set = |keys: &[RowKey], to: CellInput| {
            let mut ed = env.session.editor(slots.clone()).unwrap();
            keys.iter().for_each(|k| ed.set_cell(RowRef::Existing(k.clone()), n, to.clone()));
            block_on(env.session.commit(ed.snapshot())).unwrap()
        };
        let cell = |key: RowKey| block_on(env.session.cell(slots.clone(), key, n)).unwrap();
        let text = |t: &str| CellInput::Text(t.into());

        assert_eq!(set(&[slot(1, "x"), slot(2, "y"), slot(3, "x")], text("7")).saved().unwrap().updated, 3);
        assert_eq!([cell(slot(1, "x")), cell(slot(1, "y")), cell(slot(2, "y")), cell(slot(3, "x"))].map(|v| int(&v)), [7, 1, 7, 7]);
        // The check refuses one of them: it is named, and none is changed.
        let Committed::Refused(row, e) = set(&[slot(1, "x"), slot(2, "x"), slot(3, "x")], text("50")) else { panic!("saved") };
        assert_eq!((row, e.kind), (RowRef::Existing(slot(2, "x")), ErrorKind::Sql));
        assert_eq!(int(&cell(slot(1, "x"))), 7);
        // One is gone.
        let Committed::Refused(row, e) = set(&[slot(1, "x"), slot(9, "x")], text("3")) else { panic!("saved") };
        assert_eq!((row, e.kind), (RowRef::Existing(slot(9, "x")), ErrorKind::Conflict));
        assert_eq!(int(&cell(slot(1, "x"))), 7);
        assert_eq!(set(&[slot(1, "x"), slot(1, "y")], CellInput::Null).saved().unwrap().updated, 2);
        assert_eq!(cell(slot(1, "y")), Value::Null);
    });
}

#[test]
fn sqlite_values_keep_their_type() {
    let env = sqlite_env(false);
    run_ok(
        &env.session,
        "CREATE TABLE odd (
            id INTEGER PRIMARY KEY,
            flag BOOLEAN, bit INTEGER CHECK (bit IN (0, 1)),
            free, dec DECIMAL(10,2), label TEXT,
            loose TEXT CHECK (loose IN ('a') OR length(loose) > 3), -- CHECK (label IN ('x'))
            full TEXT GENERATED ALWAYS AS (label || '!') STORED
         );
         INSERT INTO odd (id, flag, bit, free, dec, label) VALUES (1, 1, 1, 5, 1.5, 'a'), (2, 'yes', 0, '5', 2, '7'), (3, 0, 0, NULL, 3, 'c');
         CREATE TABLE untyped (k PRIMARY KEY, v);
         INSERT INTO untyped VALUES (1, 'number'), ('1', 'text'), (x'01ff', 'blob'), (2.5, 'real'), (NULL, 'null');
         CREATE TABLE strict_any (id INTEGER PRIMARY KEY, a ANY, n INTEGER) STRICT;
         INSERT INTO strict_any VALUES (1, 5, 1);
         CREATE TABLE codes (code TEXT PRIMARY KEY, n INTEGER);
         INSERT INTO codes VALUES (NULL, 1), (NULL, 2), ('a', 3), ('b', 4), ('c', 5);
         CREATE TABLE norowid (code TEXT PRIMARY KEY) WITHOUT ROWID;",
    );
    let set = |name: &str, key: Value, column: &str, to: &str| {
        let d = table(&env, name);
        let mut ed = env.session.editor(d.clone()).unwrap();
        // As the grid does: the row is there to look at.
        let rows = block_on(env.session.browse(BrowseQuery::new(d.clone())).page(0..100)).unwrap().rows.rows;
        ed.see(rows.iter().find(|r| r[0] == key).unwrap());
        ed.set_cell(RowRef::Existing(RowKey(vec![key])), d.column(column).unwrap(), CellInput::Text(to.into()));
        block_on(env.session.commit(ed.snapshot())).unwrap()
    };
    let get = |sql: &str| {
        let out = run_ok(&env.session, sql);
        let StatementResult::Rows { rows, .. } = out.statements[0].result.as_ref().unwrap() else { panic!("no rows") };
        rows.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or_else(|| "NULL".into())).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(", ")
    };

    // A number stays a number and a text a text, where SQLite takes both.
    set("odd", Value::Int(1), "free", "6").saved().unwrap();
    set("odd", Value::Int(2), "free", "6").saved().unwrap();
    set("odd", Value::Int(3), "free", "6").saved().unwrap();
    assert_eq!(get("SELECT typeof(free), free FROM odd ORDER BY id"), "integer 6, text 6, integer 6");
    set("odd", Value::Int(1), "free", "six").saved().unwrap();
    set("odd", Value::Int(1), "label", "007").saved().unwrap();
    set("odd", Value::Int(1), "dec", "2.50").saved().unwrap();
    assert_eq!(get("SELECT typeof(free), typeof(label), label, typeof(dec), dec FROM odd WHERE id = 1"), "text text 007 real 2.5");
    set("strict_any", Value::Int(1), "a", "6").saved().unwrap();
    assert_eq!(get("SELECT typeof(a), a FROM strict_any"), "integer 6");

    // A real is written as one, and stays one. A blob is written as SQL has it.
    run_ok(&env.session, "UPDATE strict_any SET a = 2.0");
    assert_eq!(get("SELECT a, x'01ff' FROM strict_any"), "2.0 X'01FF'");
    set("strict_any", Value::Int(1), "a", "3").saved().unwrap();
    assert_eq!(get("SELECT typeof(a), a FROM strict_any"), "real 3.0");

    // Copies of rows get the types of the originals.
    let d = table(&env, "strict_any");
    let a = d.column("a").unwrap();
    let mut ed = env.session.editor(d).unwrap();
    for original in [Value::Text("5".into()), Value::Int(5), Value::Real(5.0)] {
        let id = ed.insert_row();
        ed.copy_cell(id, a, CellInput::Text(original.to_text().unwrap()), Some(&original));
    }
    block_on(env.session.commit(ed.snapshot())).unwrap().saved().unwrap();
    assert_eq!(get("SELECT typeof(a), a FROM strict_any WHERE id > 1 ORDER BY id"), "text 5, integer 5, real 5.0");

    // A key without a type: 1, '1' and a blob are three rows.
    for (key, to) in [(Value::Int(1), "n"), (Value::Text("1".into()), "t"), (Value::Bytes(Bytes::Blob(vec![1, 255])), "b"), (Value::Real(2.5), "r")] {
        assert_eq!(set("untyped", key, "v", to).saved().unwrap().updated, 1);
    }
    assert_eq!(get("SELECT v FROM untyped ORDER BY typeof(k)"), "b, n, null, r, t");
    let count = |name: &str, column: &str, value: &str| {
        let q = BrowseQuery::new(table(&env, name)).filter(column, FilterOp::Eq(value.into())).unwrap();
        block_on(env.session.browse(q).count()).unwrap()
    };
    assert_eq!((count("untyped", "k", "1"), count("untyped", "k", "'1'"), count("odd", "flag", "1")), (1, 1, 1));

    // What the definition says, and no more.
    let odd = table(&env, "odd");
    let column = |name: &str| odd.column_at(odd.column(name).unwrap()).clone();
    assert_eq!(column("bit").enum_values, ["0", "1"]);
    assert_eq!((column("loose").enum_values.len(), column("label").enum_values.len()), (0, 0));
    assert!(column("full").generated() && !column("label").generated());
    assert_eq!(column("full").default.as_deref(), Some("generated always as (label || '!') stored"));

    // A primary key can hold NULLs, but not in every table. No row is skipped by paging.
    let nullable = |name: &str| table(&env, name).columns()[0].nullable;
    assert_eq!((nullable("codes"), nullable("odd"), nullable("strict_any"), nullable("norowid")), (true, false, false, false));
    for dir in [SortDir::Asc, SortDir::Desc] {
        let b = env.session.browse(BrowseQuery::new(table(&env, "codes")).sort("code", dir).unwrap());
        let mut seen: Vec<i64> = (0..5).map(|i| int(&block_on(b.page(i..i + 1)).unwrap().rows.rows[0][1])).collect();
        seen.sort();
        assert_eq!(seen, [1, 2, 3, 4, 5]);
    }
}

#[test]
fn a_commit_never_overwrites_what_the_user_has_not_seen() {
    both(false, |env| {
        let o = table(env, "orders");
        let (status, note, total) = (o.column("status").unwrap(), o.column("note").unwrap(), o.column("total").unwrap());
        let key = |i: i64| RowKey(vec![Value::Int(i)]);
        let text = |t: &str| CellInput::Text(t.into());
        let rows = block_on(env.session.browse(BrowseQuery::new(o.clone()).sort("id", SortDir::Asc).unwrap()).page(0..20)).unwrap().rows.rows;
        let row = |i: usize| &rows[i - 1];
        let other = block_on(env.session.console()).unwrap();
        let elsewhere = |sql: &str| {
            let out = block_on(other.run(sql, ExecOptions::default())).unwrap();
            out.statements[0].result.as_ref().unwrap();
        };
        let cell = |i: i64, c| block_on(env.session.cell(o.clone(), key(i), c)).unwrap();
        let edit = |i: usize, c, input| {
            let mut ed = env.session.editor(o.clone()).unwrap();
            ed.see(row(i));
            ed.set_cell(RowRef::Existing(key(i as i64)), c, input);
            ed
        };
        let commit = |ed: &TableEditor| block_on(env.session.commit(ed.snapshot())).unwrap();

        // The same cell: nothing saved, not even the other row of the batch.
        let mut ed = edit(1, status, text("mine"));
        ed.see(row(2));
        ed.set_cell(RowRef::Existing(key(2)), status, text("mine too"));
        elsewhere("UPDATE orders SET status = 'theirs' WHERE id = 1");
        let Committed::Changed(changed) = commit(&ed) else { panic!("overwritten") };
        assert_eq!(changed, [ChangedCell { row: key(1), column: status, seen: Value::Text("paid".into()), now: Value::Text("theirs".into()), yours: Some(text("mine")) }]);
        assert_eq!((cell(1, status), cell(2, status)), (Value::Text("theirs".into()), Value::Text("paid".into())));
        // The user saves over it, unless it has changed once more.
        ed.accept(&changed);
        elsewhere("UPDATE orders SET status = 'again' WHERE id = 1");
        let Committed::Changed(changed) = commit(&ed) else { panic!("overwritten") };
        ed.accept(&changed);
        assert_eq!(commit(&ed).saved().unwrap().updated, 2);
        assert_eq!(cell(1, status), Value::Text("mine".into()));

        // Another cell of the row: both changes stay.
        let ed = edit(3, status, text("mine"));
        elsewhere("UPDATE orders SET note = 'theirs' WHERE id = 3");
        assert_eq!(commit(&ed).saved().unwrap().updated, 1);
        assert_eq!((cell(3, status), cell(3, note)), (Value::Text("mine".into()), Value::Text("theirs".into())));

        // Deleting a row looks at all of it.
        let mut ed = env.session.editor(o.clone()).unwrap();
        ed.see(row(4));
        ed.delete_row(RowRef::Existing(key(4)));
        elsewhere("UPDATE orders SET total = 1000 WHERE id = 4");
        let Committed::Changed(changed) = commit(&ed) else { panic!("deleted") };
        assert_eq!((changed.len(), changed[0].column, changed[0].yours.clone()), (1, total, None));
        ed.accept(&changed);
        assert_eq!(commit(&ed).saved().unwrap().deleted, 1);

        // Untouched rows of every type raise no false alarm: NULLs, numbers, long text.
        let mut ed = env.session.editor(o.clone()).unwrap();
        for i in 5..=9 {
            ed.see(row(i));
            ed.delete_row(RowRef::Existing(key(i as i64)));
        }
        elsewhere("UPDATE orders SET note = note WHERE id = 7");
        assert_eq!(commit(&ed).saved().unwrap().deleted, 5);

        // A long value read in full is compared in full: same start, same length.
        let long = |end: &str| format!("{}{end}", "x".repeat(2000));
        elsewhere(&format!("UPDATE orders SET note = '{}' WHERE id = 10", long("a")));
        let mut full = row(10).clone();
        full[note.get()] = cell(10, note);
        let mut ed = env.session.editor(o.clone()).unwrap();
        ed.see(&full);
        ed.set_cell(RowRef::Existing(key(10)), note, text("short"));
        elsewhere(&format!("UPDATE orders SET note = '{}' WHERE id = 10", long("b")));
        let Committed::Changed(changed) = commit(&ed) else { panic!("overwritten") };
        assert_eq!(changed[0].now, Value::Text(long("b")));
        ed.accept(&changed);
        assert_eq!(commit(&ed).saved().unwrap().updated, 1);

        // The row is gone.
        let ed = edit(11, status, text("mine"));
        elsewhere("DELETE FROM orders WHERE id = 11");
        assert!(matches!(commit(&ed), Committed::Refused(RowRef::Existing(k), e) if k == key(11) && e.kind == ErrorKind::Conflict));
    });
}

#[test]
fn read_only_cannot_be_written_through() {
    both(true, |env| {
        let o = table(env, "orders");
        assert_eq!(env.session.editor(o).unwrap_err(), NotEditable::ReadOnlyConnection);
        let c = block_on(env.session.console()).unwrap();
        let out = block_on(c.run("DELETE FROM orders", ExecOptions::default())).unwrap();
        assert_eq!(out.statements[0].result.as_ref().unwrap_err().kind, ErrorKind::ReadOnly, "{:?}", out.statements[0].result);
        let sneaky = match env.dialect {
            Dialect::Postgres => "SELECT set_config('default_transaction_read_only', 'off', false); DELETE FROM orders",
            Dialect::Sqlite => "PRAGMA query_only = OFF; DELETE FROM orders",
        };
        let out = block_on(c.run(sneaky, ExecOptions::default())).unwrap();
        let last = out.statements.last().unwrap();
        assert!(last.result.is_err(), "write went through: {:?}", out.statements);
        let commit = block_on(c.run("COMMIT", ExecOptions::default())).unwrap();
        assert_eq!(commit.statements[0].result.as_ref().unwrap_err().kind, ErrorKind::Refused);
        let rows = env.session.browse(BrowseQuery::new(table(env, "orders")));
        assert_eq!(block_on(rows.count()).unwrap(), 2500);
        assert!(env.profile.read_only);
    });
}

#[test]
fn console_results_errors_and_transactions() {
    both(false, |env| {
        let c = block_on(env.session.console()).unwrap();
        let script = "SELECT 1 AS a, 'x' AS b, NULL AS c; selec 2";
        let out = block_on(c.run(script, ExecOptions::default())).unwrap();
        assert_eq!(out.statements.len(), 2);
        match &out.statements[0].result {
            Ok(StatementResult::Rows { rows, .. }) => {
                assert_eq!(rows.rows[0], vec![Value::Int(1), Value::Text("x".into()), Value::Null]);
                assert_eq!(rows.columns[1].name, "b");
            }
            other => panic!("{other:?}"),
        }
        let err = out.statements[1].result.as_ref().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Sql);
        assert_eq!(err.position, Some(script.find("selec 2").unwrap()), "{err:?}");

        // row cap
        let capped = block_on(c.run("SELECT * FROM orders", ExecOptions { max_rows: 10, cell_limit: 64 })).unwrap();
        match &capped.statements[0].result {
            Ok(StatementResult::Rows { rows, more_available }) => {
                assert_eq!(rows.rows.len(), 10);
                assert!(*more_available);
                assert!(matches!(rows.rows[6][4], Value::Truncated(_)), "{:?}", rows.rows[6][4]);
            }
            other => panic!("{other:?}"),
        }

        // manual transactions
        block_on(c.set_mode(TxMode::Manual)).unwrap();
        let out = block_on(c.run("DELETE FROM orders WHERE id > 100", ExecOptions::default())).unwrap();
        assert_eq!(out.tx_status, TxStatus::InTransaction);
        match &out.statements[0].result {
            Ok(StatementResult::Affected { rows }) => assert_eq!(*rows, 2400),
            other => panic!("{other:?}"),
        }
        let browse = env.session.browse(BrowseQuery::new(table(env, "orders")));
        assert_eq!(block_on(browse.count()).unwrap(), 2500, "uncommitted work is invisible to the browse connection");
        assert_eq!(block_on(c.end_tx(false)).unwrap(), TxStatus::Idle);
        block_on(c.set_mode(TxMode::AutoCommit)).unwrap();
        assert_eq!(block_on(browse.count()).unwrap(), 2500);
    });
}

#[test]
fn cancel_stops_a_long_query_and_the_connection_stays_usable() {
    both(false, |env| {
        let c = block_on(env.session.console()).unwrap();
        let slow = match env.dialect {
            Dialect::Postgres => "SELECT pg_sleep(30)",
            Dialect::Sqlite => "WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g) SELECT count(*) FROM g",
        };
        let reply = c.run(slow, ExecOptions::default());
        let cancel = reply.cancel_handle();
        let t0 = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        });
        let out = block_on(reply).unwrap();
        assert_eq!(out.statements[0].result.as_ref().unwrap_err().kind, ErrorKind::Cancelled);
        assert!(t0.elapsed() < Duration::from_secs(10));
        let next = block_on(c.run("SELECT 42", ExecOptions::default())).unwrap();
        assert!(next.statements[0].result.is_ok(), "{:?}", next.statements[0].result);
    });
}

#[test]
fn pg_types_and_notices() {
    let Some(env) = pg_env(false) else { return eprintln!("skipping Postgres") };
    let c = block_on(env.session.console()).unwrap();
    let out = block_on(c.run(
        "SELECT 1::int4, 2.5::float8, true, '\\xdead'::bytea, 12.30::numeric, '{1,2}'::int[], '{\"a\":1}'::jsonb, NULL::text;
         DO $$ BEGIN RAISE NOTICE 'hello'; END $$",
        ExecOptions::default(),
    ))
    .unwrap();
    match &out.statements[0].result {
        Ok(StatementResult::Rows { rows, .. }) => assert_eq!(
            rows.rows[0],
            vec![
                Value::Int(1),
                Value::Float(2.5),
                Value::Bool(true),
                Value::Bytes(Bytes::Bytea(vec![0xde, 0xad])),
                Value::Text("12.30".into()),
                Value::Text("{1,2}".into()),
                Value::Text("{\"a\": 1}".into()),
                Value::Null,
            ]
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(out.statements[1].notices.first().map(|n| n.message.as_str()), Some("hello"));
}

#[test]
fn enum_values_are_introspected() {
    both(false, |env| {
        let ddl = match env.dialect {
            Dialect::Postgres => "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
                                  CREATE DOMAIN mood_d AS mood;
                                  CREATE TABLE moods (id int PRIMARY KEY, a mood, b mood_d, c text)",
            Dialect::Sqlite => "CREATE TABLE moods (id INTEGER PRIMARY KEY, a TEXT CHECK (a IN ('sad', 'ok', 'happy')),
                                b TEXT, c TEXT, CHECK (b IN ('sad','ok','happy')))",
        };
        run_ok(&env.session, ddl);
        let t = table(env, "moods");
        let values = |name: &str| t.column_at(t.column(name).unwrap()).enum_values.clone();
        assert_eq!(values("a"), ["sad", "ok", "happy"]);
        assert_eq!(values("b"), ["sad", "ok", "happy"], "pg: through the domain; sqlite: table-level CHECK");
        assert!(values("c").is_empty());
    });
}
