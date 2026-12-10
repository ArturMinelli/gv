# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- Tunnels: `gv tunnel [--iap] [--detach] VM [LOCAL:]REMOTE`, `gv tunnel list`, `gv tunnel stop PORT|VM|--all` (JSON for agents), and in the TUI `^o` (open a detached tunnel: ports, then route) and `^l` (tunnels card) with a `⇄ port` badge on VM rows. TUI tunnels always keep running after gv quits.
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
- Agent `exec`, `cp` and `tunnel` require an exact VM name (unknown or partial names exit 3 with fuzzy `candidates`); agent commands never run `gcloud auth login`, so expired credentials exit 5; `exec --timeout` is capped at 86400s; `tunnel stop` continues past failures and reports them in `failed`; a tunnel start refuses a port held by another local user and fails cleanly on concurrent starts.
- Internals: `search` module (fuzzy filter) and `backend::errors::is_auth` moved out of `tui`; one shared name validator and process-group kill; `rustix` replaces `/proc` and hardcoded `O_NOFOLLOW`.

### Fixed

- Errors such as "not authorized" were mistaken for an expired login (opening `gcloud auth login` or exiting 5); only gcloud's sign-in phrases count now.
- Non-UTF-8 command-line arguments no longer panic.

### Security

- Hardening from an internal audit: argv-only process execution, input validation, untrusted-cache handling, private cache and socket directories, control-character stripping of remote text, and `~/.gcloud/secret` honored only when owned by you and mode 600.
