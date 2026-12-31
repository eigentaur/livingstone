# Changelog

The version is in `Cargo.toml`. How to release is in [CONTRIBUTING.md](CONTRIBUTING.md#releases).

## 0.1.0

The first release. Livingstone opens Postgres and SQLite databases on a Mac with Apple silicon and macOS 13 or
later.

- Browse tables of any size. Filter, sort, hide and pin columns, and follow foreign keys to the related rows.
- Edit rows in the table, as a form or as JSON. Nothing is written until you save, and then all of it or none. If
  someone else changed the same cells, Livingstone shows you both values and asks.
- Run SQL in query tabs, each with a connection of its own. Select some of it to run only that. Save queries in
  folders.
- See a table's columns, keys, indexes, checks and triggers, and the SQL to recreate it.
- Connect through SSH or to a Kubernetes service or pod. A SQLite file on a server opens over SSH, without a copy.
- Mark a connection read-only, and the database itself refuses writes.
- Let Claude and other MCP agents read the open database, one connection at a time. This is off until you turn it on.
- Export to CSV or JSON.
- Passwords are in the Keychain. There are no accounts and no tracking.
