//! The clearance window: a fixed-length period during which root calls
//! reuse the operator's sudo password without asking again.

use crate::ops::AgentId;
use crate::ops::audit::{AuditEntry, Decision};
use crate::secret::{LockedSecret, Secret};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Expired,
    Revoked,
    Standby,
    AuthFailed,
}

impl CloseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            CloseReason::Expired => "expired",
            CloseReason::Revoked => "revoked",
            CloseReason::Standby => "standby",
            CloseReason::AuthFailed => "auth_failed",
        }
    }
}

// Deliberately no Debug: it holds the password.
pub struct Clearance {
    secret: LockedSecret,
    until: Instant,
    until_wall: String,
}

impl Clearance {
    pub fn open(secret: &Secret, submitted_at: Instant, secs: u32, until_wall: String) -> Self {
        Clearance {
            secret: LockedSecret::new(secret),
            until: submitted_at + Duration::from_secs(secs.into()),
            until_wall,
        }
    }

    pub fn is_open(&self, now: Instant) -> bool {
        now < self.until
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.until.saturating_duration_since(now)
    }

    /// A fresh copy, so the caller can wipe its own.
    pub fn secret(&self) -> Secret {
        self.secret.copy()
    }

    pub fn until_wall(&self) -> &str {
        &self.until_wall
    }
}

/// "CLEARANCE m:ss", rounded up to whole seconds.
pub fn countdown(remaining: Duration) -> String {
    let mut s = remaining.as_secs();
    if remaining.subsec_nanos() > 0 {
        s += 1;
    }
    format!("CLEARANCE {}:{:02}", s / 60, s % 60)
}

/// `now_rfc3339` plus `secs`; unparsable input comes back unchanged.
pub fn until_wall(now_rfc3339: &str, secs: u32) -> String {
    match chrono::DateTime::parse_from_rfc3339(now_rfc3339) {
        Ok(t) => (t + chrono::Duration::seconds(secs.into())).to_rfc3339(),
        Err(_) => now_rfc3339.to_string(),
    }
}

fn entry(args: serde_json::Value, decision: Decision) -> AuditEntry {
    let mut e = AuditEntry::new("clearance", args, decision);
    e.as_root = true;
    e.agent = Some(AgentId::Tech);
    e
}

pub fn opened_entry(secs: u32, until_wall: &str) -> AuditEntry {
    entry(json!({"event":"opened","secs":secs,"until":until_wall}), Decision::Confirmed)
}

pub fn closed_entry(reason: CloseReason, until_wall: &str) -> AuditEntry {
    entry(json!({"event":"closed","reason":reason.as_str(),"until":until_wall}), Decision::Auto)
}

/// Keep the password out of core dumps and ptrace. Failure is logged, never fatal.
pub fn harden_process() {
    if let Err(e) = nix::sys::prctl::set_dumpable(false) {
        tracing::warn!("could not disable core dumps: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::AgentId;
    use crate::ops::audit::Decision;
    use crate::secret::Secret;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn secret(s: &str) -> Secret {
        let mut x = Secret::new();
        s.chars().for_each(|c| x.push(c));
        x
    }

    #[test]
    fn countdown_rounds_up() {
        assert_eq!(countdown(Duration::from_secs(300)), "CLEARANCE 5:00");
        assert_eq!(countdown(Duration::from_secs_f64(251.2)), "CLEARANCE 4:12");
        assert_eq!(countdown(Duration::from_secs_f64(0.4)), "CLEARANCE 0:01");
        assert_eq!(countdown(Duration::ZERO), "CLEARANCE 0:00");
    }

    #[test]
    fn window_is_fixed() {
        let t0 = Instant::now();
        let c = Clearance::open(&secret("x"), t0, 300, "w".into());
        assert!(c.is_open(t0 + Duration::from_secs_f64(299.999)));
        assert!(!c.is_open(t0 + Duration::from_secs(300)));
        assert_eq!(c.remaining(t0 + Duration::from_secs(400)), Duration::ZERO);
    }

    #[test]
    fn secret_copy_matches() {
        let c = Clearance::open(&secret("hunter2"), Instant::now(), 300, "w".into());
        assert_eq!(c.secret().expose(), "hunter2");
        assert_eq!(c.until_wall(), "w");
        let l = crate::secret::LockedSecret::new(&secret("hunter2"));
        assert!(!format!("{:?}", l).contains("hunter2"));
    }

    #[test]
    fn until_wall_adds_secs() {
        assert_eq!(until_wall("2026-12-09T10:00:00+00:00", 300), "2026-12-09T10:05:00+00:00");
        assert_eq!(until_wall("garbage", 300), "garbage");
    }

    #[test]
    fn entries_shape() {
        let e = opened_entry(300, "u");
        assert_eq!(e.tool, "clearance");
        assert!(e.as_root);
        assert_eq!(e.agent, Some(AgentId::Tech));
        assert_eq!(e.argv, None);
        assert_eq!(e.decision, Decision::Confirmed);
        assert_eq!(e.args, json!({"event":"opened","secs":300,"until":"u"}));
        let e = closed_entry(CloseReason::Standby, "u");
        assert_eq!(e.decision, Decision::Auto);
        assert_eq!(e.args, json!({"event":"closed","reason":"standby","until":"u"}));
        assert_eq!(CloseReason::AuthFailed.as_str(), "auth_failed");
    }
}
