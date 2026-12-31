//! The app's view of the database layer, end to end, on a throwaway SQLite file.
//! `futures::executor::block_on` stands in for GPUI's `cx.spawn`: no tokio anywhere.
//!
//!     cargo run -p livingstone-db --example walkthrough

use std::sync::Arc;

use db::*;
use futures_executor::block_on;

fn main() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("livingstone-walkthrough-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("demo.sqlite");
    std::fs::File::create(&path).expect("db file");

    // A saved connection.
    let mut config = Config::default();
    let profile = ConnectionProfile {
        id: ConnectionId::new(),
        name: "demo".into(),
        read_only: false,
        last_used: None,
        agents: false,
        target: Target::Sqlite(SqliteTarget { path, server: None }),
    };
    config.upsert_connection(profile.clone());

    let session = block_on(connect(&profile, PasswordSource::None))?;
    println!("connected: {} ({:?})", session.info().server.version, session.info().server.latency);

    // SQL editor tab: its own connection.
    let console = block_on(session.console())?;
    let out = block_on(console.run(
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT);
         INSERT INTO people (name, note) VALUES ('Ada', NULL), ('Grace', ''), ('Linus', 'kernel');",
        ExecOptions::default(),
    ))?;
    println!("ran {} statements in {:?}", out.statements.len(), out.elapsed);

    // Sidebar + structure tab.
    let schemas = block_on(session.catalog())?;
    println!("tables: {:?}", schemas[0].relations.iter().map(|r| &r.table.name).collect::<Vec<_>>());
    let detail: Arc<TableDetail> = block_on(session.table(TableRef::new(None, "people")))?;

    // Grid: filter chips + sort, paged.
    let browse = session.browse(BrowseQuery::new(detail.clone()).filter("name", FilterOp::NotEq("Linus".into()))?.sort("name", SortDir::Desc)?);
    let page = block_on(browse.page(0..100))?;
    println!("{}", export(ExportFormat::Tsv, &page.rows.columns, &page.rows.rows));

    // Staged edits, committed in one transaction.
    let mut editor = session.editor(detail.clone()).map_err(|e| DbError::new(ErrorKind::Refused, e.to_string()))?;
    let note = detail.column("note").expect("column");
    let key = editor.key_of(&page.rows.rows[0])?;
    editor.set_cell(RowRef::Existing(key), note, CellInput::Text("edited".into()));
    let batch = editor.snapshot();
    let report = block_on(session.commit(batch.clone()))?.saved().expect("nobody else is here");
    editor.acknowledge(&batch);
    println!("committed {report:?}, still dirty: {}", editor.is_dirty());

    let all = block_on(session.browse(BrowseQuery::new(detail)).page(0..100))?;
    println!("{}", export(ExportFormat::Json, &all.rows.columns, &all.rows.rows));
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}
