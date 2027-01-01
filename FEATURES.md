# Features

<!-- Written by tools/features.py from features.json. Edit that, not this. -->

- **The millionth row, instantly.** Pages load by key, not OFFSET, so the millionth row comes as fast as the first. Filter, sort, hide and pin columns.
- **Edits that can't half-happen.** Change cells, add and delete rows. Nothing is written until ⌘S. Then it all commits in one transaction, or none of it does. If someone else changed the same cells, you see both values and choose.
- **Read-only that holds.** Mark a connection read-only and the database itself refuses writes.
- **Queries that block nothing.** Each tab has its own connection. Run a slow query and keep browsing. SQL is formatted as it runs. ⌘Z undoes that.
- **SQLite on a server.** **New.** Open a SQLite file on any server you reach with SSH. Rows arrive as you scroll, straight from the real database. Nothing is copied. The server needs `sqlite3`.
- **Tunnels that recover.** Reach a database through SSH, with your own SSH config, or inside a Kubernetes cluster. Drop the connection and your next action reconnects. Unsaved edits survive.
- **Every row as a form.** Open any row as editable fields or editable JSON.
- **Follow foreign keys.** ⌘O opens the related rows in a new tab. Schema links to the tables a table points at and the ones that point back.
- **Let your agent in.** **New.** Claude and other MCP agents can read your open database, open filtered tables and write queries for you to run. Off until you turn it on for a connection.
- **Schema and SQL.** Columns, keys, indexes, checks, triggers and comments, and the SQL to recreate the table.
- **Saved queries.** Keep queries per connection, in folders.
- **Export.** Tables and results to CSV or JSON. Copy pastes cleanly into a spreadsheet.
- **Command palette.** ⌘K finds tables, open tabs, connections and commands.
- **Passwords in the Keychain.** Never in a config file.
- **Try it in the browser.** The same app, built for the web, on a sample database. Nothing to install.
