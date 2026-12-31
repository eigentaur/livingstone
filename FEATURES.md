# Features

<!-- Written by tools/features.py from features.json. Edit that, not this. -->

- **Browse any table.** Filter, sort, hide and pin columns. Pages load by key, not OFFSET, so the millionth row comes as fast as the first.
- **Edit in place.** Change cells, add and delete rows. Nothing is written until ⌘S, then it all commits in one transaction, or not at all.
- **Every row as a form.** Open any row as editable fields, or as JSON you can edit.
- **Follow foreign keys.** ⌘O opens the related rows in a new tab. Schema links to the tables a table points at and the ones that point back.
- **Let your agent in.** **New.** Claude and other MCP agents can read the database you have open, open tables with a filter and write queries for you to run. Off until you turn it on per connection.
- **Query tabs.** Each tab has its own connection, so a long query blocks nothing. SQL is formatted when it runs, and ⌘Z undoes that.
- **Read-only that holds.** Mark a connection read-only and the database itself refuses writes.
- **Schema and SQL.** Columns, keys, indexes, checks, triggers and comments, and the SQL to recreate the table.
- **Saved queries.** Keep queries per connection, in folders.
- **Export.** A table or a result to CSV or JSON. Copy pastes cleanly into a spreadsheet.
- **SQLite on a server.** **New.** Open a SQLite file on a server you reach with SSH. Rows come as you scroll, straight from the real database, and nothing is copied. The server needs `sqlite3`.
- **Tunnels.** Reach a database through SSH, with your own SSH config, or in a Kubernetes cluster. When a connection drops, the next thing you do reconnects, and unsaved edits are still there.
- **Command palette.** ⌘K finds tables, open tabs, connections and commands.
- **Passwords in the Keychain.** Never in a config file.
- **Try it in the browser.** The same app, built for the web, on a sample database. Nothing to install.
