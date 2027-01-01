# Ideas

Maybe one day. Nothing here is planned or promised.

## More databases

Each is a new engine behind `core::driver` (see [architecture.md](architecture.md)). Start with a read-only trial: list the tables, browse one, run a query.

- **DuckDB.** Exploring data is Livingstone's job, and DuckDB also opens Parquet, CSV and JSON files. A file, like SQLite, with SQL close to Postgres. Open questions: how much bigger the app gets, and how to show lists and structs. Only one program can have a file open for writing, so read-only by default.
- **Turso.** SQLite's SQL over HTTPS, with a URL and a token. Least work, smallest audience. Worth it for someone who uses it. Open questions: transactions held open across requests (an edit commits whole or not at all), read-only tokens, table sizes. Cancel can only stop waiting. Schema lookups need bundling.
- **MySQL and MariaDB.** By far the most users, and the most work: its own quoting, types and schema tables. Only if people ask.

Not MongoDB or Redis: no tables, no SQL.

## Settings

- A switch to keep agents out of a connection. Today they can read every open database.

## Connections

- Kubernetes: menus of a context's namespaces and services. One port-forward per connection, so a broken one takes down only its own tab.
