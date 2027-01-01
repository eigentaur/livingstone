<p align="center"><img src="site/img/hat2.webp" width="320" alt="A pith helmet with Rust, Postgres and SQLite patches, on a map with a compass"></p>

<h1 align="center">Livingstone</h1>

<p align="center"><b><i>Database Explorer, I presume?</i></b><br>Postgres and SQLite on the Mac. Written in Rust, rendered on the GPU.</p>

<p align="center"><a href="../../releases">Download</a> · <a href="#build">Build</a> · <a href="#contribute">Contribute</a> · <a href="CHANGELOG.md">Changelog</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/img/customers-dark.webp">
  <img src="site/img/customers.webp" alt="Livingstone showing a customers table, with one customer open beside it">
</picture>

Most database tools grow into admin consoles. Livingstone stays an explorer. It never freezes, and it treats your data like it matters.

<!-- features:start -->
- **The millionth row, instantly.** Pages load by key, not OFFSET, so the millionth row comes as fast as the first. Filter, sort, hide and pin columns.
- **Edits that can't half-happen.** Change cells, add and delete rows. Nothing is written until ⌘S. Then it all commits in one transaction, or none of it does. If someone else changed the same cells, you see both values and choose.
- **Read-only that holds.** Mark a connection read-only and the database itself refuses writes.
- **Queries that block nothing.** Each tab has its own connection. Run a slow query and keep browsing. SQL is formatted as it runs. ⌘Z undoes that.
- **SQLite on a server.** **New.** Open a SQLite file on any server you reach with SSH. Rows arrive as you scroll, straight from the real database. Nothing is copied. The server needs `sqlite3`.
- **Tunnels that recover.** Reach a database through SSH, with your own SSH config, or inside a Kubernetes cluster. Drop the connection and your next action reconnects. Unsaved edits survive.

All of them: [FEATURES.md](FEATURES.md).
<!-- features:end -->

## Bring your own agent

Claude and other MCP agents can read your open database. They can't write: SQL that changes data waits in a query tab for you to run.

```sh
claude mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

[What agents can do](docs/agents.md)

## Human-driven development

AI writes all the code, in a tight loop with me. I say what gets built, judge every result and send it back until it feels right. What's missing is missing on purpose: [what it is, and isn't](docs/scope.md).

## Free and open source

No accounts. No tracking. [GPL v3](LICENSE). Copyright 2026 Philip Prophet.

## Build

macOS 13+, [rustup](https://rustup.rs) and the Xcode command line tools (`xcode-select --install`).

```sh
tools/bundle.sh && open target/release/Livingstone.app
```

`tools/dev.sh` runs it on a demo database and restarts it when you save.

<details><summary>Browser demo</summary>

```sh
rustup target add wasm32-unknown-unknown
rustup component add llvm-tools
cargo install wasm-bindgen-cli           # the version of wasm-bindgen in Cargo.lock
tools/web.sh                             # builds target/web-demo/
python3 -m http.server -d target/web-demo 8765
```
</details>

Drawn with [GPUI](https://gpui.rs) and [GPUI Kit](https://gpui-kit.com). How the database layer works: [docs/architecture.md](docs/architecture.md).

## Contribute

Bug? Help › Report a Bug, or [open an issue](../../issues/new/choose). Small fix? [Pull request](../../pulls). New feature? Issue first. AI-written code is welcome. Rules and checks: [CONTRIBUTING.md](CONTRIBUTING.md).
