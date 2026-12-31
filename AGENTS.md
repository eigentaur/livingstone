# Livingstone, for coding agents

A macOS app in Rust and GPUI for browsing Postgres and SQLite databases.

Read [CONTRIBUTING.md](CONTRIBUTING.md) before you change anything. Its rules and checks apply to you as they do to anyone. [docs/architecture.md](docs/architecture.md) explains the database layer.

These are the ones agents get wrong:

- Don't run `cargo fmt`.
- Don't edit `FEATURES.md` or the feature list in `README.md`. Edit `features.json` and run `tools/features.py`.
- Never start the app without `LIVINGSTONE_CONFIG`, or it opens the user's real connections and settings. `tools/snap.sh` and `tools/keys-check.sh` set it, and run without showing a window or taking focus.
- Look at your visible changes: `tools/snap.sh out.png` draws the window to a file. Check light and dark.
- Never run tests against a database you didn't start yourself.
- Postgres tests skip themselves without `LIVINGSTONE_TEST_PG` and still pass. Don't report them as run.
- Do what was asked and no more. Suggest other improvements instead of making them.
- Don't add a feature, a setting or a dependency nobody asked for.
- Commit, push and open pull requests only when the user asks.
- In a pull request, list the checks you ran and their real results, and what you couldn't test.
