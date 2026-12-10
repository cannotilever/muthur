use super::agentic::{audit_records, delegate, direct, exit_outcome, raise_run, review, run_call, seen, status_row, tool_use};
use super::*;
use crate::clearance::CloseReason;
use crate::config::AgentSection;
use crate::review::Verdict;
use crate::secret::Secret;
use crate::tools::ToolOutcome;
use serde_json::json;

/// What a root run returns when sudo refused the password.
fn insufficient() -> ToolOutcome {
    ToolOutcome {
        content: "INSUFFICIENT CLEARANCE".into(),
        is_error: true,
        argv: None,
        exit: Some(json!(1)),
        ms: 5,
        audit_output: Some("Sorry, try again.\nsudo: 1 incorrect password attempt\n".into()),
    }
}

/// Types `pw` at an armed password prompt and submits it; returns the submit time.
fn give_password(h: &mut H, pw: &str) -> Instant {
    seen(h);
    h.tick(1100);
    type_str(&mut h.t, pw);
    let at = h.clock.get();
    h.t.handle_key(&Key::Enter);
    at
}

/// Direct mode, root `dmesg` (request 1, `c1`) allowed and run with
/// `hunter2`, finishing with `outcome`. Returns the password's submit time.
fn first_root_run(h: &mut H, outcome: ToolOutcome) -> Instant {
    raise_run(h, "dmesg", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "read-only"));
    let t0 = give_password(h, "hunter2");
    assert_eq!(h.ran.borrow().len(), 1);
    h.t.on_tool_done(1, "c1".into(), outcome);
    t0
}

/// Opens the window; returns its start.
fn open_window(h: &mut H) -> Instant {
    first_root_run(h, exit_outcome(0, 1))
}

/// Request `req` calls root `run` `id` and the reviewer answers `verdict`.
fn root_call(h: &mut H, req: u64, id: &str, verdict: Verdict) {
    tool_use(h, req, &[(id, "run", run_call("journalctl -k", true))]);
    h.t.on_review(req, id.into(), review(verdict, "reads the kernel log"));
}

fn asks_yn(h: &mut H) -> bool {
    let row = status_row(h);
    matches!(h.t.state, State::Ask { .. }) && row.contains("Y/N") && !row.contains("PASSWORD")
}

fn asks_password(h: &mut H) -> bool {
    matches!(h.t.state, State::Password { .. }) && status_row(h).contains("PASSWORD:")
}

/// Presses Y at an armed Y/N prompt.
fn yes(h: &mut H) {
    seen(h);
    h.tick(1100);
    h.t.handle_key(&Key::Char('y'));
}

fn events(h: &H, event: &str) -> Vec<serde_json::Value> {
    audit_records(h)
        .into_iter()
        .filter(|r| r["tool"] == "clearance" && r["args"]["event"] == event)
        .collect()
}

fn at(t0: Instant, secs: f64) -> Instant {
    t0 + Duration::from_secs_f64(secs)
}

#[test]
fn accepted_password_opens_window() {
    let mut h = harness();
    open_window(&mut h);
    let opened = events(&h, "opened");
    assert_eq!(opened.len(), 1, "{:?}", audit_records(&h));
    assert_eq!(opened[0]["args"]["secs"], 300);
    assert_eq!(opened[0]["decision"], "confirmed");
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_yn(&mut h), "{:?}", h.t.state);
    yes(&mut h);
    assert_eq!(h.ran.borrow().len(), 2);
    assert_eq!(h.secrets.borrow()[1].as_ref().map(Secret::expose), Some("hunter2"));
    h.t.on_tool_done(2, "c2".into(), exit_outcome(0, 1));
    let last = audit_records(&h).into_iter().rfind(|r| r["tool"] == "run").unwrap();
    assert_eq!(last["decision"], "cleared");
    let audit = std::fs::read_to_string(&h.audit_path).unwrap();
    assert!(!audit.contains("hunter2"), "{audit}");
}

#[test]
fn wrong_password_never_opens() {
    let mut h = harness();
    first_root_run(&mut h, insufficient());
    assert!(events(&h, "opened").is_empty());
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

#[test]
fn interrupted_first_run_never_opens() {
    let mut h = harness();
    raise_run(&mut h, "dmesg", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "read-only"));
    give_password(&mut h, "hunter2");
    h.t.handle_key(&Key::Ctrl('c'));
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 1));
    assert!(events(&h, "opened").is_empty());
    submit(&mut h, "again");
    root_call(&mut h, 2, "c1", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

#[test]
fn window_fixed_and_expires() {
    let mut h = harness();
    let t0 = open_window(&mut h);
    // Raised just inside the window; Y lands before it ends.
    h.clock.set(at(t0, 298.5));
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_yn(&mut h));
    yes(&mut h);
    assert_eq!(h.ran.borrow().len(), 2);
    h.t.on_tool_done(2, "c2".into(), exit_outcome(0, 1));
    // Using it did not extend it.
    h.clock.set(at(t0, 300.0));
    h.t.poll_clearance();
    let closed = events(&h, "closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["args"]["reason"], "expired");
    assert_eq!(closed[0]["decision"], "auto");
    assert!(text(&mut h.t).contains("CLEARANCE EXPIRED"));
    root_call(&mut h, 3, "c3", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
    assert_eq!(events(&h, "closed").len(), 1, "closed only once");
}

#[test]
fn y_after_expiry_raises_password() {
    let mut h = harness();
    let t0 = open_window(&mut h);
    h.clock.set(at(t0, 299.0));
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_yn(&mut h));
    seen(&mut h);
    h.tick(2000);
    h.t.handle_key(&Key::Char('y'));
    assert!(asks_password(&mut h), "{:?}", h.t.state);
    assert_eq!(h.ran.borrow().len(), 1, "run_tool not called");
    assert_eq!(events(&h, "closed")[0]["args"]["reason"], "expired");
}

#[test]
fn cached_auth_failure_closes() {
    let mut h = harness();
    open_window(&mut h);
    root_call(&mut h, 2, "c2", Verdict::Allow);
    yes(&mut h);
    assert_eq!(h.ran.borrow().len(), 2);
    h.t.on_tool_done(2, "c2".into(), insufficient());
    let closed = events(&h, "closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["args"]["reason"], "auth_failed");
    let shown = text(&mut h.t);
    assert!(!shown.contains("CLEARANCE EXPIRED") && !shown.contains("CLEARANCE REVOKED"), "{shown}");
    root_call(&mut h, 3, "c3", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

/// A cached run sudo refused with pam_faillock's lines mixed in: `run` does
/// not map it to INSUFFICIENT CLEARANCE, but the window still closes.
#[test]
fn cached_faillock_failure_closes() {
    let mut h = harness();
    open_window(&mut h);
    root_call(&mut h, 2, "c2", Verdict::Allow);
    yes(&mut h);
    assert_eq!(h.ran.borrow().len(), 2);
    let text = "The account is locked due to 3 failed logins.\n(10 minutes left to unlock)\nSorry, try again.\nsudo: 1 incorrect password attempt\n";
    h.t.on_tool_done(
        2,
        "c2".into(),
        ToolOutcome {
            content: format!("EXIT 1\n{text}"),
            is_error: false,
            argv: None,
            exit: Some(json!(1)),
            ms: 5,
            audit_output: Some(text.into()),
        },
    );
    let closed = events(&h, "closed");
    assert_eq!(closed.len(), 1, "{:?}", audit_records(&h));
    assert_eq!(closed[0]["args"]["reason"], "auth_failed");
    root_call(&mut h, 3, "c3", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

/// A typed password whose run outlasted the window opens nothing.
#[test]
fn lapsed_window_never_opens() {
    let mut h = harness();
    raise_run(&mut h, "dmesg", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "read-only"));
    let t0 = give_password(&mut h, "hunter2");
    h.clock.set(at(t0, 301.0));
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 1));
    assert!(events(&h, "opened").is_empty(), "{:?}", audit_records(&h));
    assert!(events(&h, "closed").is_empty(), "{:?}", audit_records(&h));
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

#[test]
fn opened_record_pins_until() {
    let mut h = harness();
    open_window(&mut h);
    let opened = events(&h, "opened");
    // The harness's timestamp is 2026-11-18T14:02:00Z; the outcome lands at the submit.
    assert_eq!(opened[0]["args"]["until"], "2026-11-18T14:07:00+00:00");
}

#[test]
fn drop_clearance_revokes() {
    let mut h = harness();
    open_window(&mut h);
    assert!(h.t.drop_clearance(CloseReason::Revoked));
    assert!(text(&mut h.t).contains("CLEARANCE REVOKED"));
    let closed = events(&h, "closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["args"]["reason"], "revoked");
    assert!(!h.t.drop_clearance(CloseReason::Revoked));
    assert_eq!(events(&h, "closed").len(), 1);
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
}

#[test]
fn new_password_restarts_window() {
    let mut h = harness();
    let t0 = open_window(&mut h);
    h.clock.set(at(t0, 200.0));
    root_call(&mut h, 2, "c2", Verdict::Deny);
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "override");
    h.t.handle_key(&Key::Enter);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
    give_password(&mut h, "newpass");
    h.t.on_tool_done(2, "c2".into(), exit_outcome(0, 1));
    assert_eq!(events(&h, "opened").len(), 2);
    assert!(events(&h, "closed").is_empty(), "a replaced window is not closed");
    h.clock.set(at(t0, 400.0));
    root_call(&mut h, 3, "c3", Verdict::Allow);
    assert!(asks_yn(&mut h), "{:?}", h.t.state);
    yes(&mut h);
    assert_eq!(h.secrets.borrow()[2].as_ref().map(Secret::expose), Some("newpass"));
}

#[test]
fn deny_inside_window_needs_password() {
    let mut h = harness();
    open_window(&mut h);
    root_call(&mut h, 2, "c2", Verdict::Deny);
    assert!(matches!(h.t.state, State::OverridePrompt { .. }));
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "override");
    h.t.handle_key(&Key::Enter);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
    assert_eq!(h.ran.borrow().len(), 1);
}

#[test]
fn delegated_root_call_uses_window() {
    let mut h = harness();
    open_window(&mut h);
    h.t.on_llm(2, StreamEvent::Text("Done.".into()));
    h.t.on_llm(2, done(Stop::End));
    submit(&mut h, "/muthur");
    submit(&mut h, "restart nginx");
    delegate(&mut h, 3, "d1", "restart nginx");
    root_call(&mut h, 4, "c1", Verdict::Allow);
    assert!(asks_yn(&mut h), "{:?}", h.t.state);
    yes(&mut h);
    assert_eq!(h.secrets.borrow()[1].as_ref().map(Secret::expose), Some("hunter2"));
    h.t.on_tool_done(4, "c1".into(), exit_outcome(0, 1));
    let last = audit_records(&h).into_iter().rfind(|r| r["tool"] == "run").unwrap();
    assert_eq!(last["decision"], "cleared");
    assert!(last["delegated_by"].is_string(), "{last}");
}

#[test]
fn zero_secs_disables() {
    let mut h = harness();
    h.t.tech.clearance_secs = 0;
    open_window(&mut h);
    assert!(events(&h, "opened").is_empty());
    root_call(&mut h, 2, "c2", Verdict::Allow);
    assert!(asks_password(&mut h), "{:?}", h.t.state);
    assert_eq!(h.t.tick_interval(), Some(Duration::from_millis(100)), "prompting animates");
}

#[test]
fn countdown_in_title() {
    let mut h = harness();
    let t0 = open_window(&mut h);
    h.t.on_llm(2, StreamEvent::Text("Done.".into()));
    h.t.on_llm(2, done(Stop::End));
    h.clock.set(at(t0, 47.5));
    let top = screen(&mut h.t, 80, 40)[0].clone();
    assert!(top.contains("MU/TH/UR 6000") && top.contains("CLEARANCE 4:13"), "{top}");
    h.clock.set(at(t0, 120.0));
    screen(&mut h.t, 80, 40);
    assert_eq!(h.t.tick_interval(), Some(Duration::from_secs(1)));
    h.t.drop_clearance(CloseReason::Standby);
    assert!(!screen(&mut h.t, 80, 40)[0].contains("CLEARANCE"));
    assert_eq!(h.t.tick_interval(), None);
    assert!(!text(&mut h.t).contains("CLEARANCE REVOKED"), "standby leaves no note");
}

#[test]
fn tech_prompt_mentions_confirmation() {
    let p = tech_prompt(&AgentSection::default());
    assert!(p.contains("or a confirmation for a short while"), "{p}");
    assert!(!p.contains("every time"), "{p}");
    let off = AgentSection {
        clearance_secs: 0,
        ..AgentSection::default()
    };
    assert!(tech_prompt(&off).contains("every time"));
}

#[test]
fn drop_clearance_without_window() {
    let mut h = harness();
    direct(&mut h);
    assert!(!h.t.drop_clearance(CloseReason::Standby));
    assert!(audit_records(&h).is_empty());
}
