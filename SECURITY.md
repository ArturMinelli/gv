# Security Policy

## Supported versions

There is no stable release yet. Until one exists, only the latest commit on the default branch is supported. After the first release, the latest release will be supported.

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's private vulnerability reporting on the repository's Security tab. (Maintainer: enable private vulnerability reporting in the repository settings so this works.)

Include the version or commit, what you did, what you expected and what happened. A minimal reproduction helps.

## Response expectations

This is a volunteer-maintained project. We will try to acknowledge reports promptly, tell you whether we consider them in scope, and credit you in the fix unless you prefer otherwise. No fixed response times are promised.

## Scope

In scope:

- argv or command injection through VM, zone, project or path arguments
- escape-sequence or control-character injection into the terminal from remote or gcloud text
- unsafe handling of the cache, socket directory or `~/.gcloud/secret` (permissions, ownership, symlink or race issues)
- leaking secrets to output, logs or the cache
- anything that makes `gv` replay an attacker-chosen command

Out of scope:

- vulnerabilities in `gcloud`, `ssh`, `scp` or the Google Cloud platform itself
- attacks that already require root, or control of the user's `gcloud` binary or `PATH`
- `gv exec` running the command you asked for: the remote shell interprets the string by design
- a compromised VM doing what a VM can do to an ssh session you chose to open
- denial of service by a user against themselves

## Threat model

- Same-user cache tampering: another process running as you (or a bad shared `XDG_CACHE_HOME`) can edit the cache. Reads are size- and count-capped, names are validated, and a cached ssh command is replayed only if it is an absolute path to `ssh` with no NUL/newline. This does not defend against an attacker who can already run code as you.
- Cache or socket directory of another user: `XDG_CACHE_HOME` not owned like `$HOME` is ignored; the ssh socket directory is used only if it is private and owned by you.
- Hostile VM output: remote text is stripped of control characters before it is drawn, so a VM cannot inject terminal escape sequences through names or error text.
- Hostile gcloud output: gcloud JSON is parsed defensively, names are validated, unknown formats become a generic error, and the dry-run output is accepted only if it parses to an `ssh` command.
- Argv injection: no shell strings are built; user-controlled names are validated and option-looking input is rejected before it reaches gcloud, ssh or scp.
- Secrets: `gv` stores no credentials; `~/.gcloud/secret` is honored only if owned by you with mode 600, only for `CLOUDSDK_*`/`GOOGLE_*` keys, and is never printed.
- Network: `gv` makes no network calls; everything goes through `gcloud` and `ssh`, whose security properties apply.
- Host keys: agent `exec`/`cp` use `StrictHostKeyChecking=accept-new` (trust on first use; changed keys fail). Interactive sessions use the options gcloud generates.
