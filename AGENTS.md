# Livingstone, for coding agents

A macOS app in Rust and GPUI for browsing Postgres and SQLite databases.

Read [CONTRIBUTING.md](CONTRIBUTING.md) before changing anything. Its rules and checks apply to you too. [docs/architecture.md](docs/architecture.md) explains the database layer.

The rules agents get wrong:

- Don't run `cargo fmt`.
- Don't edit `FEATURES.md` or the README feature list. Edit `features.json` and run `tools/features.py`.
- Never start the app without `LIVINGSTONE_CONFIG`. Without it, the app opens the user's real connections and settings. `tools/snap.sh` and `tools/keys-check.sh` set it, and run without showing a window or taking focus.
- Look at your visible changes. `tools/snap.sh out.png` draws the window to a file. Check light and dark.
- Never run tests against a database you didn't start yourself.
- Without `LIVINGSTONE_TEST_PG`, Postgres tests skip themselves and still pass. Don't report them as run.
- Do what was asked, no more. Suggest other improvements instead of making them.
- Don't add a feature, setting or dependency nobody asked for.
- Commit, push and open pull requests only when the user asks.
- In a pull request, list the checks you ran with their real results, and what you couldn't test.
