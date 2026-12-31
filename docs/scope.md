# What Livingstone is, and isn't

Livingstone is a database explorer for the Mac. It's for finding your way around a Postgres or SQLite database, fixing a value and running a query.

## It is

- **An explorer.** You open a database to see what's in it: the tables, how they connect, and the rows.
- **Simple.** You can use it without a manual. There is no settings window. The few choices sit where they are used, and the defaults should suit most people.
- **Feature-tight.** It does a few things and finishes them. A feature that few people would use stays out, even a good one.
- **Fast.** It opens quickly, scrolls smoothly and never freezes while a database is thinking.
- **Careful with your data.** Nothing is written until you save. A save goes through whole or not at all, and never overwrites a change you haven't seen.
- **A Mac app.** It uses Mac shortcuts, the Keychain and your own SSH setup.
- **Private.** No account and no tracking.

## It isn't

- **A database manager.** No screens for creating tables, users or permissions, and none for backups, imports or server monitoring.
- **A design tool.** It shows your schema but doesn't draw diagrams, edit the schema or write migrations.
- **A full SQL IDE.** You can write, format, run and save queries. There's no debugger, query planner view or version control.
- **A reporting tool.** No charts and no dashboards. Export to CSV or JSON and use something made for that.
- **A client for every database.** Postgres and SQLite, done well. More may come, but only databases with tables and SQL.
- **A team product.** No shared workspaces, sync or cloud.
- **An AI app.** It has no chat of its own. You can let your own agent in, and it can only read. SQL that changes data waits for you to run it.

You can still run any SQL you like in a query tab, `CREATE TABLE` included. Livingstone just doesn't build screens for it.

## Before adding something

1. Does it help you find, understand or fix data?
2. Would most people use it, and often?
3. Can it work without a new setting?
4. Could something that's already there do the job with a small change?

If the first three aren't a yes, it probably belongs in another tool. If the fourth is, start there.
