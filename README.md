# gv

Find and connect to Google Cloud VMs from the terminal: a fuzzy-search picker for projects and instances, ssh or IAP ssh with a live connecting screen, and a JSON CLI for scripts and agents.

```
╭──────────────────────────────────────────────────────────────────────────╮
│ gv  p1   3 VMs · ● 3 running                ⠋ refreshing · cached 3m ago │
│                                                                          │
│ › type to filter  (name, zone, ip)                                       │
│                                                                          │
│       NAME              ZONE              STATE         IP               │
│ ▌ ●   api-prod          us-east1-b        running       192.0.2.1        │
│   ●   db-prod           us-east1-c        running       -                │
│   ●   web-1             europe-west1-b    running       192.0.2.2        │
│                                                                          │
│ ↵ ssh  ^t iap  tab project  ^y copy ip  ^r reload  esc quit              │
╰──────────────────────────────────────────────────────────────────────────╯
```

Pressing `^t` (or `↵` after `gv ssh --iap`) opens the connecting screen:

```
╭──────────────────────────────────────────────────────────────────────────╮
│                          Connecting to api-prod                          │
│              us-east1-b  ·  through IAP tunnel  ·  e2-medium             │
│                                                                          │
│                    ⠸ Opening IAP tunnel          0.0s                    │
│                                                                          │
│                                esc cancel                                │
╰──────────────────────────────────────────────────────────────────────────╯
```

(Frames above come from the test renderer with neutral fixture data; run `gv --demo` to see the real thing without gcloud.)

`gv` is a thin layer over the `gcloud` and `ssh` you already have. It makes no network calls of its own.

## Features

- Fuzzy filter over VM name, zone and external IP; project picker with the same filter.
- Instant start from a local cache, refreshed in the background (stale-while-revalidate).
- ssh and ssh through Identity-Aware Proxy (IAP), with errors shown inside the TUI and a retry/fallback key.
- Fast connects: the ssh command is resolved once, then reused (see "How connecting works").
- Colorblind-safe status glyphs (shape, not just color); honors `NO_COLOR`.
- Non-interactive JSON CLI: `list`, `projects`, `resolve`, `exec`, `cp`, with stable exit codes.
- Also usable as a Rust library.

## Providers

- **GCP** via `gcloud` (the default) is full-featured: listing, the picker, ssh (direct and IAP), `exec`, `cp`, and tunnels.
- **AWS** via the AWS CLI v2 is listing and auth only for now. `gv list`, `gv projects` and the picker work; `ssh`, `exec`, `cp` and `tunnel` print a "not supported yet" error. Select it with `gv use aws` (or ^g in the picker). An AWS "project" is a profile (`aws configure list-profiles`); the region comes from the profile or `AWS_REGION`. Sign in with `aws sso login`. Agent commands never reauth on their own. It is verified only against fixtures, not a real AWS account yet.
- Not supported yet for AWS: credentials from env vars alone with no profile, and listing more than one region.

### Getting started

The first time you run `gv` it opens a short setup screen: it shows which of `gcloud` and `aws` it found, you tick the clouds you want gv to use and press enter. Nothing is assumed, and no login starts until you pick a cloud. Re-open it any time with `gv setup` or `^g` in the picker; `gv use aws` / `gv use gcp` switches the active cloud from the shell, and `gv use` lists what is enabled and installed. With neither CLI installed the screen shows where to get one (`gv --demo` works without any). Scripts and agent commands never see the screen and fall back to the installed CLIs. Each cloud keeps its own cache, so switching never mixes projects.

Precedence: `GV_PROVIDER` env var (an unknown value is rejected with a usage error), then the saved pick if it is still enabled, then the first enabled cloud, then the first installed one. To add one, see [CONTRIBUTING.md](CONTRIBUTING.md#adding-a-provider).

## Requirements

- `gcloud` (Google Cloud CLI, `gcloud auth login`) and/or the AWS CLI v2 (`aws sso login`); at least one.
- OpenSSH `ssh` (and `scp` for `gv cp`).
- Linux or another Unix (uses unix APIs via `rustix`; CI runs on Linux only).
- Rust 1.88 or newer, only if building from source.
- Optional: `wl-copy` or `xclip` for `^y` (copy IP).

## Install

Prebuilt binaries (Linux x86_64 and aarch64, no Rust needed):

```sh
curl -LsSf https://github.com/ArturMinelli/gv/releases/latest/download/gv-installer.sh | sh
```

Or from a checkout:

```sh
git clone https://github.com/ArturMinelli/gv gv
cd gv
cargo install --path .
```

or just build it: `cargo build --release` (binary at `target/release/gv`). It is not published on crates.io.

## Quick start

```sh
gv --demo          # try the UI with canned data, no gcloud needed
gv                 # picker for gcloud's current project
gv project         # start on the project picker
gv ssh web         # pre-filtered picker; a single match connects at once
gv ssh --iap web   # same, through IAP
gv refresh         # refetch projects and VMs into the cache
```

`gv` and `gv project` need an interactive terminal. `gv ssh <query>` uses the cache for the single-match shortcut; if nothing matches it exits with a usage error (run `gv refresh`).

## Keybindings

Main list:

| Key | Action |
| --- | --- |
| type | filter by name, zone, ip (space-separated terms) |
| `↵` | ssh (IAP if started with `gv ssh --iap`) |
| `^t` | ssh via IAP |
| `^o` | open a detached tunnel to the selected VM (popup: ports, then direct or IAP); it keeps running after gv quits |
| `^l` | tunnels card: list, stop (`x`); quitting gv never stops tunnels |
| `tab` or `^p` | open the project picker |
| `^y` | copy the selected VM's external IP (needs `wl-copy` or `xclip`) |
| `^r` | reload VMs |
| `↑` `↓` or `^k` `^j` | move selection |
| `^u` | clear the filter |
| `backspace` | delete a character |
| `esc` | dismiss an error banner, otherwise quit |
| `^c` | quit |

Project picker: type to filter, `↵` select, `↑↓` / `^j` `^k` move, `esc` / `tab` / `^p` back.

Connecting screen: `esc` cancels (and `^c` quits). After a failure: `↵` retries (or, after a failed IAP attempt where plain ssh may work, ssh directly), `^t` tries via IAP when the attempt was plain ssh, `esc` goes back.

Selecting a different project runs `gcloud config set project`, so it changes gcloud's active project.

## Usage

```
gv                       VM picker for the current project
gv project               open on the project picker
gv ssh [--iap] [query]   pre-filtered picker; a single match connects at once
gv refresh               refetch projects + instances into the cache
gv tunnel [--iap] [--detach] <vm> [LOCAL:]REMOTE   forward a local port to a VM (see Tunnels)
gv --demo                canned data, no gcloud (combine with the commands above)
gv --help                help; `gv help agent` for the agent commands
gv --version             print the version
```

### Agent / JSON mode

For scripts and coding agents: no TUI, no tty, no prompts. Results are JSON on stdout; errors are one JSON line on stderr.

```
gv list [--project P] [--refresh]     JSON array of {name,zone,status,ip,internal_ip,machine_type}
gv projects [--refresh]               JSON array of {id,name}
gv resolve <query> [--project P]      the one matching VM as JSON, plus "project"
gv exec <vm> [--project P] [--timeout SECS] -- <cmd...>
gv cp <src> <dst> [--project P]       scp -r; either side may be <vm>:<path>
gv tunnel [--iap] [--detach] [--json] [--project P] <vm> [LOCAL:]REMOTE
gv tunnel list [--json]               forwards gv started: LOCAL REMOTE VM STATE AGE
gv tunnel stop PORT|VM|--all [--json] stop the forward on a local port, all forwards to a VM, or all
```

- `--project` defaults to gcloud's current project.
- Data comes from the cache unless `--refresh` is given or the cache is missing. `exec` and `cp` re-fetch once if the VM is not found or not RUNNING in the cache.
- `resolve` and `list` fuzzy-match `<query>` like `gv ssh`. `exec`, `cp` and `tunnel` need an exact VM name: an unknown or partial name exits 3 and lists the fuzzy matches in `candidates`.
- `exec` runs over non-interactive ssh with `BatchMode=yes`; remote stdout/stderr pass through and the exit code is the remote command's. It joins `<cmd...>` with spaces and the remote shell parses it, so pass one quoted string for pipes or redirects.
- `cp` allows one remote side only; local paths must not start with `-`.
- VM, zone and project names are validated against `[a-z0-9][a-z0-9._-]*` before gcloud is run.

Example:

```
$ gv list --project my-project
[{"name":"web-1","zone":"us-east1-b","status":"RUNNING","ip":"192.0.2.2","internal_ip":"10.0.0.2","machine_type":"e2-medium"}]

$ gv exec web-1 --project my-project --timeout 30 -- 'uptime'
 12:00:01 up 3 days, ...

$ gv resolve nope; echo $?
{"error":"not_found","message":"no VM matches 'nope'"}
3
```

Exit codes:

| Code | Meaning |
| --- | --- |
| 0 | ok |
| 1 | generic error (including `--timeout` expiry and no project set) |
| 2 | usage error (including `--timeout` above 86400) |
| 3 | VM not found |
| 4 | ambiguous; the error JSON has a `candidates` array |
| 5 | auth: run `gcloud auth login`; agent commands never re-authenticate interactively, even on a tty |
| 6 | VM is not RUNNING |
| other (`exec`) | the remote command's exit code (255 = ssh failure) |

### Use with coding agents

`gv` embeds a skill for Claude Code-style agents (source: `skills/gv/SKILL.md`). Install it for your user:

```sh
gv skill install                         # ~/.claude/skills/gv/SKILL.md
gv skill install --dir .claude/skills    # or just for one project
gv skill print > SKILL.md                # any other agent
gv skill status                          # is the installed skill current?
```

An installed skill carries a version stamp. After you upgrade `gv`, the TUI mentions once that an installed skill is outdated; update it with `gv skill install`. `gv skill status` checks at any time. `gv` never changes the skill on its own.

## Tunnels

`gv tunnel [--iap] <vm> [LOCAL:]REMOTE` forwards `localhost:LOCAL` to port `REMOTE` on the VM, over `gcloud compute ssh -N -L` (or IAP with `--iap`). A bare `5432` means `5432:5432`.

```
$ gv tunnel prod-db 5433:5432
connecting…
⇄ localhost:5433 → prod-db:5432 · up (Ctrl-C to stop)
```

On a terminal the tunnel stays attached until Ctrl-C, or until gcloud exits, which is an error. `--detach` returns at once and leaves it running; stop it later with `gv tunnel stop 5433`. `--json`, or a non-tty stdout, implies `--detach` and prints one JSON line. `gv tunnel stop VM` with several forwards asks which on a terminal and otherwise stops them all. `gv tunnel list` shows the forwards gv started (`up` or `dead`); `gv tunnel stop VM` stops all of a VM's forwards. `gv tunnel stop --all` keeps going past individual failures: JSON is `{"stopped":[ports]}`, plus `"failed":[{"local":N,"message":"..."}]` when something failed, and the exit code is 1 if any failed. A start refuses with "Port P is held by another user" if the port's listener belongs to another local user. Only `127.0.0.1` is bound, and the registry lives in the gv cache directory.

**Security:** a tunnel has no authentication. On a shared machine, any local user can connect to the forwarded port and reach the VM service with your access. Do not tunnel sensitive services on shared hosts. Tunnel logs (`<cache>/gv/tunnels/<port>.log`) are not size-capped while a tunnel runs (known limitation).

## How connecting works

1. Dry-run: `gcloud compute ssh --dry-run` prints the exact `ssh` command gcloud would run. gcloud's own start-up is slow, so `gv` runs this once (the TUI does it in the background shortly after you highlight a RUNNING VM) and caches the resulting argv.
2. Probe: `gv` runs that `ssh` quietly (`BatchMode`, `ConnectTimeout=20`, command `true`) with a ControlMaster socket and `ControlPersist=60`. The connecting screen shows its progress; failures are classified into short messages.
3. Direct ssh: once the master is up, `gv` hands the terminal to the same `ssh` command attached to that socket, so the session opens without another handshake.

If a cached command stops working (new host key, new IP), the entry is dropped and the full flow runs once. If the dry-run output cannot be parsed, `gv` falls back to plain `gcloud compute ssh`. `gv ssh <query>` with a single match skips the TUI and runs `gcloud compute ssh` directly.

## Files and data

| Path | What |
| --- | --- |
| `$XDG_CACHE_HOME/gv/` (else `~/.cache/gv/`) | `projects.json`, `instances-<project>.json`, `ssh-argv.json`. Directory `0700`, files `0600`. |
| `$XDG_RUNTIME_DIR/gv/` (else `/tmp/gv-$USER/`) | ssh ControlMaster sockets. Used only if the directory is private and owned by you; otherwise multiplexing is off. |
| `~/.gcloud/secret` (optional) | `KEY=VALUE` lines (optionally `export KEY=VALUE`) loaded into the environment of gcloud calls. Only `CLOUDSDK_*` and `GOOGLE_*` keys are used. Ignored, with a warning, unless it is owned by you and mode `600`. Never printed. |

The cache holds VM names, zones, status, machine types, IPs, project ids/names and the resolved `ssh` argv (which can contain a key path and a user@host). No credentials or tokens are stored. An `XDG_CACHE_HOME` not owned by the owner of `$HOME` is ignored.

To clear everything: `rm -rf ~/.cache/gv` (or `$XDG_CACHE_HOME/gv`). Stale ssh masters expire on their own 60 seconds after the last session; they live in the socket directory above.

## Security model

- Everything runs as argv (`Command::args`); no shell strings are built. Remote `exec` text is by design interpreted by the remote shell.
- Names that reach gcloud are validated (`[a-z0-9][a-z0-9._-]*`); `cp` rejects local paths starting with `-`.
- No network calls of its own; only `gcloud`, `ssh`, `scp` and optionally `wl-copy`/`xclip` are spawned.
- Cache files are treated as untrusted input: size-capped, entry-capped, names validated, and a cached ssh command is replayed only if it is an absolute path ending in `ssh` with no NUL/newline.
- Text from gcloud and ssh is stripped of control characters before it is shown.
- Host keys: gcloud's own policy wins. Agent `exec`/`cp` pass `StrictHostKeyChecking=accept-new` only as a hint (ssh keeps the first `-o` value, which is gcloud's), so gv never weakens it. gcloud trusts a new VM's key on first connect and then pins it.
- Credentials stay with gcloud. `gv` never reads tokens and never logs secrets.

This is a summary, not a guarantee; see [SECURITY.md](SECURITY.md).

## Environment variables

| Variable | Effect |
| --- | --- |
| `NO_COLOR` | non-empty: plain styling in the TUI and no color in error output |
| `XDG_CACHE_HOME` | cache location (must be owned like `$HOME`) |
| `XDG_RUNTIME_DIR` | ssh socket directory (`gv/` inside); falls back to `/tmp/gv-$USER` |
| `CLOUDSDK_CONFIG`, `CLOUDSDK_ACTIVE_CONFIG_NAME` | read when finding the active project, as gcloud does |
| `CLOUDSDK_*`, `GOOGLE_*` | inherited by gcloud; also settable via `~/.gcloud/secret` |
| `LANG`, `LC_*` | scrubbed for spawned gcloud/ssh (`LANG=C.UTF-8`) so VMs do not print locale warnings |

## Troubleshooting

- IAP 4033 / "IAP isn't authorized for this VM": you need `roles/iap.tunnelResourceAccessor` on the project. If the VM has a public IP, press `↵` on the failure screen to ssh directly.
- IAP 4003 / "couldn't reach the VM": allow firewall ingress from `35.235.240.0/20` on tcp:22 and make sure the VM is running.
- "Host key changed": run `ssh-keygen -R <ip> -f ~/.ssh/google_compute_known_hosts` (or delete that line), then retry.
- "Sign-in needed": run `gcloud auth login`. The TUI, `gv ssh` and `gv refresh` offer to do it on a terminal; agent commands exit 5 instead.
- "SSH key was rejected": your key is not on the VM (OS Login or metadata); check `roles/compute.osLogin`.
- A VM is missing or stale: `^r` in the TUI, or `gv refresh`.
- "No external IP" on `^y`: the VM has none; use IAP.

## Library use

The crate also builds as a library (`gv`); see `cargo doc --open`. It needs an authenticated `gcloud`:

```rust
use gv::backend;

if let Some(project) = backend::current_project() {
    for vm in backend::fetch_instances(&project)? {
        println!("{} {} {}", vm.name, vm.zone, vm.status);
    }
}
# anyhow::Ok(())
```

The API is not yet stable.

## Project layout

```
src/
  main.rs            thin binary: calls gv::cli::main
  lib.rs             crate docs, module list
  cli.rs             argument parsing, dispatch, `gv ssh` / `gv refresh`
  agent.rs           JSON CLI: list, projects, resolve, exec, cp
  agent/tunnel.rs    `gv tunnel`: start (attached/detached), list, stop
  model.rs           plain data types (Project, Instance, Action, GvError)
  backend/
    gcloud.rs        gcloud calls, active project, secret env, hardened Command
    cache.rs         on-disk cache (projects, instances, ssh argv)
    errors.rs        raw gcloud/ssh stderr to friendly title + hint
    actions.rs       interactive gcloud ssh with stderr summarizing
  tui/
    app.rs           pure App state: key -> Cmd, Msg -> state
    event_loop.rs    owns the terminal, runs Cmds, drains Msgs
    refresh.rs       background fetch workers
    fuzzy.rs         filter scoring and match positions
    theme.rs         palette, glyphs, NO_COLOR
    demo.rs          canned data for --demo
    ui/              rendering: list, picker, connecting, hints, status, text helpers
    connect/         preflight (dry-run, probe), argv rewriting, failure classification, ssh handoff
skills/
  gv/SKILL.md        agent skill for Claude Code-style agents
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: [SECURITY.md](SECURITY.md). Changes: [CHANGELOG.md](CHANGELOG.md).

## Disclaimer

Unofficial project, not affiliated with or endorsed by Google. Google Cloud and gcloud are trademarks of Google LLC.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
