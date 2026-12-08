# Contributing to gv

Thanks for helping. `gv` is small on purpose: it shells out to `gcloud` and `ssh` and makes no network calls of its own. Please keep it that way.

## Run, test, lint

```sh
cargo run -- --demo                         # the TUI with canned data, no gcloud
cargo test                                  # unit tests (no gcloud or network needed)
cargo fmt --check
cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --no-deps
```

Never point manual testing at VMs you do not own; `--demo` is the safe default. CI runs the same four checks on Linux. Rust 1.88+.

## Architecture tour

Layers, bottom to top; each depends only on the ones below it:

1. `model` (`src/model.rs`): plain data (`Project`, `Instance`, `Action`, `GvError`). No I/O.
2. `backend` (`src/backend/`): everything that touches the outside world.
   - `gcloud.rs`: gcloud calls, active project, `~/.gcloud/secret`, the hardened `Command` builder.
   - `cache.rs`: on-disk cache; reads are untrusted input.
   - `errors.rs`: raw stderr to a friendly title + hint.
   - `actions.rs`: interactive `gcloud compute ssh`.
3. `tui` (`src/tui/`):
   - `app.rs`: pure state. `App::key` maps a key to a `Cmd`; `App::apply` folds a worker `Msg` in. No I/O, so it is unit-testable.
   - `event_loop.rs`: owns the terminal, executes `Cmd`s, drains `Msg`s.
   - `ui/`: draws `&App`; read-only.
   - `connect/`: the ssh preflight (dry-run, probe, failure classification) and the handoff to ssh. Talks to the loop only through `Msg`.
4. `agent` (`src/agent.rs`): the non-interactive JSON CLI, built on `backend` and `model`.
5. `cli` (`src/cli.rs`): argument parsing and dispatch; `main.rs` just calls it.

### Where to add things

- A key in the TUI: handle it in `App::key` (`tui/app.rs`), return a `Cmd`, execute the `Cmd` in `event_loop.rs` if it needs I/O, add it to the hint list in `ui/hints.rs` (or `connecting.rs` `footer_keys`), update the README keybinding table and the `HELP` text in `cli.rs`. Add a key test in `app.rs`.
- A screen: add state to `App`, a `ui/<name>.rs` draw function dispatched from `ui/mod.rs`, and key handling in `App::key`. Add a render test using the `render` helper (a `TestBackend` that returns the frame as text), including a narrow size.
- A CLI command: extend `agent::is_agent`, `Cmd` and the parser in `agent.rs`, update `agent::HELP` (the test in `cli.rs` checks that every command is in the help), keep the JSON-on-stdout / JSON-error-on-stderr contract and document exit codes.
- An error mapping: add a branch to `friendly` in `backend/errors.rs` (and, for ssh failures in the connect flow, `tui/connect/failure.rs`) with a test using a representative stderr snippet. Order matters: more specific matches go first.

## Style

- Terminal widths: use the display-width helpers in `tui/ui/text.rs` (`w`, truncation helpers), never `.len()` or `.chars().count()`, for anything drawn.
- Glyphs and colors come from `tui/theme.rs` constants. Meaning must survive `NO_COLOR` (shape, not just color).
- Key hints go through `hints()` in `tui/ui/hints.rs`, in priority order (the tail is dropped on narrow terminals).
- One key-spelling convention in the UI and docs: `↵ esc tab ^t ^r ^y ^u` (caret for ctrl).
- Error wording: title in sentence case, no trailing period; hint is lowercase, actionable and says what to do next. Never show raw stderr; classify it.
- Doc comments on public items (`#![warn(missing_docs)]`); say what, side effects and errors. Comment only the why. A known shortcut gets `// shortcut: <limit>, <when to upgrade>`.
- No new dependencies for a few lines of code.

## Security rules

- Never build shell strings. Pass arguments as argv via `Command::args`. (`gv exec` text is deliberately left for the remote shell; do not widen that.)
- Validate any name that reaches gcloud (`[a-z0-9][a-z0-9._-]*`) and reject option-looking user input.
- Treat remote text (VM output, gcloud/ssh stderr, hostnames) and the cache as hostile: strip control characters before drawing or printing (`errors::strip_controls`), cap sizes.
- No network calls from `gv` itself. No telemetry.
- No secrets in logs, errors, cache or test fixtures. `~/.gcloud/secret` values are never printed.
- Cache and socket files stay private (`0700` dirs, `0600` files) and ownership-checked.
- Test fixtures use neutral data: `web-1`, `db-1`, project `my-project`, IPs from RFC 5737 (`192.0.2.x`, `198.51.100.x`, `203.0.113.x`) or `10.0.0.x`.

## Pull request checklist

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `RUSTDOCFLAGS='-D warnings' cargo doc --no-deps` pass
- [ ] New behavior has a test (state tests in `app.rs`, render tests for UI, pure-function tests for parsing)
- [ ] Narrow terminal (about 57 columns) still renders sanely
- [ ] README / `--help` / CHANGELOG updated when user-visible
- [ ] Security rules above respected; no real project names, IPs or emails in the diff
- [ ] Commits are focused and explain why

## License

By contributing you agree that your contribution is dual licensed under `MIT OR Apache-2.0`, the same as the project (see the README).
