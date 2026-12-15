# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- First-run setup screen in the TUI (`gv setup` re-opens it, `^g` too): choose which clouds gv uses, with installed CLIs detected for you. `gv use [gcp|aws|auto]` shows or switches the active cloud and marks enabled ones; the cloud name shows in the header; install instructions appear when no CLI is found. Scripts and agent commands fall back to the installed CLIs.
- `GV_PROVIDER` env var selects the cloud provider (default `gcp`; an unknown value is rejected with a usage error).
- Added AWS provider (listing and auth only, `GV_PROVIDER=aws`).

### Changed
- Internal: cloud access moved behind a `Provider` trait (`src/backend/provider.rs`), with GCP as the only implementation. No user-visible change for GCP.
- `gv ssh` passes `--quiet` after `--tunnel-through-iap` instead of before it. Same behaviour; only the argument order differs.
- Tunnel registry entries gain an optional `provider` field. Existing entries still load.

## [0.2.1] - 2026-12-10

### Fixed
- `gv tunnel stop` now also stops a forward whose `gcloud` process died but whose `ssh` child lived on and kept the port; `gv tunnel list` reports such a forward as up instead of dead.
- A failed tunnel start (busy port, IAP not authorized) no longer leaves a `.lock` file behind.

## [0.2.0] - 2026-12-10

### Added
- `gv skill install` stamps the skill with the gv version. After an upgrade, the TUI mentions once that an installed skill is outdated; `gv skill status` reports it on demand. gv never changes the skill on its own.
- The TUI remembers the last project and reopens on it at startup.
- Tunnels: `gv tunnel [--iap] [--detach] VM [LOCAL:]REMOTE`, `gv tunnel list`, `gv tunnel stop PORT|VM|--all` (JSON for agents), and in the TUI `^o` (open a detached tunnel: ports, then route) and `^l` (tunnels card) with a `⇄ port` badge on VM rows. TUI tunnels always keep running after gv quits.

### Changed
- **Breaking:** agent `exec`, `cp` and `tunnel` require an exact VM name. Unknown or partial names exit 3 and list fuzzy matches as `candidates`; `resolve` and `list` still fuzzy-match.
- Agent commands never run `gcloud auth login`: expired credentials exit 5, even on a tty.
- `exec --timeout` is capped at 86400s (larger values exit 2).
- `gv tunnel stop` continues past individual failures and reports them in a `failed` list (exit 1).

### Security
- A tunnel start refuses a port whose listener belongs to another local user, and concurrent starts of the same port fail cleanly.
- The TUI validates VM name, zone and project before starting a tunnel.
- Docs: forwarded ports are open to every local user on a shared host; README host-key wording corrected.

## [0.1.0] - 2026-12-08

### Added
- Dual license: `MIT OR Apache-2.0`.
- `gv --version` / `-V`.
- Fuzzy-search TUI for GCP VMs: project picker, VM list with colorblind-safe status glyphs and a state column, copy IP (`^y`).
- ssh and ssh through IAP (`^t`, `gv ssh --iap`); `gv ssh <query>` connects at once on a single match.
- Animated connecting screen with background preflight (dry-run, ssh probe via ControlMaster), honest stage labels, and in-TUI failure screens with retry and IAP fallback.
- Fast direct-ssh connect: resolved ssh argv is cached and reused.
- Non-interactive JSON CLI for scripts and agents: `gv list|projects|resolve|exec|cp` with documented exit codes.
- Non-blocking project switch and per-resource loading states; cache-first start with background refresh.
- Friendly error handling across ssh, gcloud, cache and the TUI; failure output with icon and color on a tty, honoring `NO_COLOR`.
- Library crate (`gv`) with a thin binary.

### Changed

- Consistent look across list, picker and connecting views.
- Local locale is no longer forwarded over ssh (no more remote `setlocale` warnings).
- Removed the Nautilus and Cursor actions.
- Minimum supported Rust is now 1.88 (what `ratatui 0.30` already required); CI checks it.
- Agent commands (`gv list|projects|resolve|exec|cp`) are parsed with clap; usage errors name the missing argument.
- Internals: `search` module (fuzzy filter) and `backend::errors::is_auth` moved out of `tui`; one shared name validator and process-group kill; `rustix` replaces `/proc` and hardcoded `O_NOFOLLOW`.

### Fixed

- Errors such as "not authorized" were mistaken for an expired login (opening `gcloud auth login` or exiting 5); only gcloud's sign-in phrases count now.
- Non-UTF-8 command-line arguments no longer panic.

### Security

- Hardening from an internal audit: argv-only process execution, input validation, untrusted-cache handling, private cache and socket directories, control-character stripping of remote text, and `~/.gcloud/secret` honored only when owned by you and mode 600.
