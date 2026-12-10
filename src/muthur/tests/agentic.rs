use super::*;
use crate::agent::Policy;
use crate::config::{AgentSection, ToolsSection};
use crate::llm::ToolResult;
use crate::review::{Review, Risk, Verdict};
use crate::secret::Secret;
use crate::tools::shell::Probe;
use crate::tools::{Invocation, ToolDefs, ToolOutcome};
use serde_json::json;
use std::sync::atomic::Ordering;

pub(super) fn tools_cfg() -> ToolsSection {
    ToolsSection::default()
}

/// The technical agent's deps: `run` available, the default `[agent]`.
fn tech_deps(cfg: &MuthurSection, probe: Probe, reviewer_ready: bool) -> AgentDeps {
    let agent = AgentSection::default();
    AgentDeps {
        defs: ToolDefs::technical(&agent, true),
        cfg: cfg.technical_cfg(),
        prompt: tech_prompt(&agent),
        facts: Box::new(|| "HOST: testhost".into()),
        policy: Policy {
            deny: Some(crate::tools::deny::test_rules()),
            net_allow: Vec::new(),
        },
        label: agent.label.clone(),
        max_rounds: agent.max_rounds,
        delegate_report: crate::config::DelegateReport::Relayed,
        probe,
        reviewer_ready,
        #[cfg(feature = "clearance")]
        clearance_secs: 300,
    }
}

pub(super) fn harness_full(cfg: MuthurSection, tools: ToolsSection, audit_online: bool, prefill: impl FnOnce(&mut ChatLog)) -> H {
    harness_tech(cfg, tools, audit_online, Probe::Ready, true, prefill)
}

fn harness_tech(cfg: MuthurSection, tools: ToolsSection, audit_online: bool, probe: Probe, reviewer_ready: bool, prefill: impl FnOnce(&mut ChatLog)) -> H {
    let tech = tech_deps(&cfg, probe, reviewer_ready);
    harness_base(cfg, audit_online, prefill, |cfg, log, audit, deps| {
        MuthurTab::new(cfg, ToolDefs::persona(&tools), "USCSS NOSTROMO", log, audit, deps, tech)
    })
}

// ---- Persona tool turns ----

fn ok(content: &str) -> ToolOutcome {
    ToolOutcome {
        content: content.into(),
        is_error: false,
        argv: Some(vec!["docker".into()]),
        exit: Some(json!(0)),
        ms: 5,
        audit_output: None,
    }
}

fn tool_call(id: &str, name: &str, input: serde_json::Value) -> StreamEvent {
    StreamEvent::ToolCall {
        id: id.into(),
        name: name.into(),
        input,
    }
}

/// Ends request `req` with a ToolUse stop carrying `calls` (id, name, input).
pub(super) fn tool_use(h: &mut H, req: u64, calls: &[(&str, &str, serde_json::Value)]) {
    let mut raw = Vec::new();
    for (id, name, input) in calls {
        h.t.on_llm(req, tool_call(id, name, input.clone()));
        raw.push(json!({"type":"tool_use","id":id,"name":name,"input":input}));
    }
    h.t.on_llm(
        req,
        StreamEvent::Done {
            stop: Stop::ToolUse,
            model: Some("claude-test".into()),
            raw: Some(raw),
        },
    );
}

pub(super) fn last_results(h: &H) -> Vec<ToolResult> {
    let s = h.sent.borrow();
    let MessageContent::ToolResults(r) = &s.last().unwrap().1.messages.last().unwrap().content else {
        panic!("{:?}", s.last().unwrap().1.messages.last())
    };
    r.clone()
}

fn records(h: &H) -> Vec<serde_json::Value> {
    std::fs::read_to_string(&h.path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

pub(super) fn status_row(h: &mut H) -> String {
    screen(&mut h.t, 80, 40)[37].clone()
}

pub(super) fn audit_records(h: &H) -> Vec<serde_json::Value> {
    std::fs::read_to_string(&h.audit_path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn shared_audit_sees_muthur_entries() {
    let mut h = harness();
    submit(&mut h, "status");
    tool_use(&mut h, 1, &[("c1", "ship_status", json!({}))]);
    h.t.on_tool_done(1, "c1".into(), ok("UP"));
    assert!(h.audit.borrow().is_online());
    // Another writer through the same handle lands in the same file.
    let e = crate::ops::audit::AuditEntry::new("cargo_start", json!({}), crate::ops::audit::Decision::Auto);
    h.audit.borrow_mut().append(&e, "ts").unwrap();
    let audit = std::fs::read_to_string(&h.audit_path).unwrap();
    assert_eq!(audit.lines().count(), 2, "{audit}");
}

#[test]
fn tool_round_runs_and_respawns() {
    let mut h = harness();
    submit(&mut h, "what containers run");
    assert!(!h.sent.borrow()[0].1.tools.is_empty());
    assert_eq!(h.sent.borrow()[0].1.tool_choice, crate::llm::ToolChoice::Auto);
    h.t.on_llm(1, StreamEvent::Text("CHECKING.".into()));
    tool_use(&mut h, 1, &[("c1", "containers", json!({}))]);
    assert_eq!(*h.ran.borrow(), vec![(1, "c1".to_string(), Invocation::Containers)]);
    let s = text(&mut h.t);
    let (c, a) = (s.find("CHECKING.").unwrap(), s.find("ACCESSING: CONTAINERS").unwrap());
    assert!(c < a, "{s}");
    assert!(status_row(&mut h).contains("ACCESSING"));
    assert_eq!(h.t.tick_interval(), Some(Duration::from_millis(100)));
    h.t.on_tool_done(1, "c1".into(), ok("web up"));
    {
        let s = h.sent.borrow();
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].0, 2);
        assert!(!s[1].1.tools.is_empty());
        assert_eq!(s[1].1.tool_choice, crate::llm::ToolChoice::Auto);
    }
    let r = last_results(&h);
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].id.as_str(), r[0].content.as_str()), ("c1", "web up"));
    let audit = std::fs::read_to_string(&h.audit_path).unwrap();
    let lines: Vec<&str> = audit.lines().collect();
    assert_eq!(lines.len(), 1);
    let rec: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(rec["decision"], "auto");
    assert_eq!(rec["agent"], "muthur");
    // The final answer lands after the note.
    h.t.on_llm(2, StreamEvent::Text("WEB UP.".into()));
    h.t.on_llm(2, done(Stop::End));
    h.tick(2000);
    let s = text(&mut h.t);
    assert!(s.find("ACCESSING: CONTAINERS").unwrap() < s.find("WEB UP.").unwrap(), "{s}");
    assert!(status_row(&mut h).contains("READY FOR INQUIRY"));
}

#[test]
fn stale_tool_done_ignored() {
    let mut h = harness();
    submit(&mut h, "x");
    h.t.on_llm(1, StreamEvent::Text("A".into()));
    h.t.on_llm(1, done(Stop::End));
    submit(&mut h, "status");
    tool_use(&mut h, 2, &[("c1", "ship_status", json!({}))]);
    h.t.on_tool_done(1, "c1".into(), ok("stale"));
    assert_eq!(h.sent.borrow().len(), 2);
    assert_eq!(h.t.state, State::Tools);
    h.t.on_tool_done(2, "c1".into(), ok("fresh"));
    assert_eq!(h.sent.borrow().len(), 3);
    assert_eq!(last_results(&h)[0].content, "fresh");
}

#[test]
fn round_limit_truncates() {
    let one = ToolsSection { max_rounds: 1, ..tools_cfg() };
    let mut h = harness_full(cfg(), one, true, |_| {});
    submit(&mut h, "status");
    assert_eq!(h.sent.borrow()[0].1.tool_choice, crate::llm::ToolChoice::Auto);
    tool_use(&mut h, 1, &[("c1", "ship_status", json!({}))]);
    h.t.on_tool_done(1, "c1".into(), ok("ship"));
    assert_eq!(h.sent.borrow()[1].1.tool_choice, crate::llm::ToolChoice::None);
    // Tool calls anyway, twice: one more forced request, then truncation.
    tool_use(&mut h, 2, &[("c2", "ship_status", json!({}))]);
    assert_eq!(h.sent.borrow().len(), 3);
    assert_eq!(h.sent.borrow()[2].1.tool_choice, crate::llm::ToolChoice::None);
    tool_use(&mut h, 3, &[("c3", "ship_status", json!({}))]);
    assert_eq!(h.sent.borrow().len(), 3);
    assert_eq!(h.t.state, State::Ready);
    h.tick(1000);
    assert!(text(&mut h.t).trim_end().contains("[TRANSMISSION TRUNCATED]"));
    // max_rounds 0: the first request is already final.
    let zero = ToolsSection { max_rounds: 0, ..tools_cfg() };
    let mut h = harness_full(cfg(), zero, true, |_| {});
    submit(&mut h, "status");
    assert_eq!(h.sent.borrow()[0].1.tool_choice, crate::llm::ToolChoice::None);
}

#[test]
fn audit_offline_flash() {
    let mut h = harness_full(cfg(), tools_cfg(), false, |_| {});
    submit(&mut h, "status");
    tool_use(&mut h, 1, &[("c1", "containers", json!({}))]);
    assert_eq!(h.ran.borrow().len(), 1);
    h.t.on_tool_done(1, "c1".into(), ok("web up"));
    assert_eq!(h.sent.borrow().len(), 2);
    let row = status_row(&mut h);
    assert!(row.contains("AUDIT LOG OFFLINE"), "{row}");
    // Review-free tools still run with the audit log offline.
    tool_use(&mut h, 2, &[("c2", "ship_status", json!({}))]);
    assert_eq!(h.ran.borrow().len(), 2);
    h.t.on_tool_done(2, "c2".into(), ok("UP"));
    assert_eq!(h.sent.borrow().len(), 3);
    assert_eq!(last_results(&h)[0].content, "UP");
}

#[test]
fn history_shows_tool_notes() {
    let mut h = harness_with(cfg(), |l| {
        l.append_user("[SHIP TIME X] STATUS", "ts", AgentId::Muthur).unwrap();
        let raw = vec![json!({"type":"tool_use","id":"c1","name":"ship_status","input":{}})];
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "".into(),
            stop: "tool_use".into(),
            raw: Some(raw),
            lane: Lane::Muthur,
        };
        l.append_assistant(a, "ts").unwrap();
        let r = |id: &str, content: &str, label: &str| ToolResult {
            id: id.into(),
            name: "x".into(),
            content: content.into(),
            is_error: false,
            label: label.into(),
        };
        l.append_tool(
            &[
                r("c1", "ok", "SHIP STATUS"),
                r("c2", "NOT AUTHORIZED: UNKNOWN CONTAINER", "CONTAINER LOGS web 50"),
            ],
            "ts",
            &Lane::Muthur,
        )
        .unwrap();
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "NOMINAL.".into(),
            stop: "end_turn".into(),
            raw: None,
            lane: Lane::Muthur,
        };
        l.append_assistant(a, "ts").unwrap();
    });
    let rows = screen(&mut h.t, 61, 40);
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle}: {rows:#?}"));
    let (u, n, d, r) = (
        at("> STATUS"),
        at("ACCESSING: SHIP STATUS"),
        at("ACCESS DENIED: CONTAINER LOGS web 50"),
        at("NOMINAL."),
    );
    assert!(u < n && n < d && d < r, "{rows:#?}");
}

#[test]
fn persona_mentions_tools() {
    let s = system_prompt(&cfg(), "X", "SCIENCE OFFICER");
    let tail = "You can query the ship's systems with your tools. Use them instead of guessing.\nFor diagnostics or changes, delegate to the SCIENCE OFFICER with a complete,\nself-contained task. It sees nothing of this conversation. Report its findings\nfaithfully: never claim something was done that was not.";
    assert!(s.ends_with(tail), "{s}");
    assert!(!s.contains("/DIRECT") && !s.contains("{OFFICER}"), "{s}");
    let own = MuthurSection {
        system_prompt: Some("Mine for {SHIP}.".into()),
        ..cfg()
    };
    assert_eq!(system_prompt(&own, "X", "SCIENCE OFFICER"), "Mine for X.");
}

#[test]
fn stream_error_mid_turn_closes_log() {
    let mut h = harness();
    submit(&mut h, "status");
    tool_use(&mut h, 1, &[("c1", "ship_status", json!({}))]);
    // While tools run no stream is open: a stray error is ignored.
    h.t.on_llm(1, StreamEvent::Error(LlmError::SignalLost));
    assert_eq!(h.t.state, State::Tools);
    h.t.on_tool_done(1, "c1".into(), ok("ship"));
    h.t.on_llm(2, StreamEvent::Error(LlmError::SignalLost));
    assert_eq!(h.t.state, State::Ready);
    assert!(text(&mut h.t).contains("UNABLE TO COMPLY -- SIGNAL LOST"));
    let recs = records(&h);
    let kinds: Vec<&str> = recs.iter().filter_map(|r| r["kind"].as_str()).filter(|k| *k != "epoch").collect();
    assert_eq!(kinds, ["user", "assistant", "tool", "assistant"]);
    let last = recs.last().unwrap();
    assert_eq!(last["stop"], "error");
    // Late outcomes after the turn ended do nothing.
    h.t.on_tool_done(1, "c1".into(), ok("late"));
    submit(&mut h, "again");
    let s = h.sent.borrow();
    assert_eq!(s.len(), 3);
    assert_eq!(s[2].1.messages.len(), 1, "failed exchange must be left out: {:?}", s[2].1.messages);
}

#[test]
fn ctrl_c_while_tool_runs_orphan_audited_as_auto() {
    let mut h = harness();
    submit(&mut h, "status");
    tool_use(&mut h, 1, &[("c1", "containers", json!({}))]);
    h.t.handle_key(&Key::Ctrl('c'));
    let a = audit_records(&h);
    assert_eq!((a.len(), &a[0]["output"], &a[0]["argv"]), (1, &json!("ABORTED BY OPERATOR"), &json!(null)));
    let shown = text(&mut h.t);
    assert!(!shown.contains("ACCESS INTERRUPTED"), "{shown}");
    h.t.on_tool_done(1, "c1".into(), ok("web up"));
    let a = audit_records(&h);
    assert_eq!(a.len(), 2);
    assert_eq!(a[1]["decision"], "auto");
    assert_eq!(a[1]["output"], "web up");
    // Only once, and nothing else changes.
    h.t.on_tool_done(1, "c1".into(), ok("web up"));
    assert_eq!(audit_records(&h).len(), 2);
    assert_eq!(h.sent.borrow().len(), 1);
    assert_eq!(h.t.state, State::Ready);
}

#[test]
fn tool_note_labels() {
    let r = |content: &str, label: &str| ToolResult {
        id: "c1".into(),
        name: "x".into(),
        content: content.into(),
        is_error: true,
        label: label.into(),
    };
    assert_eq!(turn::tool_note(&r("UP", "SHIP STATUS")), "ACCESSING: SHIP STATUS");
    assert_eq!(
        turn::tool_note(&r("NOT AUTHORIZED: UNKNOWN CONTAINER", "CONTAINER INSPECT db")),
        "ACCESS DENIED: CONTAINER INSPECT db"
    );
    assert_eq!(turn::tool_note(&r("ABORTED BY OPERATOR", "CONTAINERS")), "ACCESS DENIED: CONTAINERS");
    assert_eq!(
        turn::tool_note(&r(crate::agent::ABORTED_ISSUED, "CONTAINERS")),
        "ACCESS INTERRUPTED: CONTAINERS"
    );
}

#[test]
fn unknown_tool_is_refused_without_running() {
    let mut h = harness();
    submit(&mut h, "restart nginx");
    tool_use(
        &mut h,
        1,
        &[(
            "c1",
            "run",
            json!({"command": "systemctl restart nginx", "reason": "r", "as_root": true, "timeout_secs": 0}),
        )],
    );
    assert!(h.ran.borrow().is_empty());
    assert!(text(&mut h.t).contains("ACCESS DENIED: RUN"));
    assert_eq!(last_results(&h)[0].content, "NOT AUTHORIZED: unknown tool run");
    assert_eq!(audit_records(&h)[0]["decision"], "rejected");
}

// ---- Direct mode: the technical agent ----

pub(super) fn direct(h: &mut H) {
    submit(h, "/direct");
}

pub(super) fn review(verdict: Verdict, note: &str) -> Review {
    Review {
        verdict,
        risk: Risk::Low,
        note: note.into(),
        model: "reviewer".into(),
        ms: 3,
        error: None,
    }
}

pub(super) fn run_call(command: &str, as_root: bool) -> serde_json::Value {
    json!({"command": command, "reason": "operator asked", "as_root": as_root, "timeout_secs": 0})
}

/// Direct mode, one `run` call for request 1, sent to review.
pub(super) fn raise_run(h: &mut H, command: &str, as_root: bool) {
    direct(h);
    submit(h, "please check");
    tool_use(h, 1, &[("c1", "run", run_call(command, as_root))]);
    assert_eq!(h.reviews.borrow().len(), 1, "the call goes to review");
}

/// Renders twice: the first render draws a prompt, the second starts arming.
pub(super) fn seen(h: &mut H) {
    screen(&mut h.t, 80, 40);
    screen(&mut h.t, 80, 40);
}

fn row_text(row: &str) -> &str {
    row.trim_end_matches('│').trim_end()
}

pub(super) fn exit_outcome(code: i64, lines: usize) -> ToolOutcome {
    let text: String = (0..lines).map(|i| format!("line {i}\n")).collect();
    ToolOutcome {
        content: format!("EXIT {code}\n{text}"),
        is_error: false,
        argv: None,
        exit: Some(json!(code)),
        ms: 100,
        audit_output: Some(text),
    }
}

#[test]
fn direct_toggle_and_banner() {
    let mut h = harness();
    direct(&mut h);
    assert_eq!(h.t.transcript.last(), Some(&Entry::Note("DIRECT LINK: SCIENCE OFFICER".into())));
    let rows = screen(&mut h.t, 61, 40);
    assert!(rows[38].starts_with("│ $ "), "{}", rows[38]);
    // The technical agent gets its own prompt (with the host facts), tools and records.
    submit(&mut h, "uptime please");
    {
        let s = h.sent.borrow();
        assert_eq!(*h.agents.borrow(), vec![AgentId::Tech]);
        assert!(s[0].1.system.contains("HOST: testhost"), "{}", s[0].1.system);
        assert!(s[0].1.tools.iter().any(|t| t.name == "run"));
    }
    h.t.on_llm(1, StreamEvent::Text("Up 3 days.".into()));
    h.t.on_llm(1, done(Stop::End));
    let hist = h.reopen().history();
    assert_eq!((hist[0].agent, hist[0].reply.as_ref().unwrap().0.as_str()), (AgentId::Tech, "Up 3 days."));
    submit(&mut h, "/MUTHUR");
    assert_eq!(h.t.transcript.last(), Some(&Entry::Note("DIRECT LINK CLOSED".into())));
    let rows = screen(&mut h.t, 61, 40);
    assert!(rows[38].starts_with("│ > "), "{}", rows[38]);
    submit(&mut h, "status");
    assert_eq!(*h.agents.borrow(), vec![AgentId::Tech, AgentId::Muthur]);
    assert!(h.sent.borrow()[1].1.system.contains("MU/TH/UR 6000"));
}

#[test]
fn toggle_refused_mid_turn() {
    let mut h = harness();
    submit(&mut h, "status");
    submit(&mut h, "/direct");
    assert!(status_row(&mut h).contains("INQUIRY IN PROGRESS"));
    assert_eq!(h.t.mode, Mode::Persona);
    // And back: refused while the technical agent works.
    h.t.handle_key(&Key::Ctrl('c'));
    h.t.handle_key(&Key::Ctrl('u'));
    direct(&mut h);
    submit(&mut h, "uptime");
    submit(&mut h, "/muthur");
    assert!(status_row(&mut h).contains("INQUIRY IN PROGRESS"));
    assert_eq!(h.t.mode, Mode::Direct);
}

#[test]
fn probe_failure_in_banner() {
    let mut h = harness_tech(cfg(), tools_cfg(), true, Probe::NotIsolated, false, |_| {});
    direct(&mut h);
    assert_eq!(
        h.t.transcript.last(),
        Some(&Entry::Note(
            "DIRECT LINK: SCIENCE OFFICER\nAGENT NETWORK NOT ISOLATED — SEE DEPLOY\nREVIEWER OFFLINE".into()
        ))
    );
    let rows = screen(&mut h.t, 61, 40);
    let banner = rows.iter().position(|r| r.contains("DIRECT LINK: SCIENCE OFFICER")).unwrap();
    assert!(rows[banner + 1].contains("AGENT NETWORK NOT ISOLATED -- SEE DEPLOY"), "{rows:#?}");
    assert!(rows[banner + 2].contains("REVIEWER OFFLINE"), "{rows:#?}");
}

#[test]
fn direct_mode_keeps_case() {
    let mut h = harness_with(MuthurSection { uppercase: true, ..cfg() }, |_| {});
    direct(&mut h);
    type_str(&mut h.t, "ls -la /Var");
    assert_eq!(h.t.input, "ls -la /Var");
    h.t.handle_key(&Key::Enter);
    let s = h.sent.borrow();
    let MessageContent::Text(u) = &s[0].1.messages.last().unwrap().content else {
        panic!()
    };
    assert_eq!(u, "[SHIP TIME 18 NOV 2137 14:02] ls -la /Var");
    assert_eq!(h.t.transcript.last(), Some(&Entry::Command("ls -la /Var".into())));
    drop(s);
    // Replies keep their case too.
    h.t.on_llm(1, StreamEvent::Text("Found /Var.".into()));
    h.t.on_llm(1, done(Stop::End));
    h.t.handle_key(&Key::Esc);
    let shown = text(&mut h.t);
    assert!(shown.contains("$ ls -la /Var") && shown.contains("Found /Var."), "{shown}");
}

/// Runs `f` with every tracing event, at every level, written to a buffer.
fn traced(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let w = buf.clone();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || w.clone())
        .finish();
    tracing::subscriber::with_default(sub, f);
    String::from_utf8_lossy(&buf.0.lock().unwrap()).into_owned()
}

#[test]
fn password_never_reaches_tracing() {
    let log = traced(|| {
        tracing::trace!("capture-check");
        password_flow_body();
    });
    assert!(log.contains("capture-check"), "the subscriber must be live");
    assert!(!log.contains("hunter2"), "{log}");
}

#[test]
fn password_flow() {
    password_flow_body();
}

fn password_flow_body() {
    let mut h = harness();
    raise_run(&mut h, "id", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "read-only identity check"));
    let row = status_row(&mut h);
    assert!(row.contains("CLEARANCE REQUIRED -- id -- PASSWORD: "), "{row}");
    assert!(h.t.awaiting_operator(), "a password prompt waits for the operator");
    assert!(h.ran.borrow().is_empty());
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "hunter2");
    assert_eq!(h.t.input, "", "password chars never reach the input line");
    let row = status_row(&mut h);
    assert!(row_text(&row).ends_with("PASSWORD: *******"), "{row}");
    assert!(!row.contains("hunter2"));
    h.t.handle_key(&Key::Backspace);
    assert!(row_text(&status_row(&mut h)).ends_with("PASSWORD: ******"));
    h.t.handle_key(&Key::Char('2'));
    h.t.handle_key(&Key::Enter);
    assert_eq!(h.ran.borrow().len(), 1);
    {
        let secrets = h.secrets.borrow();
        assert_eq!(secrets[0].as_ref().map(Secret::expose), Some("hunter2"));
    }
    assert!(status_row(&mut h).contains("EXECUTING"));
    assert!(!h.t.awaiting_operator());
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 1));
    assert_eq!(h.sent.borrow().len(), 2);
    let shown = text(&mut h.t);
    assert!(shown.contains("RUN# id  [ROOT, ALLOW]") && shown.contains("EXIT 0  1 LINES  0.1 S"), "{shown}");
    let chat = std::fs::read_to_string(&h.path).unwrap();
    let audit = std::fs::read_to_string(&h.audit_path).unwrap();
    assert!(!chat.contains("hunter2"), "{chat}");
    assert!(!audit.contains("hunter2"), "{audit}");
    assert_eq!(audit_records(&h)[0]["decision"], "confirmed");
    // The secret is not kept anywhere in the tab.
    assert!(!format!("{:?}", h.t.state).contains("hunter2"));
}

#[test]
fn password_enter_with_nothing_typed_is_ignored() {
    let mut h = harness();
    raise_run(&mut h, "id", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    seen(&mut h);
    h.tick(1100);
    h.t.handle_key(&Key::Enter);
    assert!(h.ran.borrow().is_empty());
    assert!(matches!(h.t.state, State::Password { .. }));
}

#[test]
fn password_esc_denies() {
    let mut h = harness();
    raise_run(&mut h, "id", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "abc");
    h.t.handle_key(&Key::Esc);
    assert!(h.ran.borrow().is_empty());
    assert_eq!(h.sent.borrow().len(), 2);
    let r = last_results(&h);
    assert_eq!((r[0].content.as_str(), r[0].is_error), ("DENIED BY OPERATOR", true));
    assert_eq!(audit_records(&h)[0]["decision"], "denied");
    assert!(text(&mut h.t).contains("RUN# id  [ROOT, DENIED BY OPERATOR]"));
}

#[test]
fn ctrl_c_at_password_wipes_and_aborts() {
    let mut h = harness();
    raise_run(&mut h, "id", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "abc");
    let State::Password { secret, .. } = &h.t.state else {
        panic!("{:?}", h.t.state)
    };
    assert_eq!(secret.chars(), 3);
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(h.ran.borrow().is_empty());
    assert_eq!(h.t.state, State::Ready);
    let a = audit_records(&h);
    assert_eq!(a.last().unwrap()["decision"], "aborted");
    let recs = records(&h);
    let n = recs.len();
    assert_eq!(recs[n - 2]["results"][0]["content"], "ABORTED BY OPERATOR");
    assert_eq!(recs[n - 1]["stop"], "interrupted");
    // Typing now goes to the input line again.
    type_str(&mut h.t, "x");
    assert_eq!(h.t.input, "x");
}

#[test]
fn override_requires_exact_word() {
    let mut h = harness();
    raise_run(&mut h, "rm -rf /tmp/cache", false);
    h.t.on_review(1, "c1".into(), review(Verdict::Deny, "deletes files"));
    let row = status_row(&mut h);
    assert!(
        row_text(&row).ends_with("DENIED BY REVIEWER -- deletes files -- TYPE OVERRIDE TO FORCE, ESC TO REFUSE"),
        "{row}"
    );
    assert!(
        text(&mut h.t).contains("     DENIED BY REVIEWER: deletes files"),
        "the whole note is shown above"
    );
    assert!(h.t.awaiting_operator(), "an OVERRIDE prompt waits for the operator");
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "OVERRID");
    assert!(row_text(&status_row(&mut h)).ends_with("REFUSE OVERRID"));
    h.t.handle_key(&Key::Enter);
    assert!(h.ran.borrow().is_empty());
    let State::OverridePrompt { typed, .. } = &h.t.state else {
        panic!("{:?}", h.t.state)
    };
    assert_eq!(typed, "");
    type_str(&mut h.t, "overridx");
    h.t.handle_key(&Key::Backspace);
    type_str(&mut h.t, "e");
    assert!(row_text(&status_row(&mut h)).ends_with("REFUSE OVERRIDE"));
    h.t.handle_key(&Key::Enter);
    assert_eq!(h.ran.borrow().len(), 1);
    assert!(!h.t.awaiting_operator());
    assert!(h.secrets.borrow()[0].is_none(), "unprivileged runs get no password");
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 0));
    assert_eq!(audit_records(&h)[0]["decision"], "overridden");
    assert!(text(&mut h.t).contains("RUN  rm -rf /tmp/cache  [OVERRIDDEN]"));
}

#[test]
fn override_esc_refuses() {
    let mut h = harness();
    raise_run(&mut h, "rm -rf /tmp/cache", false);
    h.t.on_review(1, "c1".into(), review(Verdict::Deny, "deletes files"));
    seen(&mut h);
    h.tick(1100);
    h.t.handle_key(&Key::Esc);
    assert!(h.ran.borrow().is_empty());
    assert_eq!(last_results(&h)[0].content, "DENIED BY REVIEWER: deletes files");
}

#[test]
fn ask_prompt_confirms_after_arming() {
    let mut h = harness();
    raise_run(&mut h, "touch /tmp/x", false);
    h.t.on_review(1, "c1".into(), review(Verdict::Ask, "creates a file"));
    assert!(h.t.take_activity());
    let row = status_row(&mut h);
    assert!(row.contains("CONFIRM -- touch /tmp/x -- Y/N"), "{row}");
    assert!(h.t.awaiting_operator(), "a Y/N prompt waits for the operator");
    // The reviewer's note is shown while the operator decides.
    let shown = text(&mut h.t);
    assert!(
        shown.contains("touch /tmp/x\n") || shown.contains("│ touch /tmp/x "),
        "the pending command is shown: {shown}"
    );
    assert!(shown.contains("     REVIEW: LOW -- creates a file"), "{shown}");
    assert_eq!(h.t.tick_interval(), Some(Duration::from_millis(100)));
    seen(&mut h);
    h.tick(1100);
    h.t.handle_key(&Key::Char('x'));
    assert!(matches!(h.t.state, State::Ask { .. }));
    assert_eq!(h.t.input, "");
    h.t.handle_key(&Key::Char('y'));
    assert_eq!(
        *h.ran.borrow(),
        vec![(
            1,
            "c1".to_string(),
            Invocation::Run {
                command: "touch /tmp/x".into(),
                reason: "operator asked".into(),
                as_root: false,
                timeout_secs: 30,
            }
        )]
    );
    assert!(!h.t.awaiting_operator(), "answered");
    let rows = screen(&mut h.t, 61, 40);
    let run = rows
        .iter()
        .position(|r| r.contains("RUN  touch /tmp/x  [ASK: LOW]"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[run + 1].starts_with("│      REVIEW: LOW -- creates a file"), "{rows:#?}");
    assert_eq!(
        rows.iter().filter(|r| r.contains("REVIEW: LOW -- creates a file")).count(),
        1,
        "the pending block is gone: {rows:#?}"
    );
    assert!(!rows.iter().any(|r| r.starts_with("│ touch /tmp/x")), "{rows:#?}");
}

#[test]
fn prompt_row_truncates_to_width() {
    let long = format!("find / -name {}", "x".repeat(120));
    for verdict in [Verdict::Ask, Verdict::Deny] {
        let mut h = harness();
        raise_run(&mut h, &long, false);
        h.t.on_review(1, "c1".into(), review(verdict, &"n".repeat(120)));
        let row = status_row(&mut h);
        let shown = row_text(&row);
        assert!(shown.contains("..."), "{row}");
        assert!(shown.ends_with("-- Y/N") || shown.ends_with("ESC TO REFUSE"), "{row}");
    }
    let mut h = harness();
    raise_run(&mut h, &long, true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    let row = status_row(&mut h);
    assert!(row_text(&row).ends_with("... -- PASSWORD:"), "{row}");
}

#[test]
fn narrow_prompt_rows_drop_the_part_then_the_head() {
    let row = |h: &mut H, w: u16| row_text(&screen(&mut h.t, w, 40)[37]).to_string();
    let mut h = harness();
    raise_run(&mut h, "rm -rf /var/log/journal", false);
    h.t.on_review(1, "c1".into(), review(Verdict::Deny, "deletes the journal"));
    // The windowed tab (61 wide): only the instructions fit.
    assert_eq!(row(&mut h, 61), "│ TYPE OVERRIDE TO FORCE, ESC TO REFUSE");
    assert_eq!(row(&mut h, 67), "│ DENIED BY REVIEWER -- TYPE OVERRIDE TO FORCE, ESC TO REFUSE");
    assert_eq!(
        row(&mut h, 80),
        "│ DENIED BY REVIEWER -- deletes th... -- TYPE OVERRIDE TO FORCE, ESC TO REFUSE"
    );
    for w in [61, 67, 80, 120] {
        assert!(screen(&mut h.t, w, 40)[37].ends_with('│'), "row overflows at {w}");
    }
}

#[test]
fn ctrl_c_running_sets_cancel_flag() {
    let mut h = harness();
    raise_run(&mut h, "sleep 100", false);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "harmless"));
    assert_eq!(h.ran.borrow().len(), 1);
    let flag = h.cancels.borrow()[0].clone();
    assert!(!flag.load(Ordering::SeqCst));
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(flag.load(Ordering::SeqCst));
    assert_eq!(h.t.state, State::Ready);
    // The late outcome is audited under its real decision.
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 0));
    let a = audit_records(&h);
    assert_eq!((a[0]["decision"].as_str(), a[1]["decision"].as_str()), (Some("aborted"), Some("auto")));
}

#[test]
fn reviewing_status_and_abort() {
    let mut h = harness();
    raise_run(&mut h, "uptime", false);
    assert_eq!(h.reviews.borrow()[0].0, 1);
    assert_eq!(h.reviews.borrow()[0].1, "c1");
    assert!(status_row(&mut h).contains("REVIEWING"));
    assert_eq!(h.t.tick_interval(), Some(Duration::from_millis(100)));
    // Stale or unknown verdicts are ignored.
    h.t.on_review(7, "c1".into(), review(Verdict::Allow, "ok"));
    h.t.on_review(1, "c9".into(), review(Verdict::Allow, "ok"));
    assert!(h.ran.borrow().is_empty());
    assert!(matches!(h.t.state, State::Reviewing));
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(h.review_aborted.get());
    assert_eq!(h.t.state, State::Ready);
    assert_eq!(audit_records(&h)[0]["decision"], "aborted");
    // A verdict arriving after the abort does nothing.
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    assert!(h.ran.borrow().is_empty());
    assert_eq!(h.t.state, State::Ready);
}

#[test]
fn redisplay_interleaves_with_banners() {
    let mut h = harness_with(MuthurSection { uppercase: true, ..cfg() }, |l| {
        exchange(l, "[SHIP TIME X] HI", "HELLO", "end_turn");
        l.append_user("[SHIP TIME X] list files", "ts", AgentId::Tech).unwrap();
        let raw = vec![json!({"type":"tool_use","id":"c1","name":"run","input":run_call("ls", false)})];
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "".into(),
            stop: "tool_use".into(),
            raw: Some(raw),
            lane: Lane::Tech,
        };
        l.append_assistant(a, "ts").unwrap();
        let r = ToolResult {
            id: "c1".into(),
            name: "run".into(),
            content: "EXIT 0\na".into(),
            is_error: false,
            label: "RUN  ls  [ALLOW]".into(),
        };
        l.append_tool(&[r], "ts", &Lane::Tech).unwrap();
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "Found: one file.".into(),
            stop: "end_turn".into(),
            raw: None,
            lane: Lane::Tech,
        };
        l.append_assistant(a, "ts").unwrap();
        exchange(l, "[SHIP TIME X] BYE", "GOODBYE", "end_turn");
    });
    assert_eq!(h.t.mode, Mode::Persona);
    let rows = screen(&mut h.t, 61, 40);
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle}: {rows:#?}"));
    let order = [
        at("> HI"),
        at("DIRECT LINK: SCIENCE OFFICER"),
        at("$ list files"),
        at("RUN  ls  [ALLOW]"),
        at("Found: one file."),
        at("DIRECT LINK CLOSED"),
        at("> BYE"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{rows:#?}");
}

#[test]
fn redisplay_closes_a_trailing_direct_link() {
    let h = harness_with(cfg(), |l| {
        l.append_user("[SHIP TIME X] uptime", "ts", AgentId::Tech).unwrap();
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "Up.".into(),
            stop: "end_turn".into(),
            raw: None,
            lane: Lane::Tech,
        };
        l.append_assistant(a, "ts").unwrap();
    });
    // MUTHUR starts in persona mode, so the screen says the link is closed.
    assert_eq!(h.t.transcript.last(), Some(&Entry::Note("DIRECT LINK CLOSED".into())));
}

#[test]
fn harness_lines_sit_together() {
    let e = [
        Entry::Command("x".into()),
        Entry::Harness("RUN  ls  [ALLOW]".into()),
        Entry::Harness("EXIT 0  1 LINES  0.0 S".into()),
    ];
    let lines: Vec<String> = view::transcript_lines(&e, None, 40).into_iter().map(|l| l.text).collect();
    assert_eq!(lines, vec![view::BANNER, "", "$ x", "", "RUN  ls  [ALLOW]", "EXIT 0  1 LINES  0.0 S"]);
}

// ---- Prompt arming, for each of the three status-row prompts ----

#[derive(Clone, Copy, Debug)]
enum P {
    Ask,
    Password,
    Override,
}

const PROMPTS: [P; 3] = [P::Ask, P::Password, P::Override];

/// Raises prompt `p` without rendering it.
fn raise(h: &mut H, p: P) {
    let (root, verdict) = match p {
        P::Ask => (false, Verdict::Ask),
        P::Password => (true, Verdict::Allow),
        P::Override => (false, Verdict::Deny),
    };
    raise_run(h, "systemctl restart nginx", root);
    h.t.on_review(1, "c1".into(), review(verdict, "restarts a service"));
}

/// The keys that accept prompt `p`.
fn accept(h: &mut H, p: P) {
    match p {
        P::Ask => h.t.handle_key(&Key::Char('y')),
        P::Password => {
            type_str(&mut h.t, "pw");
            h.t.handle_key(&Key::Enter);
        }
        P::Override => {
            type_str(&mut h.t, "override");
            h.t.handle_key(&Key::Enter);
        }
    }
}

fn prompting(h: &H) -> bool {
    matches!(h.t.state, State::Ask { .. } | State::Password { .. } | State::OverridePrompt { .. })
}

#[test]
fn prompt_arms_from_second_render() {
    for p in PROMPTS {
        let mut h = harness();
        raise(&mut h, p);
        // In the background: no render for a long while, then the operator looks.
        h.tick(5000);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: unseen prompt must not be armed");
        // Drawn once: the frame may still be queued for the wire, so not armed yet.
        screen(&mut h.t, 80, 40);
        h.tick(5000);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: a prompt rendered only once must not be armed");
        // The second render starts the arming delay.
        screen(&mut h.t, 80, 40);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: keys right after the second render are ignored");
        h.tick(900);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}");
        assert!(prompting(&h), "{p:?}");
        h.tick(200);
        accept(&mut h, p);
        assert_eq!(h.ran.borrow().len(), 1, "{p:?}");
    }
}

#[test]
fn prompt_ignores_keys_during_arming() {
    for p in PROMPTS {
        let mut h = harness();
        raise(&mut h, p);
        seen(&mut h);
        h.tick(200);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}");
        assert!(prompting(&h), "{p:?}");
        assert_eq!(h.t.input, "", "{p:?}");
        match &h.t.state {
            State::Password { secret, .. } => {
                assert!(secret.is_empty(), "keys before arming are not typed")
            }
            State::OverridePrompt { typed, .. } => assert_eq!(typed, ""),
            _ => {}
        }
        h.tick(900);
        accept(&mut h, p);
        assert_eq!(h.ran.borrow().len(), 1, "{p:?}");
    }
}

#[test]
fn prompt_disarmed_while_obscured() {
    for p in PROMPTS {
        // Raised under an overlay: rendering under it never arms.
        let mut h = harness();
        raise(&mut h, p);
        h.t.set_obscured(true);
        for _ in 0..5 {
            screen(&mut h.t, 80, 40);
            h.tick(1000);
        }
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: a prompt under an overlay must not arm");
        // Uncovered: one render draws it, the next starts the delay.
        h.t.set_obscured(false);
        screen(&mut h.t, 80, 40);
        h.tick(2000);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}");
        screen(&mut h.t, 80, 40);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}");
        h.tick(1100);
        accept(&mut h, p);
        assert_eq!(h.ran.borrow().len(), 1, "{p:?}");

        // Already armed, then covered: arming starts over once uncovered.
        let mut h = harness();
        raise(&mut h, p);
        seen(&mut h);
        h.tick(1100);
        h.t.set_obscured(true);
        screen(&mut h.t, 80, 40);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: covered prompt is disarmed");
        h.t.set_obscured(false);
        seen(&mut h);
        accept(&mut h, p);
        assert!(h.ran.borrow().is_empty(), "{p:?}: re-armed from scratch");
        h.tick(1100);
        accept(&mut h, p);
        assert_eq!(h.ran.borrow().len(), 1, "{p:?}");
    }
}

#[test]
fn ctrl_c_aborts_prompt_during_arming() {
    for p in PROMPTS {
        for render in [false, true] {
            let mut h = harness();
            raise(&mut h, p);
            if render {
                seen(&mut h);
            }
            h.tick(100);
            h.t.handle_key(&Key::Ctrl('c'));
            assert_eq!(h.t.state, State::Ready, "{p:?}");
            assert!(h.ran.borrow().is_empty(), "{p:?}");
            let recs = records(&h);
            let n = recs.len();
            assert_eq!(recs[n - 2]["results"][0]["content"], "ABORTED BY OPERATOR", "{p:?}");
            assert_eq!(recs[n - 1]["stop"], "interrupted", "{p:?}");
        }
    }
}

#[test]
fn audit_offline_between_prompt_and_answer_refuses_root() {
    let mut h = harness();
    raise(&mut h, P::Password);
    seen(&mut h);
    *h.t.audit.borrow_mut() = AuditLog::offline();
    h.tick(1100);
    accept(&mut h, P::Password);
    assert!(h.ran.borrow().is_empty(), "root must not run unaudited");
    assert_eq!(last_results(&h)[0].content, "NOT AUTHORIZED: AUDIT LOG OFFLINE");
}

#[test]
fn full_command_visible_at_prompts() {
    let long = format!(
        "find /var/lib -xdev -type f -name '*.log' -mtime +30 -size +10M -printf '%p %s\\n' {}",
        "| sort -k2 -n ".repeat(6)
    );
    assert!(long.len() > 140, "{}", long.len());
    // Joins the transcript rows (without borders and indent) to look for the whole command.
    let joined = |h: &mut H| {
        let rows = screen(&mut h.t, 61, 40);
        rows[1..36]
            .iter()
            .map(|r| r.trim_start_matches('│').trim_end_matches('│').trim())
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (root, verdict, note_line) in [
        (true, Verdict::Allow, None),
        (true, Verdict::Ask, Some("REVIEW: LOW -- big logs")),
        (true, Verdict::Deny, Some("DENIED BY REVIEWER: big logs")),
        (false, Verdict::Ask, Some("REVIEW: LOW -- big logs")),
    ] {
        let mut h = harness();
        raise_run(&mut h, &long, root);
        h.t.on_review(1, "c1".into(), review(verdict, "big logs"));
        if verdict == Verdict::Deny && root {
            // OVERRIDE first, then the password.
            let all = joined(&mut h);
            assert!(all.contains(&long), "override: {all}");
            assert!(all.contains("DENIED BY REVIEWER: big logs"), "{all}");
            seen(&mut h);
            h.tick(1100);
            type_str(&mut h.t, "override");
            h.t.handle_key(&Key::Enter);
            assert!(matches!(h.t.state, State::Password { .. }));
        }
        let all = joined(&mut h);
        assert!(all.contains(&long), "{verdict:?} root={root}: {all}");
        if let Some(n) = note_line {
            assert!(all.contains(n), "{verdict:?}: {all}");
        }
        // Wrapped with the hanging indent.
        let rows = screen(&mut h.t, 61, 40);
        let first = rows.iter().position(|r| r.contains("find /var/lib")).unwrap();
        assert!(rows[first + 1].starts_with("│      "), "{rows:#?}");
    }
}

#[test]
fn password_prompt_clears_type_ahead() {
    let mut h = harness();
    raise_run(&mut h, "id", true);
    type_str(&mut h.t, "abc");
    assert_eq!(h.t.input, "abc", "typing while reviewing goes to the input line");
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "ok"));
    assert!(matches!(h.t.state, State::Password { .. }));
    assert_eq!((h.t.input.as_str(), h.t.cursor), ("", 0));
}

// ---- Delegation: MU/TH/UR hands a task to the science officer ----

/// Ends persona request `req` with one `delegate` call.
pub(super) fn delegate(h: &mut H, req: u64, id: &str, task: &str) {
    tool_use(h, req, &[(id, "delegate", json!({"task": task}))]);
}

/// The record belongs to a delegation of the persona's call `call`.
fn in_delegation(r: &serde_json::Value, call: &str) -> bool {
    r["delegated"].as_str().and_then(|d| d.rsplit_once('#')).is_some_and(|(c, _)| c == call)
}

fn harness_report(mode: crate::config::DelegateReport) -> H {
    let mut h = harness();
    h.t.tech.delegate_report = mode;
    h
}

/// The messages of the last request sent.
fn last_messages(h: &H) -> Vec<crate::llm::Message> {
    h.sent.borrow().last().unwrap().1.messages.clone()
}

fn user_text(text: &str) -> crate::llm::Message {
    crate::llm::Message {
        role: crate::llm::Role::User,
        content: MessageContent::Text(text.into()),
    }
}

/// Persona request 1 delegates `d1` "check nginx"; the child (request 2) runs
/// `uptime` (allowed), then reports "Up 3 days." from request 3.
fn delegated_uptime(h: &mut H) {
    submit(h, "why is nginx down");
    delegate(h, 1, "d1", "check nginx");
    tool_use(h, 2, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.on_tool_done(2, "c1".into(), ok("up 3 days"));
    h.t.on_llm(3, StreamEvent::Text("Up 3 days.".into()));
    h.t.on_llm(3, done(Stop::End));
}

const UPTIME_RESULT: &str = "COMMANDS:\nSCIENCE OFFICER: uptime  [ALLOW]\nREPORT:\nUp 3 days.";

#[test]
fn delegate_spawns_child_with_task_only_window() {
    let mut h = harness_with(cfg(), |l| {
        l.append_user("[SHIP TIME X] ls", "ts", AgentId::Tech).unwrap();
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "Found.".into(),
            stop: "end_turn".into(),
            raw: None,
            lane: Lane::Tech,
        };
        l.append_assistant(a, "ts").unwrap();
    });
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Tech]);
    {
        let s = h.sent.borrow();
        let req = &s.last().unwrap().1;
        assert!(req.system.starts_with(TECH_PROMPT.lines().next().unwrap()), "{}", req.system);
        assert_eq!(req.messages, vec![user_text("check nginx")]);
        assert!(req.tools.iter().any(|t| t.name == "run"), "{:?}", req.tools);
        assert!(!req.tools.iter().any(|t| t.name == "delegate"), "{:?}", req.tools);
    }
    assert!(text(&mut h.t).contains("DELEGATING TO SCIENCE OFFICER"));
}

#[test]
fn delegate_child_run_condensed_and_relayed() {
    let mut h = harness();
    delegated_uptime(&mut h);
    h.tick(2000);
    let shown = text(&mut h.t);
    assert!(shown.contains("SCIENCE OFFICER: uptime  [ALLOW]"), "{shown}");
    for absent in ["RUN ", "REVIEW:", "EXIT", "Up 3 days.", "REPORTS:"] {
        assert!(!shown.contains(absent), "{absent}: {shown}");
    }
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Muthur));
    let r = last_results(&h);
    assert_eq!(
        (r.len(), r[0].id.as_str(), r[0].content.as_str(), r[0].is_error),
        (1, "d1", UPTIME_RESULT, false)
    );
    let recs = records(&h);
    let delegated: Vec<&serde_json::Value> = recs.iter().filter(|r| in_delegation(r, "d1")).collect();
    let kinds: Vec<&str> = delegated.iter().filter_map(|r| r["kind"].as_str()).filter(|k| *k != "epoch").collect();
    assert_eq!(kinds, ["user", "assistant", "tool", "assistant"], "{recs:#?}");
    assert!(delegated.iter().all(|r| r["agent"] == "tech"), "{delegated:#?}");
    // The persona's own records stay in its lane.
    let persona_tool = recs.iter().find(|r| r["kind"] == "tool" && r["agent"] == "muthur").unwrap();
    assert!(persona_tool.get("delegated").is_none(), "{persona_tool}");
    assert_eq!(persona_tool["results"][0]["content"], UPTIME_RESULT);
    // The persona's final answer is shown as usual.
    h.t.on_llm(4, StreamEvent::Text("NGINX UP.".into()));
    h.t.on_llm(4, done(Stop::End));
    h.tick(2000);
    assert!(text(&mut h.t).contains("NGINX UP."));
    assert!(status_row(&mut h).contains("READY FOR INQUIRY"));
}

#[test]
fn delegate_verbatim_prints_report() {
    let mut h = harness_report(crate::config::DelegateReport::Verbatim);
    delegated_uptime(&mut h);
    let rows = screen(&mut h.t, 61, 40);
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle}: {rows:#?}"));
    assert_eq!(at("SCIENCE OFFICER REPORTS:") + 1, at("Up 3 days."), "{rows:#?}");
    assert_eq!(last_results(&h)[0].content, UPTIME_RESULT);
    assert_eq!(records(&h).iter().find(|r| in_delegation(r, "d1")).unwrap()["report"], "verbatim");
}

/// The entries of the reopened log, as redisplay shows them.
fn redisplayed(h: &H) -> Vec<Entry> {
    redisplay(&h.reopen(), &cfg(), "SCIENCE OFFICER")
}

fn harness_texts(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| if let Entry::Harness(s) = e { Some(s.clone()) } else { None })
        .collect()
}

#[test]
fn redisplay_folds_delegation() {
    let mut h = harness();
    delegated_uptime(&mut h);
    h.tick(2000);
    h.t.on_llm(4, StreamEvent::Text("NGINX UP.".into()));
    h.t.on_llm(4, done(Stop::End));
    let e = redisplayed(&h);
    assert_eq!(
        harness_texts(&e),
        ["DELEGATING TO SCIENCE OFFICER", "SCIENCE OFFICER: uptime  [ALLOW]"],
        "{e:#?}"
    );
    let at = |want: &Entry| e.iter().position(|x| x == want).unwrap_or_else(|| panic!("{want:?}: {e:#?}"));
    assert!(at(&Entry::User("WHY IS NGINX DOWN".into())) < at(&Entry::Harness("DELEGATING TO SCIENCE OFFICER".into())));
    assert!(
        e.iter()
            .all(|x| !matches!(x, Entry::Note(n) if n.contains("DIRECT LINK") || n.contains("ACCESSING"))),
        "{e:#?}"
    );
}

#[test]
fn redisplay_verbatim_delegation() {
    let mut h = harness_report(crate::config::DelegateReport::Verbatim);
    delegated_uptime(&mut h);
    let e = redisplayed(&h);
    let want = [
        "DELEGATING TO SCIENCE OFFICER",
        "SCIENCE OFFICER: uptime  [ALLOW]",
        "SCIENCE OFFICER REPORTS:",
        "Up 3 days.",
    ];
    assert_eq!(harness_texts(&e), want, "{e:#?}");
}

#[test]
fn redisplay_orphan_delegation_hidden() {
    let h = harness_with(cfg(), |l| {
        exchange(l, "[SHIP TIME X] HI", "HELLO", "end_turn");
        l.append_delegation("d9", "check nginx", true, "ts").unwrap();
        let a = Assistant {
            provider: Provider::Anthropic,
            model: "m".into(),
            text: "Up.".into(),
            stop: "end_turn".into(),
            raw: None,
            lane: Lane::Delegated("d9".into()),
        };
        l.append_assistant(a, "ts").unwrap();
    });
    let e = redisplayed(&h);
    assert!(harness_texts(&e).is_empty(), "{e:#?}");
}

#[test]
fn delegate_child_password_prompt() {
    let mut h = harness();
    submit(&mut h, "restart nginx");
    delegate(&mut h, 1, "d1", "restart nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("systemctl restart nginx", true))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "operator asked"));
    let row = status_row(&mut h);
    assert!(row.contains("CLEARANCE REQUIRED -- systemctl restart nginx -- PASSWORD:"), "{row}");
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "hunter2");
    h.t.handle_key(&Key::Enter);
    assert_eq!(h.ran.borrow().len(), 1);
    assert_eq!(h.secrets.borrow()[0].as_ref().map(Secret::expose), Some("hunter2"));
    h.t.on_tool_done(2, "c1".into(), exit_outcome(0, 0));
    assert!(text(&mut h.t).contains("SCIENCE OFFICER: systemctl restart nginx  [ROOT, ALLOW]"));
    h.t.on_llm(3, StreamEvent::Text("Restarted.".into()));
    h.t.on_llm(3, done(Stop::End));
    let chat = std::fs::read_to_string(&h.path).unwrap();
    let audit = std::fs::read_to_string(&h.audit_path).unwrap();
    assert!(!chat.contains("hunter2") && !audit.contains("hunter2"));
}

#[test]
fn delegate_child_error_gives_no_response() {
    let mut h = harness();
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    let log = traced(|| h.t.on_llm(2, StreamEvent::Error(LlmError::SignalLost)));
    assert!(log.contains("WARN") && log.contains("d1#") && log.contains("SignalLost"), "{log}");
    assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Tech, AgentId::Muthur]);
    let r = last_results(&h);
    assert!(r[0].content.ends_with("NO RESPONSE FROM SCIENCE OFFICER"), "{}", r[0].content);
    assert!(r[0].is_error);
    assert_ne!(h.t.state, State::Ready, "the persona turn goes on");
    h.tick(2000);
    let shown = text(&mut h.t);
    assert!(!shown.contains("UNABLE TO COMPLY"), "{shown}");
    assert!(shown.contains("NO RESPONSE FROM SCIENCE OFFICER"), "{shown}");
    let recs = records(&h);
    let child_last = recs.iter().rfind(|r| in_delegation(r, "d1") && r["kind"] == "assistant").unwrap();
    assert_eq!(child_last["stop"], "error");
}

#[test]
fn delegate_tech_not_ready_gives_no_response() {
    let mut h = harness();
    h.t.tech.cfg.api_key = None;
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Muthur]);
    let r = last_results(&h);
    assert_eq!(r[0].content, "COMMANDS:\nNONE\nNO RESPONSE FROM SCIENCE OFFICER");
    assert!(r[0].is_error);
    assert!(!records(&h).iter().any(|r| r.get("delegated").is_some()), "no delegated exchange is logged");
    h.tick(2000);
    let shown = text(&mut h.t);
    assert!(shown.contains("NO RESPONSE FROM SCIENCE OFFICER") && !shown.contains("DELEGATING"), "{shown}");
    h.t.on_llm(2, StreamEvent::Text("NO ANSWER.".into()));
    h.t.on_llm(2, done(Stop::End));
    let e = redisplayed(&h);
    assert_eq!(harness_texts(&e), ["NO RESPONSE FROM SCIENCE OFFICER"], "{e:#?}");
}

const REFUSED: &str = "COMMANDS:\nNONE\nSCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947";

#[test]
fn delegate_refused_when_probe_fails() {
    for probe in [Probe::NotIsolated, Probe::AccountOffline] {
        let mut h = harness_tech(cfg(), tools_cfg(), true, probe, true, |_| {});
        submit(&mut h, "why is nginx down");
        delegate(&mut h, 1, "d1", "check nginx");
        assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Muthur], "{probe:?}: no child request");
        let r = last_results(&h);
        assert_eq!(r[0].content, REFUSED, "{probe:?}");
        assert!(r[0].is_error);
        assert!(!records(&h).iter().any(|r| r.get("delegated").is_some()), "{probe:?}: no delegation logged");
        h.tick(2000);
        let shown = text(&mut h.t);
        assert!(shown.contains("SCIENCE OFFICER UNAVAILABLE -- SPECIAL ORDER 947") && !shown.contains("DELEGATING"), "{shown}");
        h.t.on_llm(2, StreamEvent::Text("UNABLE.".into()));
        h.t.on_llm(2, done(Stop::End));
        assert!(matches!(h.t.state, State::Ready), "{:?}", h.t.state);
        let e = redisplayed(&h);
        assert_eq!(harness_texts(&e), ["SCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947"], "{e:#?}");
        assert!(!e.iter().any(|x| matches!(x, Entry::Note(_))), "{e:#?}");
    }
}

#[test]
fn redisplay_refusal_survives_label_change() {
    let mut h = harness_tech(cfg(), tools_cfg(), true, Probe::NotIsolated, true, |_| {});
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    h.t.on_llm(2, StreamEvent::Text("UNABLE.".into()));
    h.t.on_llm(2, done(Stop::End));
    let e = redisplay(&h.reopen(), &cfg(), "ASH");
    assert_eq!(harness_texts(&e), ["ASH UNAVAILABLE — SPECIAL ORDER 947"], "{e:#?}");
    assert!(!e.iter().any(|x| matches!(x, Entry::Note(_))), "{e:#?}");
}

#[test]
fn delegate_refusal_beats_not_ready() {
    let mut h = harness_tech(cfg(), tools_cfg(), true, Probe::NotIsolated, true, |_| {});
    h.t.tech.cfg.api_key = None;
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    assert_eq!(last_results(&h)[0].content, REFUSED);
}

#[test]
fn redisplay_refusal_does_not_pair_with_later_delegation() {
    let mut h = harness_tech(cfg(), tools_cfg(), true, Probe::NotIsolated, true, |_| {});
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    // Same inquiry, same call id, now delegated for real.
    h.t.tech.probe = Probe::Ready;
    delegate(&mut h, 2, "d1", "check nginx");
    tool_use(&mut h, 3, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(3, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.on_tool_done(3, "c1".into(), ok("up 3 days"));
    h.t.on_llm(4, StreamEvent::Text("Up 3 days.".into()));
    h.t.on_llm(4, done(Stop::End));
    h.tick(2000);
    h.t.on_llm(5, StreamEvent::Text("NGINX UP.".into()));
    h.t.on_llm(5, done(Stop::End));
    let e = redisplayed(&h);
    assert_eq!(
        harness_texts(&e),
        [
            "SCIENCE OFFICER UNAVAILABLE — SPECIAL ORDER 947",
            "DELEGATING TO SCIENCE OFFICER",
            "SCIENCE OFFICER: uptime  [ALLOW]"
        ],
        "{e:#?}"
    );
}

#[test]
fn redisplay_child_error_shows_no_response() {
    let mut h = harness_report(crate::config::DelegateReport::Verbatim);
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    h.t.on_llm(2, StreamEvent::Text("Partial".into()));
    h.t.on_llm(2, StreamEvent::Error(LlmError::SignalLost));
    h.t.on_llm(3, StreamEvent::Text("NO ANSWER.".into()));
    h.t.on_llm(3, done(Stop::End));
    let live: Vec<String> =
        h.t.transcript
            .iter()
            .filter_map(|e| if let Entry::Harness(s) = e { Some(s.clone()) } else { None })
            .collect();
    let want = ["DELEGATING TO SCIENCE OFFICER", "NO RESPONSE FROM SCIENCE OFFICER"];
    assert_eq!(live, want);
    let e = redisplayed(&h);
    assert_eq!(harness_texts(&e), want, "{e:#?}");
}

/// Persona request 1 delegates `id` "check nginx" (the child, request 2,
/// answers at once), then request 3 delegates `id` again: "check disk".
fn delegate_twice(h: &mut H, id: &str) {
    submit(h, "check everything");
    delegate(h, 1, id, "check nginx");
    h.t.on_llm(2, StreamEvent::Text("Nginx fine.".into()));
    h.t.on_llm(2, done(Stop::End));
    delegate(h, 3, id, "check disk");
}

#[test]
fn repeated_call_id_delegations_are_fresh() {
    let mut h = harness();
    delegated_uptime(&mut h);
    h.t.on_llm(4, StreamEvent::Text("NGINX UP.".into()));
    h.t.on_llm(4, done(Stop::End));
    submit(&mut h, "check the disk");
    delegate(&mut h, 5, "d1", "check disk");
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Tech));
    assert_eq!(last_messages(&h), vec![user_text("check disk")]);
}

#[test]
fn repeated_call_id_in_one_turn_is_fresh() {
    let mut h = harness();
    delegate_twice(&mut h, "d1");
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Tech));
    assert_eq!(last_messages(&h), vec![user_text("check disk")]);
}

#[test]
fn empty_call_id_delegation_is_fresh() {
    let mut h = harness();
    delegate_twice(&mut h, "");
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Tech));
    assert_eq!(last_messages(&h), vec![user_text("check disk")]);
}

/// One persona turn delegates `d1` twice: the first child runs `uptime`, the
/// second `df -h`; the persona then answers.
fn delegate_twice_with_commands(h: &mut H) {
    submit(h, "check everything");
    delegate(h, 1, "d1", "check nginx");
    tool_use(h, 2, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.on_tool_done(2, "c1".into(), ok("up 3 days"));
    h.t.on_llm(3, StreamEvent::Text("Up.".into()));
    h.t.on_llm(3, done(Stop::End));
    delegate(h, 4, "d1", "check disk");
    tool_use(h, 5, &[("c1", "run", run_call("df -h", false))]);
    h.t.on_review(5, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.on_tool_done(5, "c1".into(), ok("80%"));
    h.t.on_llm(6, StreamEvent::Text("Disk fine.".into()));
    h.t.on_llm(6, done(Stop::End));
    h.t.on_llm(7, StreamEvent::Text("ALL FINE.".into()));
    h.t.on_llm(7, done(Stop::End));
}

#[test]
fn redisplay_repeated_call_id_delegations_in_order() {
    let mut h = harness();
    delegate_twice_with_commands(&mut h);
    let e = redisplayed(&h);
    let want = [
        "DELEGATING TO SCIENCE OFFICER",
        "SCIENCE OFFICER: uptime  [ALLOW]",
        "DELEGATING TO SCIENCE OFFICER",
        "SCIENCE OFFICER: df -h  [ALLOW]",
    ];
    assert_eq!(harness_texts(&e), want, "{e:#?}");
}

#[test]
fn repeated_call_id_delegations_audit_distinct_delegated_by() {
    let mut h = harness();
    delegate_twice_with_commands(&mut h);
    let a = audit_records(&h);
    let by: Vec<&str> = a.iter().filter(|e| e["tool"] == "run").map(|e| e["delegated_by"].as_str().unwrap()).collect();
    assert_eq!(by.len(), 2, "{a:#?}");
    assert_ne!(by[0], by[1]);
    assert!(by.iter().all(|b| b.starts_with("d1#")), "{by:?}");
}

#[test]
fn redisplay_invalid_task_shows_refusal() {
    let mut h = harness();
    submit(&mut h, "check it");
    delegate(&mut h, 1, "d1", "   ");
    let live: Vec<String> =
        h.t.transcript
            .iter()
            .filter_map(|e| if let Entry::Note(s) = e { Some(s.clone()) } else { None })
            .collect();
    assert!(live.iter().any(|n| n.starts_with("ACCESS DENIED:")), "{live:?}");
    h.t.on_llm(2, StreamEvent::Text("CANNOT.".into()));
    h.t.on_llm(2, done(Stop::End));
    let e = redisplayed(&h);
    let notes: Vec<String> = e.iter().filter_map(|x| if let Entry::Note(s) = x { Some(s.clone()) } else { None }).collect();
    assert_eq!(notes, live, "{e:#?}");
}

#[test]
fn redisplay_refusal_does_not_take_a_later_same_id_delegation() {
    let mut h = harness();
    submit(&mut h, "check it");
    delegate(&mut h, 1, "d1", "   ");
    delegate(&mut h, 2, "d1", "check nginx");
    tool_use(&mut h, 3, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(3, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.on_tool_done(3, "c1".into(), ok("up 3 days"));
    h.t.on_llm(4, StreamEvent::Text("Up.".into()));
    h.t.on_llm(4, done(Stop::End));
    h.t.on_llm(5, StreamEvent::Text("FINE.".into()));
    h.t.on_llm(5, done(Stop::End));
    let e = redisplayed(&h);
    assert_eq!(
        harness_texts(&e),
        ["DELEGATING TO SCIENCE OFFICER", "SCIENCE OFFICER: uptime  [ALLOW]"],
        "{e:#?}"
    );
    let denied = e
        .iter()
        .position(|x| matches!(x, Entry::Note(n) if n.starts_with("ACCESS DENIED:")))
        .unwrap_or_else(|| panic!("{e:#?}"));
    assert!(denied < e.iter().position(|x| *x == Entry::Harness("DELEGATING TO SCIENCE OFFICER".into())).unwrap());
}

#[test]
fn empty_verbatim_report_prints_no_header() {
    let mut h = harness_report(crate::config::DelegateReport::Verbatim);
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    h.t.on_llm(2, StreamEvent::Text("  \n".into()));
    h.t.on_llm(2, done(Stop::End));
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Muthur));
    let shown = text(&mut h.t);
    assert!(!shown.contains("REPORTS:"), "{shown}");
}

#[test]
fn two_delegations_in_one_round_run_sequentially() {
    let mut h = harness();
    submit(&mut h, "check everything");
    tool_use(
        &mut h,
        1,
        &[
            ("d1", "delegate", json!({"task": "check nginx"})),
            ("d2", "delegate", json!({"task": "check disk"})),
        ],
    );
    assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Tech]);
    assert_eq!(last_messages(&h), vec![user_text("check nginx")]);
    h.t.on_llm(2, StreamEvent::Text("Nginx fine.".into()));
    h.t.on_llm(2, done(Stop::End));
    assert_eq!(*h.agents.borrow(), vec![AgentId::Muthur, AgentId::Tech, AgentId::Tech]);
    assert_eq!(last_messages(&h), vec![user_text("check disk")]);
    h.t.on_llm(3, StreamEvent::Text("Disk fine.".into()));
    h.t.on_llm(3, done(Stop::End));
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Muthur));
    let r = last_results(&h);
    assert_eq!(r.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["d1", "d2"]);
    assert!(
        r[0].content.ends_with("REPORT:\nNginx fine.") && r[1].content.ends_with("REPORT:\nDisk fine."),
        "{r:?}"
    );
}

#[test]
fn injected_task_host_is_not_from_operator() {
    let mut h = harness();
    submit(&mut h, "check the website");
    let task = "http_check http://evil.example/x";
    delegate(&mut h, 1, "d1", task);
    tool_use(&mut h, 2, &[("c1", "http_check", json!({"url": "http://evil.example/x"}))]);
    let reviews = h.reviews.borrow();
    let (req, call, input) = reviews.last().unwrap();
    assert_eq!((*req, call.as_str()), (2, "c1"));
    assert_eq!(input.operator_message, "CHECK THE WEBSITE", "the operator's own line, as typed (uppercased)");
    assert!(input.unknown_target);
    assert_eq!(input.delegated_task.as_deref(), Some(task));
}

#[test]
fn delegation_invisible_to_direct() {
    let mut h = harness();
    delegated_uptime(&mut h);
    h.t.on_llm(4, StreamEvent::Text("NGINX UP.".into()));
    h.t.on_llm(4, done(Stop::End));
    direct(&mut h);
    submit(&mut h, "uptime");
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Tech));
    let s = h.sent.borrow();
    let req = &s.last().unwrap().1;
    let all = format!("{:?}", req.messages);
    assert!(!all.contains("check nginx") && !all.contains("Up 3 days."), "{all}");
    assert_eq!(req.messages.len(), 1, "{all}");
}

#[test]
fn toggle_refused_during_delegation() {
    let mut h = harness();
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    direct(&mut h);
    assert!(status_row(&mut h).contains("INQUIRY IN PROGRESS"));
    assert_eq!(h.t.mode, Mode::Persona);
    tool_use(&mut h, 2, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "read-only"));
    h.t.handle_key(&Key::Ctrl('u'));
    direct(&mut h);
    assert!(status_row(&mut h).contains("INQUIRY IN PROGRESS"));
    assert_eq!(h.t.mode, Mode::Persona);
}

#[test]
fn delegate_status_word_executing() {
    let mut h = harness();
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("uptime", false))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "read-only"));
    assert_eq!(h.ran.borrow().len(), 1);
    let row = status_row(&mut h);
    assert!(row.trim_start_matches('│').trim_start().starts_with("EXECUTING"), "{row}");
}

#[test]
fn delegate_child_root_refused_when_audit_offline() {
    let mut h = harness_full(cfg(), tools_cfg(), false, |_| {});
    submit(&mut h, "restart nginx");
    delegate(&mut h, 1, "d1", "restart nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("id", true))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "operator asked"));
    assert!(!matches!(h.t.state, State::Password { .. }), "{:?}", h.t.state);
    assert!(h.ran.borrow().is_empty());
    // The M7 refusal note, condensed (it keeps its ROOT tag).
    let line = "SCIENCE OFFICER: id  [ROOT, DENIED: AUDIT LOG OFFLINE]";
    let shown = text(&mut h.t);
    assert!(shown.contains(line), "{shown}");
    h.t.on_llm(3, StreamEvent::Text("Could not restart.".into()));
    h.t.on_llm(3, done(Stop::End));
    let r = last_results(&h);
    assert!(r[0].content.starts_with(&format!("COMMANDS:\n{line}\nREPORT:")), "{}", r[0].content);
}

#[test]
fn delegate_audit_entries() {
    let mut h = harness();
    delegated_uptime(&mut h);
    let a = audit_records(&h);
    let run = a.iter().find(|e| e["tool"] == "run").unwrap_or_else(|| panic!("{a:#?}"));
    assert_eq!(run["agent"], "tech");
    assert!(run["delegated_by"].as_str().unwrap().starts_with("d1#"), "{run}");
    let del = a.iter().find(|e| e["tool"] == "delegate").unwrap_or_else(|| panic!("{a:#?}"));
    assert_eq!((&del["agent"], &del["decision"]), (&json!("muthur"), &json!("auto")));
    assert!(del["output"].as_str().unwrap().starts_with("COMMANDS:"), "{del}");
}

#[test]
fn ctrl_c_during_delegation_ends_inquiry() {
    let mut h = harness();
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    h.t.on_llm(2, StreamEvent::Text("Checking".into()));
    h.t.handle_key(&Key::Ctrl('c'));
    assert_eq!(h.t.state, State::Ready);
    assert!(h.t.child.is_none() && h.t.turn.is_none());
    let recs = records(&h);
    let child_last = recs.iter().rfind(|r| in_delegation(r, "d1")).unwrap();
    assert_eq!((&child_last["kind"], &child_last["stop"]), (&json!("assistant"), &json!("interrupted")));
    let persona_tool = recs.iter().rfind(|r| r["kind"] == "tool" && r["agent"] == "muthur").unwrap();
    assert_eq!(persona_tool["results"][0]["content"], "ABORTED BY OPERATOR");
    // Late events of the aborted child change nothing.
    h.t.on_llm(2, done(Stop::End));
    assert_eq!(h.sent.borrow().len(), 2);
    submit(&mut h, "status");
    assert_eq!(h.agents.borrow().last(), Some(&AgentId::Muthur));
}

#[test]
fn ctrl_c_at_child_password_aborts_everything() {
    let mut h = harness();
    submit(&mut h, "restart nginx");
    delegate(&mut h, 1, "d1", "restart nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("systemctl restart nginx", true))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "operator asked"));
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "abc");
    let State::Password { secret, .. } = &h.t.state else {
        panic!("{:?}", h.t.state)
    };
    assert_eq!(secret.chars(), 3);
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(h.t.secret.is_none());
    assert_eq!(h.t.state, State::Ready);
    assert!(h.ran.borrow().is_empty());
    let recs = records(&h);
    let child_tool = recs.iter().rfind(|r| r["kind"] == "tool" && in_delegation(r, "d1")).unwrap();
    assert_eq!(child_tool["results"][0]["content"], "ABORTED BY OPERATOR");
    let persona_tool = recs.iter().rfind(|r| r["kind"] == "tool" && r["agent"] == "muthur").unwrap();
    assert_eq!(persona_tool["results"][0]["content"], "ABORTED BY OPERATOR");
    let a = audit_records(&h);
    let del = a.iter().find(|e| e["tool"] == "delegate").unwrap_or_else(|| panic!("{a:#?}"));
    assert_eq!(del["decision"], "aborted");
    assert_eq!(h.sent.borrow().len(), 2);
    let chat = std::fs::read_to_string(&h.path).unwrap();
    assert!(!chat.contains("abc"));
}

#[test]
fn ctrl_c_running_root_in_delegation_orphan_audited() {
    let mut h = harness();
    submit(&mut h, "restart nginx");
    delegate(&mut h, 1, "d1", "restart nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("systemctl restart nginx", true))]);
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "operator asked"));
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "hunter2");
    h.t.handle_key(&Key::Enter);
    assert_eq!(h.ran.borrow().len(), 1);
    let flag = h.cancels.borrow()[0].clone();
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(flag.load(Ordering::SeqCst));
    assert_eq!(h.t.state, State::Ready);
    h.t.on_tool_done(2, "c1".into(), exit_outcome(0, 1));
    let a = audit_records(&h);
    let late = a.iter().rfind(|e| e["tool"] == "run").unwrap_or_else(|| panic!("{a:#?}"));
    assert_eq!(late["decision"], "confirmed");
    assert!(late["delegated_by"].as_str().unwrap().starts_with("d1#"), "{late}");
    let n = a.len();
    h.t.on_tool_done(2, "c1".into(), exit_outcome(0, 1));
    assert_eq!(audit_records(&h).len(), n);
    assert!(!std::fs::read_to_string(&h.audit_path).unwrap().contains("hunter2"));
}

#[test]
fn ctrl_c_while_child_streams() {
    let mut h = harness();
    submit(&mut h, "why is nginx down");
    delegate(&mut h, 1, "d1", "check nginx");
    h.t.on_llm(2, StreamEvent::Text("Checking".into()));
    h.t.handle_key(&Key::Ctrl('c'));
    let recs = records(&h);
    let i = recs.iter().rposition(|r| in_delegation(r, "d1") && r["kind"] == "assistant").unwrap();
    assert_eq!(recs[i]["stop"], "interrupted");
    let j = recs.iter().rposition(|r| r["kind"] == "tool" && r["agent"] == "muthur").unwrap();
    let k = recs.iter().rposition(|r| r["kind"] == "assistant" && r["agent"] == "muthur").unwrap();
    assert!(i < j && j < k, "{recs:#?}");
    assert_eq!(recs[k]["stop"], "interrupted");
    let rows = screen(&mut h.t, 61, 40);
    assert!(rows.iter().any(|r| r.contains("[INTERRUPTED]")), "{rows:#?}");
}

#[test]
fn ctrl_c_while_child_reviewing() {
    let mut h = harness();
    submit(&mut h, "check it");
    delegate(&mut h, 1, "d1", "check nginx");
    tool_use(&mut h, 2, &[("c1", "run", run_call("uptime", false))]);
    assert!(status_row(&mut h).contains("REVIEWING"));
    h.t.handle_key(&Key::Ctrl('c'));
    assert!(h.review_aborted.get());
    assert_eq!(h.t.state, State::Ready);
    let recs = records(&h);
    let child_tool = recs.iter().rfind(|r| r["kind"] == "tool" && in_delegation(r, "d1")).unwrap();
    assert_eq!(child_tool["results"][0]["content"], "ABORTED BY OPERATOR");
    // A verdict arriving after the abort does nothing.
    h.t.on_review(2, "c1".into(), review(Verdict::Allow, "ok"));
    assert!(h.ran.borrow().is_empty());
}

/// Without the `clearance` feature an accepted password opens nothing: the
/// next root call asks for it again.
#[cfg(all(feature = "agent", not(feature = "clearance")))]
#[test]
fn no_clearance_feature_asks_every_time() {
    let mut h = harness();
    raise_run(&mut h, "dmesg", true);
    h.t.on_review(1, "c1".into(), review(Verdict::Allow, "read-only"));
    assert!(matches!(h.t.state, State::Password { .. }), "{:?}", h.t.state);
    seen(&mut h);
    h.tick(1100);
    type_str(&mut h.t, "hunter2");
    h.t.handle_key(&Key::Enter);
    assert_eq!(h.ran.borrow().len(), 1);
    h.t.on_tool_done(1, "c1".into(), exit_outcome(0, 1));
    tool_use(&mut h, 2, &[("c2", "run", run_call("journalctl -k", true))]);
    h.t.on_review(2, "c2".into(), review(Verdict::Allow, "reads the kernel log"));
    let row = status_row(&mut h);
    assert!(matches!(h.t.state, State::Password { .. }), "{:?}", h.t.state);
    assert!(row.contains("PASSWORD:") && !row.contains("Y/N"), "{row}");
    assert_eq!(h.ran.borrow().len(), 1);
}
