# M12: Clearance window for root calls

**Status:** approved 2026-12-09; opening rule tightened after final review.

## Intent

In long `/DIRECT` sessions the technical agent makes many root calls, many of
them low-risk (`dmesg`, `journalctl -k`, reading files under `/etc`). Today
every root call makes the operator type their password on the WY-60. That gets
tedious, and a password typed for the tenth time is not a better approval than
a Y.

The operator types the password once. For a fixed window (default 5 minutes)
after that, root calls the reviewer *allows* or *asks* about need only a Y/N.
The reviewer's *deny*, OVERRIDE, still needs the password.

Operators whose risk tolerance does not allow this must be able to remove the
feature completely at build time.

## Goals

- One password per window. Within the window, Y/N for root calls with verdict
  `allow` or `ask`.
- The window can be closed by hand (`^] C`) and closes on standby.
- MUTHUR holds the password; sudo never keeps a timestamp (`-k` stays).
- The countdown is always visible while the window is open.
- The audit log distinguishes "typed the password" from "Y inside the window".
- The feature can be compiled out (cargo feature `clearance`, on by default)
  or switched off at runtime (`clearance_secs = 0`).

## Non-goals

- No change for unprivileged calls, the persona, CARGO or the destruct flows.
  Destruct keeps its own `sudo -S -k` password check every time.
- No change to the deny rules, the reviewer, or what the reviewer sees.
- No idle timeout of its own: standby is the walk-away mechanism.

## Anti-goals (a failure even if it works)

- Any root call that runs without an explicit operator action (Y, password
  or OVERRIDE+password). Clearance never turns `ask` or `allow` into
  auto-run for root.
- A window that can be extended by use (sliding), or a background
  `sudo -v` loop.
- The password in sudo's timestamp files, in a core dump, in swap, in a log,
  or anywhere after the window closes.
- OVERRIDE reduced to Y.

## Approaches

- **MUTHUR holds the password in memory for the window (chosen).** MUTHUR
  controls the window: one place to close it, fail-closed on crash (the
  memory goes with the process), sudo stays `-k`. Cost: the password lives in
  MUTHUR's memory for minutes instead of seconds. That is mitigated by marking
  the process non-dumpable and locking the buffer in RAM. Yama
  `ptrace_scope = 1` on the target already stops same-user processes from
  reading it.
- **Sudo's own timestamp (drop `-k`), optionally kept alive by a `sudo -v`
  loop.** Rejected. The credential lives outside MUTHUR, so closing it early
  depends on remembering `sudo -k`, and a crash or hangup leaves it valid.
  With no tty it is keyed to the parent process, so every sudo MUTHUR spawns
  shares it. A keep-alive loop has no natural end.
- **Fewer root calls via groups/sudoers** (e.g. `muthur-agent` in
  `systemd-journal`). Not a replacement, because it covers only reads. It
  stays open as a separate operator choice and is not part of M12.

## Behaviour

### The window

- **Opens** only when a root `run` that used a *typed* password shows that
  sudo accepted it. That means it ran to a normal exit (any exit code) and,
  if that exit is 1, no output line is a sudo refusal (`Sorry, try again.` or a
  line starting `sudo:`). Fail-closed: these never open it, and the password
  is wiped as today:
  - `INSUFFICIENT CLEARANCE`;
  - any other exit-1 run with a refusal line (not in sudoers, PAM/faillock
    messages, the first-use lecture before a refusal);
  - a run that outlasted the window (it would open already expired);
  - `NotFound`;
  - `TimedOut`;
  - Ctrl-C/orphaned runs.

  So the tab keeps the typed password only until the outcome of that one
  run arrives, and never through an abort. A wrong password never opens the
  window. An OVERRIDE-path password opens it the same way.
- **Starts** at the moment the password was submitted (Enter), not when the
  command finished. **Lasts** `clearance_secs` (default 300). **Fixed:**
  using it never extends it. A new typed password (e.g. OVERRIDE inside an
  open window) restarts the window from that moment.
- **Closes** (password wiped) on whichever comes first:
  - expiry;
  - `^] C` (prefix key, any tab);
  - entering standby;
  - a root run made with the cached password coming back
    `INSUFFICIENT CLEARANCE` (password changed mid-session); the operator
    sees the usual `INSUFFICIENT CLEARANCE` result, and the next root call asks
    for the password;
  - MUTHUR exiting (drop).
- **Not closed by** Ctrl-C, ending `/DIRECT`, switching tabs, or Break.
  Standby, `^] C` and expiry are the operator's controls.

### Gates inside the window (root calls only)

| Reviewer verdict | Today | Window open |
|---|---|---|
| allow | password | Y/N |
| ask | password | Y/N (with the reviewer's note, as unprivileged `ask` shows it) |
| deny | OVERRIDE → password | OVERRIDE → **password** (unchanged) |

Deny rules and audit-offline refusals are unchanged and come first. Without
an online audit log a root call is refused as today, window or not.

If the window closes while a root Y/N is on screen, Y does not run the
command: it falls back to the password prompt for that call (N/Esc still
deny). The check happens when Y is pressed, not when the prompt was raised.

Delegated work (the persona's `delegate` → child technical turn) shares the
same window, since everything runs in the one MUTHUR tab.

### On screen

- While open, the MUTHUR pane's top border shows `CLEARANCE m:ss`, right-aligned,
  updated by the existing 1 s tick. In fullscreen it uses the same top-right
  tag as shell scrollback. Sketch (windowed):

  ```
  l MU/TH/UR qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq CLEARANCE 4:12 k
  ```

- The countdown is drawn only on the MUTHUR tab. Other tabs show nothing.
  `^] C` works from any tab.
- On close by `^] C` or expiry while the MUTHUR tab is shown, a harness note
  line `CLEARANCE REVOKED` / `CLEARANCE EXPIRED` appears in the transcript.
  Standby needs no note.
- `^] C` with no window open shows the usual overlay message
  `NO CLEARANCE HELD`.
- The prefix strip and help list `C` (`^] C  DROP CLEARANCE`). They appear
  only when the feature is compiled in.

### Audit

- New `Decision::Cleared` (serialized `"cleared"`): a root call approved
  with Y inside the window.
- Window events are audited as their own entries, built with the existing
  `AuditEntry` shape: tool `clearance`, agent `tech`, `as_root: true`, no
  argv/exit, `delegated_by` absent. No new `Decision` values for them:
  - **opened:** decision `confirmed` (the operator typed the password);
    `args` `{"event":"opened","secs":N,"until":"<RFC 3339>"}`.
  - **closed:** decision `auto`; `args`
    `{"event":"closed","reason":"expired|revoked|standby|auth_failed","until":"<scheduled end>"}`.
    Expiry is recorded when it is noticed (next tick or next root call).
    `until` carries the real end, whatever the entry's own timestamp is.
- A root call approved by typed password stays `confirmed`; after OVERRIDE,
  `overridden`.

### Agent instructions

`TECH_PROMPT`'s line "A command with as_root needs the operator to type their
password, every time. Batch root work into as few calls as possible." becomes,
when clearance is compiled in and enabled: "A command with as_root needs the
operator's approval (their password, or a confirmation for a short while
after it). Batch root work into as few calls as possible." Without the
feature, or with `clearance_secs = 0`, the original line stays.

### Protecting the held password

- At startup (feature compiled in, `clearance_secs > 0`): `prctl(PR_SET_DUMPABLE, 0)`.
  This blocks same-user ptrace and `/proc/<pid>/mem`, and excludes the process
  from core dumps. Failure is logged and not fatal.
- The held copy is a `Secret` with a fixed capacity, allocated once and
  `mlock`ed. It is never grown, so no unlocked copies. `mlock` failure (e.g.
  `RLIMIT_MEMLOCK`) is logged once and the window still works. Wiped and
  `munlock`ed on close.
- Each root run gets a fresh `duplicate()` of the held secret, as today's flow
  moves one in. The runner wipes it when the child exits.
- Never `Debug`-printed (existing redaction), never logged, never in the
  chat log.

## Configuration and build

- **Cargo feature** `clearance = ["agent"]`, in `default` alongside `agent`.
  Without it the code paths, the `^] C` key, the help/prefix text, the config
  key and the prompt change are all absent. Behaviour is exactly today's.
- **Makefile:** `CLEARANCE ?= 1`; `CLEARANCE=0` builds without it.
  `AGENT=0` implies no clearance. The `FEATURES` expression becomes an
  explicit `--no-default-features --features ...` list built from both
  flags. The existing `--no-default-features` clippy/test targets stay, plus
  one `--features agent` (agent without clearance) target.
- **Config:** `[agent] clearance_secs = 300` (u32; `0` disables at runtime;
  capped at 3600, a larger value is a config error). Documented in
  `docs/config.example.toml`. With the feature compiled out, the key is
  accepted and ignored with a startup warning (so one config works for both
  builds).
- **Docs:** `docs/ARCHITECTURE.md` (root path, gate order, audit decisions),
  `docs/deploy.md` (how to build without it, and why one might),
  README feature list.

## Where it lives (for the builder)

- `agent::Turn` (pure): learns whether a window is open through an argument
  or a query the tab answers (no clocks in `Turn`). `on_review` for root
  `allow`/`ask` emits `Confirm` when cleared, else `AskPassword` as today.
  `on_confirm` for a root call needs a "still cleared?" answer. If no, it
  emits `AskPassword` for the same call instead of running.
- `muthur` tab: owns the window (`Option<Clearance { secret, opened_at,
  until }>`), opens it from the `Run` outcome of a typed-password root run,
  supplies a duplicate to root `Run`s approved under it, closes it on
  `INSUFFICIENT CLEARANCE` from a cached run, renders the countdown.
- `app`: `^] C` → active-or-MUTHUR tab `drop_clearance()` (new `Tab` method,
  default no-op). Entering standby calls it too. Expiry is checked on the
  1 s tick.
- Exact names, the `Clearance` type's home module, and test layout are the
  builder's call.

## Tests (non-live)

- Turn: root allow/ask with window → `Confirm`; without → `AskPassword`;
  deny → `AskOverride` → `AskPassword` with window open; Y after the window
  closed → `AskPassword` for the same call.
- Tab: wrong first password does not open the window; success opens it;
  cached `INSUFFICIENT CLEARANCE` closes it; expiry at exactly
  `opened_at + secs`; not extended by use; new typed password restarts it.
- App: `^] C` closes (and from a non-MUTHUR tab); standby closes; message
  when none held.
- Audit: `cleared` decision; `opened`/`closed` entries with reasons.
- Golden: MUTHUR pane with the countdown tag; help screen with `^] C`.
- Build: `--no-default-features`, `--features agent`, default all pass
  clippy and tests. With `clearance` off, a root call after a successful one
  still asks for the password.
- `clearance_secs = 0` behaves as compiled-out.

## Calls made while writing (check these)

- Ctrl-C and leaving `/DIRECT` do **not** close the window.
- Window events get their own audit entries, using existing decisions
  (`confirmed` for opened, `auto` for closed) with the details in `args`.
- The window opens only on a run that sudo is known to have accepted. A
  cancelled, timed-out or sudo-failed run never opens it.
- Close notes `CLEARANCE REVOKED` / `EXPIRED` in the transcript.
- Window starts at password submit, not command completion.
- `clearance_secs` capped at 3600.
- `mlock`/`prctl` failures are non-fatal.
