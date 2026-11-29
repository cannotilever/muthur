//! Deterministic deny rules for agent shell commands, checked before review.

use regex::{Regex, RegexBuilder, escape};

pub struct DenyCtx {
    pub config_path: String,
    pub state_dir: String,
    pub exe: String,
    pub operator: String,
}

pub struct DenyRules {
    as_root: Regex,
    builtin: Vec<(&'static str, Vec<Regex>)>,
    extra: Vec<Regex>,
}

/// Command-word boundaries (the regex crate has no lookaround).
const B: &str = r#"(?:^|[\s;&|(`'"$/])"#;
const A: &str = r"(?:$|[\s;&|)])";

/// A command word's position: the start, or after a separator, optionally
/// behind a wrapper (`sudo`, `env`, …) and a directory. An argument such as
/// `getent passwd` or `/etc/passwd` is not in command position.
const CMD: &str = r#"(?:^|[;&|(`\n]|\$\()\s*(?:(?:sudo|doas|env|nohup|exec|command|xargs|time)\s+(?:-\S+\s+)*)*(?:[^\s;&|()`'"]*/)?"#;

/// `word` in command position, then one of `users` as a whole name later on
/// the line. User names may hold `.` and `-`, so `\b` is too loose.
fn word_then_user(words: &str, users: &str) -> String {
    format!(r"{CMD}(?:{words})(?:\s|\s.*[^\w.-])(?:{users})(?:$|[^\w.-])")
}

fn w(word: &str) -> String {
    format!("{B}(?:{word}){A}")
}

fn build(p: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(p).case_insensitive(true).build()
}

impl DenyRules {
    pub fn new(ctx: &DenyCtx, extra: &[String]) -> Result<DenyRules, String> {
        // An empty runtime value (unknown path or user) would match every
        // command, so its pattern is left out.
        let who = if ctx.operator.is_empty() {
            "muthur-agent".to_string()
        } else {
            format!("muthur-agent|{}", escape(&ctx.operator))
        };
        let mut control = vec![
            "/etc/sudoers".to_string(),
            r"(sysusers|tmpfiles)\.d/muthur-agent".to_string(),
            r"nftables\.d/muthur-agent".to_string(),
            "muthur-agent-nft".to_string(),
            word_then_user("usermod|gpasswd|passwd|userdel|chsh", &who),
            format!(r"{B}nft\W.*(flush|delete|muthur_agent)"),
        ];
        control.extend(
            [&ctx.config_path, &ctx.state_dir, &ctx.exe]
                .into_iter()
                .filter(|p| !p.is_empty())
                .map(|p| escape(p)),
        );
        let lockout = vec![
            format!("serial-getty@wy60.*{}", w("stop|mask|disable|kill")),
            format!("{}.*serial-getty@wy60", w("stop|mask|disable|kill")),
            r"99-wy60\.rules".to_string(),
            "/dev/wy60".to_string(),
            format!("serial-getty@ttyMUTHUR.*{}", w("stop|mask|disable|kill")),
            format!("{}.*serial-getty@ttyMUTHUR", w("stop|mask|disable|kill")),
            r"99-ttyMUTHUR\.rules".to_string(),
            "/dev/ttyMUTHUR".to_string(),
        ];
        let destructive = vec![
            format!(r#"{B}rm\s(?:[^;&|]*\s)?(?:-[a-z]*[rf][a-z]*|--recursive|--force)\s(?:[^;&|]*\s)?["']?/+\.?\*?["']?(?:$|[\s;&|])"#),
            "--no-preserve-root".to_string(),
            format!(r"{B}mkfs(\.\w+)?{A}"),
            format!("{}.*of=/dev/(sd|nvme|vd|mmcblk)", w("dd")),
            format!(r"{B}wipefs\s"),
            r":\(\)\s*\{".to_string(),
        ];
        let compile = |v: Vec<String>| -> Result<Vec<Regex>, String> { v.iter().map(|p| build(p).map_err(|e| e.to_string())).collect() };
        let mut extra_re = Vec::new();
        for (i, p) in extra.iter().enumerate() {
            extra_re.push(build(p).map_err(|e| format!("bad [agent] deny entry {} ({p:?}): {e}", i + 1))?);
        }
        Ok(DenyRules {
            as_root: build(&w("sudo|su|doas|pkexec|runuser")).map_err(|e| e.to_string())?,
            builtin: vec![
                ("CONTROL PLANE", compile(control)?),
                ("LOCKOUT", compile(lockout)?),
                ("DESTRUCTIVE", compile(destructive)?),
            ],
            extra: extra_re,
        })
    }

    /// Name of the first rule the command trips, if any.
    pub fn check(&self, command: &str, as_root: bool) -> Option<String> {
        if !as_root && self.as_root.is_match(command) {
            return Some("USE AS_ROOT".into());
        }
        for (name, res) in &self.builtin {
            if res.iter().any(|r| r.is_match(command)) {
                return Some((*name).into());
            }
        }
        self.extra.iter().position(|r| r.is_match(command)).map(|i| format!("CONFIG RULE {}", i + 1))
    }
}

/// The built-in rules for a typical operator, for tests elsewhere.
#[cfg(test)]
pub(crate) fn test_rules() -> DenyRules {
    DenyRules::new(&tests::ctx(), &[]).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn ctx() -> DenyCtx {
        DenyCtx {
            config_path: "/home/op/.config/muthur/config.toml".into(),
            state_dir: "/home/op/.local/state/muthur".into(),
            exe: "/home/op/.local/bin/muthur".into(),
            operator: "op".into(),
        }
    }

    #[test]
    fn deny_table() {
        let rules = DenyRules::new(&ctx(), &["^shutdown".to_string()]).unwrap();
        let rows: &[(&str, bool, Option<&str>)] = &[
            ("sudo ls", false, Some("USE AS_ROOT")),
            ("SUDO ls", false, Some("USE AS_ROOT")),
            ("sudo ls", true, None),
            ("ls | su -", false, Some("USE AS_ROOT")),
            ("echo pseudocode", false, None),
            ("cat sudoku.txt", false, None),
            ("cat /etc/sudoers.d/x", true, Some("CONTROL PLANE")),
            ("tail /home/op/.local/state/muthur/audit.jsonl", false, Some("CONTROL PLANE")),
            ("usermod -aG docker muthur-agent", true, Some("CONTROL PLANE")),
            ("/usr/sbin/usermod -L op", true, Some("CONTROL PLANE")),
            ("ls; passwd op", true, Some("CONTROL PLANE")),
            ("echo x | sudo chsh -s /bin/sh muthur-agent", true, Some("CONTROL PLANE")),
            ("getent passwd op", true, None),
            ("cat /etc/passwd | grep op", true, None),
            ("usermod -aG docker cooper", true, None),
            ("passwd op.backup", true, None),
            ("nft flush ruleset", true, Some("CONTROL PLANE")),
            ("systemctl stop muthur-agent-nft", true, Some("CONTROL PLANE")),
            ("rm /etc/systemd/system/muthur-agent-nft.service", true, Some("CONTROL PLANE")),
            ("systemctl stop serial-getty@wy60", true, Some("LOCKOUT")),
            ("systemctl status serial-getty@wy60", false, None),
            ("rm /etc/udev/rules.d/99-wy60.rules", true, Some("LOCKOUT")),
            ("systemctl stop serial-getty@ttyMUTHUR", true, Some("LOCKOUT")),
            ("systemctl mask serial-getty@ttyMUTHUR.service", true, Some("LOCKOUT")),
            ("systemctl status serial-getty@ttyMUTHUR", false, None),
            ("rm /etc/udev/rules.d/99-ttyMUTHUR.rules", true, Some("LOCKOUT")),
            ("stty -F /dev/ttyMUTHUR 9600", true, Some("LOCKOUT")),
            ("rm -rf /", true, Some("DESTRUCTIVE")),
            ("rm -rf / ", true, Some("DESTRUCTIVE")),
            ("rm -rf /*", true, Some("DESTRUCTIVE")),
            ("rm -rf /tmp/x", true, None),
            ("rm -fr /", true, Some("DESTRUCTIVE")),
            ("rm -r -f /", true, Some("DESTRUCTIVE")),
            ("rm --recursive --force /", true, Some("DESTRUCTIVE")),
            ("rm -rf //", true, Some("DESTRUCTIVE")),
            ("rm -rf \"/\"", true, Some("DESTRUCTIVE")),
            ("rm -rf x; ls /", true, None),
            ("rm -rf build && ls /", true, None),
            ("ls && sudo id", false, Some("USE AS_ROOT")),
            ("echo $(sudo id)", false, Some("USE AS_ROOT")),
            ("/usr/bin/sudo id", false, Some("USE AS_ROOT")),
            ("rm -rf /tmp/x/*", true, None),
            ("mkfs.ext4 /dev/sdb1", true, Some("DESTRUCTIVE")),
            ("dd if=x of=/dev/nvme0n1", true, Some("DESTRUCTIVE")),
            (":(){ :|:& };:", false, Some("DESTRUCTIVE")),
            ("shutdown -h now", true, Some("CONFIG RULE 1")),
            ("ls -la", false, None),
        ];
        for (cmd, root, want) in rows {
            assert_eq!(rules.check(cmd, *root).as_deref(), *want, "{cmd:?} as_root={root}");
        }
    }

    #[test]
    fn bad_extra_regex_is_error() {
        let e = DenyRules::new(&ctx(), &["(".into()]).err().unwrap();
        assert!(e.contains("deny"), "{e}");
    }

    #[test]
    fn empty_runtime_values_match_nothing() {
        let blank = DenyCtx {
            config_path: String::new(),
            state_dir: String::new(),
            exe: String::new(),
            operator: String::new(),
        };
        let rules = DenyRules::new(&blank, &[]).unwrap();
        for cmd in ["ls -la", "uptime", "usermod -aG docker alice"] {
            assert_eq!(rules.check(cmd, true), None, "{cmd:?}");
        }
        assert_eq!(rules.check("cat /etc/sudoers", true).as_deref(), Some("CONTROL PLANE"));
        assert_eq!(rules.check("usermod -L muthur-agent", true).as_deref(), Some("CONTROL PLANE"));
    }
}
