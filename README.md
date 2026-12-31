<p align="center"><img src="site/img/hat2.webp" width="320" alt="A pith helmet with Rust, Postgres and SQLite patches, on a map with a compass"></p>

<h1 align="center">Livingstone</h1>

<p align="center"><b><i>Database Explorer, I presume?</i></b><br>Postgres and SQLite on the Mac. Written in Rust, rendered on the GPU.</p>

<p align="center"><a href="../../releases">Download</a> · <a href="#build">Build</a> · <a href="#contribute">Contribute</a> · <a href="CHANGELOG.md">Changelog</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/img/customers-dark.webp">
  <img src="site/img/customers.webp" alt="Livingstone showing a customers table, with one customer open beside it">
</picture>

## An explorer, not a manager

Livingstone is for finding your way around a database. See which tables there are, how they connect and what's in them. Fix a value or run a query, and get back to work.

[What it is, and isn't](docs/scope.md)

## What it does

<!-- features:start -->
- **Browse any table.** Filter, sort, hide and pin columns. Pages load by key, not OFFSET, so the millionth row comes as fast as the first.
- **Edit in place.** Change cells, add and delete rows. Nothing is written until ⌘S, then it all commits in one transaction, or not at all.
- **Every row as a form.** Open any row as editable fields, or as JSON you can edit.
- **Follow foreign keys.** ⌘O opens the related rows in a new tab. Schema links to the tables a table points at and the ones that point back.
- **Query tabs.** Each tab has its own connection, so a long query blocks nothing. SQL is formatted when it runs, and ⌘Z undoes that.
- **Read-only that holds.** Mark a connection read-only and the database itself refuses writes.

All of them: [FEATURES.md](FEATURES.md).
<!-- features:end -->

## Let your agent in

Claude and other MCP agents can read the database you have open, and write queries for you to run. This is off until you turn it on for a connection.

```sh
claude mcp add livingstone -- /Applications/Livingstone.app/Contents/MacOS/livingstone mcp
```

[What agents can do](docs/agents.md)

## Human-led development

I decide what gets built and how it should feel. AI writes all the code, in a tight feedback loop. We've repeated the process hundreds of times already.

## Free and open source

Livingstone is free to use, at home or at work. It has no accounts and no tracking.

Copyright 2026 Philip Prophet. The license is the [GNU General Public License, version 3](LICENSE). You can change Livingstone and share it. If you distribute it or something built from it, paid or free, pass on the source under the same license.

## Build

You need macOS 13 or later, [Rust from rustup](https://rustup.rs) and the Xcode command line tools (`xcode-select --install`). `rust-toolchain.toml` pins the Rust version, and rustup installs it on the first build.

```sh
tools/bundle.sh                          # builds target/release/Livingstone.app
open target/release/Livingstone.app
```

To work on it, `tools/dev.sh` makes a demo database, runs the app on it, and rebuilds and restarts it when you save a file. Your own connections and settings aren't touched.

The browser demo needs three more things:

```sh
rustup target add wasm32-unknown-unknown
rustup component add llvm-tools
cargo install wasm-bindgen-cli           # the version of wasm-bindgen in Cargo.lock
tools/web.sh                             # builds target/web-demo/
python3 -m http.server -d target/web-demo 8765
```

The interface is drawn with [GPUI](https://gpui.rs), from the [Zed](https://zed.dev) editor, and [GPUI Kit](https://gpui-kit.com). [docs/architecture.md](docs/architecture.md) explains the database layer.

## Contribute

Found a bug or missing something? Choose Help › Report a Bug or Suggest an Improvement in the app, or [open an issue](../../issues/new/choose). For a small fix, go straight to a [pull request](../../pulls). For a new feature, open an issue first, because Livingstone leaves a lot out on purpose. [docs/ideas.md](docs/ideas.md) lists what's being considered.

[CONTRIBUTING.md](CONTRIBUTING.md) has the checks to run and the rules the code follows. Code written with AI is welcome. Agents get the same rules from [AGENTS.md](AGENTS.md).
