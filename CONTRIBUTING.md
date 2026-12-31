# Contributing

Open an issue for a bug or an idea. Open a pull request for a fix. For a new feature or a change to how something works, open an issue first so we can agree on it before you build it. [What Livingstone is, and isn't](docs/scope.md) says what fits.

## Reporting a bug

Help › Report a Bug opens the form with your versions filled in. Say what you did, what happened and what you expected, and whether it was Postgres or SQLite. Without the app, add the version and build from Livingstone › About and your macOS version. Leave out passwords, hostnames and real data from your database.

## Pull requests

- One change per pull request, and nothing in the diff that the change doesn't need.
- Say what changes for the user and why. For a visible change, add a screenshot in light and in dark mode.
- List the checks you ran and their results. If you skipped one, say so.
- Add a test for a bug fix or new behaviour in `crates/core`, `crates/pg`, `crates/sqlite` or `crates/db`. Add a case to `tools/keys-check.sh` when you change a shortcut or where the keyboard goes.
- Add a line to `CHANGELOG.md` if users will notice the change, under "## Unreleased" at the top. Add that heading if it isn't there.

Code written with AI is welcome. You answer for it as if you had typed it: read the diff, run the app, and be ready to explain it.

## License

Livingstone is under the [GNU General Public License, version 3](LICENSE). By opening a pull request you confirm that you have the right to contribute the code, and you release it under the same license. You keep your copyright.

## Checks

A pull request runs the first four on GitHub, without Postgres. Run them yourself first, it is quicker.

```sh
cargo clippy --workspace --all-targets   # no warnings
cargo test --workspace                   # SQLite only, unless LIVINGSTONE_TEST_PG is set
tools/features.py --check                # the feature lists match features.json
tools/web.sh --check                     # the browser build still compiles
tools/make-demo.sh                       # once: the demo database for the next one
tools/keys-check.sh                      # shortcuts and focus, off-screen
```

`tools/web.sh` needs the `wasm32-unknown-unknown` target and `llvm-tools` (see [Build](README.md#build)). `tools/keys-check.sh` needs the `timeout` command, from `brew install coreutils`.

If you touch `crates/core`, `crates/pg` or `crates/db`, run the tests on Postgres too. Use a throwaway server: the tests create and drop databases and end other Livingstone connections.

```sh
docker run --rm -d --name livingstone-test -p 55432:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres
LIVINGSTONE_TEST_PG=localhost:55432:postgres cargo test -p livingstone-db
docker stop livingstone-test
```

Without `LIVINGSTONE_TEST_PG` the Postgres tests skip themselves and still count as passed.

## Running the app

- `tools/dev.sh` runs it on the demo database and restarts it when you save.
- `tools/snap.sh out.png LIVINGSTONE_OPEN=orders` draws a window on the demo database to a PNG without showing it. `LIVINGSTONE_THEME=dark` gives the dark one.
- Set `LIVINGSTONE_CONFIG` to another config file whenever you start the binary yourself. Without it the app opens your real connections and settings.

## Rules for the code

**Data comes first.**

- Never write to a database unless the user asked for that write.
- Never send a user's SQL or a commit a second time. Only reads may be retried.
- The database enforces read-only connections. A check in the UI is extra, not a replacement.
- Edits commit in one transaction or not at all.
- Passwords go in the Keychain, and never in a config file, a log or an error message.

**Structure.**

- `crates/core` has no UI and no async runtime. Paging, edits, retries and SQL generation live there, not in the engines or the app.
- `crates/app` uses only `crates/db`, never an engine directly.
- The UI thread never waits on a database, a file or a process.
- Think twice before adding a dependency, and say in the pull request why it's worth it.

**Style.**

- Don't run `cargo fmt`. The code isn't formatted with it, so it would rewrite files you didn't mean to change. Match the lines around yours.
- Comments say why, or what a user sees. They don't repeat the code.
- `FEATURES.md` and the feature list in `README.md` are generated. Edit `features.json`, then run `tools/features.py`.

**The interface.**

- Livingstone is an explorer, not a manager. When in doubt, leave it out.
- Put a control where it's used. A setting is the last resort.
- Behave like a Mac app. `⌘T` is a new query, because `⌘N` means a new window on a Mac.
- Everything works from the keyboard. New shortcuts go in the menus and in the sheet in `crates/app/src/shortcuts.rs`.
- Check both light and dark mode.
- Keep text short and plain, without semicolons.

## Releases

The maintainer does this. In `CHANGELOG.md`, rename "Unreleased" to the new version, and set the same version in `Cargo.toml`. Commit, then run:

```sh
tools/release.sh
```

It runs every check above, takes the README's and the landing page's pictures again (`tools/screenshots.sh`), and builds the landing page with the browser demo (`tools/site.sh`). It publishes nothing. It ends with the commands that do, in order: commit the pictures, push the tag, publish the draft release, put the landing page online.

The tag starts `.github/workflows/release.yml`, which runs the tests, builds the app for Apple silicon, and makes a draft release with the changelog's notes. Try the app in the draft before you publish it.
