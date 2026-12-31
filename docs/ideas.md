# Ideas

Things that might be worth doing one day. Nothing here is planned or promised.

## More databases

Each is a new engine behind `core::driver` (see [architecture.md](architecture.md)). Start with a
read-only trial: list the tables, browse one, run a query.

- **DuckDB.** Looking around in data is what Livingstone is for, and DuckDB also opens Parquet, CSV and
  JSON files. A file, like SQLite, with SQL close to Postgres. To find out: how much bigger the app
  gets. Only one program can have a file open for writing, so read-only by default. Lists and structs
  need a way to show.
- **Turso.** SQLite's SQL over HTTPS, with a URL and a token. Least work, smallest audience: worth it
  for someone who uses it. To find out: transactions held open over several requests (an edit commits
  whole or not at all), read-only tokens, table sizes. Cancel can only stop waiting. Schema lookups
  need bundling.
- **MySQL and MariaDB.** By far the most users, and the most work: its own quoting, types and schema
  tables. Only when people ask.

Not MongoDB or Redis: no tables or SQL.

## Connections

- Kubernetes: menus of a context's namespaces and services. A port-forward per connection, so one that
  breaks takes only its own tab with it.
