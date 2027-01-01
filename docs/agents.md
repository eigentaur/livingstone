# Livingstone for agents

Livingstone is an MCP server. Claude and other agents can work with the database you have open.

Agents are off until you turn them on for a connection, with the robot button in the window's header. Then add Livingstone to your agent:

```sh
claude mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

Other MCP clients use the same command, `livingstone mcp`, over stdio.

| Tool | What it does |
|---|---|
| `list_connections`, `get_context` | Shows the open connections, and the tab you're looking at |
| `list_tables`, `describe_table` | Lists tables and views, and gives a table's DDL |
| `run_query` | Runs one read-only statement and returns the rows |
| `open_table`, `open_query` | Opens a filtered table or a query tab for you |
| `save_query` | Adds a query to your saved ones |

`run_query` has its own read-only connection. The database refuses anything that writes. SQL that changes data lands in a query tab for you to check and run.

`livingstone mcp` talks to the app through a socket in `~/Library/Application Support/livingstone`. Only your user can open it.
