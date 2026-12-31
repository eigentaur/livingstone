//! Agents, through MCP. `livingstone mcp` is the MCP server an agent app starts (stdio,
//! one JSON-RPC message per line). It answers the protocol itself and passes each tool
//! call to the running Livingstone over a socket beside the config file, which only this
//! user can open. Livingstone answers from its open connection windows, and only from those
//! whose agent access the user turned on (the robot button in the window's header).
//!
//! What an agent can do is what the user could: look (context, tables, read-only
//! queries) and put things on screen (a table with a filter, a query in a tab, a saved
//! query). Its queries run on a read-only connection of their own; anything that
//! writes goes into a query tab for the user to run.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc;

use futures_channel::mpsc as mpsc_async;
use futures_util::StreamExt as _;
use gpui_kit::*;
use serde_json::{Value as Json, json};

use crate::workspace::Workspace;

/// Where Livingstone listens: beside the config file, so a demo or test config has its own.
pub fn socket_path() -> PathBuf {
    let store = crate::connections::config_store();
    store.path().parent().map(|p| p.to_path_buf()).unwrap_or_default().join("agent.sock")
}

const INSTRUCTIONS: &str = "Livingstone is a database GUI on the user's Mac. These tools use the database connections the user has open in Livingstone and has allowed agents to use. Start with get_context to see what the user is looking at. Queries you run are read-only; to change data, put the SQL in a query tab with open_query for the user to review and run.";

fn tools() -> Json {
    let connection = json!({ "type": "string", "description": "Connection name, as list_connections shows it. Leave out to use the window in front." });
    json!([
        { "name": "list_connections", "description": "Database connections open in Livingstone, and whether agents may use them.",
          "inputSchema": { "type": "object", "properties": {} } },
        { "name": "get_context", "description": "What the user is looking at: the connection, the open tab (a table with its filter and selected row, or a query with its SQL and last error), and the other tabs.",
          "inputSchema": { "type": "object", "properties": { "connection": connection } } },
        { "name": "list_tables", "description": "Tables and views, with row estimates where the database has them.",
          "inputSchema": { "type": "object", "properties": { "connection": connection } } },
        { "name": "describe_table", "description": "A table's CREATE statement: columns, types, keys, foreign keys, indexes, checks, triggers.",
          "inputSchema": { "type": "object", "properties": { "table": { "type": "string", "description": "name or schema.name" }, "connection": connection }, "required": ["table"] } },
        { "name": "run_query", "description": "Run one read-only statement (SELECT, WITH, VALUES, EXPLAIN, SHOW, TABLE) on a read-only connection and return the rows. The user does not see it run. Anything that writes is refused: use open_query.",
          "inputSchema": { "type": "object", "properties": { "sql": { "type": "string" }, "limit": { "type": "integer", "description": "Most rows returned per result, 1 to 1000 (default 100)." }, "connection": connection }, "required": ["sql"] } },
        { "name": "open_table", "description": "Open a table in a tab in Livingstone, optionally filtered by a WHERE condition (without the word WHERE).",
          "inputSchema": { "type": "object", "properties": { "table": { "type": "string" }, "where": { "type": "string" }, "connection": connection }, "required": ["table"] } },
        { "name": "open_query", "description": "Open a new query tab in Livingstone with this SQL in the editor. With run, read-only SQL runs at once; anything else waits for the user to run it.",
          "inputSchema": { "type": "object", "properties": { "sql": { "type": "string" }, "run": { "type": "boolean" }, "connection": connection }, "required": ["sql"] } },
        { "name": "save_query", "description": "Add a query to the user's Saved Queries, optionally in a folder.",
          "inputSchema": { "type": "object", "properties": { "name": { "type": "string" }, "sql": { "type": "string" }, "folder": { "type": "string" }, "connection": connection }, "required": ["name", "sql"] } }
    ])
}

/// One JSON-RPC message in, the reply (if it needs one) out. `call` runs a tool.
fn handle(msg: &Json, call: &mut dyn FnMut(&str, &Json) -> Result<Json, String>) -> Option<Json> {
    let id = msg.get("id")?.clone();
    let method = msg.get("method").and_then(Json::as_str).unwrap_or_default();
    let params = msg.get("params").cloned().unwrap_or(Json::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Json::as_str).unwrap_or("2025-06-18"),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "livingstone", "title": "Livingstone", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params.get("name").and_then(Json::as_str).unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call(name, &args) {
                Ok(v) => {
                    let text = match v {
                        Json::String(s) => s,
                        v => serde_json::to_string_pretty(&v).unwrap_or_default(),
                    };
                    json!({ "content": [{ "type": "text", "text": text }] })
                }
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            }
        }
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("no method {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// `livingstone mcp`: the MCP server on stdin/stdout. It connects to Livingstone per call, so it
/// keeps working when Livingstone is started (or restarted) after the agent app.
pub fn relay() -> ! {
    let mut app: Option<(UnixStream, BufReader<UnixStream>)> = None;
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Json>(&line) {
            Ok(msg) => handle(&msg, &mut |tool, args| ask_app(&mut app, tool, args)),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } })),
        };
        if let Some(reply) = reply {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
    std::process::exit(0)
}

fn ask_app(app: &mut Option<(UnixStream, BufReader<UnixStream>)>, tool: &str, args: &Json) -> Result<Json, String> {
    let request = json!({ "tool": tool, "args": args }).to_string();
    // A connection left from an earlier call may be gone (Livingstone restarted): try once more.
    for _ in 0..2 {
        if app.is_none() {
            let stream = UnixStream::connect(socket_path()).map_err(|_| "Livingstone isn't running. Ask the user to open it and connect to a database.".to_string())?;
            let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
            *app = Some((stream, reader));
        }
        let Some((stream, reader)) = app.as_mut() else { continue };
        let mut reply = String::new();
        if writeln!(stream, "{request}").is_ok() && reader.read_line(&mut reply).is_ok_and(|n| n > 0) {
            let reply: Json = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
            return match reply.get("error").and_then(Json::as_str) {
                Some(e) => Err(e.to_string()),
                None => Ok(reply.get("ok").cloned().unwrap_or(Json::Null)),
            };
        }
        *app = None;
    }
    Err("Lost the connection to Livingstone.".into())
}

/// A tool call from `livingstone mcp`, answered on the UI thread.
struct Call {
    tool: String,
    args: Json,
    reply: mpsc::Sender<Result<Json, String>>,
}

/// Listen for `livingstone mcp`. Leaves a socket that another Livingstone answers alone (a second
/// copy, or a test run beside the user's).
pub fn start(cx: &mut App) {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        crate::trace("agents: another Livingstone is listening");
        return;
    }
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => return crate::trace(&format!("agents: can't listen at {}: {e}", path.display())),
    };
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, mut rx) = mpsc_async::unbounded::<Call>();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || serve(stream, tx));
        }
    });
    cx.spawn(async move |cx| {
        while let Some(call) = rx.next().await {
            cx.update(|cx| dispatch(call, cx));
        }
    })
    .detach();
}

/// One `livingstone mcp`: a request per line, a reply per line.
fn serve(stream: UnixStream, tx: mpsc_async::UnboundedSender<Call>) {
    let Ok(mut writer) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Json>(&line) else { continue };
        let (reply, answer) = mpsc::channel();
        let call = Call { tool: msg["tool"].as_str().unwrap_or_default().to_owned(), args: msg["args"].clone(), reply };
        if tx.unbounded_send(call).is_err() {
            break;
        }
        let out = match answer.recv() {
            Ok(Ok(v)) => json!({ "ok": v }),
            Ok(Err(e)) => json!({ "error": e }),
            Err(_) => json!({ "error": "Livingstone dropped the request." }),
        };
        if writeln!(writer, "{out}").is_err() {
            break;
        }
    }
}

/// Open connection windows, newest last.
#[derive(Default)]
struct Registry(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);
impl Global for Registry {}

/// A connection window opened: agents may find it (if its access is on).
pub fn register(window: AnyWindowHandle, workspace: WeakEntity<Workspace>, cx: &mut App) {
    cx.default_global::<Registry>().0.push((window, workspace));
}

fn open_windows(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let reg = cx.default_global::<Registry>();
    reg.0.retain(|(_, w)| w.upgrade().is_some());
    reg.0.iter().filter_map(|(h, w)| Some((*h, w.upgrade()?))).collect()
}

/// The connection a call means: named, or the window in front, or the only one.
fn pick(args: &Json, cx: &mut App) -> Result<(AnyWindowHandle, Entity<Workspace>), String> {
    let open = open_windows(cx);
    if open.is_empty() {
        return Err("No database is open in Livingstone. Ask the user to connect to one.".into());
    }
    let allowed: Vec<_> = open.iter().filter(|(_, w)| w.read(cx).profile().agents).cloned().collect();
    let off = |names: Vec<String>| {
        format!("Agents can't use {} yet. Ask the user to turn on agent access with the robot button in the window's header.", names.join(", "))
    };
    if let Some(name) = args.get("connection").and_then(Json::as_str) {
        let found = open.iter().find(|(_, w)| w.read(cx).profile().name.eq_ignore_ascii_case(name)).cloned();
        return match found {
            Some((h, w)) if w.read(cx).profile().agents => Ok((h, w)),
            Some((_, w)) => Err(off(vec![w.read(cx).profile().name.clone()])),
            None => Err(format!("No open connection is called “{name}”. Use list_connections.")),
        };
    }
    let front = cx.active_window();
    if let Some(hit) = allowed.iter().find(|(h, _)| Some(*h) == front) {
        return Ok(hit.clone());
    }
    match allowed.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(off(open.iter().map(|(_, w)| w.read(cx).profile().name.clone()).collect())),
        _ => Err("Several connections are open: say which with `connection` (see list_connections).".into()),
    }
}

/// Run a call on the UI thread; slow ones (queries) answer when done.
fn dispatch(call: Call, cx: &mut App) {
    let Call { tool, args, reply } = call;
    crate::trace(&format!("agent: {tool} {args}"));
    match run(&tool, &args, cx) {
        Ok(Answer::Now(v)) => drop(reply.send(Ok(v))),
        Ok(Answer::Later(task)) => cx
            .spawn(async move |_| {
                let _ = reply.send(task.await);
            })
            .detach(),
        Err(e) => drop(reply.send(Err(e))),
    }
}

pub enum Answer {
    Now(Json),
    Later(Task<Result<Json, String>>),
}

fn text<'a>(args: &'a Json, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Json::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("`{key}` is required"))
}

fn run(tool: &str, args: &Json, cx: &mut App) -> Result<Answer, String> {
    if tool == "list_connections" {
        let list: Vec<Json> = open_windows(cx).iter().map(|(h, w)| w.read(cx).agent_summary(cx.active_window() == Some(*h))).collect();
        return Ok(Answer::Now(Json::Array(list)));
    }
    let (window, ws) = pick(args, cx)?;
    match tool {
        "get_context" => Ok(Answer::Now(ws.read(cx).agent_context(cx))),
        "list_tables" => Ok(Answer::Now(ws.read(cx).agent_tables())),
        "describe_table" => {
            let table = text(args, "table")?.to_owned();
            Ok(Answer::Later(ws.update(cx, |w, cx| w.agent_describe(&table, cx))))
        }
        "run_query" => {
            let sql = text(args, "sql")?.to_owned();
            let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(100).clamp(1, 1000) as usize;
            Ok(Answer::Later(ws.update(cx, |w, cx| w.agent_query(sql, limit, cx))))
        }
        "open_table" => {
            let table = text(args, "table")?.to_owned();
            let filter = args.get("where").and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            on_screen(window, &ws, cx, move |w, window, cx| w.agent_open_table(&table, filter, window, cx))
        }
        "open_query" => {
            let sql = text(args, "sql")?.to_owned();
            let run = args.get("run").and_then(Json::as_bool).unwrap_or(false);
            on_screen(window, &ws, cx, move |w, window, cx| w.agent_open_query(sql, run, window, cx))
        }
        "save_query" => {
            let name = text(args, "name")?.to_owned();
            let sql = text(args, "sql")?.to_owned();
            let folder = args.get("folder").and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            on_screen(window, &ws, cx, move |w, window, cx| w.agent_save_query(name, sql, folder, window, cx))
        }
        _ => Err(format!("No tool called {tool}.")),
    }
}

/// Something the user will see: done in the connection's window.
fn on_screen(
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    cx: &mut App,
    f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> Result<Json, String>,
) -> Result<Answer, String> {
    let ws = ws.clone();
    window.update(cx, |_, window, cx| ws.update(cx, |w, cx| f(w, window, cx))).map_err(|_| "The window has closed.".to_string())?.map(Answer::Now)
}
