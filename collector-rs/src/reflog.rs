//! Reads only what a checkout's HEAD reflog gained inside one tool-call
//! bracket, and what a push wrote to a remote branch's reflog in that time.
//! Messages and identities are parsed in memory and never kept.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub offset: u64,
    pub ino: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Appended {
    Commits(Vec<String>),
    Gap(&'static str),
}

const MAX_APPENDED: u64 = 64 * 1024;
const MAX_COMMITS: usize = 20;
const MAX_TAIL: u64 = 8 * 1024;
/// Two logs are read for one call, and the wire takes 8 pushes.
const MAX_PUSHES: usize = 4;
const PUSH_ACTION: &[u8] = b"update by push";
const COMMIT_ACTIONS: [&str; 3] = ["commit", "cherry-pick", "revert"];
const REBASE_ACTIONS: [&str; 6] = [
    "rebase (pick)",
    "rebase (reword)",
    "rebase (edit)",
    "rebase (squash)",
    "rebase (fixup)",
    "rebase (continue)",
];

pub fn checkout_key(gitdir: &Path) -> Option<String> {
    let m = fs::symlink_metadata(gitdir).ok()?;
    let identity = format!("{}:{}", m.dev(), m.ino());
    Some(format!("{:x}", Sha256::digest(identity.as_bytes())))
}

/// A reflog that does not exist yet marks offset 0 of a future file.
pub fn mark(gitdir: &Path) -> Option<Mark> {
    match open(&gitdir.join("logs/HEAD")) {
        Ok(file) => {
            let m = file.metadata().ok()?;
            Some(Mark {
                offset: m.len(),
                ino: m.ino(),
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Mark { offset: 0, ino: 0 }),
        Err(_) => None,
    }
}

pub fn appended(gitdir: &Path, mark: Mark) -> Appended {
    let file = match open(&gitdir.join("logs/HEAD")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && mark.ino == 0 => {
            return Appended::Commits(Vec::new());
        }
        Err(_) => return Appended::Gap("reflog_rewritten"),
    };
    let Ok(m) = file.metadata() else {
        return Appended::Gap("reflog_rewritten");
    };
    if (mark.ino != 0 && m.ino() != mark.ino) || m.len() < mark.offset {
        return Appended::Gap("reflog_rewritten");
    }
    if m.len() - mark.offset > MAX_APPENDED {
        return Appended::Gap("reflog_overflow");
    }
    let mut raw = Vec::new();
    let read = (&file)
        .seek(SeekFrom::Start(mark.offset))
        .and_then(|_| (&file).take(MAX_APPENDED + 1).read_to_end(&mut raw));
    if read.is_err() || raw.len() as u64 > MAX_APPENDED {
        return Appended::Gap("reflog_overflow");
    }
    commits(&raw)
}

// Kept equal to the Python observer's list. A fast-forward merge moves HEAD to
// a commit that already existed, so the bracket did not create it.
pub fn creates_commit(action: &str) -> bool {
    let action = action.to_lowercase();
    if COMMIT_ACTIONS.iter().any(|a| action.starts_with(a)) {
        return true;
    }
    if action.starts_with("merge") {
        return !action.contains("fast-forward");
    }
    REBASE_ACTIONS.iter().any(|a| action.starts_with(a))
}

/// The commits that pushes wrote to one remote branch's reflog from `since`
/// to `until`, in seconds, oldest first and at most the newest four. Git
/// writes the entry only after the remote accepts the push, and a reflog has
/// no finer time than a second.
pub fn pushed(log: &Path, since: i64, until: i64) -> Vec<String> {
    let Ok(file) = open(log) else {
        return Vec::new();
    };
    let start = file
        .metadata()
        .map_or(0, |m| m.len().saturating_sub(MAX_TAIL));
    let mut raw = Vec::new();
    let read = (&file)
        .seek(SeekFrom::Start(start))
        .and_then(|_| (&file).take(MAX_TAIL).read_to_end(&mut raw));
    if read.is_err() {
        return Vec::new();
    }
    // A tail that starts inside the file starts inside a line.
    let first = match start {
        0 => 0,
        _ => raw
            .iter()
            .position(|b| *b == b'\n')
            .map_or(raw.len(), |n| n + 1),
    };
    let end = raw
        .iter()
        .rposition(|b| *b == b'\n')
        .unwrap_or(0)
        .max(first);
    let mut shas = Vec::<String>::new();
    for line in raw[first..end].split(|b| *b == b'\n') {
        if let Some(sha) = push(line, since, until) {
            shas.retain(|seen| *seen != sha);
            shas.push(sha);
        }
    }
    shas.split_off(shas.len().saturating_sub(MAX_PUSHES))
}

fn push(line: &[u8], since: i64, until: i64) -> Option<String> {
    let tab = line.iter().position(|b| *b == b'\t')?;
    if &line[tab + 1..] != PUSH_ACTION {
        return None;
    }
    let header = String::from_utf8_lossy(&line[..tab]);
    let mut end = header.rsplitn(3, ' ');
    let (_zone, at) = (end.next()?, end.next()?.parse::<i64>().ok()?);
    let new = header.split(' ').nth(1)?;
    let deleted = new.bytes().all(|b| b == b'0');
    ((since..=until).contains(&at) && crate::is_sha(new) && !deleted).then(|| new.to_owned())
}

fn open(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

// A line still being written has no newline yet; it belongs to whoever is
// writing it, so it is skipped rather than guessed at.
fn commits(raw: &[u8]) -> Appended {
    let mut shas = Vec::<String>::new();
    let end = raw.iter().rposition(|b| *b == b'\n').unwrap_or(0);
    let complete = &raw[..end];
    for line in complete.split(|b| *b == b'\n') {
        let Some(sha) = entry(line) else {
            continue;
        };
        if !shas.contains(&sha) {
            shas.push(sha);
        }
        if shas.len() > MAX_COMMITS {
            return Appended::Gap("reflog_overflow");
        }
    }
    Appended::Commits(shas)
}

fn entry(line: &[u8]) -> Option<String> {
    let tab = line.iter().position(|b| *b == b'\t')?;
    let (header, action) = (&line[..tab], &line[tab + 1..]);
    if !creates_commit(&String::from_utf8_lossy(action)) {
        return None;
    }
    let header = std::str::from_utf8(header).ok()?;
    let mut fields = header.splitn(3, ' ');
    let (_, new, _) = (fields.next()?, fields.next()?, fields.next()?);
    crate::is_sha(new).then(|| new.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    fn line(old: &str, new: &str, at: i64, message: &str) -> String {
        format!("{old} {new} Ann Example <ann@example.invalid> {at} +0100\t{message}\n")
    }
    fn gitdir() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        fs::create_dir_all(gitdir.join("logs")).unwrap();
        (dir, gitdir)
    }
    fn append(gitdir: &Path, text: &str) {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(gitdir.join("logs/HEAD"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    #[test]
    fn commit_creating_actions_match_the_python_list() {
        for action in [
            "commit: add x",
            "commit (initial): first",
            "commit (amend): fix",
            "commit (merge): Merge branch",
            "Cherry-pick: x",
            "revert: Revert \"x\"",
            "merge feature: Merge made by the 'ort' strategy.",
            "rebase (pick): x",
            "rebase (reword): x",
            "rebase (edit): x",
            "rebase (squash): x",
            "rebase (fixup): x",
            "rebase (continue): x",
        ] {
            assert!(creates_commit(action), "{action}");
        }
        for action in [
            "checkout: moving from main to topic",
            "reset: moving to HEAD~1",
            "merge feature: Fast-forward",
            "rebase (start): checkout main",
            "rebase (finish): returning to refs/heads/topic",
            "pull: Fast-forward",
            "branch: Created from HEAD",
        ] {
            assert!(!creates_commit(action), "{action}");
        }
    }

    #[test]
    fn only_entries_appended_after_the_mark_are_read() {
        let (_dir, gitdir) = gitdir();
        append(&gitdir, &line(A, B, 100, "commit: before"));
        let mark = mark(&gitdir).unwrap();
        append(&gitdir, &line(B, C, 200, "commit: inside"));
        append(&gitdir, &line(C, A, 300, "checkout: moving from x to y"));
        assert_eq!(appended(&gitdir, mark), Appended::Commits(vec![C.into()]));
    }

    #[test]
    fn a_reflog_created_inside_the_bracket_is_read_from_the_start() {
        let (_dir, gitdir) = gitdir();
        let mark = mark(&gitdir).unwrap();
        assert_eq!(mark, Mark { offset: 0, ino: 0 });
        append(
            &gitdir,
            &line(&"0".repeat(40), A, 50, "commit (initial): x"),
        );
        assert_eq!(appended(&gitdir, mark), Appended::Commits(vec![A.into()]));
    }

    #[test]
    fn repeated_and_partial_or_malformed_lines_are_skipped() {
        let (_dir, gitdir) = gitdir();
        let mark = mark(&gitdir).unwrap();
        append(&gitdir, &line(A, B, 10, "commit: one"));
        append(&gitdir, &line(C, B, 11, "commit (amend): same sha again"));
        append(
            &gitdir,
            &format!("{A} {} x <y> 12 +0000\tcommit: short\n", "ab"),
        );
        append(&gitdir, &format!("{A} {C} x <y> 13 +0000 commit: no tab\n"));
        append(
            &gitdir,
            &line(A, &"ABCDEF0123".repeat(4), 14, "commit: upper"),
        );
        append(
            &gitdir,
            line(B, C, 15, "commit: torn").trim_end_matches('\n'),
        );
        assert_eq!(appended(&gitdir, mark), Appended::Commits(vec![B.into()]));
    }

    #[test]
    fn shrunk_or_replaced_reflog_is_a_rewrite_gap() {
        let (_dir, gitdir) = gitdir();
        append(&gitdir, &line(A, B, 1, "commit: one"));
        append(&gitdir, &line(B, C, 2, "commit: two"));
        let before = mark(&gitdir).unwrap();
        fs::write(gitdir.join("logs/HEAD.new"), line(A, B, 1, "commit: one")).unwrap();
        fs::rename(gitdir.join("logs/HEAD.new"), gitdir.join("logs/HEAD")).unwrap();
        append(&gitdir, &line(B, C, 3, "commit: three"));
        append(&gitdir, &line(C, A, 4, "commit: four"));
        assert_eq!(appended(&gitdir, before), Appended::Gap("reflog_rewritten"));

        let before = mark(&gitdir).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(gitdir.join("logs/HEAD"))
            .unwrap()
            .set_len(10)
            .unwrap();
        assert_eq!(appended(&gitdir, before), Appended::Gap("reflog_rewritten"));

        let before = mark(&gitdir).unwrap();
        fs::remove_file(gitdir.join("logs/HEAD")).unwrap();
        assert_eq!(appended(&gitdir, before), Appended::Gap("reflog_rewritten"));
    }

    #[test]
    fn more_than_64_kib_or_20_commits_is_an_overflow_gap() {
        let (_dir, gitdir) = gitdir();
        let start = mark(&gitdir).unwrap();
        let filler = line(A, B, 1, &format!("checkout: {}", "x".repeat(1000)));
        for _ in 0..66 {
            append(&gitdir, &filler);
        }
        assert_eq!(appended(&gitdir, start), Appended::Gap("reflog_overflow"));

        let start = mark(&gitdir).unwrap();
        for i in 0..21 {
            append(&gitdir, &line(A, &format!("{i:040x}"), i, "commit: n"));
        }
        assert_eq!(appended(&gitdir, start), Appended::Gap("reflog_overflow"));
    }

    fn pushed_line(old: &str, new: &str, at: i64) -> String {
        line(old, new, at, "update by push")
    }
    fn remote_log(gitdir: &Path, text: &str) -> std::path::PathBuf {
        let log = gitdir.join("logs/refs/remotes/origin/feat/login");
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, text).unwrap();
        log
    }

    #[test]
    fn only_a_push_inside_the_two_seconds_is_read() {
        let (_dir, gitdir) = gitdir();
        let zero = "0".repeat(40);
        let log = remote_log(
            &gitdir,
            &[
                pushed_line(&zero, A, 99),
                pushed_line(A, B, 100),
                line(B, C, 101, "fetch origin: fast-forward"),
                line(B, C, 101, "update by push to a fork"),
                pushed_line(B, C, 102),
                pushed_line(C, A, 103),
            ]
            .concat(),
        );
        assert_eq!(pushed(&log, 100, 102), vec![B, C]);
        assert_eq!(pushed(&log, 103, 103), vec![A]);
        assert_eq!(pushed(&log, 104, 200), Vec::<String>::new());
        assert_eq!(
            pushed(&gitdir.join("logs/none"), 0, 200),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_torn_a_malformed_or_a_deleting_push_line_is_skipped() {
        let (_dir, gitdir) = gitdir();
        let zero = "0".repeat(40);
        let log = remote_log(
            &gitdir,
            &[
                pushed_line(A, &zero, 100),
                format!("{A} {B} x <y> soon +0000\tupdate by push\n"),
                format!("{A} {} x <y> 100 +0000\tupdate by push\n", "ab"),
                format!("{A} {C} Ren\u{e9} Example <y> 100 +0000\tupdate by push\n"),
                pushed_line(A, B, 100).trim_end_matches('\n').to_owned(),
            ]
            .concat(),
        );
        assert_eq!(pushed(&log, 100, 100), vec![C]);
    }

    #[test]
    fn a_long_log_gives_its_newest_four_pushes_from_its_tail() {
        let (_dir, gitdir) = gitdir();
        let sha = |i: i64| format!("{i:040x}");
        let all: String = (1..=200).map(|i| pushed_line(A, &sha(i), 100)).collect();
        assert!(all.len() as u64 > 2 * MAX_TAIL);
        let log = remote_log(&gitdir, &all);
        assert_eq!(
            pushed(&log, 100, 100),
            (197..=200).map(sha).collect::<Vec<_>>()
        );
        let again = [
            pushed_line(A, B, 100),
            pushed_line(B, C, 100),
            pushed_line(C, B, 100),
        ];
        let log = remote_log(&gitdir, &again.concat());
        assert_eq!(pushed(&log, 100, 100), vec![C, B]);
    }

    #[test]
    fn a_symlinked_remote_log_is_never_followed() {
        let (dir, gitdir) = gitdir();
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, pushed_line(A, B, 100)).unwrap();
        let log = gitdir.join("logs/pushed");
        std::os::unix::fs::symlink(&elsewhere, &log).unwrap();
        assert_eq!(pushed(&log, 100, 100), Vec::<String>::new());
    }

    #[test]
    fn symlinked_reflog_is_never_followed() {
        let (dir, gitdir) = gitdir();
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, line(A, B, 1, "commit: one")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, gitdir.join("logs/HEAD")).unwrap();
        assert_eq!(mark(&gitdir), None);
    }

    #[test]
    fn checkout_key_is_a_hash_of_the_gitdir_identity_not_its_path() {
        let (dir, gitdir) = gitdir();
        let key = checkout_key(&gitdir).unwrap();
        assert_eq!(key.len(), 64);
        assert!(!key.contains(".git"));
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        assert_ne!(checkout_key(&other).unwrap(), key);
        assert_eq!(checkout_key(&gitdir).unwrap(), key);
    }
}
