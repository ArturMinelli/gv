---
name: gv
description: How to use gv, a Rust CLI, for finding, accessing and running commands on Google Cloud (GCP) VMs. Use this skill whenever the user mentions gv, GCP/Google Cloud VMs or instances, "access/ssh into vm X", "run X on vm Y", "copy a file to/from a vm", "which VMs are in project Z", VM IPs, or checking something on a server — even if they don't say "gv". Always use it before reaching for raw `gcloud compute ssh/scp`.
---

# gv

gv is a Rust CLI that lists GCP projects and VMs and connects to them. Its human mode is an interactive TUI; for agents it has a **non-interactive JSON mode**. Use only the subcommands below.

## Hard rules

- Never run bare `gv`, `gv ssh` or `gv project`: they open an interactive TUI/tty session that an agent can't drive.
- Never run `gcloud auth login` yourself (exit 5). Tell the user to run it, e.g. `! gcloud auth login`, then retry.
- Never start/stop/reset a VM unless the user asks (exit 6 = VM not running; report it).
- Treat every VM as shared and possibly production. Prefer read-only commands (`ls`, `cat` of non-secret files, `systemctl status`, `journalctl`, `df`, `ps`, `docker ps`, `tail`). Confirm with the user before anything destructive or state-changing (rm, restart, kill, writes, package installs, deploys, `cp` that overwrites remote files).
- Never print secrets found on the VM (env files, tokens, keys, passwords, `printenv`, `docker inspect` env). If a command would show them, filter or redact (`cut -d= -f1`, `grep -v`) and say you did.

## Binary

`which gv`. If missing, install from the repo with `cargo install --path .` (or `cargo build --release` and use `target/release/gv`).

## Commands

```bash
gv projects [--refresh]                 # [{id,name}]
gv list [--project P] [--refresh]       # [{name,zone,status,ip,internal_ip,machine_type}]
gv resolve <query> [--project P]        # the single match + "project"; exit 3 none, 4 ambiguous
gv exec <vm> [--project P] [--timeout SECS] -- <cmd...>   # non-interactive ssh; remote stdout/stderr and exit code pass through
gv cp <src> <dst> [--project P]         # scp, recursive; <vm>:<path> on either side
gv tunnel [--detach] [--iap] [--project P] <vm> [LOCAL:]REMOTE   # localhost:LOCAL -> vm:REMOTE; a bare PORT means the same port on both ends
gv tunnel list [--json]                 # forwards gv started: LOCAL REMOTE VM STATE AGE
gv tunnel stop <PORT|VM|--all>          # stop one forward, all forwards to a VM, or everything
```

Output is JSON; parse with `jq`. Reads come from a cache; add `--refresh` if stale (exec/cp re-fetch once on their own). `resolve` and `list` fuzzy-match; `exec`, `cp` and `tunnel` need the exact VM name (unknown or partial names exit 3 with fuzzy matches in `candidates`). Without `--project`, gcloud's current project is used. `gv help agent` prints this contract.

## Workflow

1. Name known? `gv resolve <name> [--project P]` to confirm VM and project. Name unknown or "which VMs are in project Z"? `gv projects`, then `gv list --project Z`.
2. `gv exec <vm> --project P --timeout 60 -- <cmd>`; always give `--timeout`. Report the remote exit code and relevant output.
3. Files: `gv cp ./local.txt vm:/tmp/local.txt` (upload) or `gv cp vm:/var/log/x.log ./x.log` (download). Prefer `/tmp` or the user's home as the remote target; confirm before overwriting.

## Quoting

exec joins everything after `--` with spaces and the remote shell parses it. Keep it one quoted string when it uses pipes, redirects, globs or `&&`, otherwise they run locally:

```bash
gv exec web-1 --project prod -- 'journalctl -u app -n 50 --no-pager | grep -i error'
```

Single-quote the command and avoid putting user-supplied text unescaped into it.

## Tunnels

`gv tunnel` forwards a local port to a port on a running VM (`gcloud compute ssh -N -L`). Always pass `--detach`: attached mode (the default on a terminal) blocks until Ctrl-C, and a non-tty stdout implies it anyway. A detached tunnel outlives the command; it prints one JSON line (`state` is `up`), and `gv tunnel list` shows what is still up.

- Before opening a tunnel to a production VM, confirm with the user first (same as for destructive commands).
- Stop it with `gv tunnel stop <PORT>` as soon as you are done. Never leave a tunnel running.
- Tunnels only bind 127.0.0.1 but have no authentication: any local user on a shared machine can reach the forwarded service. Don't tunnel sensitive services on shared hosts.
- `gv tunnel up <vm> <spec>` is the start form for a VM named `list` or `stop`.

## Errors and exit codes

Errors are one JSON line on stderr: `{"error","message","candidates"?}`.

- 3 not found: check spelling with `gv list`; try `--refresh` or another project.
- 4 ambiguous: show `candidates` to the user and ask, or pick only if one matches the user's words exactly. Don't guess.
- 5 auth: see hard rules. 6 VM not running: report, don't start.
- 2 usage (includes `--timeout` above 86400), 1 generic (includes `--timeout` expiry, a tunnel that exits, a port that is already in use, or a `tunnel stop` that failed): read `message`. 255 = ssh itself failed (network, key, firewall), not the remote command.

## Projects

Pass `--project P` explicitly on every call rather than relying on gcloud's current project (the TUI project picker is off-limits). If the user names no project and the VM name exists in several, treat it as ambiguous and ask.
