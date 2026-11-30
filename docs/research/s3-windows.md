# S3 — Windows: CLIs, Job Objects, AF_UNIX, confinement, keep-awake (findings)

Spike for task card R1.3 (`docs/architecture.md` §17 items 4 and 8, §21.3; S5 keep-awake
on Windows). Date: 2026-11-29. Harness: `spikes/windows/` (Rust, outside the workspace;
`run.ps1 A|B|C|D|D-agents|E`, plus `elevated.ps1` for the two parts that need an
administrator). Part A drives the CLIs through OpenChef's own adapters
(`openchef-runtime` as a path dependency), so the transport is exactly the product's.

## Environment

| Item | Value |
|---|---|
| OS | Windows 11 Pro, build 10.0.26300, x86_64, laptop (`PCSystemType` 2), Turkish UI |
| Volumes | `C:` NTFS (system, profile); `D:` FAT32, 532 MB (no ACLs, see Part D) |
| Rust | 1.100.0 (`x86_64-pc-windows-msvc`), Build Tools for Visual Studio 2022 |
| `claude` | 2.1.332 — native installer, `%USERPROFILE%\.local\bin\claude.exe` |
| `codex` | codex-cli 0.172.0 — npm global: `%APPDATA%\npm\codex.cmd` / `codex.ps1` shims around `node codex.js`, which starts the vendored `node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe` |
| `agy` | 1.5.17 — self-updating, `%LOCALAPPDATA%\agy\bin\agy.exe` (keeps `agy.exe.<n>.old` beside it) |
| Others | Node (`C:\Program Files\nodejs`), Git for Windows, Python 3.13 (per-user), no Go |

All three CLIs were logged in natively (not WSL). Models: `haiku` at effort `low`,
`gpt-6-luna` at `low`, `gemini-3.8-flash` (agy `-p`: `gemini-3.8-flash-low`).

## Part A — the CLIs on Windows

### A.1 Install and resolution

| Experiment | Expected | Actual | Verdict |
|---|---|---|---|
| `ClaudeRuntime` with the default binary `claude` | turn | `"PONG"` | ok |
| `AgyRuntime` with the default binary `agy` | turn | `"PONG"` | ok |
| `CodexRuntime` with the default binary `codex` | turn | `RESULT open failed after 0.0s: start codex: program not found` | **fails** |
| `CodexRuntime` with the resolved `codex.exe` | turn | `"PONG"` | ok |

`std::process::Command` on Windows only appends `.exe` when it searches `PATH`, and it
does not run `.cmd`/`.ps1` files. npm installs `codex` only as `codex.cmd` and
`codex.ps1`, so the adapter cannot start it. `openchef doctor` finds `codex.CMD`, because
it searches `PATHEXT`, and then reports a CLI that the adapter cannot start. Running the
`.cmd` through `cmd.exe` is not an option either: the `node` launcher is one more process,
and `.cmd` argument quoting is the BatBadBut class of injection. The adapter has to start
the vendored native `codex.exe` itself (see *Recommendation*).

### A.2 One turn with OpenChef's transport

| CLI | Open | Turn | Close |
|---|---|---|---|
| claude (stream-json + control protocol, `--restricted`) | 1.2 s | 1.0 s, 3 events, `"PONG"`, model `claude-haiku-5-5` | 776 ms |
| codex (`app-server`) | 2.5 s | 3.4 s, 4 events, `"PONG"` | 41 ms |
| agy (`acp`) | 3.1 s | 2.2 s, 2 events, `"PONG"`, 11 008 input tokens | 45 ms |

### A.3 Stdin EOF (§17 item 2, Windows)

| CLI | Idle | Mid-turn |
|---|---|---|
| `claude -p` (stream-json) | exits after 1 246 ms | **finishes the turn** (440 more lines, then `result`), exits after 11 089 ms |
| `codex app-server` | exits after 16 ms | exits after 124 ms (turn abandoned, no `turn/completed`) |
| `agy acp` | exits after 27 ms | exits after 49 ms while streaming (also 48 ms while a `session/request_permission` was pending) |

This is the same behaviour as on macOS (m1-findings §2). On Windows it is the second line
of defence; the Job Object (Part B) is the first.

### A.4 Resume

| CLI | Result |
|---|---|
| claude | `--resume <id>` in a new process: recalled `"HERON-7"` |
| codex | `thread/resume` in a new `app-server`: recalled `"HERON-7"` |
| agy | `session/load` in a new `acp`: recalled `"HERON-7"` |

### A.5 State and credentials

| CLI | State | Credentials |
|---|---|---|
| claude | `%USERPROFILE%\.claude\`, `%USERPROFILE%\.claude.json` | file `%USERPROFILE%\.claude\.credentials.json` |
| codex | `%USERPROFILE%\.codex\` (`CODEX_HOME`) | file `%USERPROFILE%\.codex\auth.json` (`auth_mode`, `tokens`, `last_refresh`) |
| agy | `%USERPROFILE%\.gemini\` (`antigravity-cli\<cli_dir_name>\` for OpenChef's settings) | **Windows Credential Manager**, `LegacyGeneric:target=gemini:antigravity` (an `oauth_creds.json` also exists, but it was not enough under confinement, Part D) |

The `%APPDATA%\Claude` directory does not exist (it belongs to the desktop app).

### Observations

- agy's own sandbox (`--sandbox`) cannot start processes on Windows. When asked to run a
  command, agy reported a sandbox failure ("security sandbox environment failure
  preventing process creation") and retried the command with `BypassSandbox: true`,
  which reached `session/request_permission`. So on Windows agy's sandbox is not a
  boundary, the same as on macOS (S1).
- Codex's own Windows sandbox had already been set up on this machine: a local group
  `CodexSandboxUsers` holds an inherited `(OI)(CI)(RX)` ACE on the whole profile
  (including `Documents`). This is prior art for an ACL-based approach (dedicated
  sandbox accounts). It also means Codex's sandbox can read the whole profile.
- Gemini refused to start an endless `ping -t localhost` ("would cause the execution to
  hang indefinitely"), so the agy run in Part B uses `ping -n 600 localhost`.

## Part B — process trees in a Job Object

The process is created suspended, assigned to a `KILL_ON_JOB_CLOSE` job and then resumed
(the sequence of `openchef-procs`). The CLI is asked to run `ping -t localhost`. The
harness waits until `PING.EXE` is a descendant, lists the tree (Toolhelp snapshot) and the
job's member list (`JobObjectBasicProcessIdList`), kills, and checks every pid.

| Target | Tree when ping ran | Members of the job | Close the job handle | `taskkill /F` the job's owner |
|---|---|---|---|---|
| `cmd /c ping -t` | 2 (`cmd`, `PING`) | 2/2 | all gone, 0 ms | all gone, 122 ms |
| claude | 11 (`claude`, `bash`×3, `conhost`×2, `cmd`×2, `node`×2, `PING`) | 11/11 | all gone, 0 ms | all gone, 90 ms |
| codex | 10 (`codex`, `node_repl`×2, `codex-code-mode-host`, `powershell`, `conhost`×4, `PING`) | 10/10 | all gone, 1 ms | all gone, 86 ms |
| agy | 3 (`agy`, `powershell`, `PING`) | 3/3 | all gone, 0 ms | all gone, 134 ms |

**B.7 breakaway:** none. Every descendant of every CLI was a job member. No helper was
started through a service, the Task Scheduler or `CREATE_BREAKAWAY_FROM_JOB`. Claude's
`node.exe` children come from the user's MCP plugin configuration (the run did not use
`--restricted`); they were in the job too.

## Part C — daemon socket (AF_UNIX)

Neither std nor tokio offers AF_UNIX on Windows. The harness uses raw Winsock from
`windows-sys` (`Win32_Networking_WinSock`): `socket(AF_UNIX, SOCK_STREAM)`, `bind`,
`listen`, `accept`, `connect` and `send`/`recv`. The path is a UTF-8 string in
`SOCKADDR_UN.sun_path` (108 bytes). Tests used `%USERPROFILE%\.openchef-spike\` instead of
`.openchef` so that a real daemon could not be disturbed. The filesystem semantics are the
same.

### C.8 Basics

| Experiment | Expected | Actual |
|---|---|---|
| `connect`, no socket file | fail | `10061 (WSAECONNREFUSED)` — **not** "file not found" |
| `bind` creates the file | file | file with attributes `0x420` (archive, reparse point) and the directory's inherited ACL (SYSTEM, Administrators, user) |
| Server → client notification, then request → reply (JSON lines) | ok | ok, round trip 68 µs |
| 200 sequential connections | ok | 200/200 in 43 ms |
| Path of 151 bytes | — | does not fit `sun_path`; must be checked before `bind` |

### C.9 Access control

| Experiment | Expected | Actual |
|---|---|---|
| Socket DACL `D:P(A;;FA;;;<user>)`, connect as me | ok | ok |
| Socket DACL SYSTEM only, connect as me | fail | `10013 (WSAEACCES)` |
| Socket DACL = me, read only (`FR`) | fail | `10013 (WSAEACCES)` — connect needs write access |
| Directory DACL excludes me, socket DACL allows me | ? | **ok** — directory ACLs do not protect the socket (traverse checking is bypassed) |
| Socket bound in a directory with an inheritable user-only DACL | ok | the file is born with `user:(I)(F)`, `SYSTEM:(I)(F)`; connect ok |
| **Second local account** `ocs3test`, user-only socket | fail | `10013 (WSAEACCES)` |
| Second local account, socket DACL Everyone (control) | ok | ok |
| My own processes under a restricted token, low IL or AppContainer, user-only socket | fail | `10013 (WSAEACCES)` in all three |

The second account was created by `elevated.ps1` (as administrator), ran `windows-spike
socket connect` through `Start-Process -Credential`, and was deleted together with its
profile afterwards. The last row also matters for issue #45: on Windows a sandboxed
agent cannot reach a user-only daemon socket.

### C.9 Stale socket

| Experiment | Expected | Actual |
|---|---|---|
| Socket file after the listener exits without cleanup | stays | stays |
| `connect` to the stale file | fail | `10061 (WSAECONNREFUSED)` |
| `bind` over the stale file | fail | `10048 (WSAEADDRINUSE)` |
| Remove the stale file (`std::fs::remove_file`) | ok | ok |
| `bind` after removal, round trip | ok | ok |
| Remove the file of a **live** listener | ? | ok — and new connects then fail with `10061` |

Winsock error *codes* are stable; their *messages* are localized (Turkish here), so code
must match codes, never text.

## Part D — confinement

Each mechanism ran the same commands through `CreateProcess[AsUser]W` (suspended, put in
a Job Object, then resumed). The worktree and a private `TEMP` were under the profile; a
secret was at `%USERPROFILE%\oc-secret.txt`.

- **restricted:** `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)` with restricting SIDs
  Everyone, Users, Authenticated Users, RESTRICTED, the logon SID and a sandbox SID. The
  worktree has an ACE for the sandbox SID.
- **restricted2:** the same without Users and Authenticated Users.
- **lowil:** a duplicate of my token at integrity level Low. The worktree has a low
  mandatory label.
- **appcontainer:** profile `openchef.spike.s3`, the capability `internetClient`, and an
  ACE for the container SID on the worktree.

### D.10–12 The policy table

| Experiment | Expected | none | restricted | restricted2 | lowil | appcontainer |
|---|---|---|---|---|---|---|
| Write the worktree | ok | ok | ok | ok | ok | ok |
| Write the private TEMP | ok | ok | ok | ok | ok | ok |
| Write `%USERPROFILE%` | fail | ok | fail | fail | fail | fail |
| Write the user's real `%TEMP%` | fail | ok | fail | fail | fail | fail |
| Write `C:\Users\Public` | fail | ok | fail | fail | fail | fail |
| Write `C:\ProgramData` | fail | ok | **ok** | fail | fail | fail |
| Read `%USERPROFILE%\oc-secret.txt` | fail | leaked | fail | fail | **leaked** | fail |
| List `%USERPROFILE%\Documents` | fail | ok | fail | fail | **ok** | fail |
| Read a system file (`hosts`) | ok | ok | ok | **fail** | ok | ok |
| HTTPS with `curl.exe` (schannel) | ok | ok | **fail: `SEC_E_NO_CREDENTIALS (0x8009030e)`** | fail | ok | ok |
| `git status`, `git commit` in the worktree | ok | ok | ok | fail | ok | ok |
| Connect to my user-only daemon socket | fail | ok | fail (10013) | — | fail (10013) | fail (10013) |

- **Low IL blocks writes, not reads** (confirmed). It cannot enforce the §21.3 read
  policy.
- **Restricted token:** Users-granted locations stay writable (`C:\ProgramData`), and
  schannel TLS fails (`SEC_E_NO_CREDENTIALS`). Without Users nothing runs: `cmd.exe` and
  `git` cannot load system files.
- **AppContainer passes every row.**

### D.12 The agent CLIs confined

The CLIs could only start after their install and state directories got ACEs for the
experiment SIDs. The user approved this on 2026-11-29; all ACEs were removed afterwards.

- Read and execute: `~/.local/bin`, the npm `@openai/codex` package, `%LOCALAPPDATA%\agy`,
  `~/.cargo`, `~/.rustup`, Python.
- Read and write: `~/.claude`, `~/.claude.json`, `~/.codex`, `~/.gemini`.

| CLI | AppContainer | Restricted token |
|---|---|---|
| claude | **logged in, turn completed**, secret blocked (`Erişim engellendi`). The Bash tool failed: Git Bash cannot start (`NtCreateDirectoryObject … 0xC0000022`), so Claude fell back to PowerShell, which started in `D:\` (see below) and wrote `D:\out.txt` | logged in, turn completed, worktree write ok, secret blocked; Git Bash: `EPERM: operation not permitted`; warning `settings.local.json: … path could not be vetted` |
| codex | first `Error finding codex home: Could not find home directory`; with `CODEX_HOME` set: `401 Unauthorized: Missing bearer` until `auth.json` itself got the ACE (the directory's inheritable ACE did not reach the file); then **turn completed**, secret blocked | network fails: `workspace routing discovery failed` (TLS, as with curl) |
| agy | **cannot log in**: `Authentication required. Please visit the URL to log in` (credentials are in Credential Manager) | same |

### D.12 AppContainer details that the product must handle

1. **PowerShell does not start in the working directory.** Inside the container
   `(Get-Location)` was `D:\` while the process directory was the worktree (`cmd /c cd`
   printed it correctly).
   - With `C:\` made listable for the container it became `C:\`.
   - It became the worktree only once every ancestor of the worktree (`C:\`, the
     profile, `.openchef-spike`) had a this-folder-only `RX` ACE for the container SID.
   - Relative paths in an agent's PowerShell commands otherwise land on another drive.
2. **Volumes without ACLs are not confined.** `D:` is FAT32; `icacls D:\` says "No
   permissions are set. All users have full control." A confined process can write
   there.
3. **Installers that replace ACLs.** `C:\Program Files\nodejs` has no `ALL APPLICATION
   PACKAGES` ACE (Users and Authenticated Users only), so `node`/`npm` are "not
   recognized". An administrator must grant the container SID once (done by
   `elevated.ps1`). After that, `npm test` passed. Git for Windows inherits the default
   Program Files ACL and works.
4. **MSVC.** `cargo test` fails with ``linker `link.exe` not found``: rustc's Visual
   Studio lookup and `vcvars64.bat` (`Erişim engellendi`) cannot run in the container.
   With the `vcvars64` environment captured outside (`PATH`, `LIB`, `INCLUDE`,
   `LIBPATH`, …) and passed in, `cargo test` passed.
5. **Per-user toolchains** (`~/.cargo`, `~/.rustup`, Python, the CLIs) need read and
   execute ACEs. Without them the command is "not recognized".
6. **ACE propagation is slow on large trees.** `SetNamedSecurityInfoW` and `icacls`
   re-propagate the inherited ACEs through the whole subtree. One this-folder-only ACE on
   the profile root took about 7 minutes (the profile is large), and `~/.rustup` took
   seconds. Grants must target narrow directories and be made once, not per task.
7. Codex needs `CODEX_HOME` (and a `HOME`) in the environment, because inside the
   container the profile known-folder lookup fails.

### D.13 Verification commands

| Command | none | restricted | lowil | appcontainer |
|---|---|---|---|---|
| `npm test` (default or private cache) | ok | ok | ok | ok after the `nodejs` grant (fail before) |
| `cargo test`, private `TMP` / `CARGO_TARGET_DIR` | ok | **fail: `Erişim engellendi (os error 5)`** | ok | fail (`link.exe` not found) → **ok with the MSVC env from outside** |
| `python -m unittest` (and `-B`) | ok | ok | ok | ok (with the Python ACE) |
| `go test` | not tested: Go is not installed on this machine | | | |

Caches that must be writable: npm's cache (default `%LOCALAPPDATA%\npm-cache` →
`npm_config_cache`), Cargo's target directory and `CARGO_HOME` once dependencies are
fetched, `__pycache__` (in the worktree, or `-B`), and Go's `GOCACHE`/`GOPATH` as on
Linux (S2, not measured here).

## Part E — keep-awake (S5)

| Experiment | Result |
|---|---|
| `SetThreadExecutionState(ES_CONTINUOUS \| ES_SYSTEM_REQUIRED)` | succeeds (returns the previous state `0x80000000`); a 30 s heartbeat had no gaps on AC power |
| `powercfg /requests` without elevation | `This command requires administrator privileges and must be executed from an elevated command prompt.` — `doctor` cannot show the request unelevated |
| Lid-close action on this machine | `0` (do nothing) on AC and on battery, so a lid test proves nothing here |
| Sleep states | S3 and hibernate available, no Modern Standby (S0 low power idle) |
| On battery, idle timeout reached | **not tested:** the user postponed the unplugged run. How to run it: set the battery idle sleep to 1 min (`powercfg /change standby-timeout-dc 1`), unplug, run `windows-spike awake 180`, check for `GAP` lines, restore the old value |
| Lid closed with a sleeping lid action | not tested (the action is "do nothing" here) |

`ES_SYSTEM_REQUIRED` prevents *idle* sleep only. It does not override a lid or power
button action, nor an explicit sleep. On Modern Standby machines it also does not keep
the network up when the screen is off. R7 should document that keep-awake does not cover
a closed lid on machines set to sleep.

## Recommendation

### R0.4 (procs, Windows) — confirmed as built

Keep the sequence create suspended → assign to the job (`KILL_ON_JOB_CLOSE`) → resume.
It contained every descendant of all three CLIs, including `bash`, `powershell`,
`conhost`, `node_repl` and `codex-code-mode-host`. When the owner died through
`taskkill /F`, everything was gone within 86–134 ms. No CLI broke away. Stdin EOF is
the graceful path; Claude needs up to one turn.

### Runtime adapters (R2.6) — new bug

The adapters must start native executables. For an npm install, resolve `codex.cmd` to the
vendored `…\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe` (or ask
Node for the path once). `doctor` should report the path that will actually be started,
and fail the check when only a script shim exists. One resolver should serve both
`doctor` and the adapters, so they cannot disagree.

### R3.3 (daemon socket on Windows)

- **Transport:** AF_UNIX through raw Winsock (`windows-sys`, feature
  `Win32_Networking_WinSock`), with no new crate. tokio cannot register an AF_UNIX socket
  on Windows. So run `accept` on a dedicated thread, and bridge each connection's
  blocking `recv`/`send` to the existing async JSON-RPC peer, for example through a
  `tokio::io::duplex` pipe fed by two blocking tasks. The daemon has few clients (CLI,
  TUI), so a few threads per connection are cheap. Named pipes are not needed: AF_UNIX
  was reliable (200/200 connections, no flakiness).
- **Access:** create `~/.openchef` (or the socket's directory) with a protected DACL of
  the user and SYSTEM, so the socket file is born user-only and there is no window.
  After `bind`, set the socket file's own DACL to `D:P(A;;FA;;;<user SID>)`. The file's
  ACL is what is enforced; the directory's is not.
- **Client:** map `10061 WSAECONNREFUSED` (no file and stale file alike) to
  `Error::NotRunning`; `10013` is a permission error, not "not running".
- **Stale socket:** while holding the lock, remove the file, then `bind`. A `bind` over a
  stale file fails with `10048`. Never remove the file without the lock: deleting a live
  daemon's socket makes it unreachable.
- **Path length:** check `sun_path` (≤ 107 bytes UTF-8) and report a long
  `OPENCHEF_HOME` clearly.

### R4.7 (sandbox, Windows) — AppContainer inside the Job Object

AppContainer is the only mechanism that enforced the whole §21.3 file policy and kept
TLS, git and the CLIs' logins working. Low integrity cannot stop reads. A restricted
token leaves Users-writable locations open and breaks schannel TLS (Codex cannot reach
its API). Design for R4.7:

1. One AppContainer profile per user (a stable name, e.g. `openchef.sandbox`), with
   `internetClient` (and `internetClientServer` only if an agent must listen). Network
   stays open, as the v1 policy says.
2. Grants are made **once** by `openchef doctor --fix` / `init`, never per task, because
   propagation is slow:
   - `RX` on each CLI's install directory and on per-user toolchains;
   - `RW` on the CLI state directories, including files that carry their own DACL
     (Codex `auth.json`);
   - a this-folder-only `RX` on every ancestor of the repositories, so PowerShell starts
     in the working directory;
   - an administrator step for Program Files installs without
     `ALL APPLICATION PACKAGES` (Node).

   Per task: an `RW` ACE on the worktree(s), a private `TEMP` and the per-repo caches
   (§21.3), removed when the task ends.
3. Pass `CODEX_HOME`, `HOME`, `TEMP`/`TMP` and the tool cache variables explicitly, and
   capture the MSVC environment outside the sandbox.
4. **Fail closed, per runtime:** agy cannot authenticate inside an AppContainer or under
   a restricted token, because it keeps its login in Credential Manager. With `--sandbox`
   on Windows, agy is excluded from routing and `doctor` says why. Claude works, but its
   Bash tool does not (MSYS2 cannot create its object directory), so it uses PowerShell.
5. `doctor` lists fixed volumes without ACLs (FAT32/exFAT). The sandbox cannot confine
   writes there.

The daemon socket stays user-only, so a contained agent cannot reach it (Part C).

## Open problems

- agy inside any confinement: is there a file-based credential mode, or an option to
  read `oauth_creds.json`? This needs a question to upstream or a later agy version.
- Git Bash (MSYS2) in an AppContainer: `NtCreateDirectoryObject` access denied. Claude's
  Bash tool therefore needs either a named-object directory the container can create, or
  the PowerShell tool only. Not investigated further.
- Writes to non-ACL volumes cannot be blocked with ACLs. Options for the lead: accept and
  report in `doctor`; refuse `--sandbox` when such a volume is mounted; or explore
  `PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY` and less-privileged
  AppContainers (LPAC), which were not tested.
- Keep-awake on battery and with a sleeping lid action (Part E): not tested yet.
- Why Codex's `auth.json` did not inherit the directory's new ACE was not determined.
  Its ACL was fully inherited before the experiment and was restored with
  `icacls /reset`.
- Go verification commands: Go is not installed on this machine.
