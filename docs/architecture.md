# The database layer

## Problem

Livingstone browses Postgres and SQLite databases, with a GPUI front end. GPUI has its own executor. `tokio-postgres` needs a tokio runtime, and `rusqlite` blocks. The UI thread must never wait on I/O, and results must reach it as owned `Send` data. Tables can hold millions of rows. Read-only connections must not be writable by any path. Staged edits must commit in one transaction. The database layer must not know about the UI.

## Usage (caller's view)

The app depends on one crate, `db`. Every call returns a `Reply<T>`: a plain `Future` that resolves on any executor, including a GPUI `cx.spawn` and `futures::executor::block_on`.

```rust
use db::{connect, PasswordSource, Keychain, BrowseQuery, FilterOp, SortDir, CellInput};

let session = connect(&profile, PasswordSource::Stored(Arc::new(Keychain))).await?;
let schemas = session.catalog().await?;                       // sidebar
let detail  = session.table(table_ref).await?;                // Arc<TableDetail>: structure tab

// grid
let q = BrowseQuery::new(detail.clone())
    .filter("status", FilterOp::NotEq("cancelled".into()))?  // column checked now, not at SQL time
    .sort("created_at", SortDir::Desc)?;
let browse = session.browse(q);                               // cheap; paging state lives in the worker
self.pending = Some(browse.page(0..200));                     // drop a Reply = "no longer needed" (skipped if not started)
let page = browse.page(200..400).await?;                      // keyset from the last page when possible

// staged edits
let mut editor = session.editor(detail)?;                     // Err(NotEditable::NoPrimaryKey | ReadOnlyConnection | NotATable)
let key = editor.key_of(&page.rows.rows[3])?;
editor.see(&page.rows.rows[3]);                               // the commit checks that it still holds this
editor.set_cell(RowRef::Existing(key), col, CellInput::Null);
let batch = editor.snapshot();                                // ⌘S
match session.commit(batch.clone()).await {
    Ok(Committed::Saved(report)) => editor.acknowledge(&batch), // edits made during the commit survive
    Ok(Committed::Changed(cells)) => { /* someone else changed them; ask, then editor.accept(&cells) and commit again */ }
    Ok(Committed::Refused(row, e)) => { /* the database won't have the change to this row */ }
    Err(e) => { /* nothing changed; edits still pending */ }
}

// SQL editor tab: its own connection and transaction
let console = session.console().await?;
let reply = console.run(sql, ExecOptions::default());
let esc = reply.cancel_handle();                              // Esc → esc.cancel(): non-blocking, hits only this command
let out = reply.await?;                                       // per-statement results, spans, timings, tx status
```

## Shape

**One worker per connection.** `core::worker` runs one OS thread for each open connection. It owns a synchronous `driver::Engine` and all per-connection state: browse anchors and transaction mode. The app holds `Session`, `Console` and `Browse` handles. These can be cloned and are `Send + Sync`. They send private `Command`s over a channel. Nothing async lives in core, so one policy loop serves every driver.

**Drivers are thin, synchronous engines.** `pg` blocks its worker thread on a tokio runtime private to the crate. `sqlite` uses rusqlite directly. Engines translate values, catalogs and errors. Core owns every policy:

- SQL generation for browse, count, cell and edits, as pure functions
- statement splitting and classification
- read-only guards
- edit transactions and conflict checks
- paging strategy

**Cancellation.**

- Dropping a `Reply` means "I no longer need this", so the worker skips it if it hasn't started. This keeps fast scrolling cheap.
- `CancelHandle::cancel()` means "stop now". It interrupts the command only while that command is the one running, checked under the same lock the worker uses to move to the next command.
- After any interrupt, the worker calls `Engine::settle()` before taking the next command. pg waits for the cancel request and round-trips an empty query, so a late cancel can never hit the next statement.

**Paging.** `Browse::page(range)` is the whole interface. The order is always total: the user's sort, then the primary key. When the table has a primary key and every order column is non-null and fully projected, the worker continues from the last row it saw (keyset). Otherwise it falls back to OFFSET. Large text, json and bytea values are cut short *on the server* by a projection that core generates and decodes (`browse::PagePlan::fold`), so they never cross the wire. The engine does not know about previews.

**Invariants encoded in types.**

- A `BrowseQuery` can only be built from an `Arc<TableDetail>`, and its column names are resolved when the query is built.
- `TableDetail::primary_key` is never an empty list.
- A `TableEditor` can only be created by `Session::editor`, which checks that the connection is writable, the relation is a table and it has a primary key. An `EditBatch` can only come from an editor and carries its session id.
- `CellInput::{Null, Text, Default}` and `Value::{Null, Text}` keep NULL apart from the empty string.

**Read-only.** It is enforced in three places:

1. No editor means no batch, so nothing can be committed.
2. On pg, every statement on a read-only connection runs inside `BEGIN READ ONLY … ROLLBACK`. That also undoes `set_config(...)` tricks. Transaction-control statements are refused.
3. The database enforces it itself: pg starts with `default_transaction_read_only=on`, and SQLite opens with `SQLITE_OPEN_READ_ONLY` plus `query_only`.

**Transaction status** has one source: `Engine::tx_status()`. SQLite reports `is_autocommit()`. pg runs a probe, `now() <> statement_timestamp()`, where an aborted transaction errors with 25P02.

**Lost connections.** Before a command, the worker asks a connection that has been idle for a while whether it still works, and reconnects if it doesn't. A read that loses its connection is run once more on a new one. A commit or a user's SQL never is, because it may have taken effect.

**Getting there.** `db` wraps an engine's `Connector` when the database isn't directly reachable:

- `tunnel` runs `ssh` or `kubectl port-forward` first and points the Postgres engine at it. A tunnel that died is started again at the next connection.
- `remote` and `live` run the server's own `sqlite3` over SSH, one process for each connection, all over one login. They are an `Engine` like the others, so paging, edits and guards are the same.

**The browser build** has only the SQLite engine, on a database in memory.

**Crates.**

| crate | knows | depends on |
|---|---|---|
| `core` | domain types, SQL generation and formatting, config, saved queries, edits, export, worker, handles | no UI, no async runtime, no database client |
| `pg` | tokio-postgres, TLS, pg catalogs | core |
| `sqlite` | rusqlite (bundled), sqlite catalogs | core |
| `db` | picks the driver from `Target`, tunnels, SQLite over SSH, the Keychain | core, pg, sqlite |
| `app` | GPUI | db |

`core::driver` is public so the driver crates can implement it. The `db` facade does not re-export it, and the app depends only on `db`.

## Tradeoffs accepted

- We accept one OS thread per open connection in exchange for zero shared mutable state and a synchronous policy loop.
- We accept that commands on one connection run in order, so a slow page delays a catalog refresh, in exchange for real connection semantics. SQL tabs have their own connections.
- We accept two extra round trips per statement on read-only pg connections (`BEGIN READ ONLY`/`ROLLBACK`) in exchange for a read-only guarantee that SQL cannot get around.
- We accept a `tx_status` probe after each console statement on pg in exchange for one exact source of transaction state.
- We accept capping editor results (`max_rows`), draining and discarding the rest, instead of server-side cursors.
- We accept OFFSET for scrollbar jumps and for nullable sort columns in exchange for simple, correct keyset conditions.

## Alternatives considered

- **Cancelling whenever a `Reply` is dropped.** Fast scrolling would become a storm of server cancels.
- **Tracking transactions by classifying statements.** The engine is asked instead, so there is nothing to get out of step.
- **Async driver traits called directly from GPUI tasks.** This makes drivers async, and policy has to be async-tested. Stateless paging can't continue from a known row, so deep pages stay slow.
- **Each driver owning its own worker loop.** This is more natural for pg, but the read-only guard, edit commit and paging policy would be written twice and drift apart.
- **Typestate sessions (`Session<ReadOnly>`).** Read-only is a runtime config choice, so the app would carry an enum of two session types everywhere. The editor capability already gives the compile-time guarantee where it matters.

## Tests

- `cargo test -p livingstone-core` tests the policy without a database: the worker runs against a fake engine.
- `cargo test -p livingstone-db` runs the same tests end to end on SQLite, and on Postgres when `LIVINGSTONE_TEST_PG=host:port:user` is set. See [CONTRIBUTING.md](../CONTRIBUTING.md#checks).
- `cargo run -p livingstone-db --example walkthrough` is the caller's view above, on a temporary SQLite file.

One thing that is easy to get wrong: Postgres binds an unqualified `ORDER BY` name to an output column, so a projected `"total"::text` sorts as text. `browse::order_cols` always names the table.
