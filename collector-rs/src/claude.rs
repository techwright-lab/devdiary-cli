//! Consented command hooks selected by immutable harness scope.
//! The module name remains compatible with the original Claude control API.
//! Raw input is never persisted or logged.
//! Registration uses an atomic settings replacement and a private hash-only
//! receipt binding the validated plan. Crashes leave all hooks or none installed.
use crate::{
    MAX_HOOK_INPUT, Object, Result,
    checkout::{self, Checkout},
    drops,
    exit::Refusal,
    object,
    orchestrators::{self, Declared},
    ordered::{self, Json},
    outcomes,
    reflog::{self, Appended},
    store::{
        Bracket, CHECKOUT_STATE, DECLARED_RUN, FINGERPRINT, OUTCOMES, PATHS, PROMPT_FACTS, PUSHES,
        SESSION_MODE, SETTINGS_LOCK, Store, TOKEN_USAGE, TOOL_TIMING, Tokens, Turn, create_private,
        owner_writable, private,
    },
    text, token,
    vendor::Vendor,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const EVENTS: [&str; 15] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "SessionEnd",
    "StopFailure",
    "PermissionDenied",
    "PostModelSwitch",
    "Notification",
    "UserPromptExpansion",
];
const MAX_PLAN: usize = 65536;
const DECLARED_RUN_ENV: &str = "DEVDIARY_RUN_REF";
/// Sessions with this prefix exercise the installed hook end to end but are
/// recorded only in a local table that sync never reads.
pub const SELF_TEST: &str = "devdiary-selftest-";

fn read(path: &Path) -> Result<Vec<u8>> {
    private(path, false)?;
    bounded(path)
}
fn read_settings(path: &Path) -> Result<Vec<u8>> {
    owner_writable(path.parent().ok_or("invalid_path")?, true)?;
    owner_writable(path, false)?;
    bounded(path)
}
fn bounded(path: &Path) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    File::open(path)?
        .take((MAX_PLAN + 1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_PLAN {
        return Err("file_too_large".into());
    }
    Ok(raw)
}
fn hash(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn fingerprint(m: &fs::Metadata, sha: &str) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}:{sha}",
        m.dev(),
        m.ino(),
        m.size(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}
fn executable(path: &Path) -> Result<(String, String)> {
    private(path, false)?;
    let mut f = File::open(path)?;
    let m = f.metadata()?;
    if m.mode() & 0o100 == 0 || m.len() > 128 * 1024 * 1024 {
        return Err("untrusted_executable".into());
    }
    // This build's native format, not an interpreter or package-manager shim.
    let mut magic = [0; 4];
    f.read_exact(&mut magic)?;
    if !crate::platform::native_format(std::env::consts::OS, magic) {
        return Err("native_executable_required".into());
    }
    let mut digest = Sha256::new();
    digest.update(magic);
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    let sha = format!("{:x}", digest.finalize());
    Ok((fingerprint(&m, &sha), sha))
}
fn fingerprint_file(state: &Path, write: bool) -> Result<File> {
    private(state, true)?;
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .create(write)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(state.join(FINGERPRINT))?;
    let m = file.metadata()?;
    if m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
        || !m.is_file()
    {
        return Err("private_state_required".into());
    }
    Ok(file)
}
fn verify_executable(p: &Object, state: &Path) -> Result<()> {
    let (current, sha) = executable(Path::new(text(p, "executable")?))?;
    if sha != text(p, "executable_sha256")? {
        return Err("executable_changed".into());
    }
    remember(state, &current)
}
fn remember(state: &Path, fingerprint: &str) -> Result<()> {
    let mut file = fingerprint_file(state, true)?;
    file.write_all(fingerprint.as_bytes())?;
    file.set_len(fingerprint.len() as u64)?;
    Ok(())
}
// The syncing binary is normally the registered one, so hashing it here keeps
// the full hash out of the next hook's deadline. Any other binary's stat
// fingerprint never matches the registered path and the hook re-hashes.
pub(crate) fn rehash(state: &Path) -> Result<()> {
    match executable(&std::env::current_exe()?) {
        Ok((current, _)) => remember(state, &current),
        Err(_) => match fs::remove_file(state.join(FINGERPRINT)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
    }
}
// A matching stat fingerprint stands in for the full hash; any replacement,
// write or chmod changes ino, size, mtime or ctime and forces a re-hash.
fn trusted_executable(p: &Object, state: &Path) -> Result<()> {
    let path = Path::new(text(p, "executable")?);
    private(path, false)?;
    let current = fingerprint(&fs::metadata(path)?, text(p, "executable_sha256")?);
    let mut recorded = Vec::new();
    let read =
        fingerprint_file(state, false).and_then(|f| Ok(f.take(512).read_to_end(&mut recorded)?));
    if read.is_ok() && recorded == current.as_bytes() {
        return Ok(());
    }
    verify_executable(p, state)
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}
#[cfg(test)]
fn entry(plan: &Path, exe: &str) -> Result<Value> {
    entry_for(plan, exe, Vendor::Claude)
}
fn entry_for(plan: &Path, exe: &str, vendor: Vendor) -> Result<Value> {
    Ok(
        json!({"hooks": [{"type": "command", "command": format!("{} hook {} {} >/dev/null 2>&1 || :", quote(exe), vendor.slug(), quote(plan.to_str().ok_or("invalid_path")?)), "timeout": 2}]}),
    )
}
fn lock(state: &Path, shared: bool) -> Result<File> {
    private(state, true)?;
    let file = create_private(&state.join(SETTINGS_LOCK))?;
    rustix::fs::flock(
        &file,
        if shared {
            rustix::fs::FlockOperation::NonBlockingLockShared
        } else {
            rustix::fs::FlockOperation::NonBlockingLockExclusive
        },
    )?;
    Ok(file)
}
// Settings are rewritten, unlike discarded hook payloads. Refuse duplicate
// keys at every depth rather than silently deleting unrelated customer data.
pub(crate) struct UniqueKeys;
impl<'de> serde::Deserialize<'de> for UniqueKeys {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Check;
        impl<'de> serde::de::Visitor<'de> for Check {
            type Value = UniqueKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("unique JSON keys")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<UniqueKeys, A::Error> {
                let mut keys = std::collections::HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !keys.insert(key) {
                        return Err(serde::de::Error::custom("duplicate_key"));
                    }
                    map.next_value::<UniqueKeys>()?;
                }
                Ok(UniqueKeys)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<UniqueKeys, A::Error> {
                while seq.next_element::<UniqueKeys>()?.is_some() {}
                Ok(UniqueKeys)
            }
            fn visit_bool<E: serde::de::Error>(
                self,
                _: bool,
            ) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<UniqueKeys, E> {
                Ok(UniqueKeys)
            }
        }
        de.deserialize_any(Check)
    }
}
fn settings(path: &Path) -> Result<(Vec<u8>, Object)> {
    let raw = read_settings(path)?;
    serde_json::from_slice::<UniqueKeys>(&raw)?;
    let doc = object(&raw)?;
    if doc.get("hooks").is_some_and(|v| !v.is_object()) {
        return Err("invalid_hooks".into());
    }
    if let Some(hooks) = doc.get("hooks").and_then(Value::as_object) {
        for event in EVENTS.iter().copied().chain(["Interrupt"]) {
            if hooks.get(event).is_some_and(|v| !v.is_array()) {
                return Err("invalid_hooks".into());
            }
        }
    }
    Ok((raw, doc))
}
fn vendor(p: &Object) -> Result<Vendor> {
    Vendor::from_scope(
        p.get("scope")
            .and_then(Value::as_object)
            .ok_or("invalid_scope")?,
    )
}
fn owned_plan(doc: &Object, p: &Object) -> Result<()> {
    let vendor = vendor(p)?;
    let expected = &p["entry"];
    let file = || Path::new(p.get("settings").and_then(Value::as_str).unwrap_or(""));
    for &event in vendor.events() {
        let hook = doc.get("hooks").and_then(|v| v.get(event));
        if hook.is_none() && vendor.added_later().contains(&event) {
            continue;
        }
        let items = hook.and_then(Value::as_array).ok_or_else(|| {
            Refusal::with(
                "owned_entry_missing",
                file(),
                format!("the {event} hooks that held the DevDiary entry are gone"),
            )
        })?;
        let count = items.iter().filter(|e| *e == expected).count();
        if count != 1 && !(count == 0 && vendor.added_later().contains(&event)) {
            let what = match count {
                0 => format!("the DevDiary entry for {event} was edited or removed"),
                n => format!("the DevDiary entry for {event} appears {n} times"),
            };
            return Err(Refusal::with("owned_entry_changed", file(), what));
        }
    }
    Ok(())
}
fn replace(path: &Path, bytes: &[u8], expected: &[u8]) -> Result<()> {
    let mode = fs::metadata(path)?.mode() & 0o755;
    atomic_replace(path, bytes, Some(expected), mode, read_settings)
}
fn atomic_replace(
    path: &Path,
    bytes: &[u8],
    expected: Option<&[u8]>,
    mode: u32,
    current: fn(&Path) -> Result<Vec<u8>>,
) -> Result<()> {
    if bytes.len() > MAX_PLAN {
        return Err("settings_too_large".into());
    }
    let parent = path.parent().ok_or("invalid_path")?;
    let temporary = parent.join(format!(".devdiary-{}.tmp", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if let Some(expected) = expected {
            if current(path)? != expected {
                return Err("settings_changed_replan".into());
            }
            fs::rename(&temporary, path)?;
        } else {
            // Atomic create without clobbering a concurrently-created receipt.
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &temporary,
                rustix::fs::CWD,
                path,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
        }
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(&temporary);
    result
}

/// Plan contains hashes/scope and ownership only, never a settings backup (which
/// could contain provider secrets). Removal restores the layout `ordered` keeps.
/// With `agreed`, settings whose SHA-256 differs give `stale_plan` before any write.
pub fn plan_for(
    state: &Path,
    settings_path: &Path,
    plan_path: &Path,
    exe: &Path,
    agreed: Option<&str>,
) -> Result<()> {
    private(plan_path.parent().ok_or("invalid_path")?, true)?;
    if !plan_path.is_absolute() || plan_path.exists() {
        return Err("new_absolute_plan_required".into());
    }
    if plan_path.starts_with(state)
        || settings_path.starts_with(state)
        || manifest_path(plan_path) == settings_path
    {
        return Err("separate_registration_paths_required".into());
    }
    let _lock = lock(state, false)?;
    let (raw, doc) = registrable(settings_path)?;
    if agreed.is_some_and(|digest| digest != hash(&raw)) {
        return Err(Refusal::about("stale_plan", settings_path));
    }
    let store = Store::open(state, None)?;
    if !crate::installation(&store.config) {
        let repo = Path::new(text(&store.config, "repository")?);
        if !repo.is_dir() || fs::canonicalize(repo)? != repo {
            return Err("canonical_repository_required".into());
        }
    }
    let (current, digest) = executable(exe)?;
    let vendor = Vendor::from_scope(&store.config)?;
    if vendor == Vendor::Codex && settings_path.extension().is_some_and(|e| e == "toml") {
        return Err(Refusal::about("codex_hooks_json_required", settings_path));
    }
    let expected = entry_for(plan_path, exe.to_str().ok_or("invalid_path")?, vendor)?;
    let absent: Vec<_> = vendor
        .events()
        .iter()
        .filter(|e| doc.get("hooks").and_then(|h| h.get(**e)).is_none())
        .collect();
    let plan = json!({"version": 1, "state": state, "settings": settings_path, "plan": plan_path,
        "scope": store.config, "executable": exe, "executable_sha256": digest,
        "settings_sha256": hash(&raw), "entry": expected, "absent_events": absent,
        "absent_hooks": !doc.contains_key("hooks")});
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(plan_path)?;
    file.write_all(&serde_json::to_vec_pretty(&plan)?)?;
    file.sync_all()?;
    File::open(plan_path.parent().ok_or("invalid_path")?)?.sync_all()?;
    remember(state, &current)
}
fn registrable(settings_path: &Path) -> Result<(Vec<u8>, Object)> {
    let (raw, doc) = settings(settings_path)?;
    refusal(
        settings_path,
        &raw,
        "that no install on this machine recorded",
    )?;
    Ok((raw, doc))
}
/// `which` says which DevDiary entries the refusal is about, after their count.
fn refusal(settings_path: &Path, raw: &[u8], which: &str) -> Result<()> {
    if String::from_utf8_lossy(raw).contains("observer_hook") {
        return Err(Refusal::about("python_observer_registered", settings_path));
    }
    let text = String::from_utf8_lossy(raw);
    // devdiary-collector wrote these; its install must be removed by its own binary.
    if text.contains(" claude-hook ") || text.contains(" codex-hook ") {
        return Err(Refusal::about("old_collector_registered", settings_path));
    }
    // Do not stack registrations or silently take over another adapter.
    let held = text.matches(" hook claude ").count() + text.matches(" hook codex ").count();
    if held > 0 {
        return Err(Refusal::with(
            "already_registered",
            settings_path,
            format!("{} {which}", entries_named(held)),
        ));
    }
    Ok(())
}
/// "1 DevDiary hook entry", "2 DevDiary hook entries".
pub fn entries_named(n: usize) -> String {
    format!(
        "{n} DevDiary hook {}",
        if n == 1 { "entry" } else { "entries" }
    )
}

/// A DevDiary hook entry in a settings file: the event it is under, its
/// command, and the binary and plan that command runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub event: String,
    pub command: String,
    pub executable: PathBuf,
    pub plan: PathBuf,
}
impl Entry {
    /// Its binary or its plan is gone, so it records nothing. A deleted
    /// temporary folder or data root leaves these behind.
    pub fn stale(&self) -> bool {
        !self.executable.exists() || !self.plan.exists()
    }
    /// The entry as `d` shows it.
    pub fn line(&self) -> String {
        format!("{}: {}", self.event, self.command)
    }
}
const QUIET: &str = " >/dev/null 2>&1 || :";
/// The word `quote` wrote at the start of `s`, and what follows it.
fn unquote(s: &str) -> Option<(String, &str)> {
    let mut rest = s.strip_prefix('\'')?;
    let mut word = String::new();
    loop {
        let end = rest.find('\'')?;
        word.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix("\"'\"'") {
            Some(more) => {
                word.push('\'');
                rest = more;
            }
            None => return Some((word, rest)),
        }
    }
}
/// The binary and plan of a command exactly as `entry_for` writes it, for
/// either harness. Every release since the `devdiary` binary writes this shape.
fn devdiary_command(command: &str) -> Option<(PathBuf, PathBuf)> {
    let (exe, rest) = unquote(command)?;
    let rest = [Vendor::Claude, Vendor::Codex]
        .iter()
        .find_map(|v| rest.strip_prefix(format!(" hook {} ", v.slug()).as_str()))?;
    let (plan, rest) = unquote(rest)?;
    (rest == QUIET).then(|| (exe.into(), plan.into()))
}
/// The hook commands of one `hooks.<event>` list item.
fn commands(item: &Value) -> impl Iterator<Item = &str> {
    item.get("hooks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|hook| hook.get("command").and_then(Value::as_str))
}
/// Every DevDiary entry in the settings, in the order of the hook events.
fn entries_in(doc: &Object) -> Vec<Entry> {
    let mut found = Vec::new();
    for (event, items) in doc
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        for item in items.as_array().into_iter().flatten() {
            for command in commands(item) {
                if let Some((executable, plan)) = devdiary_command(command) {
                    found.push(Entry {
                        event: event.clone(),
                        command: command.into(),
                        executable,
                        plan,
                    });
                }
            }
        }
    }
    let order = |e: &Entry| {
        EVENTS
            .iter()
            .chain(&["Interrupt"])
            .position(|known| *known == e.event)
            .unwrap_or(usize::MAX)
    };
    found.sort_by_key(order);
    found
}
/// The DevDiary entries in a settings file.
pub fn devdiary_entries(settings_path: &Path) -> Result<Vec<Entry>> {
    Ok(entries_in(&settings(settings_path)?.1))
}
/// How many stale entries a settings file holds besides those of `own`, the
/// plan an install record names. Unreadable settings count none: doctor
/// reports them on their own.
pub fn stale_entries(settings_path: &Path, own: Option<&Path>) -> usize {
    devdiary_entries(settings_path).map_or(0, |entries| {
        entries
            .iter()
            .filter(|e| e.stale() && Some(e.plan.as_path()) != own)
            .count()
    })
}
/// `raw` without the hooks whose command `gone` picks. A list item left with
/// no hook goes, and so does an event left with no item. Lists that were
/// already empty stay.
fn without_commands(raw: &[u8], gone: &dyn Fn(&str) -> bool) -> Result<Vec<u8>> {
    fn command(hook: &Json) -> Option<&str> {
        match hook {
            Json::Object(fields) => fields.iter().find_map(|(k, v)| match v {
                Json::String(s) if k == "command" => Some(s.as_str()),
                _ => None,
            }),
            _ => None,
        }
    }
    let mut ordered = ordered::parse(raw)?;
    if let Some(Json::Object(events)) = ordered.get_mut("hooks") {
        events.retain_mut(|(_, items)| {
            let Json::Array(items) = items else {
                return true;
            };
            let before = items.len();
            items.retain_mut(|item| {
                let Some(Json::Array(hooks)) = item.get_mut("hooks") else {
                    return true;
                };
                let had = hooks.len();
                hooks.retain(|hook| !command(hook).is_some_and(gone));
                !(hooks.is_empty() && hooks.len() < had)
            });
            !(items.is_empty() && items.len() < before)
        });
    }
    ordered::render(&ordered, raw)
}
/// Where setup keeps the settings as they were before it removed stale
/// entries. Unlike `backup`, the copy stays: the person may want an entry back.
fn stale_copy(settings_path: &Path) -> Result<PathBuf> {
    let at = chrono::DateTime::from_timestamp(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64,
        0,
    )
    .ok_or("invalid_time")?;
    let mut name = settings_path.as_os_str().to_os_string();
    name.push(format!(".devdiary-stale-{}", at.format("%Y%m%dT%H%M%SZ")));
    Ok(name.into())
}
/// Removes the stale entries the person agreed to remove, after it copies the
/// settings beside them. It refuses with `stale_plan`, and writes nothing,
/// when the file is not the one checked or its entries are not the ones shown
/// or not all stale. Returns the SHA-256 of the settings it wrote, and the copy.
pub fn remove_stale(
    settings_path: &Path,
    agreed: &str,
    shown: &[String],
) -> Result<(String, PathBuf)> {
    let (raw, doc) = settings(settings_path).map_err(preflight_code(settings_path))?;
    let entries = entries_in(&doc);
    let lines: Vec<_> = entries.iter().map(Entry::line).collect();
    if hash(&raw) != agreed || lines != shown || !entries.iter().all(Entry::stale) {
        return Err(Refusal::about("stale_plan", settings_path));
    }
    let bytes = without_commands(&raw, &|c| entries.iter().any(|e| e.command == c))?;
    let copy = stale_copy(settings_path)?;
    save_copy(settings_path, &raw, &copy)?;
    replace(settings_path, &bytes, &raw)?;
    Ok((hash(&bytes), copy))
}
/// The refusal a person can act on for an unreadable settings file.
fn preflight_code(
    settings_path: &Path,
) -> impl Fn(Box<dyn std::error::Error>) -> Box<dyn std::error::Error> + '_ {
    move |e| match e.downcast_ref::<std::io::Error>() {
        _ if e.is::<serde_json::Error>() => UnreadableSettings::of(settings_path, e),
        _ if e.to_string() == "invalid_hooks" => Refusal::with(
            "invalid_settings",
            settings_path,
            "its \"hooks\" value must be an object whose events each hold a list",
        ),
        Some(io) if io.kind() == std::io::ErrorKind::NotFound => {
            Refusal::about("settings_missing", settings_path)
        }
        _ => e,
    }
}
/// What setup checked in a settings file before it asks anything.
#[derive(Debug)]
pub struct Checked {
    /// The SHA-256 of the settings, so a later plan can prove they are the
    /// ones the person agreed to change.
    pub digest: String,
    /// The DevDiary entries already in them. Setup decides what they mean.
    pub entries: Vec<Entry>,
}
/// Refuses settings setup cannot add to: the older hooks, and a DevDiary
/// command it cannot read as an entry.
pub fn preflight(settings_path: &Path) -> Result<Checked> {
    (|| {
        let (raw, doc) = settings(settings_path)?;
        let unread = without_commands(&raw, &|c| devdiary_command(c).is_some())?;
        refusal(settings_path, &unread, "that setup cannot read")?;
        Ok(Checked {
            digest: hash(&raw),
            entries: entries_in(&doc),
        })
    })()
    .map_err(preflight_code(settings_path))
}

/// The refusals a fresh plan would give once `plan_path`'s entries are gone,
/// checked before anything is removed.
pub fn preflight_replacing(plan_path: &Path) -> Result<()> {
    let p = load(plan_path)?;
    let path = Path::new(text(&p, "settings")?);
    let (raw, doc) = settings(path).map_err(preflight_code(path))?;
    let other = "that this install did not write";
    if owned_plan(&doc, &p).is_err() {
        return refusal(path, &raw, other);
    }
    refusal(path, &without(&p, &raw)?, other)
}
/// The connection scope a plan was made for; the hook records only while the
/// outbox holds the same one.
pub fn plan_scope(plan_path: &Path) -> Result<Object> {
    let p = load(plan_path)?;
    Ok(p["scope"].as_object().ok_or("invalid_scope")?.clone())
}
pub fn entries(plan_path: &Path) -> Result<Vec<String>> {
    let p = load(plan_path)?;
    lines(&p["entry"], vendor(&p)?)
}
pub fn entry_lines(plan_path: &Path, exe: &Path) -> Result<Vec<String>> {
    entry_lines_for(plan_path, exe, Vendor::Claude)
}
pub fn entry_lines_for(plan_path: &Path, exe: &Path, vendor: Vendor) -> Result<Vec<String>> {
    lines(
        &entry_for(plan_path, exe.to_str().ok_or("invalid_path")?, vendor)?,
        vendor,
    )
}
fn lines(entry: &Value, vendor: Vendor) -> Result<Vec<String>> {
    let command = entry["hooks"][0]["command"]
        .as_str()
        .ok_or("invalid_entry")?;
    Ok(vendor
        .events()
        .iter()
        .map(|e| format!("{e}: {command}"))
        .collect())
}
fn load(plan_path: &Path) -> Result<Object> {
    let raw = read(plan_path)?;
    serde_json::from_slice::<UniqueKeys>(&raw)?;
    let p = object(&raw)?;
    const FIELDS: [&str; 11] = [
        "version",
        "state",
        "settings",
        "plan",
        "scope",
        "executable",
        "executable_sha256",
        "settings_sha256",
        "entry",
        "absent_events",
        "absent_hooks",
    ];
    if p.len() != FIELDS.len()
        || FIELDS.iter().any(|k| !p.contains_key(*k))
        || p.get("version") != Some(&json!(1))
        || Path::new(text(&p, "plan")?) != plan_path
    {
        return Err("invalid_plan".into());
    }
    for key in ["state", "settings", "plan", "executable"] {
        let path = Path::new(text(&p, key)?);
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("invalid_plan_path".into());
        }
    }
    let state = Path::new(text(&p, "state")?);
    if plan_path.starts_with(state)
        || Path::new(text(&p, "settings")?).starts_with(state)
        || plan_path == Path::new(text(&p, "settings")?)
        || manifest_path(plan_path) == Path::new(text(&p, "settings")?)
        || manifest_path(plan_path) == Path::new(text(&p, "executable")?)
    {
        return Err("separate_registration_paths_required".into());
    }
    for key in ["executable_sha256", "settings_sha256"] {
        let digest = text(&p, key)?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("invalid_digest".into());
        }
    }
    let scope = p
        .get("scope")
        .and_then(Value::as_object)
        .ok_or("invalid_scope")?;
    if crate::scope(&serde_json::to_vec(scope)?)? != *scope {
        return Err("invalid_scope".into());
    }
    if p.get("entry") != Some(&entry_for(plan_path, text(&p, "executable")?, vendor(&p)?)?) {
        return Err("invalid_entry".into());
    }
    let absent = p["absent_events"].as_array().ok_or("invalid_plan")?;
    let mut seen = std::collections::HashSet::new();
    for event in absent {
        let event = event.as_str().ok_or("invalid_plan")?;
        if !vendor(&p)?.events().contains(&event) || !seen.insert(event) {
            return Err("invalid_plan".into());
        }
    }
    let absent_hooks = p["absent_hooks"].as_bool().ok_or("invalid_plan")?;
    if absent_hooks && !vendor(&p)?.registered().contains(&absent.len()) {
        return Err("invalid_plan".into());
    }
    Ok(p)
}

fn original(events: Vec<&str>, vendor: Vendor) -> Vec<&str> {
    events
        .into_iter()
        .filter(|e| !vendor.added_later().contains(e))
        .collect()
}
fn original_presence(p: &Object, doc: &Object) -> Result<()> {
    let planned = p["absent_events"].as_array().ok_or("invalid_plan")?;
    let absent: Vec<_> = vendor(p)?
        .events()
        .iter()
        .copied()
        .filter(|e| doc.get("hooks").and_then(|h| h.get(*e)).is_none())
        .collect();
    if original(
        planned.iter().filter_map(Value::as_str).collect(),
        vendor(p)?,
    ) != original(absent, vendor(p)?)
        || p["absent_hooks"] != json!(!doc.contains_key("hooks"))
    {
        return Err("invalid_original_presence".into());
    }
    Ok(())
}

// Outside the bounded outbox: hashes only, never a backup of customer settings.
// Bind every proposal field, including scope and removal metadata, before the
// first settings write. The same UID is trusted, not hostile receipt forgery.
fn manifest_path(plan: &Path) -> std::path::PathBuf {
    let mut name = plan.as_os_str().to_os_string();
    name.push(".registration.json");
    name.into()
}
fn manifest(plan: &Path, p: &Object) -> Result<Object> {
    let raw = read(&manifest_path(plan))?;
    serde_json::from_slice::<UniqueKeys>(&raw)?;
    let m = object(&raw)?;
    let status = text(&m, "status")?;
    if !["prepared", "installed", "removing", "removed"].contains(&status)
        || m.keys()
            .any(|k| !["status", "plan_sha256", "removed_sha256"].contains(&k.as_str()))
        || (status == "removing" && !m.contains_key("removed_sha256"))
    {
        return Err("invalid_registration".into());
    }
    if let Some(digest) = m.get("removed_sha256") {
        let digest = digest.as_str().ok_or("invalid_registration")?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("invalid_registration".into());
        }
    }
    if m.get("plan_sha256") != Some(&json!(hash(&serde_json::to_vec(p)?))) {
        return Err("plan_changed".into());
    }
    Ok(m)
}
fn save_manifest(plan: &Path, m: &Object) -> Result<()> {
    let path = manifest_path(plan);
    let old = if path.exists() {
        Some(read(&path)?)
    } else {
        None
    };
    atomic_replace(
        &path,
        &serde_json::to_vec_pretty(m)?,
        old.as_deref(),
        0o600,
        read,
    )
}

#[cfg(test)]
thread_local! { static INTERRUPT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) }; }
fn checkpoint(_stage: &'static str) -> Result<()> {
    #[cfg(test)]
    if INTERRUPT.with(|point| point.get() == Some(_stage)) {
        return Err("test_interruption".into());
    }
    Ok(())
}
fn validate(p: &Object) -> Result<Store> {
    let state = Path::new(text(p, "state")?);
    verify_executable(p, state)?;
    let store = Store::open(state, None)?;
    if p.get("scope") != Some(&Value::Object(store.config.clone())) {
        return Err("scope_changed".into());
    }
    Ok(store)
}
/// Setup copies the settings here before it writes them and removes the copy
/// once its install record is saved, so a copy that is still here marks a run
/// that stopped before uninstall could find its entries.
pub fn backup(settings_path: &Path) -> PathBuf {
    let mut name = settings_path.as_os_str().to_os_string();
    name.push(".devdiary-backup");
    name.into()
}
fn save_backup(settings_path: &Path, raw: &[u8]) -> Result<()> {
    save_copy(settings_path, raw, &backup(settings_path))
}
/// `raw` at `path`, beside the settings and with their mode.
fn save_copy(settings_path: &Path, raw: &[u8], path: &Path) -> Result<()> {
    let mode = fs::metadata(settings_path)?.mode() & 0o777;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.write_all(raw)?;
    file.sync_all()?;
    File::open(settings_path.parent().ok_or("invalid_path")?)?.sync_all()?;
    Ok(())
}
/// Called once the install record names the write, or once the entries of an
/// interrupted run are removed. A missing copy is not an error.
pub fn discard_backup(settings_path: &Path) -> Result<()> {
    match fs::remove_file(backup(settings_path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    }
    File::open(settings_path.parent().ok_or("invalid_path")?)?.sync_all()?;
    Ok(())
}
/// The settings file of a registration whose first write began and that is not
/// removed yet. Setup can stop before any install record names it.
pub fn started(plan_path: &Path) -> Result<Option<PathBuf>> {
    if !manifest_path(plan_path).exists() {
        return Ok(None);
    }
    let p = load(plan_path)?;
    if text(&manifest(plan_path, &p)?, "status")? == "removed" {
        return Ok(None);
    }
    Ok(Some(text(&p, "settings")?.into()))
}
/// Puts a left-behind backup back in place of the settings, which removes it.
pub fn restore(settings_path: &Path) -> Result<()> {
    let path = backup(settings_path);
    owner_writable(&path, false)?;
    fs::rename(&path, settings_path)?;
    File::open(settings_path.parent().ok_or("invalid_path")?)?.sync_all()?;
    Ok(())
}
pub fn apply(plan_path: &Path) -> Result<()> {
    write_hooks(plan_path, false)
}
pub fn apply_with_backup(plan_path: &Path) -> Result<()> {
    write_hooks(plan_path, true)
}
fn write_hooks(plan_path: &Path, backed_up: bool) -> Result<()> {
    let p = load(plan_path)?;
    let path = Path::new(text(&p, "settings")?);
    let _lock = lock(Path::new(text(&p, "state")?), false)?;
    let (raw, doc) = settings(path)?;
    if owned_plan(&doc, &p).is_ok() {
        let mut m = manifest(plan_path, &p)?;
        if !["prepared", "installed"].contains(&text(&m, "status")?) {
            return Err("registration_not_active".into());
        }
        validate(&p)?;
        m.insert("status".into(), json!("installed"));
        return save_manifest(plan_path, &m);
    }
    if hash(&raw) != text(&p, "settings_sha256")? {
        return Err(Refusal::about("stale_plan", path));
    }
    original_presence(&p, &doc)?;
    validate(&p)?;
    // A removed receipt can be replaced only after validating the new original.
    if manifest_path(plan_path).exists() {
        let old = object(&read(&manifest_path(plan_path))?)?;
        if old.get("status") != Some(&json!("removed")) {
            let m = manifest(plan_path, &p)?;
            if m.get("status") != Some(&json!("prepared")) {
                return Err("registration_not_active".into());
            }
        }
    }
    let mut m = object(&serde_json::to_vec(&json!({
        "plan_sha256": hash(&serde_json::to_vec(&p)?), "status": "prepared"
    }))?)?;
    let mut ordered = ordered::parse(&raw)?;
    let hooks = ordered.entry("hooks", Json::Object(vec![]))?;
    for &event in vendor(&p)?.events() {
        match hooks.entry(event, Json::Array(vec![]))? {
            Json::Array(items) => items.push(Json::from_value(&p["entry"])),
            _ => return Err("invalid_hooks".into()),
        }
    }
    let bytes = ordered::render(&ordered, &raw)?;
    if bytes.len() > MAX_PLAN {
        return Err("settings_too_large".into());
    }
    save_manifest(plan_path, &m)?;
    checkpoint("prepared")?;
    if backed_up {
        save_backup(path, &raw)?;
    }
    replace(path, &bytes, &raw)?;
    checkpoint("applied_settings")?;
    m.insert("status".into(), json!("installed"));
    save_manifest(plan_path, &m)
}
/// A harness settings file that does not parse, so the hooks in it cannot be
/// checked. `doctor` reports it in place of the registration.
#[derive(Debug)]
pub struct UnreadableSettings {
    settings: PathBuf,
    line: usize,
    column: usize,
    backup: Option<PathBuf>,
}
impl UnreadableSettings {
    /// Wraps a JSON parse error; any other error is returned as it is.
    fn of(settings: &Path, error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
        let Some(json) = error.downcast_ref::<serde_json::Error>() else {
            return error;
        };
        let copy = backup(settings);
        Box::new(Self {
            settings: settings.to_path_buf(),
            line: json.line(),
            column: json.column(),
            backup: fs::symlink_metadata(&copy).is_ok().then_some(copy),
        })
    }
    pub fn settings(&self) -> &Path {
        &self.settings
    }
    pub fn backup(&self) -> Option<&Path> {
        self.backup.as_deref()
    }
    /// Where the parse failed, as a person reads it.
    pub fn position(&self) -> String {
        format!("the error is at line {}, column {}", self.line, self.column)
    }
    pub fn report(&self) -> Value {
        json!({"registration": "settings_unreadable", "settings": self.settings,
            "line": self.line, "column": self.column, "backup": self.backup})
    }
    pub fn next_step(&self) -> String {
        let fix = match &self.backup {
            Some(copy) => format!(
                "Fix it by hand, or replace it with {}, the copy setup saved before a write that did not finish.",
                copy.display()
            ),
            None => "Fix it by hand.".to_owned(),
        };
        format!(
            "{} is not valid JSON: the error is at line {}, column {}. doctor cannot check the hooks in it and changed nothing. {fix} Then run `devdiary doctor` again.",
            self.settings.display(),
            self.line,
            self.column
        )
    }
}
impl std::fmt::Display for UnreadableSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("invalid_settings")
    }
}
impl std::error::Error for UnreadableSettings {}

/// Read-only local evidence, never a statement of effective host trust/policy.
pub fn registration_status(plan_path: &Path, state: &Path) -> Result<Object> {
    let p = load(plan_path)?;
    if Path::new(text(&p, "state")?) != state {
        return Err("scope_changed".into());
    }
    let path = Path::new(text(&p, "settings")?);
    let (_, doc) = settings(path).map_err(|e| UnreadableSettings::of(path, e))?;
    let status = if manifest_path(plan_path).exists() {
        let m = manifest(plan_path, &p)?;
        let status = text(&m, "status")?;
        if status == "installed" && owned_plan(&doc, &p).is_err() {
            "changed".to_owned()
        } else {
            status.to_owned()
        }
    } else {
        "planned_not_applied".to_owned()
    };
    object(&serde_json::to_vec(&json!({
        "registration": status,
        "target_settings_block": vendor(&p)? == Vendor::Claude && (doc.get("disableAllHooks") == Some(&json!(true))
            || doc.get("allowManagedHooksOnly") == Some(&json!(true)))
    }))?)
}
pub fn remove(plan_path: &Path) -> Result<()> {
    let p = load(plan_path)?;
    let path = Path::new(text(&p, "settings")?);
    // Without its state directory no hook can capture, so removal proceeds
    // unlocked rather than being stranded by a deleted spool.
    let state = Path::new(text(&p, "state")?);
    let _lock = if state.is_dir() {
        Some(lock(state, false)?)
    } else {
        None
    };
    let mut m = manifest(plan_path, &p)?;
    let (raw, doc) = settings(path)?;
    let status = text(&m, "status")?;
    if status == "removed" {
        // Do not re-remove or rewrite later customer edits.
        return Ok(());
    }
    if status == "removing" && m.get("removed_sha256") == Some(&json!(hash(&raw))) {
        m.insert("status".into(), json!("removed"));
        return save_manifest(plan_path, &m);
    }
    // The plan was made from settings that held no entry of ours, so the same
    // bytes now mean nothing is left to remove: the write never happened, or
    // the backup was restored over it.
    if ["prepared", "installed"].contains(&status) && hash(&raw) == text(&p, "settings_sha256")? {
        original_presence(&p, &doc)?;
        m.insert("status".into(), json!("removed"));
        return save_manifest(plan_path, &m);
    }
    if !["prepared", "installed", "removing"].contains(&status) {
        return Err("invalid_registration".into());
    }
    // Removal must remain possible after executable upgrades or spool failure.
    owned_plan(&doc, &p)?;
    let bytes = without(&p, &raw)?;
    m.insert("status".into(), json!("removing"));
    m.insert("removed_sha256".into(), json!(hash(&bytes)));
    save_manifest(plan_path, &m)?;
    checkpoint("removing")?;
    replace(path, &bytes, &raw)?;
    checkpoint("removed_settings")?;
    m.insert("status".into(), json!("removed"));
    save_manifest(plan_path, &m)?;
    checkpoint("removed")
}
fn without(p: &Object, raw: &[u8]) -> Result<Vec<u8>> {
    let absent = p
        .get("absent_events")
        .and_then(Value::as_array)
        .ok_or("invalid_plan")?;
    let mut ordered = ordered::parse(raw)?;
    let hooks = ordered.get_mut("hooks").ok_or("invalid_hooks")?;
    for &event in vendor(p)?.events() {
        let Some(Json::Array(items)) = hooks.get_mut(event) else {
            if vendor(p)?.added_later().contains(&event) {
                continue;
            }
            return Err("invalid_hooks".into());
        };
        items.retain(|e| !e.matches(&p["entry"]));
        if items.is_empty() && absent.contains(&json!(event)) {
            hooks.remove(event);
        }
    }
    if hooks.is_empty_container() && p.get("absent_hooks") == Some(&Value::Bool(true)) {
        ordered.remove("hooks");
    }
    ordered::render(&ordered, raw)
}

const HOOK_FIELDS: [&str; 24] = [
    "hook_event_name",
    "session_id",
    "cwd",
    "prompt_id",
    "turn_id",
    "tool_use_id",
    "agent_id",
    "agent_type",
    "source",
    "model",
    "reason",
    "tool_name",
    "permission_mode",
    "effort",
    "duration_ms",
    "is_interrupt",
    "error",
    "from_model",
    "to_model",
    "notification_type",
    "expansion_type",
    "command_name",
    "command_source",
    "token_usage",
];
/// The text Claude Code puts at the start of a prompt that it sends itself
/// when background work reports back.
const HARNESS_PROMPT: &str = "<task-notification>";
const HARNESS_ORIGIN: &str = "prompt_origin";

// A value of a type that a visitor has no use for is read and dropped, and
// costs the event nothing.
macro_rules! drop_other_types {
    ($nothing:expr) => {
        fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok($nothing)
        }
        fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok($nothing)
        }
        fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok($nothing)
        }
        fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok($nothing)
        }
        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok($nothing)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok($nothing)
        }
    };
}

// Compares the start of a prompt and keeps none of it. A prompt of another
// type has no start to compare.
struct PromptStart(bool);
impl<'de> serde::Deserialize<'de> for PromptStart {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Start;
        impl<'de> serde::de::Visitor<'de> for Start {
            type Value = bool;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("prompt")
            }
            fn visit_str<E>(self, prompt: &str) -> std::result::Result<bool, E> {
                Ok(prompt.starts_with(HARNESS_PROMPT))
            }
            drop_other_types!(false);
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<bool, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(false)
            }
        }
        de.deserialize_any(Start).map(Self)
    }
}

/// Where the parser puts the files that a tool call names. No hook input has
/// this key: the parser keeps only the keys of `HOOK_FIELDS` from the input.
const TOOL_FILES: &str = "tool_files";
/// The kinds of the commands that a tool call ran, the records they named, and
/// what the output says of them. The parser keeps them the same way.
const TOOL_COMMANDS: &str = "tool_commands";
const TOOL_RECORDS: &str = "tool_records";
const TOOL_URLS: &str = "tool_urls";
const TOOL_QUIET: &str = "tool_quiet";
const TOOL_CLOSED: &str = "tool_closed";
const MAX_FILES: usize = 8;
const MAX_FILE_NAME: usize = 4096;
/// A Codex patch names each file it changes on a line of its own.
const PATCH_HEADERS: [&str; 4] = [
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];

// Keeps two facts of a tool's input and nothing else of it. The file names:
// the one that a file tool of Claude Code names, and the headers of a Codex
// patch. And the commands of a shell command line. Which of the two a
// `command` holds is known only with the tool's name.
#[derive(Default)]
struct ToolInput {
    files: Vec<String>,
    commands: outcomes::Commands,
}
impl<'de> serde::Deserialize<'de> for ToolInput {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Input;
        impl<'de> serde::de::Visitor<'de> for Input {
            type Value = ToolInput;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("tool input")
            }
            fn visit_str<E>(self, _: &str) -> std::result::Result<ToolInput, E> {
                Ok(ToolInput::default())
            }
            drop_other_types!(ToolInput::default());
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<ToolInput, A::Error> {
                let (mut named, mut patched) = (Vec::new(), Vec::new());
                let mut commands = outcomes::Commands::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "file_path" | "notebook_path" => {
                            if let Value::String(file) = map.next_value::<Value>()? {
                                named.push(file);
                            }
                        }
                        "command" => {
                            if let Value::String(command) = map.next_value::<Value>()? {
                                patched = patch_files(&command);
                                commands = outcomes::commands(&command);
                            }
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                named.append(&mut patched);
                named.retain(|file| !file.is_empty() && file.len() <= MAX_FILE_NAME);
                named.truncate(MAX_FILES);
                Ok(ToolInput {
                    files: named,
                    commands,
                })
            }
        }
        de.deserialize_any(Input)
    }
}
// Keeps three facts of a tool's output and nothing else of it: the outcome
// URLs, whether it holds any text, and the issues it says were closed. Codex
// gives the output as text. Claude Code gives an object: the URLs are read
// from `stdout` only, and `gh` speaks of what it did on `stderr`.
#[derive(Default)]
struct ToolOutput {
    urls: Vec<String>,
    quiet: bool,
    closed: Vec<String>,
}
impl<'de> serde::Deserialize<'de> for ToolOutput {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Output;
        impl<'de> serde::de::Visitor<'de> for Output {
            type Value = ToolOutput;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("tool output")
            }
            fn visit_str<E>(self, output: &str) -> std::result::Result<ToolOutput, E> {
                Ok(ToolOutput {
                    urls: outcomes::urls(output),
                    quiet: output.trim().is_empty(),
                    closed: outcomes::closed(output),
                })
            }
            drop_other_types!(ToolOutput::default());
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<ToolOutput, A::Error> {
                let (mut found, mut streams) = (ToolOutput::default(), 0);
                while let Some(key) = map.next_key::<String>()? {
                    if key == "stdout" || key == "stderr" {
                        let mut stream = map.next_value::<ToolOutput>()?;
                        streams += usize::from(stream.quiet);
                        if key == "stdout" {
                            found.urls = stream.urls;
                        }
                        found.closed.append(&mut stream.closed);
                    } else {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                found.quiet = streams == 2;
                Ok(found)
            }
        }
        de.deserialize_any(Output)
    }
}
fn patch_files(patch: &str) -> Vec<String> {
    let header = |line: &str| {
        PATCH_HEADERS
            .iter()
            .find_map(|start| line.strip_prefix(start))
            .map(|file| file.trim_end().to_owned())
    };
    patch.lines().filter_map(header).take(MAX_FILES).collect()
}

fn fields(raw: &[u8], vendor: Vendor) -> Result<Object> {
    struct Known(Vendor);
    impl<'de> serde::de::Visitor<'de> for Known {
        type Value = Object;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("hook object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Object, A::Error> {
            let mut seen = std::collections::HashSet::new();
            let mut out = Object::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key.clone()) {
                    return Err(serde::de::Error::custom("duplicate"));
                }
                if HOOK_FIELDS.contains(&key.as_str()) {
                    out.insert(key, map.next_value::<Value>()?);
                } else if key == "prompt" && self.0 == Vendor::Claude {
                    if map.next_value::<PromptStart>()?.0 {
                        out.insert(HARNESS_ORIGIN.into(), "harness".into());
                    }
                } else if key == "tool_input" {
                    let input = map.next_value::<ToolInput>()?;
                    if !input.files.is_empty() {
                        out.insert(TOOL_FILES.into(), input.files.into());
                    }
                    let commands = input.commands;
                    if !commands.kinds.is_empty() {
                        out.insert(TOOL_COMMANDS.into(), commands.kinds.into());
                    }
                    if !commands.records.is_empty() {
                        let records = commands.records.into_iter().map(|(k, r)| json!([k, r]));
                        out.insert(TOOL_RECORDS.into(), records.collect());
                    }
                } else if key == "tool_response" {
                    let output = map.next_value::<ToolOutput>()?;
                    if !output.urls.is_empty() {
                        out.insert(TOOL_URLS.into(), output.urls.into());
                    }
                    if !output.closed.is_empty() {
                        out.insert(TOOL_CLOSED.into(), output.closed.into());
                    }
                    out.insert(TOOL_QUIET.into(), output.quiet.into());
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }
    if raw.len() > MAX_HOOK_INPUT {
        return Err("input_too_large".into());
    }
    let mut de = serde_json::Deserializer::from_slice(raw);
    let data = serde::Deserializer::deserialize_map(&mut de, Known(vendor))?;
    de.end()?;
    let event = text(&data, "hook_event_name")?;
    if !vendor.events().contains(&event) || !token(text(&data, "session_id")?) {
        return Err("invalid_event".into());
    }
    Ok(data)
}
fn within_repository(cwd: &Path, config: &Object) -> Result<()> {
    let repository = Path::new(text(config, "repository")?);
    if !repository.is_dir()
        || !cwd.is_dir()
        || fs::canonicalize(repository)? != repository
        || !fs::canonicalize(cwd)?.starts_with(repository)
    {
        return Err("outside_scope".into());
    }
    Ok(())
}
fn workspace_checkout(cwd: &Path, hints: &[String]) -> (Checkout, Option<PathBuf>) {
    let found = checkout::locate(cwd);
    if found.0 != Checkout::Absent {
        return found;
    }
    hints
        .iter()
        .filter(|hint| hint.len() <= 4096 && Path::new(hint).is_absolute())
        .map(|hint| checkout::locate(Path::new(hint)))
        .find(|c| c.0 != Checkout::Absent)
        .unwrap_or((Checkout::Absent, None))
}
type Located = Option<(String, Option<PathBuf>)>;
// The stamped ref is the server's spelling; GitHub names are case-insensitive.
fn locate(
    cwd: &Path,
    config: &Object,
    state: &Path,
    run: Option<&Declared>,
    unanswered: bool,
) -> Result<Located> {
    let hints = run.map_or(&[][..], |run| &run.checkout);
    let (found, gitdir) = workspace_checkout(cwd, hints);
    match found {
        Checkout::Repository(found) => crate::store::read_refs(state)?
            .into_iter()
            .find(|r| r.eq_ignore_ascii_case(&found))
            .map(|reference| Some((reference, gitdir)))
            .ok_or_else(|| "unknown_repository".into()),
        Checkout::Unresolved => Err("unknown_repository".into()),
        Checkout::Absent
            if run.is_some()
                && crate::wire_version(config) == 2
                && config["record_orchestrated_outside_repos"] == json!(true) =>
        {
            Ok(None)
        }
        Checkout::Absent
            if !unanswered && run.is_none() && owner_outside_repos(cwd, config, state) =>
        {
            Ok(None)
        }
        Checkout::Absent => Err("outside_scope".into()),
    }
}
fn owner_outside_repos(cwd: &Path, config: &Object, state: &Path) -> bool {
    crate::wire_version(config) == 2
        && crate::outside::allowed(state)
        && !crate::outside::temporary(cwd)
}
fn scoped_row(cwd: &Path, config: &Object, state: &Path) -> Result<(Object, Option<PathBuf>)> {
    if !crate::installation(config) {
        within_repository(cwd, config)?;
        let row = json!({"schema_version": 1, "repository": config["repository"]});
        return Ok((object(&serde_json::to_vec(&row)?)?, None));
    }
    let run = orchestrators::declared(state)?;
    let mut gitdir = None;
    let named = run.as_ref().filter(|run| run.named);
    let unanswered = run.is_some() && named.is_none();
    let located = locate(cwd, config, state, named, unanswered)?;
    let mut row = run.map(|run| run.row).unwrap_or_default();
    if let Some((reference, found)) = located {
        row.insert("repository_ref".into(), reference.into());
        gitdir = found;
    }
    row.insert("schema_version".into(), crate::wire_version(config).into());
    Ok((row, gitdir))
}
// DevDiary's own wrapper sets this fixed name, so unlike an offered name it
// needs no approval. Rails refuses the whole row on a bad value: leave it out.
fn declared_run() -> Option<String> {
    std::env::var(DECLARED_RUN_ENV)
        .ok()
        .filter(|value| crate::declared_run_ref(value))
}
fn normalize(data: &Object, config: &Object, state: &Path) -> Result<(Object, Option<PathBuf>)> {
    let event = text(data, "hook_event_name")?;
    let session = text(data, "session_id")?;
    let cwd = text(data, "cwd")?;
    if cwd.len() > 4096 || !Path::new(cwd).is_absolute() {
        return Err("invalid_cwd".into());
    }
    let vendor = Vendor::from_scope(config)?;
    let (mut out, gitdir) = scoped_row(Path::new(cwd), config, state)?;
    for (key, value) in json!({"installation_id": config["installation_id"], "runtime": vendor.runtime(), "session_id": session, "event": event, "actor_ref": null, "attribution_basis": "unknown", "observed_at": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64()}).as_object().ok_or("invalid_metadata")? {
        out.insert(key.clone(), value.clone());
    }
    if let Some(label) = data
        .get("agent_type")
        .filter(|v| v.as_str().is_some_and(token))
    {
        out.insert("agent_type".into(), label.clone());
    }
    let turn_key = if vendor == Vendor::Codex {
        "turn_id"
    } else {
        "prompt_id"
    };
    for key in [turn_key, "tool_use_id", "agent_id"] {
        if let Some(value) = data.get(key) {
            if !value.as_str().is_some_and(token) {
                return Err(format!("invalid_{key}").into());
            }
            out.insert(key.into(), value.clone());
        }
    }
    if event == "SessionStart" {
        if data
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|s| ["startup", "resume", "clear", "compact", "fork"].contains(&s))
        {
            out.insert("source".into(), data["source"].clone());
        }
        if data.get("model").and_then(Value::as_str).is_some_and(token) {
            out.insert("model".into(), data["model"].clone());
        }
    }
    if event == "SessionEnd"
        && data.get("reason").and_then(Value::as_str).is_some_and(|s| {
            ["clear", "resume", "logout", "prompt_input_exit", "other"].contains(&s)
        })
    {
        out.insert("reason".into(), data["reason"].clone());
    }
    const TOOL_EVENTS: [&str; 4] = [
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PermissionDenied",
    ];
    if (TOOL_EVENTS.contains(&event) || (vendor == Vendor::Codex && event == "PermissionRequest"))
        && data
            .get("tool_name")
            .and_then(Value::as_str)
            .is_some_and(token)
    {
        out.insert("tool_name".into(), data["tool_name"].clone());
    }
    // A model's name can hold a character the wire refuses; the row then
    // says only that the model changed.
    let named = |key: &str| data.get(key).filter(|v| v.as_str().is_some_and(token));
    let renamed: &[(&str, &str)] = match event {
        "StopFailure" => &[("stop_error", "error")],
        "PostModelSwitch" => &[
            ("model", "to_model"),
            ("from_model", "from_model"),
            ("switch_source", "source"),
        ],
        "Notification" => &[("notification_type", "notification_type")],
        // The command's arguments and the text it expands to are not kept.
        "UserPromptExpansion" => &[
            ("expansion_type", "expansion_type"),
            ("command_name", "command_name"),
            ("command_source", "command_source"),
        ],
        _ => &[],
    };
    for (field, key) in renamed {
        if let Some(value) = named(key).filter(|_| in_repository(&out)) {
            out.insert((*field).into(), value.clone());
        }
    }
    let identity = match event {
        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            out.get("tool_use_id").cloned()
        }
        "UserPromptSubmit" | "Stop" | "StopFailure" | "Interrupt" => out.get(turn_key).cloned(),
        "SubagentStart" | "SubagentStop" if vendor == Vendor::Codex => out
            .get("agent_id")
            .zip(out.get("turn_id"))
            .map(|(agent, turn)| json!([agent, turn])),
        "SubagentStart" | "SubagentStop" => out.get("agent_id").cloned(),
        _ => None,
    };
    let id = match identity {
        Some(identity) => correlated(config, session, out.get("agent_id"), event, &identity)?,
        None => Uuid::new_v4(),
    };
    out.insert("observation_id".into(), id.to_string().into());
    Ok((out, gitdir))
}
// Same documented correlation tuple as Python. Never hash private input.
fn correlated(
    config: &Object,
    session: &str,
    agent: Option<&Value>,
    event: &str,
    identity: &Value,
) -> Result<Uuid> {
    let tuple = json!([config["installation_id"], session, agent, event, identity]);
    Ok(Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        &serde_json::to_vec(&tuple)?,
    ))
}
/// A row outside a repository holds the event, the time and the tool name.
/// The person agreed to that and to no more, so no later fact rides on it.
fn in_repository(row: &Object) -> bool {
    row.contains_key("repository_ref")
}
const ATTENDED_ENV: &str = "CLAUDE_CODE_SESSION_ATTENDED";
const ENTRYPOINT_ENV: &str = "CLAUDE_CODE_ENTRYPOINT";

// The mode and the effort ride on the events that carry them. Claude Code
// documents neither variable, so the server reads both as hints. Codex rows
// wait for a capture of their own.
fn session_mode(store: &Store, row: &mut Object, data: &Object) -> Result<()> {
    if row.get("runtime") != Some(&json!(Vendor::Claude.runtime()))
        || !in_repository(row)
        || !store.accepts(&SESSION_MODE)?
    {
        return Ok(());
    }
    let named = |value: Option<&Value>| value.filter(|v| v.as_str().is_some_and(token)).cloned();
    if let Some(mode) = named(data.get("permission_mode")) {
        row.insert("permission_mode".into(), mode);
    }
    if let Some(level) = named(data.get("effort").and_then(|effort| effort.get("level"))) {
        row.insert("effort".into(), level);
    }
    match std::env::var(ATTENDED_ENV).as_deref() {
        Ok("1") => row.insert("session_attended".into(), true.into()),
        Ok("0") => row.insert("session_attended".into(), false.into()),
        _ => None,
    };
    if let Some(entrypoint) = std::env::var(ENTRYPOINT_ENV).ok().filter(|e| token(e)) {
        row.insert("entrypoint".into(), entrypoint.into());
    }
    Ok(())
}
// The harness's own count of a tool's run time, without the wait for permission.
fn tool_timing(store: &Store, row: &mut Object, data: &Object) -> Result<()> {
    let event = text(row, "event")?;
    if !["PostToolUse", "PostToolUseFailure"].contains(&event)
        || !in_repository(row)
        || !store.accepts(&TOOL_TIMING)?
    {
        return Ok(());
    }
    let failed = event == "PostToolUseFailure";
    if let Some(ms) = data
        .get("duration_ms")
        .and_then(Value::as_u64)
        .filter(|ms| *ms <= crate::MAX_DURATION_MS)
    {
        row.insert("duration_ms".into(), ms.into());
    }
    if let Some(interrupted) = data
        .get("is_interrupt")
        .and_then(Value::as_bool)
        .filter(|_| failed)
    {
        row.insert("interrupted".into(), interrupted.into());
    }
    Ok(())
}
// A later prompt of a running turn has that turn's prompt ID, so its number
// goes into its observation ID. Past the wire's limit it is a conflict, as before.
fn prompt_facts(store: &Store, row: &mut Object, data: &Object) -> Result<()> {
    if text(row, "event")? != "UserPromptSubmit"
        || !in_repository(row)
        || !store.accepts(&PROMPT_FACTS)?
    {
        return Ok(());
    }
    if data.contains_key(HARNESS_ORIGIN) {
        row.insert("prompt_origin".into(), "harness".into());
    }
    let Some(prompt) = row
        .get("prompt_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(());
    };
    let session = text(row, "session_id")?.to_owned();
    let seen = store.count_prompt(&session, &prompt, nanos_now()?)?;
    if (2..=64).contains(&seen) {
        let id = correlated(
            &store.config,
            &session,
            row.get("agent_id"),
            "UserPromptSubmit",
            &json!([prompt, seen]),
        )?;
        row.insert("prompt_repeat".into(), seen.into());
        row.insert("observation_id".into(), id.to_string().into());
    }
    Ok(())
}
// Only the bracketing Bash call's own checkout is read: a commit made between
// tool calls or in another checkout is honestly absent, never inferred.
fn bracket(store: &Store, state: &Path, row: &mut Object, gitdir: &Path) -> Result<()> {
    let tool = row.get("tool_use_id").and_then(Value::as_str);
    let key = reflog::checkout_key(gitdir);
    let (Some(tool), Some(key)) = (tool, key) else {
        return Ok(());
    };
    if crate::wire_version(&store.config) != 2 || row.get("tool_name") != Some(&json!("Bash")) {
        return Ok(());
    }
    let (session, tool) = (text(row, "session_id")?.to_owned(), tool.to_owned());
    let call = Bracket {
        session_id: &session,
        tool_use_id: &tool,
        checkout_key: &key,
    };
    let at = nanos_now()?;
    match text(row, "event")? {
        "PreToolUse" => {
            if let Some(mark) = reflog::mark(gitdir) {
                store.open_bracket(&call, mark, at)?;
            }
        }
        "PostToolUse" | "PostToolUseFailure" => {
            let opened = store.bracket_opened(&call)?;
            if let Some((mark, overlap)) = store.close_bracket(&call, at)? {
                linked(state, row, reflog::appended(gitdir, mark), overlap);
                if let Some(opened) = opened {
                    pushes(store, row, gitdir, opened, at)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}
// A file is named by its path from the top of the checkout. A file outside the
// checkout, and a name the wire refuses, is left out.
fn paths(store: &Store, row: &mut Object, data: &Object, gitdir: &Path) -> Result<()> {
    let closes = ["PostToolUse", "PostToolUseFailure"].contains(&text(row, "event")?);
    let tool = row.get("tool_name").and_then(Value::as_str);
    let files = data.get(TOOL_FILES).and_then(Value::as_array);
    let (Some(files), true, true) = (
        files,
        closes && tool.is_some_and(crate::file_tool),
        row.contains_key("repository_ref"),
    ) else {
        return Ok(());
    };
    if !store.accepts(&PATHS)? {
        return Ok(());
    }
    let Some(top) = checkout::top(gitdir) else {
        return Ok(());
    };
    let cwd = Path::new(text(data, "cwd")?);
    let mut found = Vec::<Value>::new();
    for file in files.iter().filter_map(Value::as_str) {
        let inside = checkout::inside(&top, &cwd.join(file));
        if let Some(path) = inside.filter(|path| crate::repository_path(path))
            && !found.iter().any(|seen| seen == &path)
        {
            found.push(path.into());
        }
    }
    if !found.is_empty() {
        row.insert("paths".into(), found.into());
    }
    Ok(())
}
// The kind of a command rides on the row that closes its call. A URL in the
// output names a record only where the command makes or changes one: the
// output of a command that reads names what the session looked at.
fn outcomes(store: &Store, row: &mut Object, data: &Object, gitdir: Option<&Path>) -> Result<()> {
    let ended = text(row, "event")? == "PostToolUse";
    let closes = (ended || text(row, "event")? == "PostToolUseFailure")
        && row.get("tool_name") == Some(&json!("Bash"));
    let Some(kinds) = data
        .get(TOOL_COMMANDS)
        .filter(|_| closes && in_repository(row))
    else {
        return Ok(());
    };
    if !store.accepts(&OUTCOMES)? {
        return Ok(());
    }
    let acts = kinds.as_array().is_some_and(|kinds| {
        kinds
            .iter()
            .filter_map(Value::as_str)
            .any(outcomes::acts_on_github)
    });
    row.insert("command_kinds".into(), kinds.clone());
    if !acts || !ended {
        return Ok(());
    }
    let mut urls = data
        .get(TOOL_URLS)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for url in named_records(row, data, gitdir) {
        if urls.len() < outcomes::MAX_URLS && !urls.contains(&json!(url)) {
            urls.push(url.into());
        }
    }
    if !urls.is_empty() {
        row.insert("outcome_urls".into(), urls.into());
    }
    Ok(())
}
// The records that a command named by its argument, where its output shows
// that it acted on them. `gh` takes a bare number in the repository of a
// remote that it picks, so that is the row's repository only where each
// remote of the checkout names it.
fn named_records(row: &Object, data: &Object, gitdir: Option<&Path>) -> Vec<String> {
    let Some(records) = data.get(TOOL_RECORDS).and_then(Value::as_array) else {
        return Vec::new();
    };
    if outcomes::AMBIENT
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return Vec::new();
    }
    let quiet = data.get(TOOL_QUIET) == Some(&json!(true));
    let closed: Vec<String> = data
        .get(TOOL_CLOSED)
        .and_then(Value::as_array)
        .map(|closed| {
            closed
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let checkout = row
        .get("repository_ref")
        .and_then(Value::as_str)
        .filter(|reference| {
            gitdir
                .and_then(checkout::sole_repository)
                .is_some_and(|found| found.eq_ignore_ascii_case(reference))
        });
    records
        .iter()
        .filter_map(|record| {
            let (kind, record) = (record.get(0)?.as_str()?, record.get(1)?.as_str()?);
            let url = outcomes::record_url(record, checkout)?;
            outcomes::confirmed(kind, &url, quiet, &closed).then_some(url)
        })
        .collect()
}
/// The Codex event for one request to the model. It is never a row.
const MODEL_REQUEST: &str = "PostModelRequest";
/// The counts of a model request as Codex names them, in the order of
/// `crate::TOKEN_COUNTS`.
const REQUEST_COUNTS: [&str; crate::TOKEN_COUNTS.len()] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
    "total_tokens",
];

fn turn(row: &Object) -> Option<Turn<'_>> {
    let named = |key| row.get(key).and_then(Value::as_str);
    Some(Turn {
        session_id: named("session_id")?,
        agent_id: named("agent_id"),
        turn_id: named("turn_id")?,
    })
}
// Codex reports the tokens of each model request, and the wire takes one sum
// for a turn. The hook adds on this machine from the first request, also
// before the server accepts the sum: a sum that starts in the middle of a
// turn is a wrong number. A request that was cancelled has no counts.
fn count_tokens(store: &Store, row: &Object, data: &Object) -> Result<()> {
    let usage = data.get("token_usage").and_then(Value::as_object);
    let (Some(usage), Some(turn), 2) = (usage, turn(row), crate::wire_version(&store.config))
    else {
        return Ok(());
    };
    if !in_repository(row) {
        return Ok(());
    }
    let mut used = Tokens::default();
    for (count, name) in used.iter_mut().zip(REQUEST_COUNTS) {
        *count = match usage.get(name) {
            None => 0,
            Some(n) => match n.as_u64().filter(|n| *n <= crate::MAX_TOKENS) {
                Some(n) => n,
                None => return Ok(()),
            },
        };
    }
    store.add_tokens(&turn, used, nanos_now()?)
}
// The row that ends a turn takes the turn's sum, the main thread's `Stop` its
// own and a subagent's `SubagentStop` its own. A sum past the wire's limits
// is left out: a part of it is a wrong number.
fn token_usage(store: &Store, row: &mut Object) -> Result<()> {
    if row.get("runtime") != Some(&json!(Vendor::Codex.runtime()))
        || !["Stop", "SubagentStop"].contains(&text(row, "event")?)
    {
        return Ok(());
    }
    let Some(turn) = turn(row) else {
        return Ok(());
    };
    let Some((used, requests)) = store.take_tokens(&turn)? else {
        return Ok(());
    };
    if !store.accepts(&TOKEN_USAGE)?
        || requests > crate::MAX_MODEL_REQUESTS
        || used.iter().any(|n| *n > crate::MAX_TOKENS)
    {
        return Ok(());
    }
    let usage: Object = crate::TOKEN_COUNTS
        .iter()
        .zip(used)
        .map(|(name, n)| ((*name).to_owned(), n.into()))
        .collect();
    row.insert("token_usage".into(), usage.into());
    row.insert("model_request_count".into(), requests.into());
    Ok(())
}
// Only a push of the checkout's own branch is read, to the remote that names
// the repository. Another checkout cannot have this branch, so its push during
// the call goes elsewhere. A saved upstream can be a shared branch, such as
// the one this branch started from, so there only a push of HEAD is this call's.
fn pushes(store: &Store, row: &mut Object, gitdir: &Path, opened: i64, closed: i64) -> Result<()> {
    const SECOND: i64 = 1_000_000_000;
    if !row.contains_key("repository_ref") || !store.accepts(&PUSHES)? {
        return Ok(());
    }
    let checkout::Head {
        branch: Some(local),
        commit,
    } = checkout::head(gitdir)
    else {
        return Ok(());
    };
    let (since, until) = (opened.div_euclid(SECOND), closed.div_euclid(SECOND));
    let mut found = Vec::<Value>::new();
    for (branch, log) in checkout::push_logs(gitdir, &local) {
        for sha in reflog::pushed(&log, since, until) {
            if branch == local || Some(&sha) == commit.as_ref() {
                found.push(json!({"branch": branch, "sha": sha}));
            }
        }
    }
    if !found.is_empty() {
        row.insert("pushes".into(), found.into());
    }
    Ok(())
}
// Read where a session or a turn starts or ends: a branch can change between them.
fn checkout_state(store: &Store, row: &mut Object, gitdir: &Path) -> Result<()> {
    const BOUNDARIES: [&str; 5] = [
        "SessionStart",
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ];
    let boundary = BOUNDARIES.contains(&text(row, "event")?);
    if !boundary || !store.accepts(&CHECKOUT_STATE)? {
        return Ok(());
    }
    let head = checkout::head(gitdir);
    for (field, value) in [
        ("branch", head.branch),
        ("head_sha", head.commit),
        ("checkout_key", reflog::checkout_key(gitdir)),
    ] {
        if let Some(value) = value {
            row.insert(field.into(), value.into());
        }
    }
    Ok(())
}
fn nanos_now() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
    )?)
}
fn linked(state: &Path, row: &mut Object, appended: Appended, overlap: u64) {
    match appended {
        Appended::Commits(shas) if shas.is_empty() => {}
        Appended::Commits(shas) => {
            row.insert("commits".into(), json!(shas));
            row.insert("overlap_count".into(), overlap.into());
        }
        Appended::Gap(gap) => {
            if gap == "reflog_rewritten" {
                drops::note(
                    state,
                    "reflog_rotated",
                    row.get("event").and_then(Value::as_str),
                );
            }
            row.insert("commit_gap".into(), gap.into());
        }
    }
}
fn input_reason(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if error.is::<serde_json::Error>() {
        return "invalid_json";
    }
    drop_reason(error)
}
// Past input parsing, unparseable JSON is registration state: settings, the
// manifest or the saved scope, never the hook event.
fn drop_reason(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if error.is::<serde_json::Error>() {
        return "stale_plan";
    }
    if let Some(e) = error.downcast_ref::<rustix::io::Errno>() {
        return if *e == rustix::io::Errno::WOULDBLOCK {
            "busy"
        } else {
            "error"
        };
    }
    if let Some(e) = error.downcast_ref::<std::io::Error>() {
        return match e.kind() {
            std::io::ErrorKind::PermissionDenied => "permission",
            _ => "error",
        };
    }
    if let Some(rusqlite::Error::SqliteFailure(e, _)) = error.downcast_ref::<rusqlite::Error>() {
        return match e.code {
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => "busy",
            _ => "error",
        };
    }
    match error.to_string().as_str() {
        "outside_scope" => "outside_scope",
        "unknown_repository" => "unknown_repository",
        "spool_full" => "spool_full",
        "observation_conflict" => "observation_conflict",
        "revoked" => "revoked",
        "invalid_metadata" => "invalid_metadata",
        "invalid_prompt_id" => "invalid_prompt_id",
        "invalid_tool_use_id" => "invalid_tool_use_id",
        "invalid_agent_id" => "invalid_agent_id",
        "input_too_large" => "input_too_large",
        "invalid_event" | "invalid_cwd" | "reserved_session" => "invalid",
        "owned_entry_missing"
        | "owned_entry_changed"
        | "executable_changed"
        | "scope_changed"
        | "plan_changed"
        | "registration_not_active"
        | "invalid_registration"
        | "repair_required"
        | "incompatible_spool" => "stale_plan",
        "private_state_required"
        | "symlink_path"
        | "unsafe_ancestor"
        | "unsafe_settings"
        | "untrusted_executable"
        | "native_executable_required" => "permission",
        _ => "error",
    }
}
/// Cheap checks run first so out-of-scope events never hash the executable,
/// parse settings or open SQLite. Every refusal after the plan loads is counted.
pub fn hook(plan_path: &Path, raw: Result<Vec<u8>>) -> Result<()> {
    hook_for(plan_path, raw, Vendor::Claude)
}
pub fn hook_for(plan_path: &Path, raw: Result<Vec<u8>>, selected: Vendor) -> Result<()> {
    let p = load(plan_path)?;
    if vendor(&p)? != selected {
        return Err("scope_changed".into());
    }
    let data = raw.and_then(|raw| fields(&raw, selected));
    let state = Path::new(text(&p, "state")?);
    let data = data.inspect_err(|error| drops::note(state, input_reason(error.as_ref()), None))?;
    let outcome = capture(plan_path, &p, state, &data);
    if let Err(error) = &outcome {
        // `fields` accepted only an event this harness names.
        let event = data.get("hook_event_name").and_then(Value::as_str);
        let reason = drop_reason(error.as_ref());
        // A model request is never a row, so one outside the recording scope
        // is no lost row: the rows of its session are counted.
        let unscoped = ["outside_scope", "unknown_repository"].contains(&reason);
        if !(unscoped && event == Some(MODEL_REQUEST)) {
            drops::note(state, reason, event);
        }
    }
    outcome
}
fn active(plan_path: &Path, p: &Object) -> Result<()> {
    let m = manifest(plan_path, p)?;
    if !["prepared", "installed"].contains(&text(&m, "status")?) {
        return Err("registration_not_active".into());
    }
    Ok(())
}
fn capture(plan_path: &Path, p: &Object, state: &Path, data: &Object) -> Result<()> {
    active(plan_path, p)?;
    if crate::pairing::revoked(state) {
        return Err("revoked".into());
    }
    let scope = p
        .get("scope")
        .and_then(Value::as_object)
        .ok_or("invalid_scope")?;
    let session = text(data, "session_id")?;
    let normalized = if session.starts_with(SELF_TEST) {
        None
    } else {
        Some(normalize(data, scope, state)?)
    };
    trusted_executable(p, state)?;
    let _lock = lock(state, true)?;
    active(plan_path, p)?;
    let (_, doc) = settings(Path::new(text(p, "settings")?))?;
    owned_plan(&doc, p)?;
    let mut store = Store::open(state, None)?;
    if *scope != store.config {
        return Err("scope_changed".into());
    }
    let Some((mut row, gitdir)) = normalized else {
        return store.self_test(session);
    };
    // The server gives a new event its meaning before the hook sends one.
    // Until then the event is not a row and not a drop.
    if !store.accepts_event(text(&row, "event")?)? {
        return release(&store, &row);
    }
    if text(&row, "event")? == MODEL_REQUEST {
        return count_tokens(&store, &row, data);
    }
    if store.accepts(&DECLARED_RUN)?
        && let Some(run) = declared_run()
    {
        row.insert("declared_run_ref".into(), run.into());
    }
    if let Some(gitdir) = &gitdir {
        bracket(&store, state, &mut row, gitdir)?;
        checkout_state(&store, &mut row, gitdir)?;
        paths(&store, &mut row, data, gitdir)?;
    }
    prompt_facts(&store, &mut row, data)?;
    session_mode(&store, &mut row, data)?;
    tool_timing(&store, &mut row, data)?;
    outcomes(&store, &mut row, data, gitdir.as_deref())?;
    token_usage(&store, &mut row)?;
    release(&store, &row)?;
    // A racing duplicate has the same UUID but a new observation timestamp.
    // The store's conflict refusal keeps the first observation unrewritten.
    store.collect(&serde_json::to_vec(&row)?)
}
// No tool call of a turn is still running where the turn starts or ends.
fn release(store: &Store, row: &Object) -> Result<()> {
    const TURN_EDGES: [&str; 5] = [
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "SessionEnd",
        "Interrupt",
    ];
    if TURN_EDGES.contains(&text(row, "event")?) {
        store.release_brackets(text(row, "session_id")?, nanos_now()?)?;
    }
    Ok(())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(original: Value) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = crate::tempdir();
        let root = dir.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let state = root.join("state");
        let repo = root.join("repo");
        for path in [&state, &repo] {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let exe = root.join("collector");
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = object(include_bytes!("../tests/fixtures/scope.json")).unwrap();
        config.insert("repository".into(), json!(repo));
        Store::open(&state, Some(&serde_json::to_vec(&config).unwrap())).unwrap();
        let path = root.join("settings.json");
        let raw = serde_json::to_vec(&original).unwrap();
        fs::write(&path, &raw).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let plan_path = root.join("plan.json");
        let absent: Vec<_> = EVENTS
            .iter()
            .filter(|e| original.get("hooks").and_then(|h| h.get(**e)).is_none())
            .collect();
        let p = json!({"version":1,"state":state,"settings":path,"plan":plan_path,
            "scope":config,"executable":exe,"executable_sha256":executable(&exe).unwrap().1,
            "settings_sha256":hash(&raw),"entry":entry(&plan_path, exe.to_str().unwrap()).unwrap(),
            "absent_events":absent,"absent_hooks":original.get("hooks").is_none()});
        fs::write(&plan_path, serde_json::to_vec(&p).unwrap()).unwrap();
        fs::set_permissions(&plan_path, fs::Permissions::from_mode(0o600)).unwrap();
        (dir, plan_path)
    }

    #[test]
    fn removal_recovers_every_durable_boundary() {
        for original in [
            json!({}),
            json!({"hooks":{}}),
            json!({"hooks":{"Stop":[],"Other":[{"keep":true}]},"secret":"NEVER_BACK_UP"}),
        ] {
            // Stop after each persisted boundary, drop all stack state/locks,
            // then re-enter the public API from disk. No production fault knobs.
            for stage in [
                "prepared",
                "applied_settings",
                "removing",
                "removed_settings",
                "removed",
            ] {
                let (dir, plan) = fixture(original.clone());
                let settings_path = dir.path().join("settings.json");
                let p = load(&plan).unwrap();
                if ["prepared", "applied_settings"].contains(&stage) {
                    INTERRUPT.with(|point| point.set(Some(stage)));
                    assert!(apply(&plan).is_err());
                } else {
                    apply(&plan).unwrap();
                    // Preserve edits made by the customer after installation.
                    let (raw, mut doc) = settings(&settings_path).unwrap();
                    doc.insert("later".into(), json!(true));
                    replace(
                        &settings_path,
                        &serde_json::to_vec_pretty(&doc).unwrap(),
                        &raw,
                    )
                    .unwrap();
                    INTERRUPT.with(|point| point.set(Some(stage)));
                    assert!(remove(&plan).is_err());
                }
                INTERRUPT.with(|point| point.set(None));
                let m = manifest(&plan, &p).unwrap();
                let expected_status = match stage {
                    "prepared" | "applied_settings" => "prepared",
                    "removing" | "removed_settings" => "removing",
                    _ => "removed",
                };
                assert_eq!(m["status"], expected_status);
                let (_, doc) = settings(&settings_path).unwrap();
                if ["applied_settings", "removing"].contains(&stage) {
                    owned_plan(&doc, &p).unwrap();
                } else {
                    assert!(owned_plan(&doc, &p).is_err());
                }
                if ["removing", "removed_settings", "removed"].contains(&stage) {
                    // An inactive registration blocks capture before any store work.
                    let event = json!({"hook_event_name": "Stop", "session_id": "s",
                        "cwd": dir.path().join("repo")});
                    assert_eq!(
                        hook(&plan, Ok(serde_json::to_vec(&event).unwrap()))
                            .unwrap_err()
                            .to_string(),
                        "registration_not_active"
                    );
                    // Removal retry works without a usable spool or executable.
                    fs::remove_dir_all(dir.path().join("state")).unwrap();
                    fs::remove_file(dir.path().join("collector")).unwrap();
                }
                remove(&plan).unwrap();
                let mut expected = original.clone();
                if !["prepared", "applied_settings"].contains(&stage) {
                    expected["later"] = json!(true);
                }
                assert_eq!(Value::Object(settings(&settings_path).unwrap().1), expected);
                let before = read(&settings_path).unwrap();
                let receipt = read(&manifest_path(&plan)).unwrap();
                remove(&plan).unwrap();
                assert_eq!(read(&settings_path).unwrap(), before);
                assert_eq!(read(&manifest_path(&plan)).unwrap(), receipt);
                assert_eq!(manifest(&plan, &p).unwrap()["status"], "removed");
                assert!(
                    !String::from_utf8(receipt)
                        .unwrap()
                        .contains("NEVER_BACK_UP")
                );
            }
        }
    }

    #[test]
    fn apply_keeps_key_order_and_layout_so_removal_restores_the_original_bytes() {
        let (dir, plan) = fixture(json!({}));
        let path = dir.path().join("settings.json");
        let original = b"{\n    \"model\": \"opus\",\n    \"hooks\": {\n        \"UserPromptSubmit\": [\n            {\n                \"hooks\": [\n                    {\n                        \"type\": \"command\",\n                        \"command\": \"codegraph prompt\"\n                    }\n                ]\n            }\n        ]\n    },\n    \"env\": {\n        \"B\": 1.5,\n        \"A\": [\n            true,\n            null\n        ]\n    }\n}\n";
        fs::write(&path, original).unwrap();
        let mut p = load(&plan).unwrap();
        p.insert("settings_sha256".into(), json!(hash(original)));
        p.insert(
            "absent_events".into(),
            json!(
                EVENTS
                    .iter()
                    .filter(|e| **e != "UserPromptSubmit")
                    .collect::<Vec<_>>()
            ),
        );
        p.insert("absent_hooks".into(), json!(false));
        fs::write(&plan, serde_json::to_vec(&p).unwrap()).unwrap();
        apply(&plan).unwrap();
        let applied = String::from_utf8(read_settings(&path).unwrap()).unwrap();
        assert!(applied.starts_with("{\n    \"model\": \"opus\",\n    \"hooks\": {\n        \"UserPromptSubmit\": [\n            {\n                \"hooks\": [\n                    {\n                        \"type\": \"command\",\n                        \"command\": \"codegraph prompt\""));
        assert!(applied.ends_with("}\n"));
        remove(&plan).unwrap();
        assert_eq!(read_settings(&path).unwrap(), original);
    }

    #[test]
    fn removal_retry_refuses_ambiguous_post_replace_edits() {
        let (dir, plan) = fixture(json!({"hooks":{"Stop":[]}}));
        apply(&plan).unwrap();
        INTERRUPT.with(|point| point.set(Some("removed_settings")));
        assert!(remove(&plan).is_err());
        INTERRUPT.with(|point| point.set(None));
        let path = dir.path().join("settings.json");
        let (raw, mut doc) = settings(&path).unwrap();
        doc.insert("later".into(), json!(true));
        replace(&path, &serde_json::to_vec_pretty(&doc).unwrap(), &raw).unwrap();
        let before = read(&path).unwrap();
        let receipt = read(&manifest_path(&plan)).unwrap();
        assert!(remove(&plan).is_err());
        assert_eq!(read(&path).unwrap(), before);
        assert_eq!(read(&manifest_path(&plan)).unwrap(), receipt);
    }

    #[test]
    fn an_interrupted_write_leaves_a_backup_of_the_original_with_its_mode() {
        let (dir, plan) = fixture(json!({"env": {"TOKEN": "secret"}}));
        let path = dir.path().join("settings.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let original = fs::read(&path).unwrap();
        INTERRUPT.with(|point| point.set(Some("applied_settings")));
        assert!(apply_with_backup(&plan).is_err());
        INTERRUPT.with(|point| point.set(None));
        let backup = dir.path().join("settings.json.devdiary-backup");
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(fs::metadata(&backup).unwrap().mode() & 0o777, 0o640);
        assert!(!fs::read_to_string(&plan).unwrap().contains("secret"));
    }

    #[test]
    fn a_successful_write_keeps_its_backup_until_it_is_discarded() {
        let (dir, plan) = fixture(json!({}));
        let path = dir.path().join("settings.json");
        let original = fs::read(&path).unwrap();
        apply_with_backup(&plan).unwrap();
        let backup = dir.path().join("settings.json.devdiary-backup");
        assert_eq!(fs::read(&backup).unwrap(), original);
        discard_backup(&path).unwrap();
        assert!(!backup.exists());
        discard_backup(&path).unwrap();
    }

    #[test]
    fn a_registration_is_started_from_its_first_write_until_it_is_removed() {
        let (dir, plan) = fixture(json!({}));
        let path = dir.path().join("settings.json");
        assert_eq!(started(&plan).unwrap(), None);
        INTERRUPT.with(|point| point.set(Some("prepared")));
        assert!(apply(&plan).is_err());
        INTERRUPT.with(|point| point.set(None));
        assert_eq!(started(&plan).unwrap(), Some(path.clone()));
        apply(&plan).unwrap();
        assert_eq!(started(&plan).unwrap(), Some(path));
        remove(&plan).unwrap();
        assert_eq!(started(&plan).unwrap(), None);
    }

    #[test]
    fn an_installed_registration_whose_original_was_restored_is_removed_without_a_write() {
        let (dir, plan) = fixture(json!({"hooks": {"Stop": []}}));
        let path = dir.path().join("settings.json");
        let original = fs::read(&path).unwrap();
        apply_with_backup(&plan).unwrap();
        restore(&path).unwrap();
        remove(&plan).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        let p = load(&plan).unwrap();
        assert_eq!(manifest(&plan, &p).unwrap()["status"], "removed");
    }

    #[test]
    fn restoring_puts_the_backup_back_and_removes_it() {
        let (dir, _) = fixture(json!({}));
        let path = dir.path().join("settings.json");
        let backup = dir.path().join("settings.json.devdiary-backup");
        fs::write(&backup, b"{\"model\":\"before\"}").unwrap();
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o640)).unwrap();
        restore(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"model\":\"before\"}");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        assert!(!backup.exists());
    }

    #[test]
    fn a_plan_of_an_older_release_names_fewer_events_and_still_loads() {
        let (_dir, plan) = fixture(json!({}));
        let written = load(&plan).unwrap();
        assert_eq!(written["absent_events"].as_array().unwrap().len(), 15);
        let later = Vendor::Claude.added_later();
        let first: Vec<_> = EVENTS.iter().filter(|e| !later.contains(e)).collect();
        let with = |more: &[&str]| {
            let mut p = written.clone();
            let events: Vec<_> = first
                .iter()
                .map(|e| **e)
                .chain(more.iter().copied())
                .collect();
            p.insert("absent_events".into(), json!(events));
            fs::write(&plan, serde_json::to_vec(&p).unwrap()).unwrap();
            load(&plan).map(|_| ())
        };
        assert!(with(&[]).is_ok(), "0.4: 9 events");
        assert!(with(&["PermissionRequest"]).is_ok(), "0.6: 10 events");
        assert!(with(&["PermissionRequest", "StopFailure"]).is_err());
        assert!(with(&["PermissionRequest", "StopFailure", "PermissionDenied"]).is_err());
        assert!(with(&later[..4]).is_ok(), "13 events");
        assert!(with(&later[..5]).is_err());
        assert!(with(later).is_ok());
    }

    #[test]
    fn a_type_valid_original_presence_change_is_refused_before_any_write() {
        for (original, change) in [
            (
                json!({"hooks": {"Stop": []}}),
                json!({"absent_events": EVENTS}),
            ),
            (json!({}), json!({"absent_hooks": false})),
            (json!({"hooks": {}}), json!({"absent_hooks": true})),
        ] {
            let (dir, plan) = fixture(original);
            let path = dir.path().join("settings.json");
            let before = fs::read(&path).unwrap();
            let mut p = load(&plan).unwrap();
            for (key, value) in change.as_object().unwrap() {
                p.insert(key.clone(), value.clone());
            }
            fs::write(&plan, serde_json::to_vec(&p).unwrap()).unwrap();
            assert!(apply_with_backup(&plan).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
            assert!(!manifest_path(&plan).exists());
            assert!(!dir.path().join("settings.json.devdiary-backup").exists());
        }
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const KEPT: &str = "codegraph hook prompt";

    /// A folder with a settings file, and the paths an earlier install's entries name.
    struct Machine {
        dir: tempfile::TempDir,
        settings: PathBuf,
    }
    impl Machine {
        fn new() -> Self {
            let dir = crate::tempdir();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let settings = dir.path().join("hooks.json");
            Self { dir, settings }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        /// Settings whose Stop and SessionStart hold the entries of `exe` and
        /// `plan`, beside a hook of the person's own.
        fn write(&self, exe: &Path, plan: &Path, vendor: Vendor) -> Vec<u8> {
            let ours = entry_for(plan, exe.to_str().unwrap(), vendor).unwrap();
            let kept = json!({"hooks": [{"type": "command", "command": KEPT}]});
            let doc = json!({"model": "fixture", "hooks": {
                "SessionStart": [ours],
                "Stop": [kept, ours],
            }});
            let raw = serde_json::to_vec_pretty(&doc).unwrap();
            fs::write(&self.settings, &raw).unwrap();
            fs::set_permissions(&self.settings, fs::Permissions::from_mode(0o640)).unwrap();
            raw
        }
        fn shown(&self) -> Vec<String> {
            devdiary_entries(&self.settings)
                .unwrap()
                .iter()
                .map(Entry::line)
                .collect()
        }
    }

    #[test]
    fn an_entry_is_read_back_from_the_command_setup_writes() {
        let m = Machine::new();
        let exe = m.path("it's/0.4.0/devdiary");
        let plan = m.path("plans/codex-1.json");
        m.write(&exe, &plan, Vendor::Codex);
        let found = devdiary_entries(&m.settings).unwrap();
        assert_eq!(found.len(), 2);
        for entry in &found {
            assert_eq!(entry.executable, exe);
            assert_eq!(entry.plan, plan);
        }
        assert_eq!(
            found.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(),
            ["SessionStart", "Stop"]
        );
        assert!(
            found[1].line().starts_with("Stop: '"),
            "{}",
            found[1].line()
        );
    }

    #[test]
    fn a_command_that_only_looks_like_an_entry_is_not_one() {
        for command in [
            "'/x/devdiary' hook codex '/x/plan.json'",
            "'/x/devdiary' hook codex '/x/plan.json' >/dev/null 2>&1 || : ; rm -rf ~",
            "/x/devdiary hook codex /x/plan.json >/dev/null 2>&1 || :",
            "'/x/devdiary' hook pi '/x/plan.json' >/dev/null 2>&1 || :",
        ] {
            assert_eq!(devdiary_command(command), None, "{command}");
        }
    }

    #[test]
    fn an_entry_is_stale_when_its_binary_or_its_plan_is_gone() {
        let m = Machine::new();
        let (exe, plan) = (m.path("devdiary"), m.path("plan.json"));
        let entry = |exe: &Path, plan: &Path| Entry {
            event: "Stop".into(),
            command: String::new(),
            executable: exe.into(),
            plan: plan.into(),
        };
        assert!(entry(&exe, &plan).stale());
        fs::write(&exe, b"").unwrap();
        assert!(entry(&exe, &plan).stale());
        fs::write(&plan, b"{}").unwrap();
        assert!(!entry(&exe, &plan).stale());
        fs::remove_file(&exe).unwrap();
        assert!(entry(&exe, &plan).stale());
    }

    #[test]
    fn preflight_lists_the_entries_and_refuses_a_mention_it_cannot_read() {
        let m = Machine::new();
        let (exe, plan) = (m.path("gone/devdiary"), m.path("gone/plan.json"));
        let raw = m.write(&exe, &plan, Vendor::Claude);
        let checked = preflight(&m.settings).unwrap();
        assert_eq!(checked.digest, hash(&raw));
        assert_eq!(checked.entries.len(), 2);
        assert!(checked.entries.iter().all(Entry::stale));

        let mut doc: Value = serde_json::from_slice(&raw).unwrap();
        doc["note"] = json!("'/x/devdiary' hook claude '/x/plan.json'");
        fs::write(&m.settings, serde_json::to_vec(&doc).unwrap()).unwrap();
        let refused = preflight(&m.settings).unwrap_err();
        let refusal = refused.downcast_ref::<Refusal>().unwrap();
        assert_eq!(refusal.code, "already_registered");
        assert_eq!(refusal.file, m.settings);
        assert_eq!(
            refusal.detail.as_deref(),
            Some("1 DevDiary hook entry that setup cannot read")
        );
    }

    #[test]
    fn removing_stale_entries_keeps_a_copy_and_every_other_hook() {
        let m = Machine::new();
        let (exe, plan) = (m.path("gone/devdiary"), m.path("gone/plan.json"));
        let raw = m.write(&exe, &plan, Vendor::Codex);
        let (digest, copy) = remove_stale(&m.settings, &hash(&raw), &m.shown()).unwrap();

        let left = fs::read(&m.settings).unwrap();
        assert_eq!(digest, hash(&left));
        let doc: Value = serde_json::from_slice(&left).unwrap();
        assert_eq!(
            doc,
            json!({"model": "fixture", "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": KEPT}]}],
            }})
        );
        assert!(
            left.starts_with(b"{\n  \"hooks\": {\n"),
            "the layout is kept"
        );
        assert_eq!(fs::metadata(&m.settings).unwrap().mode() & 0o777, 0o640);

        assert_eq!(copy.parent(), m.settings.parent());
        let name = copy.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("hooks.json.devdiary-stale-"), "{name}");
        assert_eq!(fs::read(&copy).unwrap(), raw);
        assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o777, 0o640);
        assert!(preflight(&m.settings).unwrap().entries.is_empty());
        assert!(
            !backup(&m.settings).exists(),
            "not the interrupted-run copy"
        );
    }

    #[test]
    fn a_hook_grouped_with_an_entry_stays_when_the_entry_goes() {
        let m = Machine::new();
        let (exe, plan) = (m.path("gone/devdiary"), m.path("gone/plan.json"));
        let mut item = entry_for(&plan, exe.to_str().unwrap(), Vendor::Claude).unwrap();
        item["hooks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "command", "command": KEPT}));
        let raw = serde_json::to_vec(&json!({"hooks": {"Stop": [item], "Other": []}})).unwrap();
        fs::write(&m.settings, &raw).unwrap();
        fs::set_permissions(&m.settings, fs::Permissions::from_mode(0o600)).unwrap();
        remove_stale(&m.settings, &hash(&raw), &m.shown()).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(&m.settings).unwrap()).unwrap();
        assert_eq!(
            doc,
            json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": KEPT}]}], "Other": []}})
        );
    }

    #[test]
    fn removal_refuses_a_changed_file_or_an_entry_that_is_not_stale() {
        let m = Machine::new();
        let (exe, plan) = (m.path("devdiary"), m.path("plan.json"));
        let raw = m.write(&exe, &plan, Vendor::Codex);
        let shown = m.shown();
        let changed = remove_stale(&m.settings, &hash(b"other"), &shown).unwrap_err();
        assert_eq!(changed.to_string(), "stale_plan");
        let fewer = remove_stale(&m.settings, &hash(&raw), &shown[..1]).unwrap_err();
        assert_eq!(fewer.to_string(), "stale_plan");
        // The binary came back after consent, so its entries work again.
        fs::write(&exe, b"").unwrap();
        fs::write(&plan, b"{}").unwrap();
        let working = remove_stale(&m.settings, &hash(&raw), &shown).unwrap_err();
        assert_eq!(working.to_string(), "stale_plan");
        assert_eq!(fs::read(&m.settings).unwrap(), raw);
        let names: Vec<_> = fs::read_dir(m.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains("devdiary-stale"))
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn stale_entries_leave_out_the_install_s_own() {
        let m = Machine::new();
        let (exe, own) = (m.path("devdiary"), m.path("own.json"));
        let ours = entry_for(&own, exe.to_str().unwrap(), Vendor::Claude).unwrap();
        let gone = entry_for(&m.path("gone.json"), exe.to_str().unwrap(), Vendor::Claude).unwrap();
        let raw = serde_json::to_vec(&json!({"hooks": {"Stop": [ours, gone]}})).unwrap();
        fs::write(&m.settings, raw).unwrap();
        assert_eq!(stale_entries(&m.settings, Some(&own)), 1);
        assert_eq!(stale_entries(&m.settings, None), 2);
        assert_eq!(stale_entries(&m.path("missing.json"), None), 0);
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    fn parsed(input: Value, vendor: Vendor) -> Object {
        let raw = json!({"hook_event_name": "PostToolUse", "session_id": "s", "cwd": "/r",
            "tool_name": "Edit", "tool_input": input});
        fields(&serde_json::to_vec(&raw).unwrap(), vendor).unwrap()
    }
    fn files(input: Value) -> Option<Value> {
        parsed(input, Vendor::Claude).get(TOOL_FILES).cloned()
    }

    #[test]
    fn only_the_file_name_of_a_tool_input_is_kept() {
        let edit =
            json!({"file_path": "/r/src/a.rs", "old_string": "PRIVATE", "new_string": "PRIVATE"});
        let data = parsed(edit, Vendor::Claude);
        assert_eq!(data[TOOL_FILES], json!(["/r/src/a.rs"]));
        assert!(!serde_json::to_string(&data).unwrap().contains("PRIVATE"));
        assert_eq!(
            files(json!({"notebook_path": "/r/n.ipynb", "new_source": "PRIVATE"})),
            Some(json!(["/r/n.ipynb"]))
        );
        for other in [
            json!("/r/a.rs"),
            json!(7),
            json!(null),
            json!([{"file_path": "/r/a.rs"}]),
            json!({"file_path": 7}),
            json!({"file_path": ""}),
            json!({"file_path": "x".repeat(MAX_FILE_NAME + 1)}),
            json!({"pattern": "/r/a.rs", "path": "/r"}),
            json!({"command": "cat /r/a.rs"}),
        ] {
            assert_eq!(files(other.clone()), None, "{other}");
        }
    }

    #[test]
    fn a_patch_names_its_files_in_its_headers() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-PRIVATE\n+PRIVATE\n\
            +*** Add File: not/a/header\n*** Add File: docs/b.md\r\n+PRIVATE\n\
            *** Delete File: old.txt\n*** Update File: c.rs\n*** Move to: d.rs\n*** End Patch\n";
        let data = parsed(json!({"command": patch}), Vendor::Codex);
        assert_eq!(
            data[TOOL_FILES],
            json!(["src/a.rs", "docs/b.md", "old.txt", "c.rs", "d.rs"])
        );
        assert!(!serde_json::to_string(&data).unwrap().contains("PRIVATE"));
        let many: String = (0..12).map(|i| format!("*** Add File: f{i}\n")).collect();
        let kept = files(json!({"command": many})).unwrap();
        assert_eq!(kept.as_array().unwrap().len(), MAX_FILES);
        assert_eq!(kept[7], "f7");
    }

    #[test]
    fn an_input_key_with_the_parser_s_own_name_is_not_kept() {
        let raw = json!({"hook_event_name": "PostToolUse", "session_id": "s", "cwd": "/r",
            "tool_files": ["/r/forged"], "prompt_origin": "harness"});
        let data = fields(&serde_json::to_vec(&raw).unwrap(), Vendor::Claude).unwrap();
        assert_eq!(data.get(TOOL_FILES), None);
        assert_eq!(data.get(HARNESS_ORIGIN), None);
    }
}
