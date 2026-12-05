# Delegate Refusal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** MU/TH/UR refuses to delegate to the science officer, in-universe, when the startup agent-account probe did not return `Probe::Ready`.

**Architecture:** A new `DelegateOutcome::Unavailable` gives the persona an error tool result ending in `<LABEL> UNAVAILABLE — SPECIAL ORDER 947`. `MuthurTab::delegate` (`src/muthur/turn.rs`) answers with it at once, before any child turn or log record, when `self.tech.probe != Probe::Ready`. Redisplay recognises the line the same way it recognises `NO RESPONSE FROM`.

**Tech Stack:** Rust, existing `agent` / `muthur` modules; all code behind the `agent` feature, as the surrounding code is.

**Spec:** `docs/superpowers/specs/2026-11-28-delegate-refusal-design.md`

## Global Constraints

- Screen line and last line of the tool result, exactly: `format!("{label} UNAVAILABLE — SPECIAL ORDER 947")` (em dash U+2014; the screen renders it as `--`, as with `SEE DEPLOY`).
- Tool result content: `COMMANDS:\nNONE\n<that line>`, `is_error: true`.
- Refuse for every probe other than `Probe::Ready` (`AccountOffline`, `NotIsolated`). Probe is not re-run.
- No delegation record in the chat log; no child request sent.
- `/DIRECT`, its banner, and `run` withholding are unchanged; the persona keeps the `delegate` tool.

## Review Focus

- A refused delegation followed by the persona's reply must leave the tab `Ready` (not stuck in `Tools`) — Task 2 test asserts the persona's next request is sent and its answer finishes the turn.
- Redisplay after restart must show the refusal line once and no `DELEGATING` / refusal note — Task 2 redisplay assertion.
- A refused result must never pair with a later logged delegation that has the same call id (redisplay pairs by id when content starts `COMMANDS:`) — Task 2 excludes unavailable results from `reached`; test: refuse `d1`, then in the same log a successful `d1` delegation (probe switched to `Ready` on the live tab) shows exactly one `DELEGATING TO` and one refusal line in order.
- A probe failure plus an unconfigured technical LLM must give the refusal, not `NO RESPONSE` — the probe check comes before the readiness check; Task 2 test with `api_key = None`.
- Custom `[agent] label` is used in the line — Task 1 content test uses a second label.

---

### Task 1: `DelegateOutcome::Unavailable`

**Files:**
- Modify: `src/agent/mod.rs:77-95` (enum, `content`), `src/agent/mod.rs:681-690` (`on_delegate` `is_error`)
- Test: `src/agent/tests.rs` (next to `delegate_result_content`)

**Interfaces:**
- Produces: `DelegateOutcome::Unavailable` (unit variant); `pub fn unavailable(officer: &str) -> String` in `src/agent/mod.rs`, returning `"{officer} UNAVAILABLE — SPECIAL ORDER 947"`. `content()` for it is `COMMANDS:\nNONE\n{unavailable(officer)}`; `on_delegate` marks it `is_error`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn delegate_unavailable_content() {
    let u = DelegateOutcome::Unavailable;
    assert_eq!(u.content("SCIENCE OFFICER"), "COMMANDS:\nNONE\nSCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947");
    assert_eq!(u.content("ASH"), "COMMANDS:\nNONE\nASH UNAVAILABLE — SPECIAL ORDER 947");
}

#[test]
fn on_delegate_unavailable_is_error() {
    let mut t = pturn();
    delegated(&mut t);
    let e = t.on_delegate("d1", DelegateOutcome::Unavailable, "SCIENCE OFFICER");
    // the resolved result is an error and the turn spawns the persona's next request
}
```

For the second test, assert on the result the same way `on_delegate_resolves_and_spawns` inspects the resolved result and the `Effect::Spawn` (reuse its pattern): `is_error == true`, content as above, a `Spawn` effect present.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test --lib agent::tests::delegate_unavailable_content agent::tests::on_delegate_unavailable_is_error`
Expected: compile error, no variant `Unavailable`.

- [ ] **Step 3: Implement** the variant, `unavailable()`, the `content` arm (`(&EMPTY, unavailable(officer))` — lines are always empty), and `is_error = matches!(outcome, NoResponse { .. } | Unavailable)`.

- [ ] **Step 4: Run** `cargo test --lib agent::` — Expected: all pass. Fix any non-exhaustive `match` on `DelegateOutcome` elsewhere (`cargo build --all-targets`).

- [ ] **Step 5: Commit** `feat: DelegateOutcome::Unavailable for a refused delegation`

---

### Task 2: Refuse in `delegate`, show it live and on redisplay

**Files:**
- Modify: `src/muthur/turn.rs:308-321` (`resume_persona`), `src/muthur/turn.rs:325-340` (`delegate`)
- Modify: `src/muthur/mod.rs:925-948` (redisplay of `delegate` results)
- Test: `src/muthur/tests/agentic.rs` (after `delegate_tech_not_ready_gives_no_response`)

**Interfaces:**
- Consumes: `DelegateOutcome::Unavailable`, `crate::agent::unavailable(label)` from Task 1; `self.tech.probe: Probe` (exists).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn delegate_refused_when_probe_fails() {
    for probe in [Probe::NotIsolated, Probe::AccountOffline] {
        let mut h = harness_tech(cfg(), tools_cfg(), true, probe, true, |_| {});
        submit(&mut h, "why is nginx down");
        delegate(&mut h, 1, "d1", "check nginx");
        assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Muthur], "{probe:?}: no child request");
        let r = last_results(&h);
        assert_eq!(r[0].content, "COMMANDS:\nNONE\nSCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947");
        assert!(r[0].is_error);
        assert!(!records(&h).iter().any(|r| r.get("delegated").is_some()));
        h.tick(2000);
        let shown = text(&mut h.t);
        assert!(shown.contains("SCIENCE OFFICER UNAVAILABLE -- SPECIAL ORDER 947") && !shown.contains("DELEGATING"), "{shown}");
        h.t.on_llm(2, StreamEvent::Text("UNABLE.".into()));
        h.t.on_llm(2, done(Stop::End));
        assert!(matches!(h.t.state, State::Ready));
        assert_eq!(harness_texts(&redisplayed(&h)), ["SCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947"]);
    }
}

#[test]
fn delegate_refusal_beats_not_ready() {
    let mut h = harness_tech(cfg(), tools_cfg(), true, Probe::NotIsolated, true, |_| {});
    h.t.tech.cfg.api_key = None;
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    assert!(last_results(&h)[0].content.ends_with("UNAVAILABLE — SPECIAL ORDER 947"));
}

#[test]
fn redisplay_refusal_does_not_pair_with_later_delegation() {
    // Refuse d1, then flip h.t.tech.probe = Probe::Ready and run a real d1
    // delegation (as `delegated_uptime` does, with request ids continuing).
    // redisplayed harness_texts ==
    //   ["SCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947", "DELEGATING TO SCIENCE OFFICER", ...the uptime lines as in redisplay_folds_delegation]
}
```

Check the exact text of a live screen against `-- SPECIAL ORDER` vs the em dash by looking at how `probe_failure_in_banner` matches; use whichever `text()` returns. For the third test, write the expected list by copying the harness lines that `redisplay_folds_delegation` asserts for a successful delegation, after the refusal line.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test --lib muthur::tests::agentic::delegate_refus muthur::tests::agentic::redisplay_refusal`
Expected: FAIL (a child request is spawned / `DELEGATING` shown).

- [ ] **Step 3: Implement**
  - `delegate`: after the `settle_segment` block and before the readiness check, `if self.tech.probe != Probe::Ready { tracing::warn!(probe = ?self.tech.probe, "cannot delegate: agent account not ready"); self.resume_persona(&call_id, DelegateOutcome::Unavailable); return; }`.
  - `resume_persona`: push `Entry::Harness(unavailable(&label))` for `Unavailable`, as it pushes `no_response` for `NoResponse`.
  - Redisplay: `let unavailable = r.is_error && r.content.lines().last().is_some_and(|l| l == crate::agent::unavailable(label))`; `reached` also requires `!unavailable`; the `None if !no_response` arm also requires `!unavailable`; push `Entry::Harness(unavailable(label))` when `unavailable`. Update the comment above (refused-for-probe calls never pair).

- [ ] **Step 4: Run** `cargo test` and `cargo test --no-default-features` — Expected: all pass. `cargo clippy --all-targets -- -D warnings` clean.

- [ ] **Step 5: Commit** `feat: refuse delegation with Special Order 947 when the agent account is not ready`
