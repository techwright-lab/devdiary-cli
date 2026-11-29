# devdiary

> [!IMPORTANT]
> **Using a control plane such as Paperclip? It needs its own setup, or its agents record nothing.**
> See [Integrations](docs/integrations/README.md) and the [Paperclip guide](docs/integrations/paperclip.md).

A runtime-dependency-free Python launcher for the DevDiary Agent Attribution Contract.
It keeps stable actor identity separate from runtime/model metadata, removes the
actor-bound ingest key from child environments, writes a read-only context file
(`0400` on POSIX), captures Git work references, and posts one idempotent terminal
envelope.

The CLI also exposes a durable, JSON-stdin `capture begin|finish|status|retry`
boundary for orchestrators and runtime-independent attesters. See the
[portable capture protocol](../_vault/products/devdiary/docs/contracts/portable-capture-protocol.md) in the canonical TechWright vault for the wire contract,
recovery rules, environment allowlist, and security boundaries. `devdiary-launcher run`
uses durable capture under `REGISTRY_PARENT/attribution-captures`; the legacy
HMAC spool remains supported alongside it.

This package is an early portable artifact. The launcher starts in `warn`
mode. A separate, explicitly consented **stock Claude/Codex observer** can
register local metadata hooks without wrapping ordinary tool commands. Optional
explicit upload is configured separately; hooks never perform HTTP. It does not
change Git identity, declare named work, or affect human minute derivation.

## Experimental Rust collector (separate executable; Linux and macOS)

`collector-rs` builds one `devdiary` binary: `devdiary setup` pairs this machine
with DevDiary for every tracked repository (installation scope), registers the
Claude Code and Codex hooks you agree to in the terminal, and a per-user
scheduler delivers what they record: a systemd user timer on Linux, a launchd
agent on macOS. Release one builds for Linux on x86_64 and macOS on Apple silicon;
both stay experimental. It is not a Python replacement. The commands that
worked on a single repository (`init`, `collect`, `status`, `repair`,
`claude-plan`, `claude-apply`, `claude-remove`, `hook-apply`, `hook-remove`,
`setup DIR`, `setup-plan`, `connection-status`, `connection-sync` and
`sync STATE KEY LIMIT`) are removed; they answer `invalid_command`.

The outbox is a Rust-only SQLite file under the connection folder. Its filename,
application ID and schema version refuse Python, foreign or incompatible state;
there is **no shared-writer mode**. Scope is frozen at pairing, including after
delivery. Owner-only state, no symlink ancestors or hardlinks, FULL SQLite
commits, 1400 ms lock waits, 10,000 retained rows and a 16 MiB database ceiling
bound storage. Capacity and lock failures leave existing evidence unchanged. A
delivered row is deleted in the same transaction that records its validated
receipt; the delivered counter, the last receipt and a small tombstone
(observation ID plus payload SHA-256, newest 4,000 kept) replace it, so a late
duplicate is still deduplicated or refused as a conflict. A lost response keeps
the row pending and the retry sends identical bytes. Admission reserves worst-case
SQLite table/index and overflow pages for every **pending** row, so capacity
returns as rows are acknowledged. The reservation still refuses new rows before the
physical file is full (several hundred pending rows); the 10,000-row limit is an
additional ceiling, not a promised capacity. Same-UID processes are trusted, not
sandboxed.

Frozen ASCII allowlisted wire bytes are capped at 16 KiB. Sync commits its
rotating cursor before HTTP, retains exact bytes after crash or response loss, and
acknowledges only the exact Rails receipt. 401/403 (revocation), 429, 5xx and
network failures stop the batch; row failures do not starve later rows. A
`Retry-After` on 429 (seconds or an HTTP date, at most one day) is saved in the
spool, and later syncs stop with `sync_rate_limited` before any request until it
passes. No redirects or ambient proxies; verified TLS except exact loopback HTTP;
each request has a five-second timeout including the response body. Only
`hook claude` and `hook codex` have the silent deadline/exit contract below. No
daemon, live host qualification, native Windows support, Developer ID signing,
notarization or Python retirement is included. Rails and human-minute attribution are unchanged.

Reproduce the checks (Rust 1.98.1, Python >=3.11). They run on Linux and on an
Apple-silicon Mac, where the install harness uses a fake `launchctl`:

```sh
cargo fmt --manifest-path collector-rs/Cargo.toml --check
cargo test --locked --manifest-path collector-rs/Cargo.toml
cargo clippy --locked --manifest-path collector-rs/Cargo.toml --all-targets -- -D warnings
PYTHONPATH=src python3 collector-rs/tests/conformance.py -v
python3 collector-rs/tests/install_script_test.py -v
cargo audit --file collector-rs/Cargo.lock
bin/test
```

The opt-in Rails/Puma/PostgreSQL harness `pairing_rails.py` runs `devdiary setup`
on a terminal against a local DevDiary checkout. It is described below, with the
stock-Claude qualification.

### Releases

`.github/workflows/release.yml` publishes a GitHub release when a tag `vX.Y.Z` is
pushed. The tag must equal the crate version in `collector-rs/Cargo.toml`, or the
job fails. It builds `aarch64-apple-darwin` natively on an Apple-silicon runner and
a static `x86_64-unknown-linux-musl` binary, both with Rust 1.98.1. The macOS
binary keeps the linker's ad hoc signature: the release profile does not strip,
and the job fails unless `codesign --verify` passes on the archived binary. The
release carries `devdiary-X.Y.Z-<target>.tar.gz` for each target, `SHA256SUMS` and
`install.sh`. The job writes the tag into the `RELEASE_TAG=unreleased` line of
`collector-rs/install.sh`, and fails when that file is missing. The script
downloads the archive for the machine's target from its own release, refuses it
unless it matches `SHA256SUMS`, and renames it into `~/.local/bin/devdiary`. With
a terminal open it then runs `devdiary setup` on that terminal and exits with
setup's status. Without one it installs only. `sh -s -- --version X.Y.Z` installs
another release. `collector-rs/tests/install_script_test.py` runs it under dash
and `bash --posix` against a local release fixture in a throwaway home. Each
archive has a GitHub artifact attestation:

```sh
gh attestation verify devdiary-X.Y.Z-<target>.tar.gz --repo techwright-lab/devdiary-cli
```

A pull request that changes the workflow, the crate manifest, the lockfile or
`install.sh` runs the same job as a dry run. So does a manual run. A dry run
builds, checks and assembles the files as a workflow artifact. It creates no
release and no attestation.

## Customer browser pairing (experimental client)

The ordinary origin is `https://devdiary.me`; no manual collector ref, ingest
endpoint, installation UUID or credential file contents are needed. This is
DevDiary-specific browser approval, not OAuth/device authorization.

`devdiary setup` runs the pairing described here, then the registration steps
under one-command setup. One pairing request covers every harness setup was
asked to connect. It names the harnesses, installation scope, a new installation
ID, the hostname, the OS name and version, the CPU architecture and the CLI
version. It names no local username, hardware ID or serial number. The terminal
prints an approval code such as `KBRT-WMPH` and the link
`<origin>/collector/approve?code=KBRT-WMPH`, and opens that link in the browser.
The approval code is not a secret: it only finds the request.

- Setup listens on `127.0.0.1` only, on a port the operating system picks, and
  names that port in the request. After approval, the browser returns to
  `http://127.0.0.1:<port>/callback` with a verifier. Setup takes it only from a
  request that names its own approval code, with the `Host` header
  `127.0.0.1:<port>`, and answers "Connected. Return to the terminal." once the
  connections are saved. If setup cannot listen, the request names no port, and
  the approval page shows the verifier behind "Terminal didn't connect?".
- On a machine without a local browser (Linux without `DISPLAY` or
  `WAYLAND_DISPLAY`, or any session with `SSH_CONNECTION` set), setup does not
  listen and does not open a browser. It says first: "Open this link on any device,
  then type the code the page shows." The request names no port, so the approval
  page shows the verifier at once. Setup's messages call the verifier "the code
  the approval page shows".
- The terminal also accepts the verifier typed in at any point while it waits.
  Case, hyphens and spaces do not matter. Presenting the verifier is the only way
  to receive connections: one per harness, each with its own credential, outbox
  and revocation. Setup then prints the name of the workspace it connected to.
- A denied request stops setup with `pairing_denied`. Five wrong verifiers deny
  the request too. Nothing local changes, and the next `setup` starts afresh.
- An expired request starts a fresh one and prints its new code and link. The
  start rate limit still applies, and its `Retry-After` cooldown survives a
  process restart. Status polls wait the advertised interval (at least five
  seconds) and honour an integer `Retry-After`.
- The client never falls back to the older pairing contract.
- Verified TLS, no redirect following, no ambient proxy use, bounded responses and
  five-second request deadlines. Alternate origins require both `--origin ORIGIN`
  and `--trust-origin`; HTTP is accepted only for numeric loopback development.
  `--no-browser` prints the link without opening it. No pairing or collector
  bearer is ever put in a URL, child argument, environment variable, vendor
  settings or diagnostic.
- Ctrl-C while setup waits leaves nothing behind. Only presenting a verifier can
  issue connections, so setup marks the folder before it does. If the answer to a
  presented verifier is lost, or a saved connection fails to write, setup refuses
  to pair again in that folder. Revoke unused connections in the browser, move the
  connection folder aside, and run `setup` again; it then pairs a new
  installation. There is no secret replay or recovery endpoint. If
  `connection.json` was committed, ordinary `setup` resumes local initialization
  without issuing another credential.
- `connection.json` atomically commits the token and frozen scope together (0600,
  fsync, no overwrite); credentials stay outside `outbox/`. Do not print or commit
  it. A killed writer can leave a private `.pairing-*.tmp`; these are not adopted
  as credentials. An existing connection cannot be re-paired/retargeted, even
  after delivery. To pair again, move the connection folder aside; it keeps its
  outbox. Revocation is server-side. This slice does not implement credential
  rotation.
- Browser approval never supplies local hook consent or Claude trust; setup asks
  for that separately in the terminal. Organization policy is respected, not
  deleted or bypassed. `doctor` reports host trust and runtime qualification as
  unknown.
- Sync treats 401/403 as revocation: it writes `connection/revoked`, stops, and
  refuses later syncs. The hook then stops spooling and counts a `revoked` drop.

Verification: `python3 collector-rs/tests/pairing.py -v` runs `devdiary setup`
against `collector-rs/tests/pairing_server.py`, a local server that applies the
pairing contract's rules. Debug builds also honour `DEVDIARY_DEBUG_OPENER` (the
program that opens the link) and `DEVDIARY_DEBUG_CALLBACK_PORT` (the port setup
tries to listen on); release builds read neither. The real Rails pairing harness
waits for [#57](https://github.com/techwright-lab/devdiary-cli/issues/57).

## One-command setup (systemd user timer on Linux, launchd agent on macOS)

The Rust binary is `devdiary`. It accepts `--vendor claude|codex` on `setup`, `doctor`,
`upgrade`, `uninstall`, `outside-repos` and `orchestrators approve`. Without it,
`setup` sets up every harness it finds and the other commands act on Claude. Codex uses its active `CODEX_HOME/hooks.json` (otherwise
`~/.codex/hooks.json`), a separate connection/spool under `cli/codex`, and a
separate `devdiary-codex-sync.timer` (`me.devdiary.codex-sync` on macOS). Review changed definitions in
Codex's ordinary `/hooks` screen after setup or upgrade. Registration and
fixture success do not qualify stock lifecycle coverage or counted minutes.
C1 acceptance and current evidence live in the canonical vault plan:
`_vault/products/devdiary/docs/harness-plan.md` in the TechWright workspace.

Build the debug collector first with
`cargo build --locked --manifest-path collector-rs/Cargo.toml`.
Pinned stock qualification is opt-in through
`python3 collector-rs/tests/qualify_codex.py --help`; without provider consent it
runs no vendor process. It requires the complete Codex 0.166.0 package and pinned
SHA, preserves the resolver symlink target in its isolated filesystem, and uses
the ordinary hook-trust UI. CI runs only its network-inert control tests. Passing
capture gates does not establish server minute correctness.

`setup` asks in the terminal for each harness, runs the browser pairing above once
for every harness you accepted, then applies each harness's hook entries for an
installation-scope connection and delivers the spool from the scheduler. The hook
contract does not change: it stays silent, exits 0 and never performs HTTP.

```sh
cargo build --release --locked --manifest-path collector-rs/Cargo.toml
collector-rs/target/release/devdiary setup \
  [--settings ~/.claude/settings.json] [--record-orchestrated-outside-repos] \
  [--origin ORIGIN --trust-origin] [--no-browser]
devdiary login
devdiary doctor
devdiary sync
devdiary upgrade [--yes]
devdiary uninstall
```

`setup` starts with the DevDiary header and prints four numbered steps
(`[1/4] Check this machine` and so on) as text that stays in scrollback. It
stops at the first failure, except that one harness failing after the pairing
does not stop the others:

1. **Check this machine.** Refuses at once (`no_terminal`) when stdin is not a
   terminal; release one has no unattended setup. It then checks the machine before
   it sends anything:
   it refuses an OS or CPU that release one does not target
   (`platform_unsupported`), a scheduler it cannot reach
   (`scheduler_unreachable`: no `systemctl --user` session on Linux, no GUI login
   session on macOS, for example SSH only), and a running binary that is not this
   build's executable format (`executable_format_unsupported`: ELF on Linux, a
   64-bit thin or universal Mach-O on macOS). `upgrade` runs the same check. It
   looks for Claude Code by `~/.claude/settings.json` and for Codex by its home
   folder (`CODEX_HOME`, otherwise `~/.codex`), and prints one row for each. A
   harness that `devdiary` already set up is shown as set up and not offered again;
   when every harness found is set up, setup says so and names `devdiary doctor`.
   With neither found it names the paths it checked and stops with
   `no_harness_found`. `--vendor` or `--settings` names one harness instead, and
   `--settings` alone names Claude Code. For each harness it refuses a relative
   `--settings` path (`unsupported_path`), a
   missing settings file (`settings_missing`), settings that are not valid JSON
   (`invalid_settings`), already hold a `devdiary` hook whose binary and plan still
   exist (`already_registered`: the message names the file, how many entries it
   holds and the binary they run, or `devdiary uninstall` for entries an earlier
   setup on this machine wrote before it saved its install record) or a
   hook of the older `devdiary-collector` (`old_collector_registered`: run
   `devdiary-collector uninstall` first, then set up again with a new pairing), or
   register the Python observer. A `devdiary` entry whose binary or plan no longer
   exists, such as one left by a deleted temporary folder, records nothing: when
   every such entry in the file is stale, setup names the file, how many there are
   and the binaries they run, and offers to remove them in step 2. It warns, without stopping, when another
   `devdiary` comes first on `PATH`. An alternate `--origin` without `--trust-origin` is refused, as for
   `setup`. A saved connection that the server revoked is refused
   (`connection_revoked`): run `uninstall`, move the connection folder aside (its
   pending rows stay there) and run `setup` again. Nothing is paired or changed.
   If an earlier setup stopped while it wrote the settings, or before it saved its
   install record, it left a copy named `<settings file>.devdiary-backup`. Setup
   offers to restore that copy before it reads the settings. Declining keeps both
   files and stops with `backup_kept`.
2. **Choose what DevDiary may change.** With both harnesses found it asks which to
   set up (`both`, `claude` or `codex`); `--vendor` skips the question. For each one
   it summarises the change (how many hook entries, the settings file they go in and
   the sync job) and asks `[y/N/d]`. `d` prints the exact entries, then asks again.
   Stale entries to remove get their own first row of the summary, and `d` prints
   them before the entries to add.
   For Codex without a hooks file it first asks to create an empty `hooks.json`.
   A declined harness is left as it was. Declining every harness stops with
   `consent_declined`: nothing is sent and nothing changes.
3. **Approve this machine in DevDiary.** One pairing request covers every accepted
   harness. It pairs installation scope into
   `~/.local/share/devdiary/cli/claude/connection` (`cli/codex` for Codex). It never
   reads the old `devdiary/collector` folder.
   This path is fixed under `$HOME`; `$XDG_DATA_HOME` is not used, so every shell
   finds the same install. If setup stops after this step, the next run reuses the
   saved connections, asks again and does not pair again. Then, for each accepted
   harness in turn, setup does steps 4 to 7 below. A harness that fails one of them
   is reported with its code (for example `self_test_failed`), and the next harness
   still goes on. Setup then exits with the first such code and does not wait.
4. Copies the running binary to `~/.local/share/devdiary/cli/HARNESS/VERSION/` (0700),
   so the registered hook survives rebuilds and `cargo clean`.
5. Plans the hook entries for that copy and applies the plan. Entries that differ
   from the ones shown, or settings edited after step 1, give `stale_plan`, and the
   settings are left exactly as they are; run `setup` again. Stale entries the
   person agreed to remove go first, in their own write: setup copies the settings
   to `<settings file>.devdiary-stale-<UTC time>` with the same mode, keeps that
   copy, and names it under "Changed on this machine". Before the hook write, setup
   copies the settings to `<settings file>.devdiary-backup` with the same mode. It
   removes the copy once the install record that names the write is saved. The
   plan never holds a copy of the settings.
6. Writes `devdiary-claude-sync.service` and `.timer` (`devdiary-codex-sync` for
   Codex) under
   `~/.config/systemd/user/` (`$XDG_CONFIG_HOME` when set), then
   `systemctl --user daemon-reload` and `enable --now` the timer. The timer runs
   `sync CONNECTION_DIR` 30 s after it starts and then 2 min after each run
   (`RandomizedDelaySec=30`, `Nice=10`). On macOS it writes
   `~/Library/LaunchAgents/me.devdiary.claude-sync.plist` (`me.devdiary.codex-sync`
   for Codex), owned by you and not writable by group or others, then runs
   `launchctl bootstrap gui/UID PLIST`. The agent runs `sync CONNECTION_DIR` at load
   and every 120 s (`ProcessType` Background, `Nice` 10, `LowPriorityIO`), with every
   path in `ProgramArguments` and no log paths. Before it asks, setup says that macOS
   shows a background-item notification and lists the agent under Login Items, and
   that switching it off there stops delivery. Runs missed during sleep are not made
   up; the outbox keeps the rows for the next run.
7. A local self-test: the installed hook receives a `SessionStart` whose session id
   starts with `devdiary-selftest-`. The hook records it only in a local
   `self_test` table, which sync never reads; the outbox refuses such ids.
8. Reads the scope endpoint once for each harness. If the server offers
   orchestrator names, prints them and asks `[y/N]`. Declining keeps the hooks.
9. **Wait for your first session.** Setup reads each new connection's outbox and
   sends its pending rows itself, at most every 30 seconds. When the first receipt
   arrives it names the harness and the time. After 15 minutes it ends with exit
   status 0, says recording is on, and names `devdiary doctor`. Ctrl+C stops only
   the wait: the hooks, connections and scheduler stay. Setup reports no progress
   to the server. Debug builds read `DEVDIARY_DEBUG_FIRST_SESSION_WAIT` (seconds) so
   the install harness can shorten the wait; release builds do not.

Before the wait, setup prints a short checklist: each harness and the workspace it
records to (when this run paired it), the Codex `/hooks` reminder, and the sync job,
then what changed on this machine and what was sent to DevDiary. It ends with one
`Next:` command.

A failed command prints `✗` and what happened, why, the lists of what changed and
what was sent (for `setup`), and one `Next:` command. A refusal about a file names
the file and what in it to fix, such as the line and column of a JSON error or the
mode that lets others write it. Its last line is
`error_code: <code>`, unstyled, and it exits with status 2. An error without a
stable code prints `error_code: unexpected_error`, so no path or server text
reaches the terminal.

### Help and output style

`devdiary --help`, `devdiary help` and a bare `devdiary` print the command overview;
`devdiary <command> --help` explains one command with examples. The hook commands
and the sync job's `sync CONNECTION_DIR` entry point are left out of help.

Output is styled (colour, the boxed header, marks and a live wait line) when stdout
is a terminal, `NO_COLOR` is unset and `TERM` is not `dumb`. Otherwise it is plain:
the same words with no escape codes and no redraws, so logs and tests read the same
text. Truecolor is used when `COLORTERM` is `truecolor` or `24bit`. Results carry
`✓`, `!` or `✗`, paths under the home folder print from `~`, and lines wrap at the
terminal width, at most 100 columns. `doctor --json` prints no header, so its
stdout stays a JSON report.

`devdiary --version`, `devdiary -V` and `devdiary version` print `devdiary <version>`.

`sync CONNECTION_DIR` sends batches of 100 at most 10 times and stops at the first
batch that a 401/403, 429, 5xx or network failure stops, when no full batch is
left, or once it has visited every row that was pending when it started. Rows the
server rejects (other 4xx, invalid receipts) stay pending and are sent at most once
per run. Server refusals and rejections end the run with exit 0 and are kept for
`doctor` as `last_sync_error` (for example `http_422`); local failures fail the
unit.
`sync` with no argument does the same now, for every installed harness.

Each sync batch refreshes the scope first. A
network failure, a non-200 reply, a read failure, or an oversized or invalid reply
keeps the last good refs, offer, approvals and declared-run answer, and spooled rows
are still delivered.
A refused orchestrator entry is reported the same way, but the new refs still apply,
and an offer is saved without the entry only when no saved offer has entries yet.
The last code is kept for `doctor` as `last_scope_refresh_error`, until a good
refresh clears it. Revocation and a
server-requested wait still stop the run. `setup` and `upgrade` fail on any
refresh error.

`doctor` prints a readable report: the header, then one line for each harness (or
for the one `--vendor` names) with `✓`, `!` or `✗`, a dimmed reason under each
problem, and `Next:` with the command that fixes the first problem. A harness that
records reads like `✓ Claude Code records to DevDiary: 0 waiting to send, 12 sent,
last sync 2026-11-22T00:10:00Z.` It checks the hooks, the sync job, a revoked
connection, the last sync and scope refresh, orchestrator names that wait, and
stale `devdiary` entries in the settings file besides the install's own.
It names the workspace a harness records to when pairing saved the name in
`workspace.json` in the connection folder; connections paired before 0.5.0 read
"records to DevDiary". When the hooks dropped events and nothing was sent, the
line reads `!` and says in plain words what each reason means, for every reason
the drop log counts: `unknown_repository` is a session in a repository the
workspace does not track, `outside_scope` a session outside the recording scope,
such as a folder that is not a git repository, and so on. Where the hook recorded
the event, the words name it: "2 Stop events repeated for a turn already
recorded". `Next:` then says to track the repository in DevDiary, or to run
`devdiary outside-repos on` while that is off. Drops beside deliveries show as a
dimmed line under the harness. A `reflog_rotated` count is not a dropped event:
the event was kept without its commits, and doctor says so on its own line.

`doctor --json` prints the report of one harness (Claude unless `--vendor codex`) as
JSON, for scripts: the registration state, `systemctl --user is-enabled/is-active` for
the timer (on macOS, `loaded` from the exit status of
`launchctl print gui/UID/LABEL`, whose output it never reads), pending and
delivered counts, drops by reason (`drops`), the same drops by reason and hook
event (`drops_by_event`, for example `{"observation_conflict": {"Stop": 2}}`;
drops recorded by v0.5.0, or before the hook read the event's name, are counted
in `drops` only), the last receipt, `last_sync_error`, `last_sync_at` (the
last sync run, from the sync status file), `last_scope_refresh_error` and
`stale_entries`, the number of stale `devdiary` entries. When the harness settings file
is not valid JSON, the registration reads `settings_unreadable` with the file's
path, the error's line and column, and any backup setup left beside it. `doctor`
still runs the other checks, names the file and the fix (on stderr with `--json`),
writes nothing and exits 1.
`upgrade` first checks that the settings would accept a fresh
plan once the old entries are gone and that the connection was not revoked, prints
the 10 new entries and asks once; only then does it remove the old registration, copy
the new binary over the pinned one and install the fresh plan. Declining leaves the
running hooks and their pinned binary untouched. The install
record is replaced only on success, so after a failed upgrade `uninstall` still
finds and disables the timer. `uninstall` disables and deletes the timer units,
then removes the hook entries. Without a user systemd bus it still deletes the unit
files and removes the hooks, then exits 2 with `timer_unconfirmed`. On macOS it runs
`launchctl bootout gui/UID/LABEL`, deletes the plist, then removes the hooks. An
agent that is not loaded counts as stopped, and one still loaded after bootout
gives `timer_unconfirmed`. `upgrade` rewrites the plist for the new pinned copy,
then unloads and reloads the agent. Leftover units without an install record are
also disabled and deleted. If setup stopped before saving its install record,
`uninstall` removes that run's hook entries and settings backup. A second
`uninstall` is a no-op. Settings keep their key order and their compact or
pretty-printed layout;
string escapes and number spellings come back in canonical JSON form (`\u00e9`
returns as `é`, `1.50` as `1.5`), so such files keep their meaning but not their
sha256. The connection
and any pending rows stay; revoke the connection in the browser to retire the
credential. Headless machines need `loginctl enable-linger` for the timer to run
while logged out.

### Moving this machine to another account

A machine records to the DevDiary account that approved it. `devdiary login`, in a
terminal, moves every harness that is set up to another account with one approval:

```sh
devdiary login [--no-browser]
```

1. **Check this machine.** It names the workspace each harness records to now,
   from `workspace.json` in its connection folder. With nothing set up it stops
   with `not_installed` and names `devdiary setup`; without a terminal, with
   `no_terminal`.
2. **Choose what DevDiary may change.** The new connections need new hook entries,
   because each plan names the connection it records to. Login summarises them
   for each harness, `d` prints the exact entries, and it asks once:
   `Sign this machine in to another account? [y/N/d]`. Declining stops with
   `consent_declined`; nothing is sent.
3. **Retire the old connections.** It runs one sync for each harness, so what waits
   goes to the old account. It then calls `DELETE /ingest/v1/collector/connection`
   with each old connection's token, on the origin that connection was paired with.
   `204` and `401` both count as retired. A network failure stops login with
   `revoke_unreachable`, and any other answer with `revoke_refused`, before anything
   on this machine changes. Only once every old connection is retired does it move
   each connection folder aside, as `connection.retired-<UTC time>` beside it and
   as private as it was. Rows still waiting stay there and are never sent; login
   says how many.
4. **Approve this machine in DevDiary.** One pairing request covers every harness,
   with the same browser and no-browser handling as `setup`. It says first to
   approve while signed in to the account the machine should record to. It then
   replaces each harness's hook entries through the same plan and checks as
   `upgrade`, and runs the self-test. The pinned copy and the sync job stay as
   they are. It ends with a checklist of the workspace each harness records to,
   the Codex `/hooks` reminder, and `Next: devdiary doctor`.

A Ctrl+C or a failed approval after step 3 leaves the machine unpaired with the
hooks in place; meanwhile `sync` answers `not_paired` and writes nothing in the
empty connection folder. Running `devdiary login` again finishes the job: it pairs
the harnesses without a connection, and rewrites the hooks of any harness an
earlier run paired but did not finish. A folder an interrupted pairing left behind
is moved aside too. If that pairing presented a verifier whose answer was lost,
login says to revoke the connection DevDiary may hold for it.

`setup` for a harness with a saved connection says which workspace it is
connected to and names `devdiary login` for another account.

### What the collector sends

The hooks record what Claude Code and Codex sessions do in your tracked repositories.
The collector sends what a session does, not what you write.

Each row holds the event, its time, the harness, and the IDs of the session, the turn,
the tool call and the subagent. A row can also hold the tool's name, the model, why a
session started or ended, the repository, and the commits that a `Bash` call made.

The server turns on each of these with a scope key. Until then the hook does not send
it. The section tells what the hook reads to make it.

| What | Fields | Section |
| --- | --- | --- |
| The branch and the commit of the checkout | `branch`, `head_sha`, `checkout_key` | Branch and commit of the checkout |
| The pushes of the checkout's branch | `pushes` | Pushes of the checkout's branch |
| The paths of the files a tool call names, from the top of the repository | `paths` | Files that a tool call names |
| Links to pull requests, issues, comments and reviews that a command made or changed, and the kind of the command | `outcome_urls`, `command_kinds` | What a command did on GitHub |
| The mode of the session and a tool's run time | `permission_mode`, `effort`, `session_attended`, `entrypoint`, `duration_ms`, `interrupted` | Session mode and tool run time |
| That Claude Code sent a prompt itself, and the number of a later prompt in its turn | `prompt_origin`, `prompt_repeat` | Prompts that Claude Code sends, and later prompts of one turn |
| A failed turn, a denied tool call, a change of model | `stop_error`, `from_model`, `switch_source` | A failed turn, a denied tool call and a change of model |
| The kind of a notification, and the name of a slash command or an MCP prompt that a prompt ran | `notification_type`, `expansion_type`, `command_name`, `command_source` | A notification and a command that a prompt runs |
| The token counts of a Codex turn | `token_usage`, `model_request_count` | Tokens of a Codex turn |

The collector never sends:

- a prompt, or the arguments of a slash command;
- a transcript or an assistant message;
- the content of a file, or the old and new text of an edit;
- the text of a command, or the text of its output;
- a path outside the repository, or an absolute path;
- the text of a notification.

The hook reads a command line and a command's output on this machine to find the kind
of the command and the links. It keeps those and nothing else of either.

### Sessions outside repositories

By default your own sessions outside a git repository are not recorded.
`devdiary outside-repos on`, in a terminal, turns that on. A row holds the event, the time and the tool name, never a path. The optional
fields that a scope key turns on are for rows in a repository: a row outside one carries none of them. Rows
under `/tmp`, `/var/tmp` and the system temp folder stay out, because background tools
run throwaway sessions there. A run with an unanswered orchestrator offer stays out too.
`devdiary outside-repos off` turns it off, with no terminal needed. `doctor`
shows the choice as `outside_repos`. It is a local file, so the saved scope does not
change and no new pairing is needed. The server must accept rows with no repository
first; older servers refuse them and they stay pending.

### Orchestrator names need local approval

Approval alone is not enough. Each control plane must also start sessions that load the
collector hooks. Paperclip needs one service setting: see the
[Paperclip guide](docs/integrations/paperclip.md).

A control plane (an orchestrator, a tool that starts agents) marks its runs with
environment variables. The collector holds no list of these tools. A workspace
manager turns one on in DevDiary, and the scope endpoint then offers its variable
names, for example `PAPERCLIP_AGENT_ID` for the `paperclip` preset:

```json
{"orchestrators": [{"key": "paperclip", "env": {
  "agent_ref": "PAPERCLIP_AGENT_ID", "run_ref": "PAPERCLIP_RUN_ID",
  "task_ref": "PAPERCLIP_TASK_ID",
  "checkout_path": ["PAPERCLIP_WORKSPACE_WORKTREE_PATH", "PAPERCLIP_WORKSPACE_CWD"]}}]}
```

Every scope refresh stores this list as `orchestrators-offered.json` (0600) in the
outbox. The hook takes no names from it. Of the names a server can choose, the hook
reads only those in `orchestrators-approved.json` (0600). The one fixed name it also
reads is `DEVDIARY_RUN_REF`, below. Three commands write that file, always after
the same prompt on a terminal: `setup`, `upgrade` and:

```sh
devdiary orchestrators approve [CONNECTION_DIR]
```

The prompt prints each key with its refs and its checkout paths as separate groups.
When an approved list already exists it also prints what was added and removed. It
asks `[y/N]` and saves what it printed. Without a terminal `orchestrators approve`
refuses with `approval_required`, and it has no `--yes`. `upgrade --yes` finishes
without a terminal and leaves the change waiting; its `--yes` covers only the hook
entries. So a server cannot widen what the hook reads unless a person agrees.

When the offer changes, the approved list keeps working unchanged, also when the
offer gets smaller. `doctor` (`orchestrators`) reports that a change waits for
approval. `refused` counts entries that were refused. When a
preset is offered and not approved, `doctor` prints a line on stderr, and `notice`
holds the same text.

A bad offered file stops no command. `doctor` reports `offered_list_unreadable`;
the next scope reply that has the field replaces the file. `orchestrators approve`
refuses with `offered_list_unreadable` until then. A file with the wrong owner or mode
is different: as for all state, every command refuses until it is fixed.

The collector refuses a whole entry if one name does not match
`^[A-Z][A-Z0-9_]{0,63}$`, or contains `SECRET`, `KEY`, `AUTH`, `COOKIE`, `PASS`, `PWD`,
`CRED`, `TOK`, `DSN`, `BEARER`, `JWT`, `PRIVATE`, `SESSION` or `DATABASE_URL`, or has
`PAT` as a whole `_`-separated segment (`GH_PAT`, not `WORK_PATH`), or is exactly one
of `HOME`, `PATH`, `USER`, `LOGNAME`, `PWD`, `OLDPWD`, `SHELL`, `TERM`, `LANG`,
`HOSTNAME` or `TMPDIR`, which are set in every shell. It also refuses an entry with
more than 8 names or without a ref, and a list with more than 8 entries. The approved file is checked
again on each read: if it fails, the hook reads no names and drops the row (`error`).

If two approved entries match the environment, the first in the list wins. Values
are never logged. A ref is sent only when it is a UUID. Any matching variable, even
with a malformed value, marks the run as orchestrated: the row carries `orchestrator`
with the preset key, so the server does not treat it as the machine owner's own work.
Rows from other runs have no `orchestrator` field. `checkout_path` values are local
hints used when `cwd` is not a repository; they never leave the machine.

An offer nobody answered fails closed. While the approved list is empty or unreadable
and the offer has an entry, a refused entry or cannot be read, every row carries
`orchestrator: "unapproved"`. The hook reads no offered name for these rows, so
they have no refs and use no checkout path. The server keeps them with binding
unknown, so an agent run never reads as the machine owner's work, and `doctor` says
runs stay unknown until approved. Outside a repository such a row is dropped
(`outside_scope`), also with `--record-orchestrated-outside-repos`. `unapproved` is
reserved and cannot be a preset key. With an unreadable approved list and no offer the
hook drops the row, as above.

Once an approved list exists, a preset added to the offer is not read until approved.
Its runs can look like ordinary runs, and `doctor` says so.

### Runs started by `devdiary-launcher run`

`devdiary-launcher run` exports `DEVDIARY_RUN_REF` (`urn:devdiary:run:<uuid>`) and declares a
session with that ref. The hook sends the same ref in the optional v2 field
`declared_run_ref`, so the server can match the observed visit to the declared
session and show one run once.

The scope request lists the optional reply keys this collector understands:

```text
DevDiary-Scope-Keys: accepts_declared_run_ref, accepts_checkout_state, accepts_prompt_origin, accepts_session_mode, accepts_tool_timing, accepts_pushes, accepts_paths, accepts_outcomes, accepts_token_usage, accepts_events
```

The server must send an optional key only to a request that names it in that header.
Older collectors do not send it, and they refuse a scope reply with a key they do not
know (`scope_refresh_invalid_response`), which keeps their refs and offer stale until
`upgrade`.

The field needs a `true` answer in the scope reply:

```json
{"accepts_declared_run_ref": true}
```

Each good refresh saves the answer in the outbox database. A missing key or `false`
turns the field off, and a reply that does not list schema v2 does too. A non-boolean
value makes the reply invalid (`scope_refresh_invalid_response`), so the last good
answer stays. Until the first `true`, the hook does not read the variable, and the outbox
refuses a row with the field.

The name is fixed and is DevDiary's own, so it needs no local approval and the server
cannot change it. The hook sends the value only when it exactly matches
`urn:devdiary:run:` plus a lowercase UUID. Otherwise it leaves the field out and keeps
the row. The field is independent of `orchestrator`, so an orchestrated or `unapproved`
row can carry it. Schema v1 rows never send it.

On Claude Code 2.1.314, a stock `claude -p` run passed the variable to the command
hooks for SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Stop and
SessionEnd.

### Branch and commit of the checkout

A session that makes no commit has no commit link to its work. With a `true` answer to
`accepts_checkout_state` in the scope reply, the hook adds three optional v2 fields to
a `SessionStart`, `UserPromptSubmit`, `Stop` or `SessionEnd` row in a tracked repository:

- `branch`: the short branch name from the checkout's `HEAD` file. The hook leaves it
  out when HEAD is detached or when the name does not fit the wire: it must match
  `[A-Za-z0-9_:./@+-]{1,200}`, have no `..`, not start with `-`, `/` or `refs/`, and not end
  with `/` or `.lock`.
- `head_sha`: the commit that HEAD names, 40 hexadecimal characters. The hook reads the
  branch's file under `refs/heads`, or its line in `packed-refs`.
- `checkout_key`: a SHA-256 of the git directory's device and inode numbers. It
  separates two worktrees of one repository. It is the key that the commit bracket
  already uses on this machine. It holds no path.

The hook reads these files and starts no git process. It leaves out each field that it
cannot read, and it keeps the row. Tool and subagent rows carry none of the three. The
answer is saved and withdrawn like the answer for `declared_run_ref`: a missing key or
`false` turns the fields off, and so does a reply that does not list schema v2. The outbox
refuses a row with one of these fields until the answer is `true`. A repository with
reftable storage has no branch file, so its rows carry `checkout_key` only.

### Prompts that Claude Code sends, and later prompts of one turn

Claude Code fires `UserPromptSubmit` for a turn that it starts itself, for example when
background work reports back. It also fires `UserPromptSubmit` again, with the same
`prompt_id`, for an input that arrives while a turn runs. Without the answer below, the
hook drops that later event as `observation_conflict`.

With a `true` answer to `accepts_prompt_origin` in the scope reply, the hook adds two
optional v2 fields to a Claude Code `UserPromptSubmit` row:

- `prompt_origin`: `harness` when the prompt text starts with `<task-notification>`,
  the text that Claude Code 2.1.332 puts at the start of a background report. The hook
  compares the start of the text and keeps none of it. The hook leaves the field out for
  each other prompt. A row with no `prompt_origin` has no known marker. It is not proof
  that a person typed the prompt: a message from another session and a scheduled task
  have markers that this collector does not know.
- `prompt_repeat`: the number of this prompt in its turn, from 2 to 64. The first
  prompt of a turn has no `prompt_repeat`. The number is part of the observation ID, so
  a later prompt is a new row and not a conflict. Past 64, a prompt is a conflict as
  before.

The outbox counts the prompts of a turn in `prompt_counts`, by session and `prompt_id`.
It holds no text. It keeps the newest 256 turns for six hours. Codex rows carry neither
field. The answer is saved and withdrawn like the answer for `declared_run_ref`.

### Session mode and tool run time

Two more scope keys turn on optional v2 fields of Claude Code rows. Each answer is saved
and withdrawn like the answer for `declared_run_ref`.

With `accepts_session_mode`:

- `permission_mode` and `effort` (the hook's `effort.level`), on each event whose hook
  input has them. Claude Code leaves `permission_mode` out of `SessionStart`,
  `SubagentStart` and `SessionEnd`, and `effort` out of `SessionStart`,
  `UserPromptSubmit`, `SubagentStart` and `SessionEnd`.
- `session_attended`: `true` when `CLAUDE_CODE_SESSION_ATTENDED` is `1` in the hook's
  environment and `false` when it is `0`. Claude Code 2.1.332 set `1` in an interactive
  session and `0` in a `--print` session.
- `entrypoint`: the value of `CLAUDE_CODE_ENTRYPOINT`, for example `cli` or `sdk-cli`.

The Claude Code documentation names neither variable. The server reads both as hints.

With `accepts_tool_timing`:

- `duration_ms` on a `PostToolUse` or `PostToolUseFailure` row: the hook's own
  `duration_ms`, from 0 to 86,400,000. It leaves out the wait for a permission answer.
- `interrupted` on a `PostToolUseFailure` row: the hook's `is_interrupt`.

The hook leaves out a value that does not fit its rule and keeps the row. Codex rows carry
none of these fields.

### A failed turn, a denied tool call and a change of model

`setup` and `upgrade` register three more Claude Code events. With the two events of the
next section, a new registration has 15 hook entries. `upgrade` shows the entries and
asks before it writes them. A registration of an older release has 9 or 10 entries and
keeps working until `upgrade`.

| Event | When Claude Code sends it | What the row adds |
| --- | --- | --- |
| `StopFailure` | An API error ends a turn. No `Stop` follows. | `stop_error`: the hook's `error`, for example `rate_limit` or `server_error` |
| `PermissionDenied` | Auto mode refuses a tool call. A refusal by the person, by a deny rule or by a `PreToolUse` hook does not send it. | `tool_name` and `tool_use_id`, as on a tool row. The hook's `reason` is not kept. |
| `PostModelSwitch` | The model of the session changes, also when Claude Code changes it: a fallback, or the model restored on resume. | `model`: the hook's `to_model`. `from_model`. `switch_source`: the hook's `source`, one of `command`, `picker`, `sdk`, `auto`, `resume` |

The scope key for events is a list, because a server learns events one at a time:

```json
{"accepts_events": ["StopFailure", "PermissionDenied", "PostModelSwitch"]}
```

- The hook sends one of these events only after a scope reply names it. Until then the
  event is no row and no drop: `doctor` does not count it.
- The hook ignores a name in the list that it does not know. A value that is not a list
  of strings makes the reply invalid (`scope_refresh_invalid_response`).
- A reply without the key, or without schema v2, turns the three events off. The outbox
  refuses a row of an event that is off (`event_not_accepted`).
- `StopFailure` is a turn's end. It carries the checkout state when `accepts_checkout_state`
  is `true`. It also closes the commit brackets that the turn left open, and it does this
  before the server accepts the event.
- A value that does not match `[A-Za-z0-9_:./@+-]{1,200}` is left out and the row stays. A
  model name with `[1m]` is such a value.
- The second `StopFailure` of one turn has the ID of the first and is dropped as
  `observation_conflict`. A `PostModelSwitch` row has a random ID.

The field names and the meanings come from the Claude Code hooks reference, read on
2026-11-29. No real session produced these three events during development. Codex rows
carry none of these events.

### A notification and a command that a prompt runs

`setup` and `upgrade` also register `Notification` and `UserPromptExpansion` for Claude
Code. Both are in the list of `accepts_events`, and the rules of that list apply: no row
and no drop until a scope reply names the event.

| Event | When Claude Code sends it | What the row adds |
| --- | --- | --- |
| `Notification` | Claude Code tells the person something, for example that it waits for a permission answer or for input. | `notification_type`: the hook's value, for example `permission_prompt` or `idle_prompt`. The `message` and the `title` are not kept. |
| `UserPromptExpansion` | A prompt runs a slash command or an MCP prompt. It comes before the `UserPromptSubmit` of that prompt. | `expansion_type`: `slash_command` or `mcp_prompt`. `command_name`. `command_source`. The hook's `command_args` and `prompt` are not kept. |

- Each row carries the `prompt_id` of its turn when the hook input has one. Each row has
  a random ID, because one turn can have more than one of each event.
- A value that does not match `[A-Za-z0-9_:./@+-]{1,200}` is left out and the row stays. A
  command name with a space is such a value.
- Neither event starts or ends a turn on this machine: a commit bracket that is open
  stays open.
- An interactive session sends `PermissionRequest` when a permission prompt opens, and
  `Notification` with `permission_prompt` some seconds later for the same prompt
  (Claude Code 2.1.332). A `--print` session sends `PermissionRequest` only.

The `Notification` fields come from real hook input of Claude Code 2.1.332. No real
session produced `UserPromptExpansion` during development; its field names come from the
hooks reference, read on 2026-11-29.

### The oldest Claude Code for this registration

Use Claude Code 2.1.251 or later. It is the first release that knows each of the 15
events. The first release of each later event, from the Claude Code changelog and from
the published packages:

| Event | First release |
| --- | --- |
| `PermissionRequest` | 2.0.45 |
| `StopFailure` | 2.1.78 |
| `PermissionDenied` | 2.1.89 |
| `UserPromptExpansion` | 2.1.116 |
| `PostModelSwitch` | 2.1.251 |

An older Claude Code does not fail. It skips the entry of an event that it does not
know, and it tells the person at each start. This was checked on Claude Code 2.1.331 with
`PreSkillShellCommand`, an event that 2.1.332 added:

- An interactive session opens with the dialog `Settings Warning`. The dialog names the
  settings file and says `Unknown hook event "PreSkillShellCommand" was ignored`. The
  session starts after the person selects `Continue`. The dialog comes again at the next
  start.
- A `--print` session writes the same text to its error output and runs. Its exit code
  is 0.
- Both say `the rest of the file is in effect`, and the hooks of the other events ran.

`setup` and `upgrade` do not read the Claude Code version. They write all 15 entries.
`devdiary uninstall` removes them.

### Files that a tool call names

With a `true` answer to `accepts_paths` in the scope reply, the row that closes a file
tool's call in a tracked repository can carry the optional v2 field `paths`:

```json
{"tool_name": "Edit", "paths": ["src/app.py"]}
```

- The file tools are `Edit`, `MultiEdit`, `Write`, `Read` and `NotebookEdit` of Claude
  Code, and `apply_patch` of Codex. The row is `PostToolUse` or `PostToolUseFailure`.
- For a Claude Code tool the hook reads `file_path`, or `notebook_path`, from the tool's
  input. For a Codex patch it reads the lines `*** Add File:`, `*** Update File:`,
  `*** Delete File:` and `*** Move to:` of the patch text. It keeps no other part of the
  input: no old text, no new text and no patch body.
- A path is written from the top of the checkout, with `/` between its parts, for
  example `src/app.py`. A linked worktree has its own top. A name that is not absolute
  is read from the session's folder.
- The hook leaves out a file that is outside the checkout, and it keeps the row. So no
  row holds a path of your home folder or of another repository.
- One row carries at most 8 paths, each one time. A patch with more files sends the
  first 8.
- The hook sends a path of 1 to 1,024 printable ASCII characters with no `\`. It leaves
  out any other name, for example one with an accented letter. The server accepts
  UTF-8; this build keeps the frozen row ASCII.
- A `Read` is a file tool. The row's `tool_name` says whether the session read the file
  or changed it. `Grep`, `Glob` and `Bash` name no file here.
- A submodule's files are left out: the hook finds the top of a checkout from the main
  repository's `.git` directory or from a linked worktree's pointer.

No Codex run with a real patch produced a row during development. The patch headers come
from one real `apply_patch` payload, captured on 2026-11-28.

### Pushes of the checkout's branch

A commit names work on this machine. A push names the branch on GitHub. With a `true`
answer to `accepts_pushes` in the scope reply, the row that closes a `Bash` call in a
tracked repository can carry the optional v2 field `pushes`:

```json
{"pushes": [{"branch": "feat/login", "sha": "0123456789abcdef0123456789abcdef01234567"}]}
```

`branch` is the name of the remote branch, without the remote's name. `sha` is the commit
that the push moved it to. One row carries at most 8 pushes, and at most 4 for one branch.

Git writes the line `update by push` to the reflog of a remote branch after the remote
accepts a push. At the end of a `Bash` call, the hook reads the end of at most two of
these reflogs, and it keeps the lines that git wrote between the start and the end of the
call. It starts no git process and it does not read the command. The two reflogs are:

- the remote branch with the name of the checkout's own branch;
- the upstream that git saved for that branch, when its name is different. Here the hook
  keeps only a push of the commit that HEAD names at the end of the call. The upstream
  can be a shared branch: `git worktree add -b topic <dir> origin/main` saves
  `origin/main`, and the checkout of `main` can push during the call.

The hook reads only the remote that names the repository: `origin`, or the only remote
with a GitHub URL. A second worktree cannot have the same branch checked out, so its
ordinary push during the call goes to another branch, and the hook does not read it.

What the hook does not see:

- a push of a branch other than the checkout's own, or to another remote;
- a push when HEAD is detached, or when the command changed the branch after the push;
- a push to another name without `-u`, or with `-u` when the command made a commit after
  the push;
- a push that deleted a branch, and a push that the remote refused;
- a push in a repository with reftable storage, or with `core.logAllRefUpdates` off.

A reflog has no finer time than one second. A push that ended in the second in which
the next `Bash` call started can ride on both rows. The server must count a push once
for each session, branch and commit.

### What a command did on GitHub

A session that opens a pull request or comments on an issue has done work that no
commit shows. With a `true` answer to `accepts_outcomes` in the scope reply, the row that
closes a `Bash` call can carry two optional v2 fields:

```json
{"command_kinds": ["gh_pr_create"], "outcome_urls": ["https://github.com/acme/demo/pull/12"]}
```

`command_kinds` names what the command line runs. The hook reads the first words of each
command of the line and keeps one of eight names:

| Kind | Command |
| --- | --- |
| `git_push` | `git push` |
| `gh_pr_create` | `gh pr create`, `gh pr new` |
| `gh_pr_merge` | `gh pr merge` |
| `gh_pr_comment` | `gh pr comment` |
| `gh_pr_review` | `gh pr review` |
| `gh_issue_create` | `gh issue create`, `gh issue new` |
| `gh_issue_comment` | `gh issue comment` |
| `gh_issue_close` | `gh issue close` |

- The row is `PostToolUse` or `PostToolUseFailure` of `Bash`, for Claude Code and for
  Codex. A row outside a repository carries neither field.
- A line with more than one command has each kind one time, in the order of the line:
  `git push && gh pr create --fill` gives `git_push` and `gh_pr_create`.
- The hook reads a command after `;`, `&`, `|` and a new line, in `( )`, in `$( )` and in
  backquotes. It passes a variable assignment, `env`, `command`, `exec`, `time` and the
  shell words `if`, `then`, `else`, `elif`, `do`, `while`, `until`, `!` and `{` before a
  command. It reads `git -C <dir> push` and `gh -R <repository> pr create`.
- Text is not a command: the hook passes the content of quotes, a comment and a
  here-document. So `git commit -m "then git push"` has no kind, and the body of
  `gh pr create --body "$(cat <<'EOF' ... EOF)"` adds none.
- A command with `--help`, `-h` or `--dry-run` has no kind. A `gh` command with `--web`
  or `-w` has none, and a `git push` with `-n` has none.
- The hook does not see a command that the shell finds through an alias, a function, a
  variable or a script, and it does not read `gh api`. A missing kind is not proof that
  the session did not push.
- `git_push` says that the command line had a push. The field `pushes` says what the
  remote accepted (section "Pushes of the checkout's branch").

`outcome_urls` holds the URLs of pull requests, issues, comments and reviews in the
command's output, and the record that `gh pr merge`, `gh pr review` or `gh issue close`
names:

- Only a `PostToolUse` row carries it, and only when the line has a `gh_` kind. The
  output of another command is not searched for a row: `gh pr view`, `gh pr list` and
  `cat` name what the session read. So a URL on a row is a record that the session
  made or changed.
- A URL has the form `https://github.com/<owner>/<repository>/pull/<number>` or
  `.../issues/<number>`, with an optional `#issuecomment-<id>`, `#pullrequestreview-<id>`
  or `#discussion_r<id>`, and at most 300 characters. A longer path, for example
  `/pull/12/files`, is not such a URL.
- One row carries at most 8 URLs, each one time, the first ones of the output.
- Claude Code gives the output as an object, and the hook reads its `stdout`. Codex gives
  the output as text. The hook keeps nothing else of the output.
- `gh pr merge`, `gh pr review` and `gh issue close` print no URL. The hook builds the
  URL of the record from the command's argument, without a request to GitHub:
  - A URL argument names the record. `gh` also reads `http` and a longer path, so
    `.../pull/12/files` is pull request 12.
  - A number, or `#` and a number, names a record of the repository that `-R` or
    `--repo` names, or else of the row's `repository_ref`. The second needs each remote
    of the checkout to name that repository, with no `gh-resolved` that names another,
    because `gh` picks `upstream` before `origin`.
  - With no argument, `gh pr merge` and `gh pr review` act on the pull request of the
    current branch. The hook cannot know which one, and leaves the URL out. So does a
    branch name as the argument.
  - The hook reads the options of each of the three commands, so a value such as
    `-b 5` is not taken for the number. An option it does not know leaves the URL
    out.
  - A line with `cd`, `pushd` or `popd` gets no URL from a bare number. A line that
    names `GH_REPO` or `GH_HOST`, or a hook process with either set, gets no URL from
    an argument at all.
  - `gh pr merge` with `--auto` or `--disable-auto` merges nothing now, and has no URL.
- The URL of such a record needs the output to show that the command acted on it.
  Away from a terminal, `gh pr merge` and `gh pr review` print nothing when they act,
  and they print an error, "was already merged" or "is already queued to merge" when
  they do not. So their URL needs an empty output: `stdout` and `stderr` for Claude
  Code, the text for Codex. `gh issue close` prints `Closed issue OWNER/REPO#N`, or
  "is already closed" when it closed nothing. Its URL needs that line, with the same
  repository and number. Any other text in the output, also from another command of the
  line, leaves the URL out.
- A merge into a branch with a merge queue prints nothing either. Its URL is sent,
  though GitHub merges the pull request later. `gh issue close` with the number of a
  pull request closes the pull request, and the URL then names an issue.
- One line can run a command that makes a record and a command that reads one, for
  example `gh pr view 5 && gh pr comment 6 -b done`. The row then holds the URLs of
  both. The hook does not say which command printed a URL.
- The repository of a URL can be another one than the row's `repository_ref`.
- `gh pr create` fails when the branch has an open pull request, and names it on the
  line after `already exists:`. The hook leaves out a URL at the start of the line after
  a line that ends with `already exists:`. Codex has no event for a failed command and
  gives no exit code, so this text is the only sign there. A Codex row of a command that
  failed in another way can still hold a URL that its error names.

The command line and its output are read on this machine and are not sent. The answer
is saved and withdrawn like the answer for `declared_run_ref`.

The shape of the `Bash` input and output comes from real hook input of Claude Code
2.1.332 and codex-cli 0.172.0. No real session ran `gh` during development: the output
texts in the tests are written by hand.

### Tokens of a Codex turn

Codex reports the tokens of each request to the model in the hook event
`PostModelRequest`. `setup` and `upgrade` register this event for Codex, so a new Codex
registration has 11 hook entries. A registration of an older release has 10 and keeps
working until `upgrade`. Claude Code has no such event, and its rows carry no tokens.

With a `true` answer to `accepts_token_usage` in the scope reply, the row that ends a
Codex turn carries two optional v2 fields:

```json
{"token_usage": {"input": 78803, "cached_input": 41856, "cache_write_input": 0,
                 "output": 310, "reasoning_output": 64, "total": 79113},
 "model_request_count": 3}
```

- A `PostModelRequest` is never a row. The hook adds its six counts to the sum of its
  turn in the table `token_sums` of the outbox database, by session, subagent and
  `turn_id`. The table holds numbers only.
- A request of a session outside the recording scope is not added, and `doctor` does not
  count it as a drop: the rows of that session are counted. A request of a session
  outside a repository is not added either.
- `Stop` takes the sum of the main thread's requests in that turn. `SubagentStop` takes
  the sum of that subagent's requests. The two do not overlap: the server adds them.
- A request to make the context smaller is a request of its turn, and it is in the
  sum.
- `model_request_count` is the number of requests in the sum. A request that was
  cancelled has no counts and is not in it. Each try of a request that Codex sends
  again is one request.
- The hook adds from the first request, also before the server accepts the fields. A
  sum that starts in the middle of a turn is a wrong number. The hook sends the sum only
  after the answer is `true`, and it removes the sum when the turn ends.
- A turn that ends without `Stop`, for example after an interrupt, sends no tokens. Its
  sum leaves the table after six hours. The table keeps the newest 256 sums.
- A turn that goes on after its `Stop`, because another hook continued it, has the
  counts up to the first `Stop` only. The second `Stop` has the ID of the first and is
  dropped as `observation_conflict`.
- A count is from 0 to 10^12 and `model_request_count` from 1 to 100,000. The hook leaves
  a request with another value out of the sum, and it leaves both fields out for a sum
  past one of these limits. The row stays.
- The Codex names are `input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`,
  `output_tokens`, `reasoning_output_tokens` and `total_tokens`. The wire names have no
  `_tokens`.

The answer is saved and withdrawn like the answer for `declared_run_ref`.

The field names come from real hook input of codex-cli 0.172.0, where the
`input_tokens` of the three requests of one turn added to the `input_tokens` that
`codex exec --json` reported for the turn. No real session with a subagent was run: the
`agent_id` of a subagent's request comes from the Codex source.

A Codex that does not know `PostModelRequest` skips its entry: the Codex source reads
the events of `hooks.json` by name and ignores a name that it does not know. This was
not checked on an older Codex.

No harness can reach the real `~/.claude` or `~/.codex`. Every test module that
starts a process calls `isolation.guard()` from `setUpModule`: the caller's `HOME`,
`CODEX_HOME` and `CLAUDE_CONFIG_DIR` leave the process, and a process whose
environment leads to the real home folder does not start. The live qualification
scripts check each environment they build instead. `isolation_test.py` asserts
both, and fails when a new harness starts processes without the guard.

Verification: `python3 collector-rs/tests/install_test.py -v` (temp HOME, a mock
pairing/ingest server and a fake systemctl, or a fake launchctl on macOS; debug
builds only honour `DEVDIARY_COLLECTOR_SYSTEMCTL` and `DEVDIARY_COLLECTOR_LAUNCHCTL`,
and release builds run only `/bin/launchctl` on macOS; release builds run the first of `/usr/bin/systemctl`,
`/bin/systemctl` and `/run/current-system/sw/bin/systemctl`, never a `PATH` lookup).

## Rust Claude raw-hook adapter: fixture-qualified only

`devdiary setup` registers `hook claude PLAN` (or `hook codex PLAN`). It accepts stock Claude command-hook stdin for SessionStart,
UserPromptSubmit, PreToolUse, PostToolUse, PostToolUseFailure, PermissionRequest, Stop, SubagentStart,
SubagentStop and SessionEnd, following `src/devdiary/observer_hook.py`, and for StopFailure,
PermissionDenied and PostModelSwitch (section "A failed turn, a denied tool call and a
change of model"), and for Notification and UserPromptExpansion (section "A notification
and a command that a prompt runs"). It uses
only the installation's Rust outbox, which the timer's `sync` delivers; it never invokes
Python, reads a transcript, makes a network call, or reads provider credentials.

**Qualification:** executable/shell fixtures, Python-reference metadata parity,
local HTTP delivery, concurrency and failure tests are not a successful stock
Claude session. No live Claude settings were changed to develop this slice.
A separately consented smoke still requires an unmodified Claude installation,
disposable settings/repository, existing subscription authentication in normal
HOME, and explicit provider-usage approval. Verify real lifecycle/tool events,
unknown attribution, ordinary host output, delivery and clean removal. Do not
bypass a trust prompt or call this runtime-qualified before that gate. Windows
is unsupported (the crate requires Unix). macOS on Apple silicon passes the same
fixtures but stays experimental: it has no CI job or recorded real-Mac run yet. Codex is deliberately deferred: its
future adapter must implement its own events, turn/child correlation and exact
host trust/setup contract rather than aliasing the Claude command.

Registration, review and removal go through `devdiary setup` (which prints the
entries and asks before writing them), `devdiary doctor` and `devdiary uninstall`.

- The executable is an absolute, owner-only native ELF file with private/trusted
  ancestors, shell-quoted paths and a SHA-256 pin verified at plan and apply. The
  hook compares a stat fingerprint (device, inode, size, mtime and ctime in ns)
  saved in the outbox after the last full hash; any replacement, write or chmod forces
  a full re-hash. Each sync hashes its own binary and saves that fingerprint (or
  discards the saved one when hashing fails). Symlinks, hardlinks and
  shared state permissions are refused, not repaired. Settings and their directory
  only need to be owned by you and not group/world-writable, with exactly one link
  and no symlinked ancestor; a replaced settings file keeps its original mode.
  Setup refuses settings that already register the Python observer hook
  (`python_observer_registered`).
  Updates require removal and a freshly reviewed plan; removal remains possible
  after executable/spool failures. Same-UID processes remain trusted.
- Plan and settings are bounded to 64 KiB. The plan stores only ownership, hashes
  and scope, **not a copy of settings secrets**. Setup applies only after your
  answer in the terminal. Apply validates the complete proposal, including original key
  presence against the hash-matched settings, before persisting ownership. Unknown
  fields, duplicate keys and inconsistent removal metadata are refused. The private
  `$PLAN.registration.json` receipt binds all validated plan fields by hash; retain
  it with the plan. Apply rejects changed settings/scope/binary; retry of an already
  exact installation is harmless. Edited, duplicate or partially missing owned
  entries block removal instead of deleting customer changes. Pre-receipt
  experimental installations are not adopted automatically.
- Setup/removal use a stable, nonblocking advisory lock (`outbox/claude-settings.lock`,
  so the settings directory need not be private) and private fsynced atomic
  replacement, with an immediate pre-rename content check. Cooperating hooks hold
  a shared lock. Noncooperating editors cannot be made transactional: keep the
  host/settings editors quiescent. A crash leaves the old or complete new JSON;
  run `setup` or `uninstall` again. Removal records its target hash before replacing settings
  and retains a final removal receipt, so retry after the settings rename completes
  without reinstalling hooks. A prepared-but-unapplied registration can be removed.
  If settings change after an interrupted removal's rename, recovery fails closed
  for inspection rather than guessing ownership. A private temporary file can
  survive a killed writer. Unrelated values/hooks survive removal. Apply keeps the
  file's key order, indentation and trailing newline and appends new keys last, so
  removal restores the original bytes for files written as `JSON.stringify(v, null,
  indent)` (Claude's own format); other layouts are restored as the same JSON. The private plan, hash-only receipt,
  lock and collected outbox are intentionally retained. Deterministic test-only
  interruption seams cover durable transitions; no production fault switches exist.
- The raw allowlist is applied before persistence. Only validated session,
  prompt/tool/child IDs, event-specific model/source/reason/tool name and a local
  observation timestamp survive. The branch, the commit and the checkout key come
  from the checkout's git directory, not from the hook input. From a Claude Code
  prompt the hook keeps one fact: that its text starts with `<task-notification>`. From a
  tool's input the hook keeps the names of the files that the call names, and sends one
  only as a path inside the checkout (section "Files that a tool call names"). From a
  shell command the hook keeps the kinds of the commands it runs, and from the command's
  output the URLs of pull requests, issues and their comments (section "What a command
  did on GitHub"). Actor is always unknown; incoming actor claims,
  prompts, transcripts, the other tool arguments, the rest of a tool result and extra fields are discarded.
  CWD must resolve to the exact consented repository or a descendant; sibling
  worktrees and symlink escapes are excluded, without invoking Git.
- The dedup tuple matches Python (installation, session, child, event, documented
  correlation ID), represented as a deterministic UUID in this isolated spool.
  The first committed bytes win, including their timestamp. Lifecycle events
  without delivery IDs get random UUIDs: repeated starts/resumes/ends are not
  collapsed. Stop remains a **turn** observation, not SessionEnd; no completion,
  authorship, human minutes or duration is inferred. No binding support is added.
- Raw stdin is capped at 16 MiB; fields outside the allowlist are skipped without
  being parsed into memory. A Claude Code prompt is
  decoded to compare its start, and is not kept. Of a tool's input, the values of
  `file_path`, `notebook_path` and `command` are decoded: the first two are file names,
  and of `command` only the file headers of a Codex patch and the kinds of its shell
  commands are kept. The other keys of the input are skipped. Of a tool's result, the
  text is decoded when the result is text, and else the value of `stdout`. The hook
  searches it for the URLs of the section "What a command did on GitHub" and keeps
  nothing else of it. The other keys of the result are skipped. The hook runs its
  cheap checks first: parse and event allowlist, plan, registration receipt,
  revocation, repository scope, executable fingerprint, and only then the settings
  re-parse and SQLite. A whole-process 700 ms watchdog covers stdin,
  validation, filesystem and SQLite work; the registered command also has a
  two-second host timeout. The command exits zero with no stdout/stderr on malformed
  input, missing registration, timeout, lock/full-spool/permission failures or panic.
  A shell neutralizer also silences missing/broken executable failures. OS-level
  scheduling stalls remain outside an application deadline guarantee. Failed
  captures are dropped, not retried by the hook: zero exit is **not** proof of
  capture. Every refusal after the plan loads is counted by reason
  (`outside_scope`, `spool_full`, `permission`, `invalid`, `observation_conflict`,
  `revoked`, `stale_plan`, `busy`, `error`) as one byte appended to `outbox/drops.log`
  without opening SQLite. When the hook has read the event's name, a second byte
  in the same write names it, from a fixed list of the harnesses' hook events,
  never from the hook input. Sync folds the log into the spool's `drops` and
  `drop_events` tables, and `doctor` prints the totals. Reason bytes are `a`
  onward and event bytes `A` onward, so a log written by v0.5.0 still counts by
  reason, and v0.5.0 counts a newer log by reason and skips the event bytes.
  Drops before the plan loads cannot be attributed to an outbox and are not
  counted.

Additional Linux fixture gate:

```sh
PYTHONPATH=src python3 collector-rs/tests/claude_hook.py -v
```

## Rails interoperability and stock-Claude qualification

Each harness here gives `devdiary setup` a temporary HOME and a fake `systemctl`
or `launchctl`. Setup writes the hooks, the connection and the job definition in
that HOME. It never starts a timer or launch agent in your session. Only a debug
build reads the fake scheduler, so each harness runs `collector-rs/target/debug/devdiary`
and refuses any other build. Build it first with `cargo build`.

Each harness creates one loopback PostgreSQL database with a random
`devdiary_qualification_<hex>` name. It checks that the name is absent before it
creates the database, and drops it at the end. It never uses the development
database or a `DATABASE_URL` that you set.

### Rails pairing interoperability (no vendor or model)

`pairing_rails.py` runs `devdiary setup` on a terminal against real Rails, Puma
and PostgreSQL. Hook input is synthetic. The harness checks these behaviours:

- Setup refuses a lost exchange answer with `setup_incomplete` and writes no hooks.
  The consumed request cannot be exchanged again.
- After the unused connection is revoked and the folder is moved aside, a new
  setup pairs installation scope. The approval uses the real page, and a POST
  without its CSRF token is refused first.
- Hooks read only the environment names in an approved orchestrator list, and
  never send the Paperclip API key.
- `sync CONNECTION_DIR` sends v2 rows. When an answer is lost after commit, the
  next sync sends the same bytes and the server keeps one record.
- The credential refuses a changed installation or runtime (403). The server
  refuses an invented actor or an untracked repository (422).
- After revocation, a captured row stays pending and is never stored.
- `uninstall` restores the settings file exactly.

```sh
cargo build --locked --manifest-path collector-rs/Cargo.toml
python3 collector-rs/tests/pairing_rails.py --rails-checkout "$DISPOSABLE_RAILS_CHECKOUT"
# The same run as an opt-in unit test:
DEVDIARY_RAILS_CHECKOUT="$DISPOSABLE_RAILS_CHECKOUT" python3 collector-rs/tests/pairing_rails_test.py LocalRailsInteropTest -v
# qualify_rails.rb's pair and deliver stages, with six synthetic hook events:
DEVDIARY_RAILS_CHECKOUT="$DISPOSABLE_RAILS_CHECKOUT" python3 collector-rs/tests/qualification_test.py SyntheticRailsStagesTest -v
```

The checkout must have no dotenv or credential key files. It must have an
installed test bundle and its built front-end assets. Run the
harness with that checkout's Ruby and `bundle` first on `PATH`. The harness does
not read `GEM_HOME`. A version manager that uses it needs a `ruby` and `bundle`
wrapper on `PATH`. The schema comes from `db/structure.sql` when the app's
`schema_format` is `:sql`, and from `db/schema.rb` otherwise.

### Stock-Claude qualification (live mode currently blocked)

**Live qualification fails closed before any vendor execution.** Local managed
files (including Linux `/etc/claude-code/managed-settings.d/`) are refused.
Even their absence cannot establish absence of cached or freshly delivered
server policy. There is no supported pre-launch remote-policy proof implemented
here, and no bypass flag. The opt-in command below documents the intended interface,
not a currently available live run. Fake-vendor tests explicitly stub this gate.
The historical one-Read runtime evidence belongs to source `a5463de`, not this
head; no new provider run is claimed.

Official references: [managed settings](https://code.claude.com/docs/en/managed-settings)
and [server delivery/caching](https://code.claude.com/docs/en/server-managed-settings).
Remote settings can contain hooks, apply from cache at startup, and refresh later;
`--setting-sources`, an auth-method projection, and init tools/MCP/plugin lists
are not proof that hooks or policy are isolated. Supporting live qualification
again requires a reviewed, vendor-supported policy-proof design, not cache removal
or disabling organizational policy.

```sh
# Network-inert default: no authentication probe, child process or model call.
python3 collector-rs/tests/qualify_claude.py
# Ordinary CI runs only these fake-vendor control-flow tests, NOT qualification:
python3 collector-rs/tests/qualification_test.py -v
# After explicit approval for ONE subscription-backed print session:
cargo build --locked --manifest-path collector-rs/Cargo.toml
python3 collector-rs/tests/qualify_claude.py \
  --consent-provider-use --max-model-runs 1 --claude-version 2.1.280 \
  --auth-file "$HOME/.claude/.credentials.json" \
  --rails-checkout "$DISPOSABLE_RAILS_CHECKOUT" --pg-user "$USER"
```

Behind the gate, a live run does these steps in order:

1. It pins the source SHAs, the native Claude executable's SHA-256 and version,
   and the collector hash. It checks subscription auth, using only the
   logged-in flag, the method and the provider.
2. `qualify_rails.rb pair` boots Rails on a fixed loopback port. `devdiary setup`
   then pairs against it on a terminal and writes the hooks in the temporary HOME.
3. Stock Claude runs one print session in a `bwrap` sandbox. Only the run's
   folder is writable. HOME is the temporary HOME, and the vendor login file is
   bound in read-only. Claude reads setup's hooks from its user settings.
4. The harness checks the outbox: each of the six events once, one session, one
   tool call, unknown authorship, and no private text or local path.
5. `qualify_rails.rb deliver` boots Rails again on the same port. It sends the
   rows with `sync CONNECTION_DIR` and loses the first answer after commit.
   Stored rows must equal the outbox rows, and the lost answer must replay the
   same bytes.
6. The harness reads the receipts from `devdiary doctor --json`. It always runs
   `devdiary uninstall`, checks that the settings are restored, and drops the
   owned database. Your own `~/.claude/settings.json`, `settings.local.json` and
   `~/.claude.json` must be unchanged.

Linux prerequisites: an installed mise-selected native Claude and Ruby, `bwrap`,
a fresh Claude login (the sandbox cannot refresh its token), an installed Rails
test bundle, and loopback PostgreSQL with a local test role allowed to create
and drop databases (no password discovery or fallback; optional `--pg-port`).
No installation or update is attempted. CI refuses live mode. Each invocation has
one non-retried host launch, two turns maximum and a 100-second deadline.
Rerunning needs fresh consent. This bounds host sessions and turns, not
vendor-internal HTTP retries or a dollar tariff.

Database safety does not rely on `DATABASE_URL` precedence: the Ruby process
installs a PostgreSQL connection-target guard before application boot, rejects
additional/hidden test configurations and routing overrides, verifies every
application pool plus the actual server database, loads the schema in that
same process, and rechecks before fixtures. Only the exact owned loopback
host/port/database/user is accepted. The random name stays below PostgreSQL's
63-byte identifier limit. This is protection against configuration mistakes in a
reviewed checkout, not a sandbox for malicious Ruby application/schema code.
Cleanup stages are independent; failures are aggregated, make the result fail,
and cannot prevent later cleanup attempts or the parent process-group/DB fallback.

Standalone safety regressions (Ruby 3.4, ActiveRecord 8.1.3.1, pg, minitest):

```sh
ruby collector-rs/tests/qualification_safety_test.rb
ruby collector-rs/tests/qualification_cleanup_test.rb
ruby collector-rs/tests/rails_setup_test.rb
# Optional loopback-only real PG target/schema/drop proof; no vendor calls:
QUALIFICATION_PG_TEST=1 QUALIFICATION_RUBY="$(mise which ruby)" \
  python3 collector-rs/tests/qualification_postgres_test.py -v
```

The optional proof uses synthetic application/schema files, not captured vendor
rows or product HTTP ingestion; it does not renew the historical runtime evidence.

Only a sanitized stage/result JSON goes to stdout; raw host output stays bounded
in memory, the temporary HOME and outbox are deleted, and provider transcripts are
never read/copied. Exit zero requires all gates. Fixture failure/child/resume/repeated-start
regressions do **not** qualify real interactive/resume/child behavior. No Codex,
named actor, original-work reconciliation, human-minute, platform or release claim.
Canonical design and dated runtime evidence remain in the
[DevDiary vault](../_vault/products/devdiary/docs/customer-owned-attribution-design.md).

## Explicit observer upload

After installing a consented repository-scoped observer, optionally configure a
separate private connection. Provision a collector credential through the server's
approved workflow and put it in an owner-only regular file (0600, no symlink or
hardlink). Never put its contents in arguments, environment, vendor settings or
chat. No device authorization or automatic Git-remote mapping is performed.

```sh
devdiary-launcher observer connect --state-dir "$STATE" \
  --endpoint https://app.example.test/ingest/v1/observations \
  --collector-ref "$COLLECTOR_REF" \
  --repository-ref https://github.com/OWNER/REPO \
  --key-file "$PRIVATE_KEY_FILE" --consent
devdiary-launcher observer sync --state-dir "$STATE" --limit 100
devdiary-launcher observer health --state-dir "$STATE"
```

`connect` binds this installation's existing local repository root to the exact
canonical GitHub URL you approve. It stores the key **locator**, not the key, in
`STATE/upload-connection.json` (0600), separate from the vendor ownership manifest.
The collector ref must match the server's receipt. Actor bindings remain captured
local evidence; an explicit actor must already exist on the server. Unknown actors
are supported and never inferred.

Only `sync` performs HTTP: no startup daemon or hook upload. Each request has a
five-second wall deadline, rejects redirects, bypasses ambient proxies, and requires
TLS except exact localhost/loopback test endpoints. Sync freezes allowlisted JSON
bytes, endpoint, collector and installation/repository scope in the SQLite outbox
before sending. It preserves Codex `turn_id`, converts epoch timestamps to UTC with
six fractional digits, and removes local-only fields. Each batch scans at most 100
new rows by durable SQL cursor and retries at most 100 frozen pending rows. A separate
persisted attempt cursor rotates through pending rows, advancing before HTTP so a
crash or poison row cannot starve later observations. Row-specific failures remain
pending while the bounded batch continues; authentication/authorization failures
(401/403), rate limits (429), network failures and HTTP 5xx stop the batch.
HTTP 200/201 is acknowledged only with the exact four
receipt keys and matching IDs plus a positive integer record ID. 401, 409, redirects,
invalid receipts and uncertain responses remain pending; no server error bodies
are printed or stored. Health includes pending/delivered counts and safe last HTTP
failure codes. Local setup/key errors exit 2 with a generic diagnostic; sync delivery
failures exit 1.

Rotate key contents or rerun `connect` with a new protected key-file locator for
the **same** collector and scope. Once any payload is frozen, changed endpoint,
repository, installation or collector is rejected, even after acknowledgement.
Do not delete the SQLite spool to reset delivery: that destroys retry evidence.
Removing/recreating just the connection file with the identical scope preserves
receipts and pending retries. Revoke the collector server-side to disable delivery;
401 retains pending evidence. Removing hooks stops new collection, not explicit
sync of already-consented retained metadata. Delivered records are retained and
still count toward the bounded local spool; there is no automatic pruning yet.
This is metadata ingestion, not Sessions creation or human-minute attribution.

## Stock Claude/Codex observer: isolated POSIX pilot

The observer implements documented command hooks from
[Claude's official hook reference](https://code.claude.com/docs/en/hooks):
`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`,
`PostToolUseFailure`, `Stop`, `SubagentStart`, `SubagentStop`, `SessionEnd`.
Documentation/schema verification and fixture tests **are not stock-runtime
qualification**. Windows (structured `observer_platform_unsupported`), remote/container hosts,
managed-policy resolution and device authorization are not implemented. Health intentionally reports `runtime_qualified: false`.

`devdiary-launcher observer discover [--vendor claude|codex]` checks PATH executables and
runs only `--version`/`--help` in temporary HOME/config/cwd with a minimal,
credential-free environment. It never enables hooks or reads vendor credentials,
private sessions, trust databases, or user config. This is read-only discovery of
the installation; temporary probe files are removed. Results distinguish missing,
unsafe/failed probes, unknown version, absent supported interface, and a detected
documented interface **without claiming qualified support or a minimum release**.
Health includes this current tool probe separately from registration and trust.
Script/package-manager wrappers are reported as `script_wrapper_not_probed`:
even `--version` can trigger an update in a wrapper. Put the already-installed
native vendor binary on PATH to probe it; DevDiary does not install tools.

For Codex, use `--vendor codex` and select its documented **hooks.json** location
(e.g. `$CODEX_HOME/hooks.json` or `REPO/.codex/hooks.json`); do not target
`config.toml`. One private STATE belongs to one vendor/repository installation.
Claude remains the default for old commands/manifests; `--vendor claude` is
explicitly supported. `apply`/`remove --vendor` optionally assert the saved vendor.
Both preserve unrelated existing JSON hooks and fail on conflicting owned edits.

Codex hooks follow the [official reference](https://developers.openai.com/codex/hooks):
`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`,
`SubagentStart`, `SubagentStop`, `SessionEnd`, `Interrupt`. No Claude-only
`PostToolUseFailure` registration is sent to Codex. Codex `turn_id` is retained
instead of Claude `prompt_id`; tool IDs and child/turn pairs support deduplication.
Both use the same bounded schema with `runtime`/`source_tag` (`claude-code` or
`codex`) and unknown actor by default. These tags are not actor identities.
`Interrupt`, `Stop`, and `SubagentStop` never imply parent SessionEnd.

After applying Codex hooks, open ordinary Codex and use **`/hooks` to review and
trust the exact definitions yourself**. Project-local layers also require normal
workspace trust. Definitions changed later need renewed review. DevDiary never
writes trust state, passes a trust-bypass switch, or changes feature/policy flags.
`features.hooks=false`, managed-only policy, inactive config layers or disabled
hooks can prevent collection; their resolution is deliberately not inspected.
An installed registration or recorded event does not prove current trust.
Hosted tools are not covered by Codex local-function hooks.

Compatibility evidence: installed `codex-cli 0.153.4 --version/--help` and the
official `rust-v0.153.4` generated input schemas were checked; generated commands
are fixture-tested with isolated local storage. No Codex model call, live install,
trust approval, or full stock event lifecycle is claimed by this qualification.
For a runtime qualification use a disposable repo and CODEX_HOME/hooks.json,
normal interactive `/hooks` approval, and inspect observations after normal exit.
No launcher or vendor/orchestrator patch is required.

Use absolute paths. `--executable` is a trusted **Python interpreter**, not the
vendor binary. The interpreter, hook script and their resolved ancestors must
be owned by the current user or root and not group/world-writable (sticky temporary
ancestors are allowed). Shared writable toolcache interpreters are rejected, not
implicitly trusted. Use a private copied virtualenv (`python -m venv --copies ...`)
or a suitably protected installation. This path check is not a Python dependency
sandbox: the interpreter's standard library and base installation must also be trusted.
In an installed package, use its stable Python environment. From
this source checkout, prefix commands with `PYTHONPATH=src python3 -m devdiary` in
place of `devdiary-launcher`. Only `apply --consent` and `remove --consent` change settings.
Planning writes nothing; redirect its JSON output to a private plan file yourself.
Do not point a fixture run at live user settings.

```sh
# REPO, SETTINGS, STATE, PLAN, PYTHON are absolute, user-selected fixture paths.
# REPO must already exist. STATE must be absent or private (0700).
devdiary-launcher observer plan --vendor claude --repository "$REPO" --settings "$SETTINGS" \
  --state-dir "$STATE" --executable "$PYTHON" > "$PLAN"
# Inspect the plan, stop concurrent settings editors, then approve:
devdiary-launcher observer apply --plan "$PLAN" --consent
devdiary-launcher observer health --state-dir "$STATE"
devdiary-launcher observer observations --state-dir "$STATE" --limit 100
# Retains local metadata; stale loaded registrations become no-ops:
devdiary-launcher observer remove --state-dir "$STATE" --consent
```

To qualify a disposable stock Claude session, launch **from REPO** with a
separate temporary `CLAUDE_CONFIG_DIR`, `--setting-sources ''` and
`--settings "$SETTINGS"`. Use normal interactive Claude and accept its workspace
trust dialog, or a separately approved `--print` fixture. Do not use `--bare` or
`--safe-mode`: they disable hooks. On supported releases, `--strict-mcp-config`
and an empty explicit MCP configuration isolate unrelated MCP integrations.
`--print --no-session-persistence` does not itself prove hook execution. Inspect
actual observations, including SessionEnd, after exit; silently ignored settings
and a successful Claude process are not evidence of coverage. This package does
not launch Claude or bypass its authentication/trust controls.

The generated command is a shell-quoted absolute Python `-I` invocation of
`src/devdiary/observer_hook.py --state-dir STATE --installation-id ID` (ID is in
the private ownership manifest). It returns exit 0 with empty stdout/stderr for
all supported events and failures, never a host decision or added context. A
0.7-second internal deadline covers blocked stdin; each registered synchronous
hook has a 1-second host timeout. Imports/startup are still subject to the host
budget. Input is capped at 64 KiB. Oversize inputs are dropped, not truncated.

Storage is a private SQLite metadata spool, with FULL synchronous commits,
50 ms lock wait, 10,000-row and 16 MiB ceilings. No hook HTTP, daemon, prompts, tool
arguments/results, assistant messages, transcript reads/paths, environment dumps,
or content hashes. Plans/manifests contain no copy of existing customer settings
(which could contain credentials). Setup/removal therefore preserve unrelated
JSON **semantics**, not formatting; idempotent re-apply leaves settings bytes
unchanged. Full spools drop new events; removal retains old observations and the
manifest. There is no automatic retention deletion command in this slice.

Actor identity defaults to unknown. Optionally pass `--actor-ref EXACT_REF
--binding-session EXACT_VENDOR_SESSION_ID` to **plan**, with an existing registry
selected via global `--config`. `--binding-agent-id EXACT_CHILD_ID` restricts it
to one child; without it only main-session events match. Plan and apply require
an exact registered actor ref, never an alias, tool/model mapping, shared account,
or repository-derived identity. Binding is local user-supplied evidence, **not an
authenticated declaration**. Other sessions/children remain unknown. Rebinding
requires remove/reinstall; old records retain their observed binding snapshot.

Tool/prompt/child correlation IDs deduplicate applicable event kinds separately.
Claude does not expose a unique delivery ID on every lifecycle hook: starts,
resumes, ends, or turns without IDs are retained as ambiguous observations, not
collapsed by payload hash. `Stop` is a turn stop, not session completion;
`SubagentStop` never ends the parent. Start/resume reopens the session summary;
missing start/end remains incomplete. Timestamps are collector observation times,
not authoritative host completion times. No durations or Git work claims are
inferred. Sibling worktrees require their own consented repository scope.

Ownership manifests, nonblocking cooperative locks, stale-plan hashes and a
second hash check immediately before atomic replace guard against conflicting
edits. **Portable filesystems cannot atomically CAS an unrelated application's
settings write**: keep the host/settings editors quiescent during setup/removal.
Uninstall refuses modified/missing/duplicate owned groups rather than deleting
customer edits. Prepared/removing manifests expose interrupted operations and
support replay after settings writes; re-plan an interrupted apply. Changes to
registration definitions require removal/reinstall and renewed host approval.

Health separates registration, target-file disable flags, storage, dropped
inputs and observed/missing lifecycle evidence. It cannot inspect host trust,
other settings tiers or policy, or count failures that occur before storage can
be opened; no events means awaiting events, not a healthy connected runtime.
`unsafe_permissions` means the private state, manifest, lock or database is not
owner-only (directory 0700 / files 0600); health does not repair permissions.
Qualification still needs pinned-release normal commands, trust/restart/resume,
tool/subagent events, concurrent worktrees, offline/crash behavior, and measured
hook latency. Original work attribution/human-day reconciliation is separate.


## Install

Python 3.11 or newer is required.

```text
uv tool install .
# or: pipx install .
uv build .  # build sdist and wheel artifacts
```

## First run

```text
devdiary-launcher init \
  --namespace urn:acme \
  --principal-ref urn:acme:human:owner \
  --endpoint https://app.example.test/ingest/v1/sessions

devdiary-launcher actor add \
  --ref urn:acme:actor:reviewer \
  --display-name "Code Reviewer" \
  --attester-ref urn:acme:attester:local-launcher \
  --lane review \
  --identity paperclip_agent_id=agent-123

devdiary-launcher adapter add \
  --name my-runtime \
  --runtime custom-cli \
  --session-ref-env DEVDIARY_RUNTIME_SESSION_REF_MY_RUNTIME \
  --provider-env DEVDIARY_RUNTIME_PROVIDER_MY_RUNTIME \
  --model-env DEVDIARY_RUNTIME_MODEL_MY_RUNTIME

devdiary-launcher doctor --actor urn:acme:actor:reviewer

devdiary-launcher run --actor urn:acme:actor:reviewer -- your-command
```

Known outputs may be declared explicitly before the command, for example with
`--pull-request`, `--issue`, or `--artifact`. Git repositories and commits made
while the wrapped process runs are collected automatically; explicit values are
deduplicated with discovered values.

Automatic commit discovery uses Git reflog entries created while the command
runs. It survives resets and avoids treating a branch checkout as new work.
Unusual plumbing that creates commits without reflog entries must provide an
explicit `--commit` reference or use a future runtime-adapter output.

If an ingest key is present but the endpoint is unavailable in `warn` or
`enforce` mode, the exact terminal envelope is queued as a user-controlled JSON
file beside the registry (`0600` on POSIX; inherited user ACLs on Windows). Each
queue entry is authenticated with HMAC-SHA-256;
modified, injected, or key-rotation-stale entries are retained but never sent.
No legacy HMAC entry is queued when a key is absent. The durable capture still
retains its frozen terminal envelope, including when delivery is disabled; it is
not HMAC-authenticated and relies on the private state directory/OS access controls.
Retry durable records with JSON stdin to `capture retry --state-dir STATE --json`
using the original `capture_id` and the configured credential. To retry legacy
HMAC entries without minting a new event identity:

```text
devdiary-launcher emit pending
```

Set the configured key environment variable (default:
`DEVDIARY_INGEST_KEY`) only in the launcher environment. The launcher consumes
it, scrubs the inherited native environment block on Linux, and removes it
before starting `your-command`. Runtime contexts retain only a generic command
classification (legacy contexts also include an argument count), never raw command arguments. Never place a
key in the Cast Registry, command arguments, runtime metadata, work-reference
URLs, or exported aliases.

Environment stripping is defense in depth, not a same-UID sandbox. A malicious
process running as the same operating-system identity may be able to inspect
other process memory or a long-lived parent shell on permissive systems. Pass
the key as a one-command environment assignment rather than exporting it in a
long-lived shell, and run untrusted workloads under a different UID/container
or through a separately isolated attester.

Wrapped process trees are fail-closed. POSIX interruption handlers are armed
before process creation and commands run in isolated process groups. On Windows,
the command starts suspended, is assigned to a kill-on-close Job Object, and is
resumed only after assignment succeeds. Unexpected child crashes are declared
failed; only launcher/user interruption is declared cancelled.

The default registry is the user-controlled
`~/.config/devdiary/attribution.json` (or the platform's XDG/AppData equivalent).
It is ordinary editable JSON and contains actor mappings plus the *name* of the
key environment variable, but never the key value. The registry is non-secret
but security-sensitive because it selects the ingest destination. Do not point
`--config` at an unreviewed repository file; copy project actor mappings into a
trusted user registry instead.
