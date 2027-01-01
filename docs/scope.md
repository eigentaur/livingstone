# What Livingstone is, and isn't

A database explorer for the Mac. Find your way around a Postgres or SQLite database, fix a value, run a query.

## It is

- **An explorer.** Open a database to see what's in it: the tables, how they connect, the rows.
- **Simple.** No manual needed. No settings window. The few choices sit where they're used, and the defaults suit most people.
- **Feature-tight.** A few things, finished. A feature few people would use stays out, even a good one.
- **Fast.** Opens quickly, scrolls smoothly, never freezes while a database thinks.
- **Careful with your data.** Nothing is written until you save. A save goes through whole or not at all, and never overwrites a change you haven't seen.
- **A Mac app.** Mac shortcuts, the Keychain, your own SSH setup.
- **Private.** No account, no tracking.

## It isn't

- **A database manager.** No screens for creating tables, users or permissions. None for backups, imports or server monitoring.
- **A design tool.** It shows your schema. It doesn't draw diagrams, edit the schema or write migrations.
- **A full SQL IDE.** Write, format, run and save queries. No debugger, no query planner view, no version control.
- **A reporting tool.** No charts, no dashboards. Export to CSV or JSON and use a tool made for that.
- **A client for every database.** Postgres and SQLite, done well. More may come, but only databases with tables and SQL.
- **A team product.** No shared workspaces, sync or cloud.
- **An AI app.** No chat of its own. You can let your own agent in, and it can only read. SQL that changes data waits for you to run it.

Any SQL still runs in a query tab, `CREATE TABLE` included. Livingstone just doesn't build screens for it.

## Before adding something

1. Does it help you find, understand or fix data?
2. Would most people use it, and often?
3. Can it work without a new setting?
4. Could something already there do the job with a small change?

Not a yes to the first three? It probably belongs in another tool. A yes to the fourth? Start there.
