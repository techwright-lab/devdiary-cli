use crate::{
    MAX_WIRE, Object, Result, drops, endpoint, exit::Refusal, freeze, orchestrators, receipt,
    reflog::Mark, scope,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const DB: &str = "collector-rust-v1.sqlite3";
const APP_ID: i64 = 1145328177;
const VERSION: i64 = 2;
pub(crate) const SETTINGS_LOCK: &str = "claude-settings.lock";
pub(crate) const FINGERPRINT: &str = "executable-fingerprint";
const REFS: &str = "repository-refs.json";
const MAX_REFS: u64 = 262144;
const SCOPE_PATH: &str = "/ingest/v1/collector/scope";
// Collectors older than this header refuse a scope reply with any key they do not
// know, so the server may send an optional key only when it is listed here.
const SCOPE_KEYS_HEADER: &str = "DevDiary-Scope-Keys";
/// Wire fields the hook sends only after a scope reply answers `true` to their key.
pub(crate) struct Gate {
    key: &'static str,
    fields: &'static [&'static str],
    refusal: &'static str,
}
pub(crate) const DECLARED_RUN: Gate = Gate {
    key: "accepts_declared_run_ref",
    fields: &["declared_run_ref"],
    refusal: "declared_run_not_accepted",
};
pub(crate) const CHECKOUT_STATE: Gate = Gate {
    key: "accepts_checkout_state",
    fields: &["branch", "head_sha", "checkout_key"],
    refusal: "checkout_state_not_accepted",
};
pub(crate) const PROMPT_FACTS: Gate = Gate {
    key: "accepts_prompt_origin",
    fields: &["prompt_origin", "prompt_repeat"],
    refusal: "prompt_facts_not_accepted",
};
pub(crate) const SESSION_MODE: Gate = Gate {
    key: "accepts_session_mode",
    fields: &[
        "permission_mode",
        "effort",
        "session_attended",
        "entrypoint",
    ],
    refusal: "session_mode_not_accepted",
};
pub(crate) const TOOL_TIMING: Gate = Gate {
    key: "accepts_tool_timing",
    fields: &["duration_ms", "interrupted"],
    refusal: "tool_timing_not_accepted",
};
pub(crate) const PUSHES: Gate = Gate {
    key: "accepts_pushes",
    fields: &["pushes"],
    refusal: "pushes_not_accepted",
};
pub(crate) const PATHS: Gate = Gate {
    key: "accepts_paths",
    fields: &["paths"],
    refusal: "paths_not_accepted",
};
pub(crate) const OUTCOMES: Gate = Gate {
    key: "accepts_outcomes",
    fields: &["command_kinds", "outcome_urls"],
    refusal: "outcomes_not_accepted",
};
pub(crate) const TOKEN_USAGE: Gate = Gate {
    key: "accepts_token_usage",
    fields: &["token_usage", "model_request_count"],
    refusal: "token_usage_not_accepted",
};
/// The scope key whose answer is a list: the server learns events one at a
/// time. The hook sends each of these events only after the list names it.
const EVENTS_KEY: &str = "accepts_events";
pub(crate) const GATED_EVENTS: [&str; 5] = [
    "StopFailure",
    "PermissionDenied",
    "PostModelSwitch",
    "Notification",
    "UserPromptExpansion",
];
const MAX_EVENT_NAMES: usize = 64;
const GATES: [&Gate; 9] = [
    &DECLARED_RUN,
    &CHECKOUT_STATE,
    &PROMPT_FACTS,
    &SESSION_MODE,
    &TOOL_TIMING,
    &PUSHES,
    &PATHS,
    &OUTCOMES,
    &TOKEN_USAGE,
];
// Delivered IDs are kept so a late duplicate hook firing is still deduplicated
// instead of being resent as a conflicting observation.
const TOMBSTONES: i64 = 4000;
const SCHEMA: &str = "
    CREATE TABLE scope (singleton INTEGER PRIMARY KEY CHECK(singleton=1), json BLOB NOT NULL, cursor INTEGER NOT NULL DEFAULT 0, delivered INTEGER NOT NULL DEFAULT 0, last_receipt BLOB, retry_after INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE outbox (seq INTEGER PRIMARY KEY, observation_id TEXT UNIQUE NOT NULL, payload BLOB NOT NULL, failure TEXT);";
const ADDED_TABLES: &str = "
    CREATE TABLE delivered (observation_id TEXT PRIMARY KEY, digest BLOB NOT NULL, at INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE drops (reason TEXT PRIMARY KEY, count INTEGER NOT NULL, last_at INTEGER NOT NULL) WITHOUT ROWID;";
const FOLD_TABLE: &str = "CREATE TABLE IF NOT EXISTS drops_folded (singleton INTEGER PRIMARY KEY CHECK(singleton=1), inode INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS self_test (session_id TEXT PRIMARY KEY, at INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS drop_events (reason TEXT NOT NULL, event TEXT NOT NULL, count INTEGER NOT NULL, PRIMARY KEY(reason, event)) WITHOUT ROWID;";
const SELF_TESTS: i64 = 10;
const MARKS_TABLE: &str = "CREATE TABLE IF NOT EXISTS bracket_marks (session_id TEXT NOT NULL, tool_use_id TEXT NOT NULL, checkout_key TEXT NOT NULL, offset INTEGER NOT NULL, ino INTEGER NOT NULL, opened_at INTEGER NOT NULL, closed_at INTEGER, PRIMARY KEY(session_id, tool_use_id)) WITHOUT ROWID;";
const SCOPE_FAILURE_TABLE: &str = "CREATE TABLE IF NOT EXISTS scope_refresh_failure (singleton INTEGER PRIMARY KEY CHECK(singleton=1), code TEXT NOT NULL);";
const GATES_TABLE: &str =
    "CREATE TABLE IF NOT EXISTS accepted_keys (key TEXT PRIMARY KEY) WITHOUT ROWID;";
const PROMPTS_TABLE: &str = "CREATE TABLE IF NOT EXISTS prompt_counts (session_id TEXT NOT NULL, prompt_id TEXT NOT NULL, count INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(session_id, prompt_id)) WITHOUT ROWID;";
// The main thread of a session has no agent: its `agent_id` is empty.
const TOKENS_TABLE: &str = "CREATE TABLE IF NOT EXISTS token_sums (session_id TEXT NOT NULL, agent_id TEXT NOT NULL, turn_id TEXT NOT NULL, input INTEGER NOT NULL, cached_input INTEGER NOT NULL, cache_write_input INTEGER NOT NULL, output INTEGER NOT NULL, reasoning_output INTEGER NOT NULL, total INTEGER NOT NULL, requests INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(session_id, agent_id, turn_id)) WITHOUT ROWID;";
// Releases up to 0.6.1 kept the one answer they knew in a table of its own.
const GATES_FROM_0_6: &str = "INSERT OR IGNORE INTO accepted_keys SELECT 'accepts_declared_run_ref' FROM declared_run_accepted;
    DROP TABLE declared_run_accepted;";
const OFFER_REFUSED: &str = "scope_refresh_offer_refused";
const MARK_TTL_NANOS: i64 = 6 * 3_600_000_000_000;
const MAX_MARKS: i64 = 256;

fn trusted_ancestors(path: &Path) -> Result<()> {
    match untrusted_ancestor(path)? {
        Some((code, _)) => Err(code.into()),
        None => Ok(()),
    }
}
/// The first path on the way to `path` that is a symlink, or a folder that
/// another user owns or can write to, with its code.
fn untrusted_ancestor(path: &Path) -> Result<Option<(&'static str, PathBuf)>> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("absolute_private_path_required".into());
    }
    for p in path.ancestors() {
        let metadata = fs::symlink_metadata(p)?;
        if metadata.file_type().is_symlink() {
            return Ok(Some(("symlink_path", p.to_path_buf())));
        }
        if p != path
            && ((metadata.uid() != 0 && metadata.uid() != rustix::process::geteuid().as_raw())
                || (metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0))
        {
            return Ok(Some(("unsafe_ancestor", p.to_path_buf())));
        }
    }
    Ok(None)
}
fn owned_by_us(path: &Path, directory: bool, forbidden_mode: u32) -> std::io::Result<bool> {
    let m = fs::metadata(path)?;
    if m.nlink() == 0 {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    Ok(m.uid() == rustix::process::geteuid().as_raw()
        && m.mode() & forbidden_mode == 0
        && if directory {
            m.is_dir()
        } else {
            m.is_file() && m.nlink() == 1
        })
}
// The same UID is trusted, as in the Python reference. Never follow symlink
// ancestors; reject shared permissions/hardlinks rather than repairing them.
pub fn private(path: &Path, directory: bool) -> Result<()> {
    trusted_ancestors(path)?;
    if !owned_by_us(path, directory, 0o077).unwrap_or(false) {
        return Err("private_state_required".into());
    }
    Ok(())
}
// Customer settings stay readable by others (0644 under 0755); only writes by
// anyone but the owner, hardlinks and symlinks are refused.
pub fn owner_writable(path: &Path, directory: bool) -> Result<()> {
    let refuse = |why: String| Err(Refusal::with("unsafe_settings", path, why));
    match untrusted_ancestor(path)? {
        Some((_, at)) if at == path => return refuse("is a symbolic link".into()),
        Some(("symlink_path", at)) => {
            return refuse(format!(
                "is reached through the symbolic link {}",
                crate::ui::path(&at)
            ));
        }
        Some((_, at)) => {
            return refuse(format!(
                "is inside {}, which another user owns or can write to",
                crate::ui::path(&at)
            ));
        }
        None => {}
    }
    if !owned_by_us(path, directory, 0o022).unwrap_or(false) {
        return refuse(unsafe_reason(path, directory));
    }
    Ok(())
}
/// Why `path` fails `owner_writable`'s own check, as a person can fix it.
fn unsafe_reason(path: &Path, directory: bool) -> String {
    let Ok(m) = fs::metadata(path) else {
        return "cannot be read".into();
    };
    let mode = m.mode() & 0o7777;
    if m.uid() != rustix::process::geteuid().as_raw() {
        "is owned by another user".into()
    } else if mode & 0o022 != 0 {
        format!(
            "can be written by group or others (mode {mode:o}); `chmod go-w {}` fixes it",
            crate::ui::path(path)
        )
    } else if directory && !m.is_dir() {
        "is not a folder".into()
    } else if !directory && !m.is_file() {
        "is not a regular file".into()
    } else {
        "has another hard link to it".into()
    }
}
pub(crate) fn create_private(path: &Path) -> Result<File> {
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(f) => {
            f.sync_all()?;
            File::open(path.parent().ok_or("invalid_path")?)?.sync_all()?;
            Ok(f)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            private(path, false)?;
            Ok(OpenOptions::new().read(true).write(true).open(path)?)
        }
        Err(e) => Err(e.into()),
    }
}
pub(crate) fn now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64)
}
fn state_check(state: &Path) -> Result<()> {
    private(state, true)?;
    let persistent = [DB, "sync.lock", SETTINGS_LOCK];
    for entry in fs::read_dir(state)? {
        let e = entry?;
        let name = e.file_name();
        if ![
            DB,
            "collector-rust-v1.sqlite3-journal",
            "collector-rust-v1.sqlite3-wal",
            "collector-rust-v1.sqlite3-shm",
            "sync.lock",
            SETTINGS_LOCK,
            FINGERPRINT,
            REFS,
            "repository-refs.json.next",
            drops::LOG,
            drops::FOLDING,
        ]
        .iter()
        .chain(&orchestrators::STATE_FILES)
        .chain(&[crate::outside::CONSENT])
        .any(|n| name == *n)
        {
            return Err("separate_empty_rust_state_required".into());
        }
        state_entry(&e.path(), !persistent.iter().any(|n| name == *n))?;
    }
    Ok(())
}
// Journals, the fingerprint and drop logs can be unlinked between readdir
// and stat. Only a missing transient file is harmless; never ignore
// ownership, symlink, permissions or a missing database/lock.
fn state_entry(path: &Path, transient: bool) -> Result<()> {
    let owned = trusted_ancestors(path).and_then(|()| Ok(owned_by_us(path, false, 0o077)?));
    let missing = |e: &(dyn std::error::Error + 'static)| {
        e.downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    match owned {
        Ok(true) => Ok(()),
        Ok(false) => Err("private_state_required".into()),
        Err(e) if transient && missing(e.as_ref()) => Ok(()),
        Err(e) => Err(e),
    }
}
// Full fsync on a journaled spool makes parallel writers queue. This connection
// timeout does not extend a hook process's separate 700 ms whole-process deadline.
const BUSY_WAIT: Duration = Duration::from_millis(1400);
fn connect(path: &Path, page_limit: bool) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(BUSY_WAIT)?;
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA journal_mode=DELETE;")?;
    if page_limit {
        db.execute_batch("PRAGMA max_page_count=4096;")?;
    }
    let page_size: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    if page_size != 4096 {
        return Err("incompatible_spool".into());
    }
    Ok(db)
}
fn pragma(db: &Connection, name: &str) -> Result<i64> {
    Ok(db.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))?)
}
fn digest(payload: &[u8]) -> Vec<u8> {
    Sha256::digest(payload).to_vec()
}

pub struct Store {
    pub db: Connection,
    pub config: Object,
}
/// One turn of a session's main thread, or of one of its subagents. Local
/// only: the key of the turn's token sum.
pub struct Turn<'a> {
    pub session_id: &'a str,
    pub agent_id: Option<&'a str>,
    pub turn_id: &'a str,
}
/// The six counts of `token_usage`, in the order of `TOKEN_COUNTS`.
pub type Tokens = [u64; crate::TOKEN_COUNTS.len()];
/// One Bash tool call in one checkout. Local only: never spooled or sent.
pub struct Bracket<'a> {
    pub session_id: &'a str,
    pub tool_use_id: &'a str,
    pub checkout_key: &'a str,
}
impl Store {
    pub fn open(state: &Path, initial: Option<&[u8]>) -> Result<Self> {
        state_check(state)?;
        let path = state.join(DB);
        if let Some(raw) = initial {
            scope(raw)?;
            create_private(&path)?;
        } else {
            private(&path, false)?;
        }
        if fs::metadata(&path)?.len() > 16 * 1024 * 1024 {
            return Err("spool_full".into());
        }
        let mut db = connect(&path, true)?;
        // Only an empty file accepts this; it must precede the first table.
        if initial.is_some() && fs::metadata(&path)?.len() == 0 {
            db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = pragma(&tx, "application_id")?;
        let version = pragma(&tx, "user_version")?;
        if id == 0 && version == 0 && initial.is_some() {
            create(&tx, initial.ok_or("scope_required")?)?;
        } else if id != APP_ID || !(1..=VERSION).contains(&version) {
            return Err("incompatible_spool".into());
        } else if version != VERSION || pragma(&tx, "auto_vacuum")? != 2 {
            return Err("repair_required".into());
        }
        let saved: Vec<u8> =
            tx.query_row("SELECT json FROM scope WHERE singleton=1", [], |r| r.get(0))?;
        let config = scope(&saved)?;
        if let Some(raw) = initial
            && config != scope(raw)?
        {
            return Err("frozen_scope_conflict".into());
        }
        tx.execute_batch(FOLD_TABLE)?;
        tx.execute_batch(MARKS_TABLE)?;
        tx.execute_batch(SCOPE_FAILURE_TABLE)?;
        tx.execute_batch(GATES_TABLE)?;
        tx.execute_batch(PROMPTS_TABLE)?;
        tx.execute_batch(TOKENS_TABLE)?;
        let earlier = tx
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='declared_run_accepted'",
                [],
                |_| Ok(()),
            )
            .optional()?;
        if earlier.is_some() {
            tx.execute_batch(GATES_FROM_0_6)?;
        }
        tx.commit()?;
        File::open(state)?.sync_all()?;
        Ok(Self { db, config })
    }
    pub fn scope_refresh_failure(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT code FROM scope_refresh_failure", [], |r| r.get(0))
            .optional()?)
    }
    fn note_scope_refresh(&self, failure: Option<&str>) -> Result<()> {
        match failure {
            Some(code) => self.db.execute(
                "INSERT OR REPLACE INTO scope_refresh_failure(singleton,code) VALUES(1,?)",
                [code],
            )?,
            None => self.db.execute("DELETE FROM scope_refresh_failure", [])?,
        };
        Ok(())
    }
    pub(crate) fn accepts(&self, gate: &Gate) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM accepted_keys WHERE key=?",
                [gate.key],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
    /// An event that needs no answer is always accepted.
    pub(crate) fn accepts_event(&self, event: &str) -> Result<bool> {
        if !GATED_EVENTS.contains(&event) {
            return Ok(true);
        }
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM accepted_keys WHERE key=?",
                [event_key(event)],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
    fn note_accepted<K: AsRef<str>>(&self, keys: &[K]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM accepted_keys", [])?;
        for key in keys {
            tx.execute("INSERT INTO accepted_keys(key) VALUES(?)", [key.as_ref()])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn collect(&mut self, raw: &[u8]) -> Result<()> {
        let payload = freeze(raw, &self.config)?;
        let parsed = crate::object(&payload)?;
        for gate in GATES {
            if gate.fields.iter().any(|field| parsed.contains_key(*field)) && !self.accepts(gate)? {
                return Err(gate.refusal.into());
            }
        }
        if !self.accepts_event(crate::text(&parsed, "event")?)? {
            return Err("event_not_accepted".into());
        }
        if crate::text(&parsed, "session_id")?.starts_with(crate::claude::SELF_TEST) {
            return Err("reserved_session".into());
        }
        let id = parsed["observation_id"].as_str().ok_or("invalid_id")?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending: Option<Vec<u8>> = tx
            .query_row(
                "SELECT payload FROM outbox WHERE observation_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let delivered: Option<Vec<u8>> = tx
            .query_row(
                "SELECT digest FROM delivered WHERE observation_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = pending.map(|p| digest(&p)).or(delivered) {
            if old != digest(&payload) {
                return Err("observation_conflict".into());
            }
        } else {
            let count: i64 = tx.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?;
            if count >= 10000 {
                return Err("spool_full".into());
            }
            tx.execute(
                "INSERT INTO outbox(observation_id,payload) VALUES(?,?)",
                params![id, payload],
            )?;
            // Worst case per pending row: a leaf and an interior page for the table
            // and its unique index, plus overflow with 1024 bytes of ID/header/failure
            // slack. 256 fixed pages cover schema, scope, drops, capped tombstones and
            // capped bracket marks.
            let reserved: i64 = tx.query_row(
                "SELECT 256 + coalesce(sum(4 + (length(payload)+1024+4091)/4092),0) FROM outbox",
                [],
                |r| r.get(0),
            )?;
            if reserved > 4096 {
                return Err("spool_full".into());
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn self_test(&mut self, session: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO self_test(session_id,at) VALUES(?,?)",
            params![session, now()?],
        )?;
        tx.execute(
            "DELETE FROM self_test WHERE session_id IN (SELECT session_id FROM self_test ORDER BY at DESC LIMIT -1 OFFSET ?)",
            [SELF_TESTS],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn self_tested(&self, session: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM self_test WHERE session_id=?",
                [session],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
    // A repeated PreToolUse keeps the first offset, so the bracket never shrinks.
    pub fn open_bracket(&self, bracket: &Bracket, mark: Mark, at: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        prune_marks(&tx, at)?;
        tx.execute(
            "INSERT OR IGNORE INTO bracket_marks(session_id,tool_use_id,checkout_key,offset,ino,opened_at) VALUES(?,?,?,?,?,?)",
            params![
                bracket.session_id,
                bracket.tool_use_id,
                bracket.checkout_key,
                mark.offset as i64,
                mark.ino as i64,
                at
            ],
        )?;
        tx.execute(
            "DELETE FROM bracket_marks WHERE (session_id,tool_use_id) IN (SELECT session_id,tool_use_id FROM bracket_marks m ORDER BY (closed_at IS NULL OR EXISTS (SELECT 1 FROM bracket_marks o WHERE o.checkout_key=m.checkout_key AND o.closed_at IS NULL AND o.opened_at<=m.closed_at)) DESC, opened_at DESC LIMIT -1 OFFSET ?)",
            [MAX_MARKS],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// When a call's bracket opened, while it is still open.
    pub fn bracket_opened(&self, bracket: &Bracket) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row(
                "SELECT opened_at FROM bracket_marks WHERE session_id=? AND tool_use_id=? AND checkout_key=? AND closed_at IS NULL",
                params![bracket.session_id, bracket.tool_use_id, bracket.checkout_key],
                |r| r.get(0),
            )
            .optional()?)
    }
    /// Closed marks stay until pruned so a bracket that closes later still
    /// counts this one as overlapping. Only other sessions are overlap: one
    /// session's parallel calls are a single claim. Capped at the wire maximum.
    pub fn close_bracket(&self, bracket: &Bracket, at: i64) -> Result<Option<(Mark, u64)>> {
        let tx = self.db.unchecked_transaction()?;
        prune_marks(&tx, at)?;
        let open: Option<(String, i64, i64, i64)> = tx
            .query_row(
                "SELECT checkout_key,offset,ino,opened_at FROM bracket_marks WHERE session_id=? AND tool_use_id=? AND closed_at IS NULL",
                params![bracket.session_id, bracket.tool_use_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        tx.execute(
            "UPDATE bracket_marks SET closed_at=? WHERE session_id=? AND tool_use_id=?",
            params![at, bracket.session_id, bracket.tool_use_id],
        )?;
        let result = match open {
            Some((key, offset, ino, opened_at)) if key == bracket.checkout_key => {
                let overlap: i64 = tx.query_row(
                    "SELECT count(*) FROM bracket_marks WHERE checkout_key=? AND session_id<>? AND opened_at<=? AND (closed_at IS NULL OR closed_at>=?)",
                    params![key, bracket.session_id, at, opened_at],
                    |r| r.get(0),
                )?;
                let mark = Mark {
                    offset: offset as u64,
                    ino: ino as u64,
                };
                Some((mark, overlap.min(64) as u64))
            }
            _ => None,
        };
        tx.commit()?;
        Ok(result)
    }
    /// How many prompts this turn has had, this one included. A harness sends a
    /// later input of a running turn under that turn's prompt ID.
    pub fn count_prompt(&self, session_id: &str, prompt_id: &str, at: i64) -> Result<u64> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM prompt_counts WHERE at<?",
            [at - MARK_TTL_NANOS],
        )?;
        tx.execute(
            "INSERT INTO prompt_counts(session_id,prompt_id,count,at) VALUES(?,?,1,?) ON CONFLICT(session_id,prompt_id) DO UPDATE SET count=count+1, at=excluded.at",
            params![session_id, prompt_id, at],
        )?;
        tx.execute(
            "DELETE FROM prompt_counts WHERE (session_id,prompt_id) IN (SELECT session_id,prompt_id FROM prompt_counts ORDER BY at DESC LIMIT -1 OFFSET ?)",
            [MAX_MARKS],
        )?;
        let count: i64 = tx.query_row(
            "SELECT count FROM prompt_counts WHERE session_id=? AND prompt_id=?",
            params![session_id, prompt_id],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(count as u64)
    }
    /// Adds one model request to the sum of its turn. The hook holds the sum
    /// until the turn ends: the harness reports each request, and the wire
    /// takes one total. Past the wire's limit of requests the sum stays as it
    /// is, and the count says that it is not whole.
    pub fn add_tokens(&self, turn: &Turn, used: Tokens, at: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM token_sums WHERE at<?", [at - MARK_TTL_NANOS])?;
        let used = used.map(|n| n.min(crate::MAX_TOKENS) as i64);
        tx.execute(
            "INSERT INTO token_sums(session_id,agent_id,turn_id,input,cached_input,cache_write_input,output,reasoning_output,total,requests,at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10)
             ON CONFLICT(session_id,agent_id,turn_id) DO UPDATE SET
               input=input+iif(requests<?11,excluded.input,0),
               cached_input=cached_input+iif(requests<?11,excluded.cached_input,0),
               cache_write_input=cache_write_input+iif(requests<?11,excluded.cache_write_input,0),
               output=output+iif(requests<?11,excluded.output,0),
               reasoning_output=reasoning_output+iif(requests<?11,excluded.reasoning_output,0),
               total=total+iif(requests<?11,excluded.total,0),
               requests=min(requests+1,?11+1), at=excluded.at",
            params![
                turn.session_id,
                turn.agent_id.unwrap_or_default(),
                turn.turn_id,
                used[0],
                used[1],
                used[2],
                used[3],
                used[4],
                used[5],
                at,
                crate::MAX_MODEL_REQUESTS as i64,
            ],
        )?;
        tx.execute(
            "DELETE FROM token_sums WHERE (session_id,agent_id,turn_id) IN (SELECT session_id,agent_id,turn_id FROM token_sums ORDER BY at DESC LIMIT -1 OFFSET ?)",
            [MAX_MARKS],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// The sum of a turn and the number of its requests. The sum is taken:
    /// the turn has ended, and a second end of it has nothing to add.
    pub fn take_tokens(&self, turn: &Turn) -> Result<Option<(Tokens, u64)>> {
        let key = params![
            turn.session_id,
            turn.agent_id.unwrap_or_default(),
            turn.turn_id
        ];
        let tx = self.db.unchecked_transaction()?;
        let sum = tx
            .query_row(
                "SELECT input,cached_input,cache_write_input,output,reasoning_output,total,requests FROM token_sums WHERE session_id=? AND agent_id=? AND turn_id=?",
                key,
                |r| {
                    let mut used = Tokens::default();
                    for (at, count) in used.iter_mut().enumerate() {
                        *count = r.get::<_, i64>(at)? as u64;
                    }
                    Ok((used, r.get::<_, i64>(used.len())? as u64))
                },
            )
            .optional()?;
        tx.execute(
            "DELETE FROM token_sums WHERE session_id=? AND agent_id=? AND turn_id=?",
            key,
        )?;
        tx.commit()?;
        Ok(sum)
    }
    /// An unclosed call may still be waiting for permission, so it counts as
    /// overlap until its session's turn ends; a Post after that links nothing.
    pub fn release_brackets(&self, session_id: &str, at: i64) -> Result<()> {
        self.db.execute(
            "UPDATE bracket_marks SET closed_at=? WHERE session_id=? AND closed_at IS NULL",
            params![at, session_id],
        )?;
        Ok(())
    }
    pub fn counts(&self) -> Result<(i64, i64)> {
        Ok(self.db.query_row(
            "SELECT (SELECT count(*) FROM outbox), delivered FROM scope WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
    pub fn last_receipt(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row("SELECT last_receipt FROM scope", [], |r| r.get(0))?)
    }
    fn batch(&self, limit: usize) -> Result<Vec<(i64, Vec<u8>)>> {
        let cursor: i64 = self
            .db
            .query_row("SELECT cursor FROM scope", [], |r| r.get(0))?;
        let mut result = Vec::new();
        for comparison in [">", "<="] {
            let mut statement = self.db.prepare(&format!(
                "SELECT seq,payload FROM outbox WHERE seq {comparison} ? ORDER BY seq LIMIT ?"
            ))?;
            let rows = statement
                .query_map(params![cursor, (limit - result.len()) as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            for row in rows {
                result.push(row?);
            }
        }
        Ok(result)
    }
    // The row, its tombstone and the counter change together, so a crash
    // either keeps the row pending or records it delivered, never neither.
    fn deliver(&mut self, seq: i64, payload: &[u8], receipt: &[u8]) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO delivered(observation_id,digest,at) SELECT observation_id,?,? FROM outbox WHERE seq=?",
            params![digest(payload), now()?, seq],
        )?;
        tx.execute("DELETE FROM outbox WHERE seq=?", [seq])?;
        tx.execute(
            "UPDATE scope SET delivered=delivered+1,last_receipt=? WHERE singleton=1",
            [receipt],
        )?;
        tx.commit()?;
        Ok(())
    }
    fn compact(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM delivered WHERE observation_id IN (SELECT observation_id FROM delivered ORDER BY at DESC, observation_id LIMIT -1 OFFSET ?)",
            [TOMBSTONES],
        )?;
        self.db.execute_batch("PRAGMA incremental_vacuum;")?;
        Ok(())
    }
}
fn prune_marks(tx: &Transaction, at: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM bracket_marks WHERE opened_at<?",
        [at - MARK_TTL_NANOS],
    )?;
    Ok(())
}
fn create(tx: &Transaction, initial: &[u8]) -> Result<()> {
    let tables: i64 = tx.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    if tables != 0 {
        return Err("foreign_spool".into());
    }
    tx.execute_batch(&format!(
        "PRAGMA application_id={APP_ID}; PRAGMA user_version={VERSION}; {SCHEMA} {ADDED_TABLES}"
    ))?;
    tx.execute(
        "INSERT INTO scope(singleton,json) VALUES(1,?)",
        [serde_json::to_vec(&scope(initial)?)?],
    )?;
    Ok(())
}

pub fn repository_refs(value: &serde_json::Value) -> Result<Vec<String>> {
    let refs: Vec<String> = value
        .as_array()
        .ok_or("invalid_repository_refs")?
        .iter()
        .map(|r| {
            r.as_str()
                .filter(|r| crate::repository_ref(r))
                .map(str::to_owned)
                .ok_or("invalid_repository_refs")
        })
        .collect::<std::result::Result<_, _>>()?;
    let mut seen = std::collections::HashSet::new();
    Ok(refs
        .into_iter()
        .filter(|r| seen.insert(r.to_ascii_lowercase()))
        .collect())
}
pub(crate) fn read_refs(state: &Path) -> Result<Vec<String>> {
    let path = state.join(REFS);
    private(&path, false)?;
    let mut raw = Vec::new();
    File::open(path)?.take(MAX_REFS + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_REFS {
        return Err("invalid_repository_refs".into());
    }
    repository_refs(&serde_json::from_slice(&raw)?)
}
pub(crate) fn has_refs(state: &Path) -> bool {
    state.join(REFS).exists()
}
fn replace_refs(state: &Path, refs: &[String]) -> Result<()> {
    let raw = serde_json::to_vec(refs)?;
    if raw.len() as u64 > MAX_REFS {
        return Err("invalid_repository_refs".into());
    }
    replace(state, REFS, &raw)
}
// Callers hold sync.lock, so the fixed staging name has one writer.
pub(crate) fn replace(state: &Path, name: &str, raw: &[u8]) -> Result<()> {
    let next = state.join(format!("{name}.next"));
    match fs::remove_file(&next) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&next)?;
    std::io::Write::write_all(&mut file, raw)?;
    file.sync_all()?;
    fs::rename(&next, state.join(name))?;
    File::open(state)?.sync_all()?;
    Ok(())
}
pub(crate) fn seed_refs(state: &Path, refs: &[String]) -> Result<()> {
    let lock = create_private(&state.join("sync.lock"))?;
    lock.lock()?;
    if has_refs(state) {
        return Ok(());
    }
    replace_refs(state, refs)
}

pub struct Report {
    pub pending: i64,
    pub delivered: i64,
    pub attempted: usize,
    pub stopped: Option<String>,
    pub refused: usize,
    pub refusal: Option<String>,
    pub scope_refresh_error: Option<&'static str>,
}
pub fn sync_report(
    state: &Path,
    key: &str,
    limit: usize,
    revoked: Option<&Path>,
) -> Result<Report> {
    if !(1..=100).contains(&limit) {
        return Err("invalid_limit".into());
    }
    state_check(state)?;
    let lock = create_private(&state.join("sync.lock"))?;
    lock.try_lock()?;
    let mut store = Store::open(state, None)?;
    drops::fold(&store, state)?;
    if revoked.is_some_and(Path::exists) {
        return Err("revoked".into());
    }
    let retry_after: i64 = store
        .db
        .query_row("SELECT retry_after FROM scope", [], |r| r.get(0))?;
    if retry_after > now()? {
        return Err("sync_rate_limited".into());
    }
    crate::claude::rehash(state)?;
    let url = store.config["endpoint"]
        .as_str()
        .ok_or("invalid_endpoint")?
        .to_owned();
    endpoint(&url)?;
    let collector = store.config["collector_ref"]
        .as_str()
        .ok_or("invalid_collector")?
        .to_owned();
    let client = client()?;
    let scope_refresh_error = if crate::installation(&store.config) {
        refresh_and_note(&client, &store, state, key, revoked)?
    } else {
        None
    };
    let mut attempted = 0;
    let mut stopped = None;
    let mut refused = 0;
    let mut refusal = None;
    for (seq, payload) in store.batch(limit)? {
        attempted += 1;
        // Autocommit FULL before any HTTP. Lost response or process death cannot
        // erase frozen bytes or pin the next invocation to a poison row.
        store
            .db
            .execute("UPDATE scope SET cursor=? WHERE singleton=1", [seq])?;
        match post(&client, &url, key, &payload, &collector) {
            Ok(r) => store.deliver(seq, &payload, &serde_json::to_vec(&r)?)?,
            Err(failure) => {
                store.db.execute(
                    "UPDATE outbox SET failure=? WHERE seq=?",
                    params![failure.code, seq],
                )?;
                if let Some(seconds) = failure.retry_after {
                    store.db.execute(
                        "UPDATE scope SET retry_after=? WHERE singleton=1",
                        [now()? + seconds],
                    )?;
                }
                if failure.revoked
                    && let Some(marker) = revoked
                {
                    create_private(marker)?;
                }
                if failure.stop {
                    stopped = Some(failure.code);
                    break;
                }
                refused += 1;
                refusal = Some(failure.code);
            }
        }
    }
    store.compact()?;
    let (pending, delivered) = store.counts()?;
    Ok(Report {
        pending,
        delivered,
        attempted,
        stopped,
        refused,
        refusal,
        scope_refresh_error,
    })
}
fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(5))
        .build()?)
}
pub(crate) fn scope_now(state: &Path, key: &str, revoked: Option<&Path>) -> Result<()> {
    let lock = create_private(&state.join("sync.lock"))?;
    lock.lock()?;
    let store = Store::open(state, None)?;
    match refresh_and_note(&client()?, &store, state, key, revoked)? {
        Some(code) => Err(code.into()),
        None => Ok(()),
    }
}
fn refresh_and_note(
    client: &reqwest::blocking::Client,
    store: &Store,
    state: &Path,
    key: &str,
    revoked: Option<&Path>,
) -> Result<Option<&'static str>> {
    let failure = refresh_scope(client, store, state, key, revoked)?;
    store.note_scope_refresh(failure)?;
    Ok(failure)
}
// A returned code never stops delivery. A failed refresh keeps refs, offer and
// approvals; a refused entry holds back only the offer. Err stops the run:
// revocation, a server-requested wait or a local failure.
fn refresh_scope(
    client: &reqwest::blocking::Client,
    store: &Store,
    state: &Path,
    key: &str,
    revoked: Option<&Path>,
) -> Result<Option<&'static str>> {
    let mut url = reqwest::Url::parse(
        store.config["endpoint"]
            .as_str()
            .ok_or("invalid_endpoint")?,
    )?;
    url.set_path(SCOPE_PATH);
    let Ok(response) = client
        .get(url)
        .bearer_auth(key)
        .header("Accept", "application/json")
        .header(SCOPE_KEYS_HEADER, scope_keys())
        .send()
    else {
        return Ok(Some("scope_refresh_network_failure"));
    };
    let status = response.status().as_u16();
    if matches!(status, 401 | 403) {
        if let Some(marker) = revoked {
            create_private(marker)?;
        }
        return Err("revoked".into());
    }
    if status == 429 {
        let wait = response
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| retry_after(v, now().ok()?))
            .unwrap_or(60);
        store.db.execute(
            "UPDATE scope SET retry_after=? WHERE singleton=1",
            [now()? + wait],
        )?;
        return Err("sync_rate_limited".into());
    }
    if status != 200 {
        return Ok(Some("scope_refresh_http_failure"));
    }
    let mut raw = Vec::new();
    if response.take(MAX_REFS + 1).read_to_end(&mut raw).is_err() {
        return Ok(Some("scope_refresh_read_failure"));
    }
    if raw.len() as u64 > MAX_REFS {
        return Ok(Some("scope_refresh_response_too_large"));
    }
    let Ok(reply) = scope_reply(&raw, &store.config) else {
        return Ok(Some("scope_refresh_invalid_response"));
    };
    let refused = reply
        .offer
        .as_ref()
        .is_some_and(|o| o["refused"] != serde_json::json!(0));
    replace_refs(state, &reply.refs)?;
    // With no saved entries nothing good can be lost, and saving the clean part
    // lets the hook mark rows of a run that nobody has approved.
    if let Some(offer) = reply
        .offer
        .filter(|_| !refused || !orchestrators::entries_saved(state))
    {
        orchestrators::save_offer(state, &offer)?;
    }
    if !refused {
        store.note_accepted(&reply.accepted)?;
    }
    Ok(refused.then_some(OFFER_REFUSED))
}
fn scope_keys() -> String {
    let keys = GATES.iter().map(|gate| gate.key).chain([EVENTS_KEY]);
    keys.collect::<Vec<_>>().join(", ")
}
fn event_key(event: &str) -> String {
    format!("{EVENTS_KEY}:{event}")
}
// A name this build does not know is another build's event.
fn accepted_events(answer: &serde_json::Value) -> Option<Vec<&'static str>> {
    let names = answer.as_array().filter(|n| n.len() <= MAX_EVENT_NAMES)?;
    let names: Vec<&str> = names.iter().map(|n| n.as_str()).collect::<Option<_>>()?;
    Some(
        GATED_EVENTS
            .into_iter()
            .filter(|event| names.contains(event))
            .collect(),
    )
}
struct ScopeReply {
    refs: Vec<String>,
    offer: Option<serde_json::Value>,
    accepted: Vec<String>,
}
fn scope_reply(raw: &[u8], config: &Object) -> Result<ScopeReply> {
    serde_json::from_slice::<crate::claude::UniqueKeys>(raw)?;
    let doc = crate::object(raw)?;
    let keys = [
        "schema_version",
        "collector_ref",
        "scope_kind",
        "repository_refs",
        "observation_schema_versions",
    ];
    let offer = doc.get("orchestrators").map(orchestrators::offer);
    let answers: Vec<_> = GATES
        .iter()
        .filter_map(|gate| doc.get(gate.key).map(|answer| (gate.key, answer)))
        .collect();
    let events = doc.get(EVENTS_KEY).map(accepted_events);
    let optional = usize::from(offer.is_some()) + answers.len() + usize::from(events.is_some());
    if doc.len() != keys.len() + optional
        || answers.iter().any(|(_, answer)| !answer.is_boolean())
        || events.as_ref().is_some_and(|events| events.is_none())
        || keys.iter().any(|k| !doc.contains_key(*k))
        || doc["schema_version"] != serde_json::json!(1)
        || doc.get("collector_ref") != config.get("collector_ref")
        || doc["scope_kind"] != serde_json::json!("installation")
        || accepted_versions(doc.get("observation_schema_versions")).is_none()
    {
        return Err("invalid_scope_response".into());
    }
    let v2 = accepted_versions(doc.get("observation_schema_versions"))
        .is_some_and(|versions| versions.contains(&serde_json::json!(2)))
        && crate::wire_version(config) == 2;
    Ok(ScopeReply {
        refs: repository_refs(&doc["repository_refs"])?,
        offer,
        accepted: answers
            .iter()
            .filter(|(_, answer)| **answer == serde_json::Value::Bool(true))
            .map(|(key, _)| (*key).to_owned())
            .chain(events.flatten().into_iter().flatten().map(event_key))
            .filter(|_| v2)
            .collect(),
    })
}
pub(crate) fn accepted_versions(
    versions: Option<&serde_json::Value>,
) -> Option<&Vec<serde_json::Value>> {
    versions
        .and_then(serde_json::Value::as_array)
        .filter(|v| v.iter().all(|n| n.as_u64().is_some()) && v.contains(&serde_json::json!(1)))
}
const MAX_RETRY_AFTER: i64 = 86400;
fn retry_after(value: &str, now: i64) -> Option<i64> {
    let value = value.trim();
    let seconds = if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        value.parse::<i64>().unwrap_or(MAX_RETRY_AFTER)
    } else {
        let until = chrono::DateTime::parse_from_rfc2822(value)
            .ok()?
            .timestamp();
        until.saturating_sub(now).max(0)
    };
    Some(seconds.min(MAX_RETRY_AFTER))
}
struct Failure {
    code: String,
    stop: bool,
    revoked: bool,
    retry_after: Option<i64>,
}
impl Failure {
    fn network() -> Self {
        Self {
            code: "network_failure".into(),
            stop: true,
            revoked: false,
            retry_after: None,
        }
    }
}
fn post(
    client: &reqwest::blocking::Client,
    url: &str,
    key: &str,
    payload: &[u8],
    collector: &str,
) -> std::result::Result<Object, Failure> {
    let response = client
        .post(url)
        .bearer_auth(key)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(payload.to_vec())
        .send()
        .map_err(|_| Failure::network())?;
    let status = response.status().as_u16();
    if !matches!(status, 200 | 201) {
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
            .filter(|_| status == 429)
            .and_then(|v| retry_after(v, now().ok()?));
        return Err(Failure {
            code: format!("http_{status}"),
            stop: matches!(status, 401 | 403 | 429 | 500..=599),
            revoked: matches!(status, 401 | 403),
            retry_after,
        });
    }
    let mut raw = Vec::new();
    response
        .take((MAX_WIRE + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::network())?;
    receipt(&raw, payload, collector).map_err(|_| Failure {
        code: "invalid_receipt".into(),
        stop: false,
        revoked: false,
        retry_after: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reflog::Mark;

    const HOUR: i64 = 3_600_000_000_000;
    fn store() -> (tempfile::TempDir, Store) {
        let dir = crate::tempdir();
        let state = dir.path().join("state");
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let scope = include_bytes!("../tests/fixtures/installation-scope.json");
        let store = Store::open(&state, Some(scope)).unwrap();
        (dir, store)
    }
    fn bracket<'a>(session: &'a str, tool: &'a str, key: &'a str) -> Bracket<'a> {
        Bracket {
            session_id: session,
            tool_use_id: tool,
            checkout_key: key,
        }
    }
    const MARK: Mark = Mark { offset: 7, ino: 9 };

    #[test]
    fn a_new_event_is_accepted_only_after_the_reply_names_it() {
        let (_dir, mut store) = store();
        for event in GATED_EVENTS {
            assert!(!store.accepts_event(event).unwrap(), "{event}");
        }
        assert!(store.accepts_event("Stop").unwrap());
        store
            .note_accepted(&[event_key("StopFailure"), DECLARED_RUN.key.to_owned()])
            .unwrap();
        assert!(store.accepts_event("StopFailure").unwrap());
        assert!(!store.accepts_event("PermissionDenied").unwrap());
        assert!(store.accepts(&DECLARED_RUN).unwrap());

        let mut row = crate::object(include_bytes!(
            "../tests/fixtures/local-observation-v2.json"
        ))
        .unwrap();
        for field in ["commits", "overlap_count", "tool_name", "tool_use_id"] {
            row.remove(field);
        }
        for (event, result) in [
            ("PostModelSwitch", Err("event_not_accepted")),
            ("StopFailure", Ok(())),
        ] {
            row.insert("event".into(), event.into());
            let collected = store.collect(&serde_json::to_vec(&row).unwrap());
            assert_eq!(
                collected.map_err(|e| e.to_string()),
                result.map_err(str::to_owned)
            );
        }
    }

    #[test]
    fn the_list_of_events_keeps_only_the_names_this_build_knows() {
        let known = |answer| accepted_events(&answer);
        assert_eq!(known(serde_json::json!([])), Some(vec![]));
        assert_eq!(
            known(serde_json::json!([
                "Setup",
                "Notification",
                "PostModelSwitch",
                "StopFailure",
                "Stop"
            ])),
            Some(vec!["StopFailure", "PostModelSwitch", "Notification"])
        );
        for bad in [
            serde_json::json!(true),
            serde_json::json!("StopFailure"),
            serde_json::json!(["StopFailure", 7]),
            serde_json::json!({"StopFailure": true}),
            serde_json::json!(vec!["StopFailure"; MAX_EVENT_NAMES + 1]),
        ] {
            assert_eq!(known(bad.clone()), None, "{bad}");
        }
    }

    #[test]
    fn a_bracket_tells_when_it_opened_only_while_it_is_open() {
        let (_dir, store) = store();
        let call = bracket("s", "t", "k");
        assert_eq!(store.bracket_opened(&call).unwrap(), None);
        store.open_bracket(&call, MARK, HOUR).unwrap();
        assert_eq!(store.bracket_opened(&call).unwrap(), Some(HOUR));
        let elsewhere = bracket("s", "t", "other");
        assert_eq!(store.bracket_opened(&elsewhere).unwrap(), None);
        store.close_bracket(&call, HOUR + 1).unwrap();
        assert_eq!(store.bracket_opened(&call).unwrap(), None);
    }

    #[test]
    fn an_outbox_from_0_6_keeps_its_declared_run_answer() {
        let (dir, store) = store();
        store
            .db
            .execute_batch(
                "DROP TABLE accepted_keys;
                 CREATE TABLE declared_run_accepted (singleton INTEGER PRIMARY KEY CHECK(singleton=1));
                 INSERT INTO declared_run_accepted VALUES(1);",
            )
            .unwrap();
        drop(store);
        let store = Store::open(&dir.path().join("state"), None).unwrap();
        assert!(store.accepts(&DECLARED_RUN).unwrap());
        assert!(!store.accepts(&CHECKOUT_STATE).unwrap());
        let kept: i64 = store
            .db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='declared_run_accepted'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 0);
    }

    #[test]
    fn prompts_are_counted_for_each_turn_of_each_session() {
        let (_dir, store) = store();
        assert_eq!(store.count_prompt("s1", "p1", 10).unwrap(), 1);
        assert_eq!(store.count_prompt("s1", "p1", 11).unwrap(), 2);
        assert_eq!(store.count_prompt("s1", "p2", 12).unwrap(), 1);
        assert_eq!(store.count_prompt("s2", "p1", 13).unwrap(), 1);
        assert_eq!(store.count_prompt("s1", "p1", 14).unwrap(), 3);
    }

    #[test]
    fn a_prompt_count_older_than_six_hours_starts_again() {
        let (_dir, store) = store();
        assert_eq!(store.count_prompt("s1", "p1", 10).unwrap(), 1);
        assert_eq!(
            store.count_prompt("s1", "p1", 11 + MARK_TTL_NANOS).unwrap(),
            1
        );
    }

    #[test]
    fn prompt_counts_are_capped_and_keep_the_newest_turns() {
        let (_dir, store) = store();
        for turn in 0..MAX_MARKS + 5 {
            store.count_prompt("s1", &format!("p{turn}"), turn).unwrap();
        }
        let kept: i64 = store
            .db
            .query_row("SELECT count(*) FROM prompt_counts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, MAX_MARKS);
        let newest = format!("p{}", MAX_MARKS + 4);
        assert_eq!(store.count_prompt("s1", &newest, MAX_MARKS + 5).unwrap(), 2);
        assert_eq!(store.count_prompt("s1", "p0", MAX_MARKS + 6).unwrap(), 1);
    }

    #[test]
    fn the_tokens_of_a_turn_are_summed_by_thread_and_taken_once() {
        let (_dir, store) = store();
        let main = Turn {
            session_id: "s1",
            agent_id: None,
            turn_id: "t1",
        };
        let child = Turn {
            agent_id: Some("a1"),
            ..main
        };
        store.add_tokens(&main, [10, 4, 0, 2, 1, 12], 1).unwrap();
        store.add_tokens(&main, [20, 0, 3, 5, 0, 25], 2).unwrap();
        store.add_tokens(&child, [7, 0, 0, 1, 0, 8], 3).unwrap();
        assert_eq!(
            store.take_tokens(&main).unwrap(),
            Some(([30, 4, 3, 7, 1, 37], 2))
        );
        assert_eq!(store.take_tokens(&main).unwrap(), None);
        assert_eq!(
            store.take_tokens(&child).unwrap(),
            Some(([7, 0, 0, 1, 0, 8], 1))
        );
        let other = Turn {
            turn_id: "t2",
            ..main
        };
        assert_eq!(store.take_tokens(&other).unwrap(), None);
    }

    #[test]
    fn token_sums_are_capped_and_an_old_one_is_forgotten() {
        let (_dir, store) = store();
        fn turn(turn_id: &str) -> Turn<'_> {
            Turn {
                session_id: "s1",
                agent_id: None,
                turn_id,
            }
        }
        let kept = |store: &Store| -> i64 {
            store
                .db
                .query_row("SELECT count(*) FROM token_sums", [], |r| r.get(0))
                .unwrap()
        };
        for n in 0..MAX_MARKS + 5 {
            let name = format!("t{n}");
            store.add_tokens(&turn(&name), [1; 6], n).unwrap();
        }
        assert_eq!(kept(&store), MAX_MARKS);
        assert_eq!(store.take_tokens(&turn("t0")).unwrap(), None);
        store
            .add_tokens(&turn("late"), [1; 6], MARK_TTL_NANOS * 2)
            .unwrap();
        assert_eq!(kept(&store), 1);
    }

    #[test]
    fn a_token_sum_stops_at_the_wire_s_limit_of_requests_and_says_so() {
        let (_dir, store) = store();
        let turn = Turn {
            session_id: "s1",
            agent_id: None,
            turn_id: "t1",
        };
        store.add_tokens(&turn, [1; 6], 1).unwrap();
        store
            .db
            .execute(
                "UPDATE token_sums SET requests=?",
                [crate::MAX_MODEL_REQUESTS as i64 - 1],
            )
            .unwrap();
        for at in 2..5 {
            store.add_tokens(&turn, [u64::MAX; 6], at).unwrap();
        }
        let (used, requests) = store.take_tokens(&turn).unwrap().unwrap();
        assert_eq!(used, [1 + crate::MAX_TOKENS; 6]);
        assert_eq!(requests, crate::MAX_MODEL_REQUESTS + 1);
    }

    #[test]
    fn a_gated_field_is_refused_until_its_key_is_accepted() {
        let (_dir, mut store) = store();
        let mut row: serde_json::Value = serde_json::from_slice(include_bytes!(
            "../tests/fixtures/local-observation-v2.json"
        ))
        .unwrap();
        let fields = row.as_object_mut().unwrap();
        fields.remove("commits");
        fields.remove("overlap_count");
        row["event"] = "Stop".into();
        row["branch"] = "main".into();
        let raw = serde_json::to_vec(&row).unwrap();
        assert_eq!(
            store.collect(&raw).unwrap_err().to_string(),
            "checkout_state_not_accepted"
        );
        store.note_accepted(&[DECLARED_RUN.key]).unwrap();
        assert!(store.collect(&raw).is_err());
        store
            .note_accepted(&[DECLARED_RUN.key, CHECKOUT_STATE.key])
            .unwrap();
        store.collect(&raw).unwrap();
        assert_eq!(store.counts().unwrap().0, 1);
    }

    #[test]
    fn a_connection_waits_out_a_six_hundred_millisecond_write_lock() {
        use std::sync::mpsc;

        let (dir, store) = store();
        let holder = Connection::open(dir.path().join("state").join(DB)).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                started_tx.send(()).unwrap();
                let result = store
                    .db
                    .execute_batch("BEGIN IMMEDIATE; COMMIT;")
                    .map_err(|error| error.to_string());
                finished_tx.send(result).unwrap();
            });
            started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let while_locked = finished_rx.recv_timeout(Duration::from_millis(600));
            holder.execute_batch("COMMIT").unwrap();
            let waited = matches!(&while_locked, Err(mpsc::RecvTimeoutError::Timeout));
            let result = match while_locked {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    finished_rx.recv_timeout(Duration::from_secs(2)).unwrap()
                }
                Err(error) => panic!("writer disconnected: {error}"),
            };
            writer.join().unwrap();
            assert!(
                waited,
                "writer returned before the held transaction released"
            );
            assert!(result.is_ok(), "writer failed after release: {result:?}");
        });
    }

    #[test]
    fn a_closed_bracket_returns_its_mark_once() {
        let (_dir, store) = store();
        let own = bracket("s", "t", "k");
        store.open_bracket(&own, MARK, HOUR).unwrap();
        store
            .open_bracket(&own, Mark { offset: 99, ino: 9 }, HOUR + 1)
            .unwrap();
        assert_eq!(
            store.close_bracket(&own, HOUR + 2).unwrap(),
            Some((MARK, 0))
        );
        assert_eq!(store.close_bracket(&own, HOUR + 3).unwrap(), None);
        assert_eq!(
            store
                .close_bracket(&bracket("s", "never", "k"), HOUR)
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_post_in_another_checkout_closes_without_a_mark() {
        let (_dir, store) = store();
        store
            .open_bracket(&bracket("s", "t", "k"), MARK, HOUR)
            .unwrap();
        assert_eq!(
            store
                .close_bracket(&bracket("s", "t", "other"), HOUR + 1)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .close_bracket(&bracket("s", "t", "k"), HOUR + 2)
                .unwrap(),
            None
        );
    }

    #[test]
    fn overlap_counts_other_brackets_on_the_same_checkout_that_shared_time() {
        let (_dir, store) = store();
        let a = bracket("a", "t", "k");
        let b = bracket("b", "t", "k");
        store.open_bracket(&a, MARK, 10).unwrap();
        store.open_bracket(&b, MARK, 20).unwrap();
        store
            .open_bracket(&bracket("c", "t", "sibling"), MARK, 15)
            .unwrap();
        store
            .open_bracket(&bracket("d", "t", "k"), MARK, 1)
            .unwrap();
        store.close_bracket(&bracket("d", "t", "k"), 5).unwrap();
        assert_eq!(store.close_bracket(&a, 30).unwrap(), Some((MARK, 1)));
        assert_eq!(store.close_bracket(&b, 40).unwrap(), Some((MARK, 1)));
        store
            .open_bracket(&bracket("e", "t", "k"), MARK, 50)
            .unwrap();
        assert_eq!(
            store.close_bracket(&bracket("e", "t", "k"), 60).unwrap(),
            Some((MARK, 0))
        );
    }

    #[test]
    fn marks_older_than_six_hours_are_pruned_without_a_result() {
        let (_dir, store) = store();
        store
            .open_bracket(&bracket("s", "lost", "k"), MARK, HOUR)
            .unwrap();
        store
            .open_bracket(&bracket("s", "next", "k"), MARK, 7 * HOUR + 1)
            .unwrap();
        let marks: i64 = store
            .db
            .query_row("SELECT count(*) FROM bracket_marks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(marks, 1);
        assert_eq!(
            store
                .close_bracket(&bracket("s", "lost", "k"), 7 * HOUR + 2)
                .unwrap(),
            None
        );
    }

    #[test]
    fn open_marks_are_capped() {
        let (_dir, store) = store();
        for i in 0..300 {
            store
                .open_bracket(&bracket("s", &format!("t{i}"), "k"), MARK, HOUR + i)
                .unwrap();
        }
        let marks: i64 = store
            .db
            .query_row("SELECT count(*) FROM bracket_marks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(marks, 256);
        assert_eq!(
            store
                .close_bracket(&bracket("s", "t0", "k"), 2 * HOUR)
                .unwrap(),
            None
        );
    }

    #[test]
    fn an_open_bracket_outlives_the_mark_cap() {
        let (_dir, store) = store();
        let long = bracket("long", "t", "k");
        store.open_bracket(&long, MARK, HOUR).unwrap();
        let inside = bracket("inside", "t", "k");
        store.open_bracket(&inside, MARK, HOUR).unwrap();
        store.close_bracket(&inside, HOUR).unwrap();
        for i in 0..MAX_MARKS {
            let tool = format!("t{i}");
            let other = bracket("busy", &tool, "other");
            store.open_bracket(&other, MARK, HOUR + 1 + i).unwrap();
            store.close_bracket(&other, HOUR + 1 + i).unwrap();
        }
        let short = bracket("short", "t", "k");
        store.open_bracket(&short, MARK, HOUR + 1000).unwrap();
        assert_eq!(
            store.close_bracket(&short, HOUR + 1001).unwrap(),
            Some((MARK, 1))
        );
        assert_eq!(
            store.close_bracket(&long, HOUR + 1002).unwrap(),
            Some((MARK, 2))
        );
    }

    #[test]
    fn brackets_of_the_same_session_are_not_overlap() {
        let (_dir, store) = store();
        let status = bracket("s", "status", "k");
        let commit = bracket("s", "commit", "k");
        store.open_bracket(&status, MARK, 10).unwrap();
        store.open_bracket(&commit, MARK, 20).unwrap();
        assert_eq!(store.close_bracket(&commit, 30).unwrap(), Some((MARK, 0)));
        assert_eq!(store.close_bracket(&status, 40).unwrap(), Some((MARK, 0)));
    }

    #[test]
    fn an_unclosed_mark_counts_however_long_its_call_waits() {
        let (_dir, store) = store();
        let minute = HOUR / 60;
        let waiting = bracket("a", "t", "k");
        store.open_bracket(&waiting, MARK, HOUR).unwrap();
        let other = bracket("b", "t", "k");
        store
            .open_bracket(&other, MARK, HOUR + 15 * minute)
            .unwrap();
        assert_eq!(
            store.close_bracket(&other, HOUR + 21 * minute).unwrap(),
            Some((MARK, 1))
        );
        assert_eq!(
            store.close_bracket(&waiting, HOUR + 22 * minute).unwrap(),
            Some((MARK, 1))
        );
    }

    #[test]
    fn a_released_mark_counts_only_for_brackets_open_before_its_release() {
        let (_dir, store) = store();
        let denied = bracket("denied", "t", "k");
        store.open_bracket(&denied, MARK, HOUR).unwrap();
        let before = bracket("before", "t", "k");
        store.open_bracket(&before, MARK, 2 * HOUR).unwrap();
        store.release_brackets("denied", 3 * HOUR).unwrap();
        let after = bracket("after", "t", "k");
        store.open_bracket(&after, MARK, 3 * HOUR + 1).unwrap();
        assert_eq!(
            store.close_bracket(&before, 3 * HOUR + 2).unwrap(),
            Some((MARK, 2))
        );
        assert_eq!(
            store.close_bracket(&after, 3 * HOUR + 3).unwrap(),
            Some((MARK, 1))
        );
        assert_eq!(store.close_bracket(&denied, 3 * HOUR + 4).unwrap(), None);
    }

    #[test]
    fn a_journal_that_vanishes_during_the_state_check_is_harmless() {
        let (dir, _store) = store();
        let state = dir.path().join("state");
        let journal = state.join("collector-rust-v1.sqlite3-journal");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let churn = {
            let (journal, stop) = (journal.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    drop(create_private(&journal));
                    drop(fs::remove_file(&journal));
                }
            })
        };
        let failures = (0..5_000)
            .filter_map(|_| state_check(&state).err().map(|e| e.to_string()))
            .collect::<Vec<_>>();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        churn.join().unwrap();
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn refs_differing_only_by_case_keep_the_first_spelling() {
        let refs = repository_refs(&serde_json::json!([
            "https://github.com/Acme/Demo",
            "https://github.com/acme/other",
            "https://github.com/acme/demo",
        ]))
        .unwrap();
        assert_eq!(
            refs,
            [
                "https://github.com/Acme/Demo",
                "https://github.com/acme/other"
            ]
        );
    }

    #[test]
    fn retry_after_seconds_beyond_a_day_are_clamped() {
        assert_eq!(retry_after("172800", 0), Some(86400));
        assert_eq!(retry_after("30", 0), Some(30));
        assert_eq!(retry_after("-1", 0), None);
        assert_eq!(retry_after("soon", 0), None);
    }

    #[test]
    fn retry_after_http_dates_wait_until_that_time() {
        let at = 1792567680;
        let date = "Wed, 21 Oct 2026 07:28:00 GMT";
        assert_eq!(retry_after(date, at - 90), Some(90));
        assert_eq!(retry_after(date, at + 90), Some(0));
        assert_eq!(retry_after(date, at - 172800), Some(86400));
    }
}
