#![forbid(unsafe_code)]
#[cfg(not(unix))]
compile_error!("This experimental collector currently requires Unix private-file semantics");

mod callback;
pub mod checkout;
pub mod claude;
pub mod cli;
pub mod drops;
pub mod exit;
pub mod install;
pub mod launchd;
pub mod login;
mod machine;
pub mod orchestrators;
mod ordered;
mod outcomes;
pub mod outside;
pub mod pairing;
pub mod platform;
pub mod reflog;
pub mod scheduler;
pub mod store;
pub mod systemd;
pub mod ui;
pub mod vendor;
use chrono::{DateTime, Datelike, Utc};
use serde::de::{MapAccess, Visitor};
use serde_json::{Map, Value, json};
use std::fmt;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_INPUT: usize = 65536;
pub const MAX_HOOK_INPUT: usize = 16 * 1024 * 1024;
pub const MAX_WIRE: usize = 16384;
pub type Object = Map<String, Value>;

// macOS puts the temp folder under the `/var` symlink, which the
// symlink-ancestor rule refuses, so fixtures start from its canonical path.
#[cfg(test)]
pub(crate) fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap()
}

// Reject duplicate top-level keys before interpretation. Nested private values
// are discarded, never inspected or persisted; all accepted fields are scalars.
pub fn object(raw: &[u8]) -> Result<Object> {
    struct Unique;
    impl<'de> Visitor<'de> for Unique {
        type Value = Object;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("unique object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Object, A::Error> {
            let mut result = Object::new();
            while let Some((k, v)) = map.next_entry::<String, Value>()? {
                if result.insert(k, v).is_some() {
                    return Err(serde::de::Error::custom("duplicate"));
                }
            }
            Ok(result)
        }
    }
    let mut de = serde_json::Deserializer::from_slice(raw);
    let result = serde::Deserializer::deserialize_map(&mut de, Unique)?;
    de.end()?;
    Ok(result)
}

fn text<'a>(o: &'a Object, key: &str) -> Result<&'a str> {
    o.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| "invalid_metadata".into())
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_:./@+-".contains(&b))
}
fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}
fn repository(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://github.com/") else {
        return false;
    };
    let parts: Vec<_> = rest.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|p| !p.is_empty())
        && parts[0]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        && parts[1]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && !s.ends_with(".git")
        && !s.ends_with("/.")
        && !s.ends_with("/..")
        && token(s)
}
pub fn endpoint(s: &str) -> Result<()> {
    let u = reqwest::Url::parse(s)?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.path() != "/ingest/v1/observations"
        || u.host_str().is_none()
        || u.as_str() != s
        || !(u.scheme() == "https"
            || (u.scheme() == "http"
                && matches!(u.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
    {
        return Err("invalid_endpoint".into());
    }
    Ok(())
}
pub fn scope(raw: &[u8]) -> Result<Object> {
    if raw.len() > MAX_WIRE {
        return Err("scope_too_large".into());
    }
    let mut o = object(raw)?;
    let runtime = o.remove("runtime");
    if let Some(runtime) = &runtime {
        if !matches!(runtime.as_str(), Some("claude-code" | "codex")) {
            return Err("invalid_scope".into());
        }
        let mut validated = scope(&serde_json::to_vec(&o)?)?;
        validated.insert("runtime".into(), runtime.clone());
        return Ok(validated);
    }
    if o.contains_key("scope_kind") {
        return installation_scope(o);
    }
    let keys = [
        "endpoint",
        "collector_ref",
        "repository",
        "repository_ref",
        "installation_id",
    ];
    if o.len() != keys.len()
        || keys.iter().any(|k| !o.contains_key(*k))
        || !token(text(&o, "collector_ref")?)
        || !uuid(text(&o, "installation_id")?)
        || !repository(text(&o, "repository_ref")?)
        || !text(&o, "repository")?.starts_with('/')
        || text(&o, "repository")?.len() > 4096
    {
        return Err("invalid_scope".into());
    }
    endpoint(text(&o, "endpoint")?)?;
    Ok(o)
}
fn installation_scope(o: Object) -> Result<Object> {
    let keys = [
        "endpoint",
        "collector_ref",
        "installation_id",
        "scope_kind",
        "observation_schema_versions",
        "record_orchestrated_outside_repos",
    ];
    let versions = o.get("observation_schema_versions");
    if o.len() != keys.len()
        || keys.iter().any(|k| !o.contains_key(*k))
        || text(&o, "scope_kind")? != "installation"
        || !token(text(&o, "collector_ref")?)
        || !uuid(text(&o, "installation_id")?)
        || !o["record_orchestrated_outside_repos"].is_boolean()
        || !(versions == Some(&json!([1])) || versions == Some(&json!([1, 2])))
    {
        return Err("invalid_scope".into());
    }
    endpoint(text(&o, "endpoint")?)?;
    Ok(o)
}
pub fn installation(config: &Object) -> bool {
    config.contains_key("scope_kind")
}
pub fn wire_version(config: &Object) -> u64 {
    if config.get("observation_schema_versions") == Some(&json!([1, 2])) {
        2
    } else {
        1
    }
}
pub fn repository_ref(s: &str) -> bool {
    repository(s)
}
pub(crate) fn is_uuid(s: &str) -> bool {
    uuid(s)
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn is_sha(s: &str) -> bool {
    hex(s, 40)
}
// The server's rule for a short branch name: a token git itself would accept.
// The server reads a name that starts with `refs/` as a full ref, so a branch
// that git stores as `refs/heads/refs/x` has no short name the wire can carry.
pub(crate) fn branch_name(s: &str) -> bool {
    token(s)
        && !s.contains("..")
        && !s.starts_with(['-', '/'])
        && !s.starts_with("refs/")
        && !s.ends_with('/')
        && !s.ends_with(".lock")
}
/// The tools whose input names a file: Claude Code's, and Codex's patch tool.
pub(crate) fn file_tool(name: &str) -> bool {
    [
        "Edit",
        "MultiEdit",
        "Write",
        "Read",
        "NotebookEdit",
        "apply_patch",
    ]
    .contains(&name)
}
/// A file's path from the top of its repository. The server takes any text
/// without a control character; this build sends printable ASCII only, so the
/// frozen row stays ASCII.
pub(crate) fn repository_path(s: &str) -> bool {
    (1..=1024).contains(&s.len())
        && s.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'\\')
        && !s.starts_with('~')
        && s.split('/').all(|part| !["", ".", ".."].contains(&part))
}
pub(crate) fn declared_run_ref(s: &str) -> bool {
    s.strip_prefix("urn:devdiary:run:").is_some_and(uuid)
}
pub(crate) fn orchestrator_key(s: &str) -> bool {
    s != "none"
        && s.len() <= 64
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

const V1_FIELDS: [&str; 17] = [
    "schema_version",
    "observation_id",
    "installation_id",
    "runtime",
    "session_id",
    "event",
    "observed_at",
    "attribution_basis",
    "prompt_id",
    "turn_id",
    "tool_use_id",
    "agent_id",
    "agent_type",
    "model",
    "tool_name",
    "source",
    "reason",
];
const V2_FIELDS: [&str; 33] = [
    "repository_ref",
    "declared_run_ref",
    "orchestrator",
    "orchestrator_agent_ref",
    "orchestrator_run_ref",
    "orchestrator_task_ref",
    "commits",
    "overlap_count",
    "commit_gap",
    "branch",
    "head_sha",
    "checkout_key",
    "prompt_origin",
    "prompt_repeat",
    "permission_mode",
    "effort",
    "session_attended",
    "entrypoint",
    "duration_ms",
    "interrupted",
    "pushes",
    "stop_error",
    "from_model",
    "switch_source",
    "paths",
    "notification_type",
    "expansion_type",
    "command_name",
    "command_source",
    "command_kinds",
    "outcome_urls",
    "token_usage",
    "model_request_count",
];
// Every other wire value is a token.
const NOT_TOKENS: [&str; 13] = [
    "schema_version",
    "commits",
    "overlap_count",
    "prompt_repeat",
    "session_attended",
    "duration_ms",
    "interrupted",
    "pushes",
    "paths",
    "command_kinds",
    "outcome_urls",
    "token_usage",
    "model_request_count",
];
pub(crate) const MAX_DURATION_MS: u64 = 86_400_000;
/// The counts of `token_usage`, in the order the outbox keeps them.
pub(crate) const TOKEN_COUNTS: [&str; 6] = [
    "input",
    "cached_input",
    "cache_write_input",
    "output",
    "reasoning_output",
    "total",
];
pub(crate) const MAX_TOKENS: u64 = 1_000_000_000_000;
pub(crate) const MAX_MODEL_REQUESTS: u64 = 100_000;
const ORCHESTRATOR_REFS: [&str; 3] = [
    "orchestrator_agent_ref",
    "orchestrator_run_ref",
    "orchestrator_task_ref",
];

/// Local normalized Python-observer metadata, not raw vendor hooks. Unknown
/// identity only. Nulls are omitted exactly like Python's SQL projection.
pub fn freeze(raw: &[u8], config: &Object) -> Result<Vec<u8>> {
    if raw.len() > MAX_INPUT {
        return Err("input_too_large".into());
    }
    let input = object(raw)?;
    let version = wire_version(config);
    if config
        .get("runtime")
        .is_some_and(|r| input.get("runtime") != Some(r))
    {
        return Err("invalid_scope_or_identity".into());
    }
    let repository_matches = if installation(config) {
        !input.contains_key("repository")
    } else {
        input.get("repository") == config.get("repository")
    };
    if input.get("schema_version").and_then(Value::as_u64) != Some(version)
        || !repository_matches
        || input.get("installation_id") != config.get("installation_id")
        || input.get("attribution_basis").and_then(Value::as_str) != Some("unknown")
        || input.get("actor_ref").is_some_and(|v| !v.is_null())
    {
        return Err("invalid_scope_or_identity".into());
    }
    let extra: &[&str] = match (installation(config), version) {
        (false, _) => &[],
        (true, 1) => &V2_FIELDS[..1],
        (true, _) => &V2_FIELDS,
    };
    let mut out = Object::new();
    for field in V1_FIELDS.iter().chain(extra) {
        if let Some(v) = input.get(*field).filter(|v| !v.is_null()) {
            out.insert((*field).into(), v.clone());
        }
    }
    for field in [
        "observation_id",
        "installation_id",
        "runtime",
        "session_id",
        "event",
        "attribution_basis",
    ] {
        if !token(text(&out, field)?) {
            return Err("invalid_metadata".into());
        }
    }
    if !uuid(text(&out, "observation_id")?)
        || !matches!(text(&out, "runtime")?, "claude-code" | "codex")
    {
        return Err("invalid_metadata".into());
    }
    let n = out
        .get("observed_at")
        .filter(|v| v.is_number())
        .ok_or("invalid_timestamp")?;
    let micros = decimal_micros(&n.to_string())?;
    let time = DateTime::<Utc>::from_timestamp_micros(micros).ok_or("invalid_timestamp")?;
    // Python strftime's sub-1000 year padding varies by platform. This slice
    // refuses that historical range rather than freezing different wire bytes.
    if time.year() < 1000 {
        return Err("invalid_timestamp".into());
    }
    let timestamp = time.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    if timestamp.len() != 27 {
        return Err("invalid_timestamp".into());
    }
    out.insert("observed_at".into(), timestamp.into());
    if installation(config) {
        located(&out, config, version)?;
    } else {
        out.insert("repository_ref".into(), config["repository_ref"].clone());
    }
    if version == 2 {
        in_repository(&out)?;
        orchestrated(&out)?;
        captured(&out)?;
        checked_out(&out)?;
        prompted(&out)?;
        timed(&out)?;
        pushed(&out)?;
        ended_or_switched(&out)?;
        touched(&out)?;
        acted(&out)?;
        counted(&out)?;
        if out
            .get("declared_run_ref")
            .is_some_and(|v| !v.as_str().is_some_and(declared_run_ref))
        {
            return Err("invalid_declared_run".into());
        }
    }
    for (k, v) in &out {
        if !NOT_TOKENS.contains(&k.as_str()) && !v.as_str().is_some_and(token) {
            return Err("invalid_metadata".into());
        }
    }
    let bytes = serde_json::to_vec(&out)?; // sorted map; retained strings are ASCII
    if bytes.len() > MAX_WIRE {
        return Err("wire_too_large".into());
    }
    Ok(bytes)
}
// Two consents: an owner row is gated at capture, an orchestrated row by the saved opt-in.
fn located(out: &Object, config: &Object, version: u64) -> Result<()> {
    match out.get("repository_ref") {
        Some(r) if r.as_str().is_some_and(repository) => Ok(()),
        None if version == 2 && repo_less_allowed(out, config) => Ok(()),
        _ => Err("invalid_repository".into()),
    }
}
fn repo_less_allowed(out: &Object, config: &Object) -> bool {
    match out.get("orchestrator") {
        None => true,
        Some(key) if key == "unapproved" => false,
        Some(_) => config["record_orchestrated_outside_repos"] == json!(true),
    }
}
fn orchestrated(out: &Object) -> Result<()> {
    let named = out.get("orchestrator");
    if named.is_some_and(|key| !key.as_str().is_some_and(orchestrator_key)) {
        return Err("invalid_orchestrator".into());
    }
    for key in ORCHESTRATOR_REFS {
        if let Some(v) = out.get(key)
            && (named.is_none() || !v.as_str().is_some_and(uuid))
        {
            return Err("invalid_orchestrator".into());
        }
    }
    Ok(())
}
// SHAs are claimable only from one Bash bracket inside a known repository.
fn captured(out: &Object) -> Result<()> {
    let fields = ["commits", "overlap_count", "commit_gap"];
    if fields.iter().any(|k| out.contains_key(*k)) && !closes_bracket(out) {
        return Err("invalid_commits".into());
    }
    if out.contains_key("commits") && !out.contains_key("overlap_count") {
        return Err("invalid_commits".into());
    }
    if let Some(commits) = out.get("commits") {
        let valid = commits.as_array().is_some_and(|shas| {
            (1..=20).contains(&shas.len())
                && shas.iter().all(|sha| sha.as_str().is_some_and(is_sha))
        });
        if !valid || out.contains_key("commit_gap") {
            return Err("invalid_commits".into());
        }
    }
    if out
        .get("overlap_count")
        .is_some_and(|n| !n.as_u64().is_some_and(|n| n <= 64))
        || out
            .get("commit_gap")
            .is_some_and(|g| !matches!(g.as_str(), Some("reflog_rewritten" | "reflog_overflow")))
    {
        return Err("invalid_commits".into());
    }
    Ok(())
}

// A turn that an error ended names the error. A change of model names the
// model before it and what made the change. A notification names its kind,
// and an expanded prompt names the command that it ran.
fn ended_or_switched(out: &Object) -> Result<()> {
    let event = out.get("event").and_then(Value::as_str);
    let switched = ["from_model", "switch_source"];
    let expanded = ["expansion_type", "command_name", "command_source"];
    if (out.contains_key("stop_error") && event != Some("StopFailure"))
        || (switched.iter().any(|field| out.contains_key(*field))
            && event != Some("PostModelSwitch"))
        || (out.contains_key("notification_type") && event != Some("Notification"))
        || (expanded.iter().any(|field| out.contains_key(*field))
            && event != Some("UserPromptExpansion"))
    {
        return Err("invalid_event_facts".into());
    }
    Ok(())
}

// A file's path is claimable only from the row that closes a file tool's call
// inside a known repository.
fn touched(out: &Object) -> Result<()> {
    let Some(paths) = out.get("paths") else {
        return Ok(());
    };
    let closes = matches!(
        out.get("event").and_then(Value::as_str),
        Some("PostToolUse" | "PostToolUseFailure")
    ) && out
        .get("tool_name")
        .and_then(Value::as_str)
        .is_some_and(file_tool)
        && out.contains_key("repository_ref");
    let valid = paths.as_array().is_some_and(|paths| {
        (1..=8).contains(&paths.len())
            && paths.iter().enumerate().all(|(at, path)| {
                path.as_str().is_some_and(repository_path) && !paths[..at].contains(path)
            })
    });
    if !closes || !valid {
        return Err("invalid_paths".into());
    }
    Ok(())
}

// The kind of a command is claimable from the row that closes its Bash call.
// A URL is claimable only where the command ran to its end, and only beside a
// kind that makes or changes a pull request or an issue.
fn acted(out: &Object) -> Result<()> {
    let (kinds, urls) = (out.get("command_kinds"), out.get("outcome_urls"));
    if kinds.is_none() && urls.is_none() {
        return Ok(());
    }
    let event = out.get("event").and_then(Value::as_str);
    let closes = matches!(event, Some("PostToolUse" | "PostToolUseFailure"))
        && out.get("tool_name") == Some(&json!("Bash"));
    let listed = |list: &Value, rule: fn(&str) -> bool| {
        list.as_array().is_some_and(|list| {
            (1..=8).contains(&list.len())
                && list.iter().enumerate().all(|(at, entry)| {
                    entry.as_str().is_some_and(rule) && !list[..at].contains(entry)
                })
        })
    };
    let named = kinds.is_some_and(|kinds| listed(kinds, |kind| outcomes::KINDS.contains(&kind)));
    let acts = kinds.and_then(Value::as_array).is_some_and(|kinds| {
        kinds
            .iter()
            .filter_map(Value::as_str)
            .any(outcomes::acts_on_github)
    });
    let linked = urls.is_none_or(|urls| {
        acts && event == Some("PostToolUse") && listed(urls, outcomes::outcome_url)
    });
    if !closes || !named || !linked {
        return Err("invalid_outcomes".into());
    }
    Ok(())
}

// The tokens of a turn are claimable only from the row that ends the turn of
// a Codex session or of one of its subagents, with the number of model
// requests that the counts are the sum of.
fn counted(out: &Object) -> Result<()> {
    let (usage, requests) = (out.get("token_usage"), out.get("model_request_count"));
    if usage.is_none() && requests.is_none() {
        return Ok(());
    }
    let ends = matches!(
        out.get("event").and_then(Value::as_str),
        Some("Stop" | "SubagentStop")
    ) && out.get("runtime") == Some(&json!("codex"));
    let summed = usage.and_then(Value::as_object).is_some_and(|usage| {
        usage.len() == TOKEN_COUNTS.len()
            && TOKEN_COUNTS.iter().all(|count| {
                usage
                    .get(*count)
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n <= MAX_TOKENS)
            })
    });
    let requested = requests
        .and_then(Value::as_u64)
        .is_some_and(|n| (1..=MAX_MODEL_REQUESTS).contains(&n));
    if !ends || !summed || !requested {
        return Err("invalid_token_usage".into());
    }
    Ok(())
}

fn closes_bracket(out: &Object) -> bool {
    matches!(
        out.get("event").and_then(Value::as_str),
        Some("PostToolUse" | "PostToolUseFailure")
    ) && out.get("tool_name") == Some(&json!("Bash"))
        && out.contains_key("tool_use_id")
        && out.contains_key("repository_ref")
}

// A push is claimable where a commit is: from one Bash bracket inside a known
// repository. Each one names a remote branch and the commit it moved to.
fn pushed(out: &Object) -> Result<()> {
    let Some(pushes) = out.get("pushes") else {
        return Ok(());
    };
    let named = |push: &Value| {
        push.as_object().is_some_and(|push| {
            let text = |key| push.get(key).and_then(Value::as_str);
            push.len() == 2
                && text("branch").is_some_and(branch_name)
                && text("sha").is_some_and(is_sha)
        })
    };
    let valid = pushes.as_array().is_some_and(|pushes| {
        (1..=8).contains(&pushes.len())
            && pushes
                .iter()
                .enumerate()
                .all(|(at, push)| named(push) && !pushes[..at].contains(push))
    });
    if !valid || !closes_bracket(out) {
        return Err("invalid_pushes".into());
    }
    Ok(())
}

// A hint about the whole session rides on any row. A tool's own time rides
// only on the row that closes its call.
fn timed(out: &Object) -> Result<()> {
    let event = out.get("event").and_then(Value::as_str);
    let closes = matches!(event, Some("PostToolUse" | "PostToolUseFailure"));
    let duration = out.get("duration_ms");
    let interrupted = out.get("interrupted");
    if out.get("session_attended").is_some_and(|v| !v.is_boolean())
        || duration
            .is_some_and(|ms| !closes || !ms.as_u64().is_some_and(|ms| ms <= MAX_DURATION_MS))
        || interrupted.is_some_and(|v| event != Some("PostToolUseFailure") || !v.is_boolean())
    {
        return Err("invalid_session_facts".into());
    }
    Ok(())
}

// A row outside a repository holds the event, the time and the tool name: that
// is what the person agreed to. None of these facts rides on it.
const REPOSITORY_FACTS: [&str; 19] = [
    "prompt_origin",
    "prompt_repeat",
    "permission_mode",
    "effort",
    "session_attended",
    "entrypoint",
    "duration_ms",
    "interrupted",
    "stop_error",
    "from_model",
    "switch_source",
    "notification_type",
    "expansion_type",
    "command_name",
    "command_source",
    "command_kinds",
    "outcome_urls",
    "token_usage",
    "model_request_count",
];
fn in_repository(out: &Object) -> Result<()> {
    if !out.contains_key("repository_ref")
        && REPOSITORY_FACTS.iter().any(|fact| out.contains_key(*fact))
    {
        return Err("invalid_repository_facts".into());
    }
    Ok(())
}

// Only a prompt has an origin, and only a later prompt of one turn is a repeat.
fn prompted(out: &Object) -> Result<()> {
    let origin = out.get("prompt_origin");
    let repeat = out.get("prompt_repeat");
    if origin.is_none() && repeat.is_none() {
        return Ok(());
    }
    if out.get("event") != Some(&json!("UserPromptSubmit"))
        || origin.is_some_and(|origin| origin != "harness")
        || repeat.is_some_and(|n| !n.as_u64().is_some_and(|n| (2..=64).contains(&n)))
    {
        return Err("invalid_prompt_facts".into());
    }
    Ok(())
}

// A checkout's state is claimable only where a session or a turn starts or
// ends, inside a known repository.
fn checked_out(out: &Object) -> Result<()> {
    type Rule = fn(&str) -> bool;
    let rules: [(&str, Rule); 3] = [
        ("branch", branch_name),
        ("head_sha", is_sha),
        ("checkout_key", |s| hex(s, 64)),
    ];
    if !rules.iter().any(|(field, _)| out.contains_key(*field)) {
        return Ok(());
    }
    let boundary = matches!(
        out.get("event").and_then(Value::as_str),
        Some("SessionStart" | "UserPromptSubmit" | "Stop" | "StopFailure" | "SessionEnd")
    );
    let valid = rules.iter().all(|(field, rule)| {
        out.get(*field)
            .is_none_or(|value| value.as_str().is_some_and(rule))
    });
    if !boundary || !out.contains_key("repository_ref") || !valid {
        return Err("invalid_checkout_state".into());
    }
    Ok(())
}

// Input is serde_json's validated, round-trip numeric spelling, matching the
// Python reference's Decimal(str(number)), not binary float multiplication.
// Move the decimal point logically: never materialize exponent-sized integers
// or impose a fixed decimal scale. Only the bounded integer microseconds are
// accumulated; discarded digits decide exact half-even rounding.
fn decimal_micros(number: &str) -> Result<i64> {
    let negative = number.starts_with('-');
    let magnitude = number.strip_prefix('-').unwrap_or(number);
    let (coefficient, exponent) = match magnitude.split_once(['e', 'E']) {
        Some((coefficient, exponent)) => (coefficient, exponent.parse::<i32>()?),
        None => (magnitude, 0),
    };
    let whole = coefficient.find('.').unwrap_or(coefficient.len()) as i32;
    let digits: Vec<u8> = coefficient.bytes().filter(|b| *b != b'.').collect();
    let point = whole + exponent + 6;
    if point < 0 {
        return Ok(0);
    }
    // An i64 has at most 19 decimal digits. No accepted timestamp can be
    // larger; range rejection happens before loops proportional to exponent.
    if point > 19 {
        return Err("invalid_timestamp".into());
    }
    let point = point as usize;
    let mut micros = 0_u64;
    for i in 0..point {
        let digit = digits.get(i).copied().unwrap_or(b'0') - b'0';
        micros = micros
            .checked_mul(10)
            .and_then(|n| n.checked_add(u64::from(digit)))
            .ok_or("invalid_timestamp")?;
    }
    if let Some(&first) = digits.get(point) {
        let above_half =
            first > b'5' || (first == b'5' && digits[point + 1..].iter().any(|b| *b != b'0'));
        if above_half || (first == b'5' && micros % 2 == 1) {
            micros = micros.checked_add(1).ok_or("invalid_timestamp")?;
        }
    }
    let signed = if negative {
        -i128::from(micros)
    } else {
        i128::from(micros)
    };
    Ok(i64::try_from(signed)?)
}

pub fn receipt(raw: &[u8], payload: &[u8], collector: &str) -> Result<Object> {
    if raw.len() > MAX_WIRE {
        return Err("invalid_receipt".into());
    }
    let r = object(raw)?;
    let p = object(payload)?;
    if r.len() != 4
        || r.get("collector_ref").and_then(Value::as_str) != Some(collector)
        || r.get("observation_id") != p.get("observation_id")
        || r.get("installation_id") != p.get("installation_id")
        || !r
            .get("record_id")
            .and_then(Value::as_u64)
            .is_some_and(|id| id > 0)
    {
        return Err("invalid_receipt".into());
    }
    Ok(r)
}
