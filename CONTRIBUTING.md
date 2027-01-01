# Contributing

Bug or idea? Open an issue. A fix? Open a pull request. A new feature, or a change to how something works? Open an issue first, so we agree before you build. [What Livingstone is, and isn't](docs/scope.md) says what fits.

## Reporting a bug

Help › Report a Bug opens the form with your versions filled in. Say what you did, what happened, what you expected, and whether it was Postgres or SQLite. Reporting without the app? Add the version and build from Livingstone › About, and your macOS version. Leave out passwords, hostnames and real data.

## Pull requests

- One change per pull request. Nothing in the diff the change doesn't need.
- Say what changes for the user, and why. Visible change? Add a screenshot in light and in dark mode.
- List the checks you ran and their results. Say which you skipped.
- Bug fix or new behaviour in `crates/core`, `crates/pg`, `crates/sqlite` or `crates/db`? Add a test. Changed a shortcut or where the keyboard goes? Add a case to `tools/keys-check.sh`.
- Will users notice? Add a line to `CHANGELOG.md` under "## Unreleased" at the top. Add the heading if it's missing.

AI-written code is welcome. You answer for it as if you typed it: read the diff, run the app, be ready to explain it.

## License

Livingstone is under the [GNU General Public License, version 3](LICENSE). By opening a pull request you confirm that you have the right to contribute the code, and you release it under the same license. You keep your copyright.

## Checks

GitHub runs the first four on every pull request, without Postgres. Run them yourself first. It's quicker.

```sh
cargo clippy --workspace --all-targets   # no warnings
cargo test --workspace                   # SQLite only, unless LIVINGSTONE_TEST_PG is set
tools/features.py --check                # the feature lists match features.json
tools/web.sh --check                     # the browser build still compiles
tools/make-demo.sh                       # once: the demo database for the next one
tools/keys-check.sh                      # shortcuts and focus, off-screen
```

`tools/web.sh` needs the `wasm32-unknown-unknown` target and `llvm-tools` (see [Build](README.md#build)). `tools/keys-check.sh` needs `timeout`, from `brew install coreutils`.

Touched `crates/core`, `crates/pg` or `crates/db`? Run the tests on Postgres too, on a throwaway server. The tests create and drop databases and end other Livingstone connections.

```sh
docker run --rm -d --name livingstone-test -p 55432:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres
LIVINGSTONE_TEST_PG=localhost:55432:postgres cargo test -p livingstone-db
docker stop livingstone-test
```

Without `LIVINGSTONE_TEST_PG`, the Postgres tests skip themselves and still pass.

## Running the app

- `tools/dev.sh` runs it on the demo database and restarts it when you save.
- `tools/snap.sh out.png LIVINGSTONE_OPEN=orders` draws a window on the demo database to a PNG, off-screen. Add `LIVINGSTONE_THEME=dark` for dark.
- Starting the binary yourself? Set `LIVINGSTONE_CONFIG` to another config file. Without it, the app opens your real connections and settings.

## Rules for the code

**Data comes first.**

- Write to a database only when the user asked for that write.
- Never resend a user's SQL or a commit. Only reads may be retried.
- The database enforces read-only connections. A UI check is extra, not a replacement.
- Edits commit in one transaction, or not at all.
- Passwords live in the Keychain. Never in a config file, a log or an error message.

**Structure.**

- `crates/core` has no UI and no async runtime. Paging, edits, retries and SQL generation live there, not in the engines or the app.
- `crates/app` uses only `crates/db`, never an engine directly.
- The UI thread never waits on a database, a file or a process.
- Think twice before adding a dependency. Justify it in the pull request.

**Style.**

- Don't run `cargo fmt`. The code isn't formatted with it, so it rewrites files you didn't mean to touch. Match the lines around yours.
- Comments say why, or what a user sees. Not what the code does.
- `FEATURES.md` and the README feature list are generated. Edit `features.json`, then run `tools/features.py`.

**The interface.**

- An explorer, not a manager. When in doubt, leave it out.
- Put a control where it's used. A setting is the last resort.
- Behave like a Mac app. `⌘T` is a new query, because `⌘N` means a new window on a Mac.
- Everything works from the keyboard. New shortcuts go in the menus and in the sheet in `crates/app/src/shortcuts.rs`.
- Check light and dark mode.
- Keep text short and plain. No semicolons.

## Releases

The maintainer does this. In `CHANGELOG.md`, rename "Unreleased" to the new version. Set the same version in `Cargo.toml`. Commit, then run:

```sh
tools/release.sh
```

It runs every check above, retakes the README and landing page pictures (`tools/screenshots.sh`), and builds the landing page with the browser demo (`tools/site.sh`). It publishes nothing. It ends with the commands that do, in order: commit the pictures, push the tag, publish the draft release, put the landing page online.

The tag starts `.github/workflows/release.yml`. It runs the tests, builds the app for Apple silicon and makes a draft release with the changelog's notes. Try the app in the draft before you publish it.
