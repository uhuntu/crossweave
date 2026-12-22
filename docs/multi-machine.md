# Multi-machine & Extra Homes

## Extra homes (dual-boot / mounted partitions)

On a dual-boot machine or when another OS's disk is mounted locally (e.g. a Windows partition at `/mnt/win`), `cw` can read those session stores directly alongside your primary home — no sync, no ssh, no daemon:

```bash
# ~/.config/crossweave/homes (one path per line; `#` comments ignored)
echo /mnt/win > ~/.config/crossweave/homes
# or per-run via env var (colon-separated on POSIX, semicolon on Windows):
CROSSWEAVE_EXTRA_HOMES=/mnt/win cw
# show only sessions from a specific home (or `local` for primary only):
cw --home win                   # shorthand for `cw sessions --home win`
cw --home /mnt/win              # also works directly without prior configuration
cw --home local                 # primary home only
```

A Windows mount root (such as `/mnt/win`) automatically expands its `Users/*` subdirectories (skipping built-in system folders like `Public`, `Default`, `All Users`); a direct user home path (such as `/mnt/win/Users/Administrator`) is read as-is, and an unmounted path is skipped quietly. Extra-home sessions merge into `cw`, `cw sessions`, `cw ui`, `cw search`, `cw show`, `cw note`, and `cw wiki`; `cw delete` works with the usual confirmation and backup, while `cw rename` refuses to modify extra-home stores in place. Resuming one (`cw resume <N>` / `cw <N>`) automatically hands its context off to a fresh session of the same tool in your current environment instead of attempting an in-place native resume.

## Other machines

A session that happened on the laptop does not exist on the desktop — each tool's store is per-machine, and no amount of local reading can answer "where was that conversation". crossweave's answer is an index, not a service: every machine publishes a small JSON file describing its own sessions, and the files meet in a directory you sync yourself (Syncthing, git, Dropbox — anything that moves files):

```bash
mkdir -p ~/.config/crossweave/machines   # the directory's existence is the switch
# point your sync tool of choice at it, on every machine that runs cw
```

From then on every listing refreshes this machine's index in that directory (metadata only — tool, id, title, directory, timestamp; the transcripts never leave the machine they live on), and `cw sessions --machines` merges the others in: local rows first, then a second section of remote rows, each naming the machine it lives on. A row the local store also holds — mirrored stores do this — stays a plain resumable local row. A truly remote row resumes where it lives: `cw resume <N>` (or `cw <N>`) opens an ssh session to that machine and runs `cw resume` there, in your terminal — the session's own tool, on its own machine, with its own files; quitting it brings you back. Words after the row ride along as they would locally. The handoff to a different tool still refuses a remote row, naming the machine, since the transcript would have to travel. Without the directory nothing changes: no publish, no merge, no new behavior to learn — and `CROSSWEAVE_MACHINES_DIR` moves the directory, `CROSSWEAVE_MACHINE_NAME` overrides the name a machine publishes under. Indexes older than two weeks drop out of the merge with a note: a machine unused that long is a ghost, not a pointer.

No always-on sync tool? The pull mode needs none: `cw sessions --machines 241 149` — each target is any ssh destination (an alias from `~/.ssh/config` works as-is, jump hosts included), and cw has the remote run `cw machines`, which prints that machine's index JSON on the spot. Nothing is configured, nothing is stored. A target that is unreachable, or still runs a cw older than this feature, costs one stderr line and never takes the listing down — the remote pays one `cw update`, and a password-only host needs key auth (or a live mux master), since the pull runs BatchMode rather than hang at a login prompt. The two transports feed the same merge: a synced directory and ssh targets mix freely in one `--machines`.

`cw machines` is the overview: this machine, every machine in the sync directory, and any ssh destinations you name (`cw machines 241-tunnel 149-tunnel`) or have named before, each with its cw version, session count, newest session and how fresh its index is — the quick answer to "which machines can cw see, and are they current?". Piped (which is how an ssh pull meets it) or with `--json`, it prints this machine's index JSON instead, as it always has, so older cw installs pulling from this one are unaffected.

You name an ssh destination once. Every target that answers a pull — from `cw machines <targets>` or `cw sessions --machines <targets>` — is remembered (in `~/.cache/crossweave/ssh_targets.json`, a cache, not a config: delete it and nothing breaks), and from then on a bare `cw machines` or `cw sessions --machines` pulls them again on its own; a plain `cw` stays offline. A target that does not answer is never remembered, and a remembered one that is down costs one stderr line rather than being forgotten — the machine may just be off — while `cw machines --forget <target>` drops it for good. Two aliases that reach the same machine are pulled once, through the newest one that worked, and a machine the sync directory already covers is not pulled at all. Several targets are pulled at once, so a host that is off holds up no other.

A pull over ssh brings back the machine's notes too (`cw machines --notes` on its side prints them). They are kept in this vault under `_machines/<machine>/<project>/`, apart from this machine's own notes, so Obsidian shows where each came from and a pull never overwrites one. Each pull replaces that machine's folder whole, so a note deleted there goes here as well. A fresh `cw codex` (or `cw context`) in a project then reads the same-named project's notes from every machine, newest first within the usual three. Each pulled note says which machine it is on (`(claude, 2026-11-06, on swc-build)`), and its resume line says the session lives there. Plain `cw` and a tool launch never go over ssh: they read the copy the last pull left. A machine with a cw older than this sends no notes, and that is not an error.

`cw machines update [tools|all]` runs `cw update` with the same argument on this machine and on every machine cw knows (the remembered targets, plus the sync directory's machines by name), all at once. Each machine's output is printed as one block when it finishes, then one line says how many updated and which failed; the exit code is non-zero if any did. It runs non-interactively, through the remote's login shell, so each machine updates with its own PATH and its own `CROSSWEAVE_UPDATE_PROXY`.

Where the resume connects: a row pulled over ssh goes back through the destination it was pulled from; a row from the sync directory uses the machine's own name, so a `Host <name>` entry in `~/.ssh/config` is all it takes (cw says so if the name does not reach anything). On the remote it runs your login shell interactively (`$SHELL -il`), so the tool finds the same PATH and environment it would if you had ssh'd in and typed the command, and it finds cw on PATH or at the installer's `~/.local/bin/cw`; a Windows host gets the `cw.cmd` launcher. Both the pull and the resume tolerate a host alias that also carries a long-lived tunnel's `RemoteForward`s: the pull drops forwards it never needs, and the resume lets a forward that is already held by the tunnel fail with a warning instead of ending the connection.

