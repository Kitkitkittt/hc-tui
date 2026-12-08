# External terminal explorer and managed launcher

**Status:** Proposed fork extension; design only, not implemented or validated on a live desktop.
**Scope:** Discover terminals started outside Herdr Core, make them navigable from hc-tui, and make future terminals managed by default without changing the user's normal desktop workflow.

## 1. Problem and decision

A user may launch a shell, an SSH client, a coding agent or a long-running command from a regular terminal emulator, IDE or desktop shortcut. Those processes do not appear in `hc ls` merely because hc-tui is running.

Keep Herdr Core as the authoritative persistent PTY runtime. Extend this fork with an optional, capability-aware external explorer and a separate managed-shell launcher. Do not fork the core, introduce a second always-on terminal runtime, or promise transparent takeover of every Linux PTY.

Distinguish four operations:

- **Discover:** identify a terminal/window/process that already exists.
- **Focus:** switch to its original desktop window.
- **Bridge:** use a supported backend to view or interact with an existing session without claiming ownership of its underlying PTY.
- **Migrate or resume:** explicitly transfer a supported live session, or restart an application in a new managed terminal using its own continuation mechanism.

The first two solve the visibility problem without disturbing running work. The launcher prevents most future occurrences.

## 2. Existing code and upstream boundary

The official [hc command specification](https://github.com/herdrdev/herdr-core/blob/master/docs/commands.md) exposes `run`, `ls`, `get`, `attach`, `read`, `events`, `exec`, `connect` and machine operations. It does not document an arbitrary external PTY import or an `hc explore` command.

The existing [workspace adoption implementation](../crates/hc-tui/src/operations/adoption.rs) assigns space/tab labels to **already managed** terminals and reconciles layout identities through CAS. It is not OS-level PTY adoption. Keep its semantics unchanged.

Integration points to review before implementation:

- `crates/hc-tui/src/project.rs`, `project_snapshot.rs` and `chrome/endpoint_sidebar.rs`: projection, endpoint grouping and presentation.
- `crates/hc-tui/src/app/`: navigation, runtime reconciliation and lifecycle; add a distinct external discovery path rather than changing native terminal semantics.
- `crates/hc-proto/`: existing core protocol client; retain native core contracts.
- `docs/requirements.md`, `docs/plan.md`, `docs/parity.md` and `docs/integration.md`: existing parity and scratch-session test obligations.

Treat this proposal as a fork-specific opt-in extension. Disabled mode must preserve upstream appearance, key bindings, behavior and protocol compatibility. Do not silently change shared herdr-app documents or turn discovered processes into fake `terminal.*` records.

## 3. Target architecture

```text
                          hc-tui
                  unified session explorer
                             |
                 capability-aware projection
                  /          |           \
          Managed HC      External       Bridged
          core RPC        procfs         tmux / emulator
          event stream    desktop IPC    specific adapters
                  \          |           /
                 local, deduplicated registry
                             |
                   optional metadata export
```

A discovered session is not necessarily a terminal, and a terminal window is not necessarily a single PTY (tabs, splits, nested SSH, multiplexers and single-instance emulators complicate the mapping).

Use distinct source identities and explicit capabilities:

| Source | Identity (proposed) | Capabilities |
|---|---|---|
| HC managed | endpoint + core session + terminal ID + creation generation | native attach, read, send and lifecycle actions |
| Linux process/TTY | host/boot identity + UID + PID/start time + TTY identity where available | discover, inspect metadata |
| Desktop window | compositor instance + window address + lifecycle generation | focus when verified |
| Multiplexer/emulator | adapter + server/socket identity + stable pane ID | adapter-specific read/attach/input |
| Experimental migration proxy | core terminal ID + explicit link to original source | mediated interaction, not native ownership |

Keep stable local identifiers distinct from display labels. Never deduplicate on window title or PID alone. Where correlation is ambiguous, show separate records or an unresolved relationship; never guess a destructive target. Retire stale records on exit and revalidate identity immediately before an action.

Suggested model: `SessionSource`, `SessionIdentity`, `SessionCapabilities`, `SessionObservation`. Capability flags distinguish focus, read, attach, input, resume and migrate; default to denied when unavailable. External agent activity is observed or unknown, not an authoritative Herdr state.

## 4. P0: transparent managed-shell launcher

Provide an explicitly invoked launcher (for example, `hc-shell`) that the desktop configuration can call when opening a regular terminal. It should create a managed shell via the selected HC endpoint/session, then attach the current frontend. The desktop shortcut or emulator startup command is the integration point; do not replace a user's login shell globally or hook every interactive shell startup.

Illustrative local prototype using documented CLI flags (not a shipped or tested script):

```bash
#!/usr/bin/env bash
set -euo pipefail

name="shell-$(date +%s)-$$"
hc run --bg --name "$name" --no-parent --cwd "$PWD" -- "${SHELL:-/bin/bash}"
exec hc attach "$name"
```

Implementation requirements:

- Resolve the intended core session and endpoint consistently with hc-tui; preserve working directory and supported shell selection. Prefer the returned terminal ID over a name lookup in the production launcher.
- Keep names within the core's constraints; handle collision/failure explicitly. Use argv rather than shell-string evaluation. Do not silently spawn duplicates if an attach fails.
- Confirm detach, exit and frontend-close behavior against supported core versions. Detach should not terminate the managed program; exiting the shell should end the shell session.
- Avoid recursion and nested managed shells. Verify the relevant core context markers before implementing a guard; do not assume a particular environment variable exists across versions.
- Keep a separate raw/emergency terminal shortcut. If HC is unavailable, report the failure and offer an explicit raw-shell path rather than hiding the loss of persistence.
- Keep desktop-specific configuration in the dotfiles integration, not hardcoded in the TUI. Reuse the existing core lifecycle rather than adding another daemon.

Acceptance: a normal desktop terminal launches a managed shell, appears once in HC inventory and hc-tui, preserves the launch directory, accepts input and detaches/reattaches without restarting the shell. Verify window close separately from shell exit, and verify the raw shortcut still works.

## 5. P0: external discovery and focus (Linux first)

Add an opt-in local explorer. A future hc-tui-specific CLI or palette command could expose discovery, but do not add a fake command to official `hc`.

### Sources

- Linux procfs: enumerate same-user processes, read PID start time, parent/session/process-group information and controlling TTY where accessible. Group by TTY; identify foreground processes where supported. Do not read `/dev/pts/*` to capture output: reading the slave can consume input instead of mirroring the display.
- Hyprland: use an initial structured clients snapshot and its event socket for window open/close/move/title changes; reconcile after reconnect or ambiguous events. Use a bounded, immediately closed control connection for queries/focus. Correlate windows to processes only when supported by evidence.
- Recognize known terminal emulator and agent executable names as hints. Optional agent-specific metadata adapters can later add session information with explicit authorization. Never infer a working/idle/blocked agent state from process existence alone.

First target: local Linux desktop with Hyprland and Ghostty. Ghostty-specific external content capture and input injection are not assumed. A window may be focusable even if its exact tab/PTY association cannot be determined. On a non-Hyprland host, degrade to supported process metadata; on macOS/Windows or remote headless sessions, keep existing native behavior unless a separately tested adapter is present.

### UX

Add a collapsible **External sessions** group, separate from native managed inventory. Show source, agent/process type where known, workspace, TTY and capability labels. An example (illustrative, not live data):

```text
  MANAGED
    Codex                 working
    Shell                 idle
  EXTERNAL
    Claude Code           external / focus
    Ghostty window        external / focus
    Shell pts/4           external / inspect
```

Proposed actions: Enter focuses a verified window; Inspect shows metadata; Adopt opens a capability-specific bridge/resume menu; Refresh reconciles sources. Choose configurable shortcuts through the existing key registry and avoid overriding upstream bindings by default. Unsupported actions are disabled with a reason, not simulated.

External discovery must never trigger native kill, keep, send, seen, interrupt or notifications by accident. Existing managed sessions and their frontend windows must not appear as duplicate independent external agents.

## 6. P1: adapters, registry and observability

Reuse existing upstream capabilities where available rather than building a universal terminal emulator:

| Backend | Potential functionality | Constraints |
|---|---|---|
| tmux | list sessions/panes, capture pane, attach to existing session | explicit socket selection, read-only/interactive distinction, no forced detach or resizing other clients without consent |
| Kitty remote control | enumerate windows, read text, focus and optionally send input | authorized and scoped local control only; no broad enablement of remote control by default |
| Ghostty | window focus via compositor; managed launcher | verify version-specific APIs before claiming external scrollback, tab-level selection or input |
| Agent continuation | open a managed terminal with a supported application resume command | require verified session selection; never automatically interrupt the original |

Where useful, a managed HC terminal may host an explicitly requested adapter client (e.g. an existing tmux session). That is a bridge; it does not move ownership of the original process into HC. Do not enable it automatically.

Unify the visual projection, not the ownership or control plane. Existing `hc ls` remains an authoritative list of managed terminals. Showing every external item there would require a separate upstream core proposal with a clearly distinct inventory API and capability semantics, not a fake terminal or idle proxy per observed process.

Optional observability integration: export minimal local session metadata and lifecycle counters through an explicitly configured existing collector, not a new service. Never export terminal output, environment variables, full arguments, raw agent transcripts, credentials or window titles by default. No public listeners, cross-user inspection or unapproved remote commands. Remote discovery is deferred; any eventual remote adapter must use the existing authorized transport and enforce per-host permissions.

Performance: event-driven desktop discovery where available, bounded same-user procfs scans with a conservative configurable interval and backoff, no per-process shell subprocesses, bounded cache and immediate cancellation on detach. Measure wakeups/CPU and memory on idle battery operation before enabling by default.

## 7. P2: experimental live migration (not part of MVP)

[reptyr](https://github.com/nelhage/reptyr) can move a running program to a different terminal; its [`-T` mode](https://man.archlinux.org/man/reptyr.1.en) attempts to take the original PTY master and relay the whole TTY. This is more invasive than ordinary observation. It is platform- and permission-dependent and is not a general-purpose PTY import API.

Disposable local scratch experiment only, with an explicitly owned test terminal and a verified test PID:

```bash
# Use an isolated HC session and test process, never an existing work session.
ps -u "$(id -u)" -o pid,ppid,tty,stat,comm
# Replace PID with the verified disposable test process ID.
hc run --bg --name recovered --no-parent -- reptyr -T PID
hc ls
hc attach recovered
```

The HC holder would own the proxy terminal; reptyr would relay the original session if migration succeeds. No historical terminal-emulator scrollback recovery, native agent-status compatibility or safe rollback is guaranteed.

Do not run as root, weaken ptrace/Yama policy, steal a production terminal, or attach to SSH/other users' sessions. Never automatically migrate, close the original window, kill the original process, or claim rollback is available before testing it. If permissions or process type prevent migration, report unsupported and prefer application-native resume or the managed launcher. Require explicit confirmation, target revalidation, bounded timeout and a demonstrated recovery procedure before enabling this in the UI.

Test on disposable shells with foreground and background jobs, resize, Ctrl+C, detach, reattach, normal exit and failure. Validate target identity and observable input/output continuity independently; a newly listed HC proxy alone is not evidence of successful migration.

## 8. Delivery order and acceptance gates

This is a proposal, not a claim that the implementation or tests exist. One independent slice per change; preserve unrelated work.

| Phase | Deliverable | Evidence required |
|---|---|---|
| P0a | Managed launcher + optional desktop binding | scratch launch, inventory, cwd, attach, detach, exit, error/recursion paths; raw fallback |
| P0b | Local external discovery + focus | same-user fixture detection, window lifecycle, missing compositor, stale/PID reuse, ambiguous mapping, no mutation on scan |
| P1a | Unified projection + capability actions | no duplicate managed entries, correct backend routing, denied unsupported actions, default parity unchanged |
| P1b | Optional backend adapters and metadata export | adapter-specific scratch tests, permission-denied paths, no raw content export, bounded idle resource use |
| P2 | Live migration feasibility | isolated evidence for process/TTY continuity and failure/recovery; no default enablement |

Use neutral synthetic fixtures and temporary HOME/XDG directories, following [integration isolation](integration.md). Never connect tests to existing personal HC sessions. Exercise Linux without Hyprland, process races, multi-tab emulators, inaccessible procfs entries, unsupported platforms, and remote endpoints. Cover CLI failure and input routing with fake-core tests, and run real-core smoke and relevant parity suites. Before implementation commits run the repository's `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` gates. Report exact test results and unresolved limitations; do not mark a missing or skipped capability as passing.

**Ship first:** managed launching and read-only local discovery/focus. Do not wait for universal live migration, agent transcript capture, remote discovery or core protocol changes.

## Upstream references

- [Herdr Core](https://github.com/herdrdev/herdr-core) and [command reference](https://github.com/herdrdev/herdr-core/blob/master/docs/commands.md)
- [Linux procfs](https://man7.org/linux/man-pages/man5/proc.5.html)
- [Hyprland IPC](https://wiki.hypr.land/ipc/) and [hyprctl](https://wiki.hypr.land/Configuring/Using-hyprctl/)
- [Ghostty](https://github.com/ghostty-org/ghostty)
- [Kitty remote control](https://sw.kovidgoyal.net/kitty/remote-control/)
- [tmux](https://github.com/tmux/tmux)
- [reptyr](https://github.com/nelhage/reptyr) and [manual](https://man.archlinux.org/man/reptyr.1.en)
