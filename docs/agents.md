# Livingstone for agents

Livingstone is an MCP server. Any MCP agent can read the database you have open: Claude Code, Codex, Copilot CLI, Gemini CLI, Cursor and the rest.

## Add Livingstone to your agent

Every agent runs the same command over stdio:

```sh
/Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

**Claude Code**

```sh
claude mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

**Codex**

```sh
codex mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

**GitHub Copilot CLI**

```sh
copilot mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

**Gemini CLI**

```sh
gemini mcp add -s user livingstone /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

**Anything else** (Cursor, Claude Desktop and most other clients) takes a JSON entry like this in its MCP config:

```json
{
  "mcpServers": {
    "livingstone": {
      "command": "/Applications/Livingstone.app/Contents/MacOS/livingstone",
      "args": ["mcp"]
    }
  }
}
```

## What an agent can do

| Tool | What it does |
|---|---|
| `list_connections`, `get_context` | Shows the open connections, and the tab you're looking at |
| `list_tables`, `describe_table` | Lists tables and views, and gives a table's DDL |
| `run_query` | Runs one read-only statement and returns the rows |
| `open_table`, `open_query` | Opens a filtered table or a query tab for you |
| `save_query` | Adds a query to your saved ones |

## What it sees

Every database open in Livingstone. What it reads goes to its AI model. Close a connection to keep agents out.

## What it can't

Write. `run_query` has its own read-only connection, and the database refuses anything that writes. SQL that changes data lands in a query tab for you to check and run.

`livingstone mcp` talks to the app through a socket in `~/Library/Application Support/livingstone`. Only your user can open it.
