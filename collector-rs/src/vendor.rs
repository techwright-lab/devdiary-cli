//! Execution harness identity, independent of actor and control plane.
use crate::{Object, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Vendor {
    #[default]
    Claude,
    Codex,
}

impl Vendor {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            _ => Err("unsupported_vendor".into()),
        }
    }

    pub fn runtime(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn from_scope(scope: &Object) -> Result<Self> {
        match scope.get("runtime") {
            None => Ok(Self::Claude),
            Some(serde_json::Value::String(s)) if s == "claude-code" => Ok(Self::Claude),
            Some(serde_json::Value::String(s)) if s == "codex" => Ok(Self::Codex),
            _ => Err("unsupported_vendor".into()),
        }
    }
    /// The harness's name as a person knows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
    pub fn slug(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
    pub fn events(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &crate::claude::EVENTS,
            Self::Codex => &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PermissionRequest",
                "Stop",
                "SubagentStart",
                "SubagentStop",
                "SessionEnd",
                "Interrupt",
                "PostModelRequest",
            ],
        }
    }
    // Only these events may be absent from older registrations of this vendor.
    // Keep original hooks strict, and extend this list when adding a new event.
    pub fn added_later(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "PermissionRequest",
                "StopFailure",
                "PermissionDenied",
                "PostModelSwitch",
                "Notification",
                "UserPromptExpansion",
            ],
            Self::Codex => &["PostModelRequest"],
        }
    }
    /// How many events each release of the hook registered, oldest first. A
    /// plan of an older release names that many events, and `upgrade` and
    /// `uninstall` of this build must still read it.
    pub fn registered(self) -> &'static [usize] {
        match self {
            Self::Claude => &[9, 10, 13, 15],
            Self::Codex => &[10, 11],
        }
    }
    pub fn service(self) -> &'static str {
        match self {
            Self::Claude => crate::systemd::SERVICE,
            Self::Codex => "devdiary-codex-sync.service",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "me.devdiary.claude-sync",
            Self::Codex => "me.devdiary.codex-sync",
        }
    }
    pub fn timer(self) -> &'static str {
        match self {
            Self::Claude => crate::systemd::TIMER,
            Self::Codex => "devdiary-codex-sync.timer",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_registration_holds_every_event_and_the_oldest_none_added_later() {
        for vendor in [Vendor::Claude, Vendor::Codex] {
            let counts = vendor.registered();
            assert_eq!(counts.last(), Some(&vendor.events().len()));
            assert_eq!(
                counts[0],
                vendor.events().len() - vendor.added_later().len()
            );
            assert!(counts.is_sorted());
        }
    }

    #[test]
    fn each_harness_has_its_own_launchd_label() {
        assert_eq!(Vendor::Claude.label(), "me.devdiary.claude-sync");
        assert_eq!(Vendor::Codex.label(), "me.devdiary.codex-sync");
    }
}
