//! Maps a hook cwd to the GitHub repository of its checkout with plain reads:
//! no git process, no include or insteadOf handling, no symlinked git files.
use crate::pairing::github_remote;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const MAX_DEPTH: usize = 64;
const MAX_POINTER: u64 = 4096;
const MAX_CONFIG: u64 = 16 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum Checkout {
    Repository(String),
    Unresolved,
    Absent,
}

pub fn resolve(cwd: &Path) -> Checkout {
    locate(cwd).0
}

/// The checkout and, when it resolves, its own git directory: a linked
/// worktree's admin directory, not the shared common directory.
pub fn locate(cwd: &Path) -> (Checkout, Option<PathBuf>) {
    let Ok(cwd) = fs::canonicalize(cwd) else {
        return (Checkout::Absent, None);
    };
    for dir in cwd.ancestors().take(MAX_DEPTH) {
        match fs::symlink_metadata(dir.join(".git")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return (Checkout::Unresolved, None),
            Ok(_) if stray_git_dir(&dir.join(".git")) => continue,
            Ok(_) => {
                let gitdir = git_dir(dir);
                return match gitdir.as_deref().and_then(repository) {
                    Some(found) => (Checkout::Repository(found), gitdir),
                    None => (Checkout::Unresolved, None),
                };
            }
        }
    }
    (Checkout::Absent, None)
}

/// Where a checkout's HEAD points. A branch is kept only when its name fits
/// the wire's rule, a commit only when a plain read finds its SHA.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Head {
    pub branch: Option<String>,
    pub commit: Option<String>,
}

pub fn head(gitdir: &Path) -> Head {
    let Some(raw) = read(&gitdir.join("HEAD"), MAX_POINTER) else {
        return Head::default();
    };
    let Ok(raw) = String::from_utf8(raw) else {
        return Head::default();
    };
    let raw = raw.trim_end_matches(['\n', '\r']);
    let Some(name) = raw.strip_prefix("ref: refs/heads/") else {
        return Head {
            branch: None,
            commit: crate::is_sha(raw).then(|| raw.to_owned()),
        };
    };
    if !ref_path(name) {
        return Head::default();
    }
    Head {
        branch: crate::branch_name(name).then(|| name.to_owned()),
        commit: common_dir(gitdir).and_then(|common| branch_commit(&common, name)),
    }
}

// Git refuses these parts in a ref name. Refusing them here also keeps the
// ref's path inside refs/heads, and leaves out a reftable repository's stub.
fn ref_path(name: &str) -> bool {
    name.split('/')
        .all(|part| !part.is_empty() && !part.starts_with('.'))
}

// A branch that git has packed has no file of its own.
fn branch_commit(common: &Path, name: &str) -> Option<String> {
    let reference = format!("refs/heads/{name}");
    let loose = read(&common.join(&reference), MAX_POINTER);
    let sha = match loose {
        Some(raw) => String::from_utf8(raw).ok()?,
        None => packed(regular(&common.join("packed-refs"))?, &reference)?,
    };
    let sha = sha.trim_end_matches(['\n', '\r']);
    crate::is_sha(sha).then(|| sha.to_owned())
}

fn packed(refs: File, reference: &str) -> Option<String> {
    BufReader::new(refs.take(MAX_CONFIG))
        .split(b'\n')
        .map_while(|line| line.ok())
        .find_map(|line| {
            let sha = line
                .strip_suffix(reference.as_bytes())?
                .strip_suffix(b" ")?;
            String::from_utf8(sha.to_vec()).ok()
        })
}

// Git itself walks past a directory that is not a repository, and so must a
// run working under one, or every row in that tree drops as unknown.
fn stray_git_dir(dotgit: &Path) -> bool {
    dotgit.is_dir() && !dotgit.join("HEAD").exists() && !dotgit.join("config").exists()
}

fn repository(gitdir: &Path) -> Option<String> {
    let common = common_dir(gitdir)?;
    Some(remote(regular(&common.join("config"))?)?.1)
}

/// The top directory of the working tree that `gitdir` belongs to. A linked
/// worktree's admin directory names it in its `gitdir` file. A submodule has
/// no such file, so it has no answer here.
pub fn top(gitdir: &Path) -> Option<PathBuf> {
    let dotgit = match fs::symlink_metadata(gitdir.join("commondir")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => gitdir.to_path_buf(),
        Err(_) => return None,
        Ok(_) => {
            let raw = String::from_utf8(read(&gitdir.join("gitdir"), MAX_POINTER)?).ok()?;
            PathBuf::from(raw.trim_end_matches(['\n', '\r']))
        }
    };
    let top = dotgit.parent()?;
    let same = fs::canonicalize(git_dir(top)?).ok()? == fs::canonicalize(gitdir).ok()?;
    (dotgit.file_name()? == ".git" && same).then(|| top.to_path_buf())
}

/// `file` as a path from `top` with `/` between its parts, when it is inside
/// `top`. Only names are compared, and one link in the way to the file is
/// resolved: the hook's cwd can be a link to the checkout.
pub fn inside(top: &Path, file: &Path) -> Option<String> {
    let lexical = |file: &Path| {
        let mut parts = Vec::new();
        for part in file.strip_prefix(top).ok()?.components() {
            match part {
                std::path::Component::Normal(part) => parts.push(part.to_str()?),
                std::path::Component::CurDir => {}
                _ => return None,
            }
        }
        (!parts.is_empty()).then(|| parts.join("/"))
    };
    lexical(file).or_else(|| {
        let real = fs::canonicalize(file.parent()?).ok()?;
        lexical(&real.join(file.file_name()?))
    })
}

/// The remote branches a push of this checkout's own branch updates, each with
/// the path of its reflog: the branch of the same name, and then the upstream
/// that `git push -u` saved. Only the remote that names the repository is
/// read, so a push to another remote is absent.
pub fn push_logs(gitdir: &Path, local: &str) -> Vec<(String, PathBuf)> {
    let found = || {
        let common = common_dir(gitdir)?;
        let config = common.join("config");
        let (name, _) = remote(regular(&config)?)?;
        if !ref_path(&name) {
            return None;
        }
        let mut branches = vec![local.to_owned()];
        if let Some(other) = upstream(regular(&config)?, &name, local)
            && other != local
            && crate::branch_name(&other)
            && ref_path(&other)
        {
            branches.push(other);
        }
        let logs = common.join("logs/refs/remotes").join(&name);
        let logs = branches.into_iter().map(|b| (b.clone(), logs.join(&b)));
        Some(logs.collect())
    };
    found().unwrap_or_default()
}

// A later value of a key wins, as it does in git.
fn upstream(config: File, remote: &str, branch: &str) -> Option<String> {
    let (mut inside, mut on_remote, mut merge) = (false, false, None);
    for line in BufReader::new(config.take(MAX_CONFIG))
        .split(b'\n')
        .map_while(|line| line.ok())
    {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if let Some(header) = text.strip_prefix('[') {
            inside = subsection(header, "branch").as_deref() == Some(branch);
            continue;
        }
        let Some((key, value)) = text.split_once('=').filter(|_| inside) else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "remote" => on_remote = config_value(value) == remote,
            "merge" => {
                merge = config_value(value)
                    .strip_prefix("refs/heads/")
                    .map(str::to_owned)
            }
            _ => {}
        }
    }
    merge.filter(|_| on_remote)
}

fn git_dir(dir: &Path) -> Option<PathBuf> {
    let dotgit = dir.join(".git");
    let kind = fs::symlink_metadata(&dotgit).ok()?.file_type();
    if kind.is_dir() {
        return Some(dotgit);
    }
    let pointer = String::from_utf8(read(&dotgit, MAX_POINTER)?).ok()?;
    let target = pointer
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\n', '\r']);
    real_dir(&dir.join(target))
}

fn common_dir(gitdir: &Path) -> Option<PathBuf> {
    let file = gitdir.join("commondir");
    match fs::symlink_metadata(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(gitdir.to_path_buf()),
        Err(_) => None,
        Ok(_) => {
            let raw = String::from_utf8(read(&file, MAX_POINTER)?).ok()?;
            real_dir(&gitdir.join(raw.trim_end_matches(['\n', '\r'])))
        }
    }
}

fn real_dir(path: &Path) -> Option<PathBuf> {
    let m = fs::symlink_metadata(path).ok()?;
    m.is_dir().then(|| path.to_path_buf())
}

fn regular(path: &Path) -> Option<File> {
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    regular(path)?.take(limit + 1).read_to_end(&mut raw).ok()?;
    (raw.len() as u64 <= limit).then_some(raw)
}

// Origin wins; otherwise exactly one remote may name a GitHub repository.
// The answer is the remote's name and its repository.
fn remote(config: File) -> Option<(String, String)> {
    let mut reader = BufReader::new(config.take(MAX_CONFIG + 1));
    let (mut section, mut urls, mut line, mut total) = (None, Vec::new(), Vec::new(), 0);
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).ok()? {
            0 => break,
            n => total += n as u64,
        }
        if total > MAX_CONFIG {
            return None;
        }
        let text = String::from_utf8_lossy(&line);
        let Some((name, url)) = remote_url(text.trim(), &mut section) else {
            continue;
        };
        if urls.iter().any(|(n, _)| *n == name) {
            continue;
        }
        if name == "origin"
            && let Ok(found) = github_remote(&url)
        {
            return Some((name, found));
        }
        urls.push((name, url));
    }
    let mut github = urls
        .into_iter()
        .filter_map(|(name, url)| Some((name, github_remote(&url).ok()?)));
    let found = github.next()?;
    github.next().is_none().then_some(found)
}

/// The repository that each remote of the checkout names, where all name the
/// same one. `gh` picks `upstream` before `origin`, and a remote's
/// `gh-resolved` value can name any repository: with one repository there is
/// nothing to pick.
pub fn sole_repository(gitdir: &Path) -> Option<String> {
    let config = read(&common_dir(gitdir)?.join("config"), MAX_CONFIG)?;
    let (mut section, mut found) = (None, None::<String>);
    for line in String::from_utf8_lossy(&config).lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            section = subsection(header, "remote");
            continue;
        }
        let (Some(_), Some((key, value))) = (&section, line.split_once('=')) else {
            continue;
        };
        let (key, value) = (key.trim(), config_value(value));
        if key.eq_ignore_ascii_case("url") {
            let repository = github_remote(&value).ok()?;
            if found
                .as_ref()
                .is_some_and(|seen| !seen.eq_ignore_ascii_case(&repository))
            {
                return None;
            }
            found.get_or_insert(repository);
        } else if key.eq_ignore_ascii_case("gh-resolved") && value != "base" {
            return None;
        }
    }
    found
}

fn remote_url(line: &str, section: &mut Option<String>) -> Option<(String, String)> {
    if let Some(header) = line.strip_prefix('[') {
        *section = subsection(header, "remote");
        return None;
    }
    let name = section.as_ref()?;
    let (key, value) = line.split_once('=')?;
    key.trim()
        .eq_ignore_ascii_case("url")
        .then(|| (name.clone(), config_value(value)))
}

fn config_value(raw: &str) -> String {
    let (mut value, mut quoted, mut chars) = (String::new(), false, raw.chars());
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => value.extend(chars.next()),
            ';' | '#' if !quoted => break,
            _ => value.push(c),
        }
    }
    value.trim().to_owned()
}

fn subsection(header: &str, kind: &str) -> Option<String> {
    let header = header.split(']').next()?.trim();
    let (found, rest) = header.split_once(char::is_whitespace)?;
    if !found.eq_ignore_ascii_case(kind) {
        return None;
    }
    let name = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, path::PathBuf};

    fn config(gitdir: &Path, body: &str) {
        fs::create_dir_all(gitdir).unwrap();
        fs::write(gitdir.join("config"), body).unwrap();
    }
    fn origin(url: &str) -> String {
        format!(
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        )
    }
    fn repo(root: &Path, url: &str) -> PathBuf {
        let repo = root.join("main");
        config(&repo.join(".git"), &origin(url));
        repo
    }
    fn found(slug: &str) -> Checkout {
        Checkout::Repository(format!("https://github.com/{slug}"))
    }

    #[test]
    fn a_stray_git_dir_is_not_a_checkout() {
        let dir = crate::tempdir();
        let stray = dir.path().join("workspace");
        fs::create_dir_all(stray.join(".git/info")).unwrap();
        assert_eq!(resolve(&stray), Checkout::Absent);
    }

    #[test]
    fn a_stray_git_dir_does_not_hide_the_repository_above_it() {
        let dir = crate::tempdir();
        let repo = repo(dir.path(), "https://github.com/acme/project.git");
        fs::create_dir_all(repo.join("nested/.git/info")).unwrap();
        assert_eq!(resolve(&repo.join("nested")), found("acme/project"));
    }

    #[test]
    fn ssh_https_and_git_suffix_remotes_canonicalize() {
        for url in [
            "git@github.com:acme/project.git",
            "ssh://git@github.com/acme/project.git",
            "https://github.com/acme/project.git",
            "https://github.com/acme/project",
        ] {
            let dir = crate::tempdir();
            let repo = repo(dir.path(), url);
            fs::create_dir_all(repo.join("src/deep")).unwrap();
            assert_eq!(
                resolve(&repo.join("src/deep")),
                found("acme/project"),
                "{url}"
            );
        }
    }

    #[test]
    fn linked_worktree_git_file_resolves_through_commondir() {
        let dir = crate::tempdir();
        let main = repo(dir.path(), "git@github.com:acme/project.git");
        let admin = main.join(".git/worktrees/feature");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        for tree in [
            main.join(".worktrees/feature"),
            dir.path().join("home/.t3/worktrees/project/feature"),
        ] {
            fs::create_dir_all(&tree).unwrap();
            fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
            assert_eq!(resolve(&tree), found("acme/project"), "{}", tree.display());
        }
    }

    #[test]
    fn relative_gitdir_is_read_from_the_git_file_directory() {
        let dir = crate::tempdir();
        let main = repo(dir.path(), "https://github.com/acme/project");
        let admin = main.join(".git/worktrees/rel");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..").unwrap();
        let tree = main.join(".worktrees/rel");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), "gitdir: ../../.git/worktrees/rel\n").unwrap();
        assert_eq!(resolve(&tree), found("acme/project"));
    }

    #[test]
    fn nested_submodule_resolves_to_its_own_remote() {
        let dir = crate::tempdir();
        let main = repo(dir.path(), "git@github.com:acme/parent.git");
        config(
            &main.join(".git/modules/vendor/lib"),
            &origin("https://github.com/other/lib.git"),
        );
        let sub = main.join("vendor/lib");
        fs::create_dir_all(sub.join("src")).unwrap();
        fs::write(sub.join(".git"), "gitdir: ../../.git/modules/vendor/lib\n").unwrap();
        assert_eq!(resolve(&sub.join("src")), found("other/lib"));
        assert_eq!(resolve(&main.join("vendor")), found("acme/parent"));
    }

    #[test]
    fn single_github_remote_is_used_without_origin() {
        let dir = crate::tempdir();
        let repo = dir.path().join("r");
        config(
            &repo.join(".git"),
            "[remote \"upstream\"]\n  url = git@github.com:acme/up.git\n[remote \"mirror\"]\n  url = https://gitlab.com/acme/up.git\n",
        );
        assert_eq!(resolve(&repo), found("acme/up"));
        config(
            &repo.join(".git"),
            "[remote \"a\"]\n url = git@github.com:acme/a.git\n[remote \"b\"]\n url = git@github.com:acme/b.git\n",
        );
        assert_eq!(resolve(&repo), Checkout::Unresolved);
    }

    #[test]
    fn a_bare_number_has_one_repository_only_where_each_remote_names_it() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join("r/.git");
        let project = Some("https://github.com/acme/project".to_owned());
        for (body, expected) in [
            (origin("git@github.com:acme/project.git"), project.clone()),
            (
                origin("git@github.com:acme/project.git")
                    + "[remote \"github\"]\n\turl = https://github.com/Acme/Project\n\tgh-resolved = base\n",
                project.clone(),
            ),
            (
                origin("git@github.com:acme/project.git")
                    + "[remote \"upstream\"]\n\turl = git@github.com:acme/up.git\n",
                None,
            ),
            (
                origin("git@github.com:acme/project.git")
                    + "[remote \"mirror\"]\n\turl = https://gitlab.com/acme/project.git\n",
                None,
            ),
            (
                origin("git@github.com:acme/project.git") + "\tgh-resolved = acme/up\n",
                None,
            ),
            ("[core]\n\tbare = false\n".to_owned(), None),
        ] {
            config(&gitdir, &body);
            assert_eq!(sole_repository(&gitdir), expected, "{body}");
        }
    }

    #[test]
    fn located_gitdir_is_the_worktree_admin_directory() {
        let dir = crate::tempdir();
        let main = repo(dir.path(), "git@github.com:acme/project.git");
        let admin = main.join(".git/worktrees/feature");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let tree = dir.path().join("feature");
        fs::create_dir_all(tree.join("src")).unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        assert_eq!(locate(&tree.join("src")).1, Some(admin));
        assert_eq!(locate(&main).1, Some(main.join(".git")));
        assert_eq!(locate(dir.path()), (Checkout::Absent, None));
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn on_branch(gitdir: &Path, name: &str) {
        fs::create_dir_all(gitdir).unwrap();
        fs::write(gitdir.join("HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
    }
    fn loose(common: &Path, name: &str, sha: &str) {
        let file = common.join("refs/heads").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("{sha}\n")).unwrap();
    }

    fn logs(gitdir: &Path) -> Vec<(String, PathBuf)> {
        let root = common_dir(gitdir).unwrap().join("logs/refs/remotes");
        push_logs(gitdir, &head(gitdir).branch.unwrap())
            .into_iter()
            .map(|(branch, log)| (branch, log.strip_prefix(&root).unwrap().to_path_buf()))
            .collect()
    }
    fn tracking(branch: &str, remote: &str, merge: &str) -> String {
        format!("[branch \"{branch}\"]\n\tremote = {remote}\n\tmerge = {merge}\n")
    }

    #[test]
    fn a_push_is_looked_for_on_the_same_name_and_on_the_saved_upstream() {
        let dir = crate::tempdir();
        let gitdir = repo(dir.path(), "git@github.com:acme/demo.git").join(".git");
        on_branch(&gitdir, "local/topic");
        let same = (
            "local/topic".to_owned(),
            PathBuf::from("origin/local/topic"),
        );
        assert_eq!(logs(&gitdir), vec![same.clone()]);

        let base = origin("git@github.com:acme/demo.git");
        let other = tracking("other", "origin", "refs/heads/not-this-branch");
        for (saved, found) in [
            (
                tracking("local/topic", "origin", "refs/heads/feat/login"),
                Some("feat/login"),
            ),
            (
                tracking("local/topic", "origin", "refs/heads/local/topic"),
                None,
            ),
            (
                tracking("local/topic", "fork", "refs/heads/feat/login"),
                None,
            ),
            (tracking("local/topic", "origin", "refs/tags/v1"), None),
            (tracking("local/topic", "origin", "refs/heads/a b"), None),
            (
                tracking("local/topic", "origin", "refs/heads/../../HEAD"),
                None,
            ),
        ] {
            config(&gitdir, &format!("{base}{other}{saved}"));
            let mut expected = vec![same.clone()];
            if let Some(name) = found {
                expected.push((name.to_owned(), Path::new("origin").join(name)));
            }
            assert_eq!(logs(&gitdir), expected, "{saved}");
        }
        let twice = [
            tracking("local/topic", "fork", "refs/heads/old"),
            tracking("local/topic", "origin", "refs/heads/feat/login"),
        ];
        config(&gitdir, &format!("{base}{}", twice.concat()));
        assert_eq!(logs(&gitdir)[1].0, "feat/login");
    }

    #[test]
    fn a_push_is_looked_for_only_on_the_remote_that_names_the_repository() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join("r/.git");
        let fork = "[remote \"upstream\"]\n\turl = git@github.com:acme/demo.git\n";
        let mirror = "[remote \"origin\"]\n\turl = https://gitlab.com/acme/demo.git\n";
        config(&gitdir, &format!("{mirror}{fork}"));
        on_branch(&gitdir, "main");
        assert_eq!(
            logs(&gitdir),
            vec![("main".into(), PathBuf::from("upstream/main"))]
        );
        config(&gitdir, mirror);
        assert_eq!(push_logs(&gitdir, "main"), Vec::new());
    }

    #[test]
    fn a_linked_worktree_looks_in_the_shared_directory_for_its_own_branch() {
        let dir = crate::tempdir();
        let common = repo(dir.path(), "git@github.com:acme/demo.git").join(".git");
        on_branch(&common, "main");
        let admin = common.join("worktrees/side");
        on_branch(&admin, "side");
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            push_logs(&admin, "side"),
            vec![(
                "side".into(),
                common.join("worktrees/side/../../logs/refs/remotes/origin/side")
            )]
        );
    }

    #[test]
    fn the_top_of_a_checkout_is_found_from_its_git_directory() {
        let dir = crate::tempdir();
        let root = fs::canonicalize(dir.path()).unwrap();
        let main = repo(&root, "git@github.com:acme/demo.git");
        assert_eq!(top(&main.join(".git")), Some(main.clone()));

        let admin = main.join(".git/worktrees/side");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let tree = root.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", tree.join(".git").display()),
        )
        .unwrap();
        assert_eq!(top(&admin), Some(tree.clone()));

        // The admin directory names a tree that does not point back to it.
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", main.join(".git").display()),
        )
        .unwrap();
        assert_eq!(top(&admin), None);
        fs::remove_file(admin.join("gitdir")).unwrap();
        assert_eq!(top(&admin), None);
    }

    #[test]
    fn a_file_is_named_from_the_top_only_when_it_is_inside() {
        let dir = crate::tempdir();
        let root = fs::canonicalize(dir.path()).unwrap();
        let top = root.join("repo");
        fs::create_dir_all(top.join("src/deep")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        for (file, path) in [
            (top.join("src/app.rs"), Some("src/app.rs")),
            (
                top.join("src/./deep/new file.rs"),
                Some("src/deep/new file.rs"),
            ),
            (top.join("src/deep/../app.rs"), Some("src/app.rs")),
            (top.join("missing/dir/app.rs"), Some("missing/dir/app.rs")),
            (top.join("missing/../app.rs"), None),
            (top.clone(), None),
            (root.join("other/app.rs"), None),
            (top.join("../other/app.rs"), None),
            (root.join("repo-2/app.rs"), None),
            (PathBuf::from("src/app.rs"), None),
        ] {
            assert_eq!(inside(&top, &file).as_deref(), path, "{}", file.display());
        }
        symlink(&top, root.join("link")).unwrap();
        assert_eq!(
            inside(&top, &root.join("link/src/app.rs")).as_deref(),
            Some("src/app.rs")
        );
        symlink(root.join("other"), top.join("out")).unwrap();
        assert_eq!(inside(&top, &top.join("out/x/../app.rs")), None);
    }

    #[test]
    fn head_names_the_branch_and_its_commit() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        on_branch(&gitdir, "feature/login");
        loose(&gitdir, "feature/login", SHA);
        loose(&gitdir, "feature/other", OTHER);
        assert_eq!(
            head(&gitdir),
            Head {
                branch: Some("feature/login".into()),
                commit: Some(SHA.into())
            }
        );
    }

    #[test]
    fn a_linked_worktree_has_its_own_head_and_the_shared_refs() {
        let dir = crate::tempdir();
        let common = dir.path().join(".git");
        on_branch(&common, "main");
        loose(&common, "main", OTHER);
        loose(&common, "feature", SHA);
        let admin = common.join("worktrees/feature");
        on_branch(&admin, "feature");
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            head(&admin),
            Head {
                branch: Some("feature".into()),
                commit: Some(SHA.into())
            }
        );
    }

    #[test]
    fn a_packed_branch_is_found_in_packed_refs() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        on_branch(&gitdir, "main");
        fs::write(
            gitdir.join("packed-refs"),
            format!(
                "# pack-refs with: peeled fully-peeled sorted\n{OTHER} refs/heads/main-old\n{SHA} refs/heads/main\n{OTHER} refs/remotes/origin/refs/heads/main\n"
            ),
        )
        .unwrap();
        assert_eq!(head(&gitdir).commit.as_deref(), Some(SHA));
    }

    #[test]
    fn a_loose_ref_wins_over_its_packed_line() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        on_branch(&gitdir, "main");
        loose(&gitdir, "main", SHA);
        fs::write(
            gitdir.join("packed-refs"),
            format!("{OTHER} refs/heads/main\n"),
        )
        .unwrap();
        assert_eq!(head(&gitdir).commit.as_deref(), Some(SHA));
    }

    #[test]
    fn a_detached_head_has_a_commit_and_no_branch() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(gitdir.join("HEAD"), format!("{SHA}\n")).unwrap();
        assert_eq!(
            head(&gitdir),
            Head {
                branch: None,
                commit: Some(SHA.into())
            }
        );
    }

    #[test]
    fn a_branch_name_the_wire_refuses_keeps_its_commit() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        for name in ["fix/#12 caf\u{e9}", "refs/topic", "refs/heads/main"] {
            on_branch(&gitdir, name);
            loose(&gitdir, name, SHA);
            assert_eq!(
                head(&gitdir),
                Head {
                    branch: None,
                    commit: Some(SHA.into())
                },
                "{name}"
            );
        }
        on_branch(&gitdir, "refs-topic");
        loose(&gitdir, "refs-topic", SHA);
        assert_eq!(head(&gitdir).branch.as_deref(), Some("refs-topic"));
    }

    #[test]
    fn a_head_that_names_no_branch_file_is_unknown() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join("repo/.git");
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(dir.path().join("outside"), format!("{SHA}\n")).unwrap();
        for target in [
            "ref: refs/heads/.invalid",
            "ref: refs/heads/../../../../outside",
            "ref: refs/heads/",
            "ref: refs/remotes/origin/main",
            "not a head",
        ] {
            fs::write(gitdir.join("HEAD"), format!("{target}\n")).unwrap();
            assert_eq!(head(&gitdir), Head::default(), "{target}");
        }
        fs::remove_file(gitdir.join("HEAD")).unwrap();
        assert_eq!(head(&gitdir), Head::default());
    }

    #[test]
    fn a_branch_with_no_commit_yet_has_only_its_name() {
        let dir = crate::tempdir();
        let gitdir = dir.path().join(".git");
        on_branch(&gitdir, "main");
        assert_eq!(
            head(&gitdir),
            Head {
                branch: Some("main".into()),
                commit: None
            }
        );
    }

    #[test]
    fn non_github_or_missing_remote_is_unresolved() {
        let dir = crate::tempdir();
        let repo = dir.path().join("r");
        config(
            &repo.join(".git"),
            &origin("https://gitlab.com/acme/project.git"),
        );
        assert_eq!(resolve(&repo), Checkout::Unresolved);
        config(&repo.join(".git"), "[core]\n\tbare = false\n");
        assert_eq!(resolve(&repo), Checkout::Unresolved);
    }

    #[test]
    fn directory_without_checkout_is_absent() {
        let dir = crate::tempdir();
        let plain = dir.path().join("plain/child");
        fs::create_dir_all(&plain).unwrap();
        assert_eq!(resolve(&plain), Checkout::Absent);
    }

    #[test]
    fn symlink_escape_is_rejected() {
        let dir = crate::tempdir();
        let other = repo(dir.path(), "git@github.com:acme/secret.git");
        let linked = dir.path().join("linked");
        fs::create_dir_all(&linked).unwrap();
        symlink(other.join(".git"), linked.join(".git")).unwrap();
        assert_eq!(resolve(&linked), Checkout::Unresolved);

        let config_link = dir.path().join("config-link");
        fs::create_dir_all(config_link.join(".git")).unwrap();
        symlink(other.join(".git/config"), config_link.join(".git/config")).unwrap();
        assert_eq!(resolve(&config_link), Checkout::Unresolved);

        let pointed = dir.path().join("pointed");
        fs::create_dir_all(&pointed).unwrap();
        symlink(other.join(".git"), dir.path().join("gitdir-link")).unwrap();
        fs::write(
            pointed.join(".git"),
            format!("gitdir: {}\n", dir.path().join("gitdir-link").display()),
        )
        .unwrap();
        assert_eq!(resolve(&pointed), Checkout::Unresolved);
    }

    #[test]
    fn large_config_with_many_branches_still_resolves() {
        let dir = crate::tempdir();
        let repo = dir.path().join("r");
        let branches: String = (0..3000)
            .map(|i| format!("[branch \"feature/{i}\"]\n\tremote = origin\n\tmerge = refs/heads/feature/{i}\n"))
            .collect();
        let body = format!("{branches}{}", origin("git@github.com:acme/big.git"));
        assert!(body.len() > 150_000);
        config(&repo.join(".git"), &body);
        assert_eq!(resolve(&repo), found("acme/big"));
    }

    #[test]
    fn non_utf8_bytes_elsewhere_in_config_do_not_matter() {
        let dir = crate::tempdir();
        let repo = repo(dir.path(), "git@github.com:acme/demo.git");
        let mut raw = fs::read(repo.join(".git/config")).unwrap();
        raw.extend_from_slice(b"[user]\n\tname = Ren\xe9\n");
        fs::write(repo.join(".git/config"), raw).unwrap();
        assert_eq!(resolve(&repo), found("acme/demo"));
    }

    #[test]
    fn inline_comments_are_stripped_from_the_url() {
        for url in [
            "git@github.com:acme/demo.git ; main",
            "git@github.com:acme/demo.git # main",
            "\"git@github.com:acme/demo.git\" ; main",
        ] {
            let dir = crate::tempdir();
            let repo = repo(dir.path(), url);
            assert_eq!(resolve(&repo), found("acme/demo"), "{url}");
        }
    }

    #[test]
    fn symlinked_commondir_target_is_rejected() {
        let dir = crate::tempdir();
        let other = repo(dir.path(), "git@github.com:acme/secret.git");
        let admin = dir.path().join("admin");
        fs::create_dir_all(&admin).unwrap();
        symlink(other.join(".git"), dir.path().join("common-link")).unwrap();
        fs::write(
            admin.join("commondir"),
            format!("{}\n", dir.path().join("common-link").display()),
        )
        .unwrap();
        let tree = dir.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        assert_eq!(resolve(&tree), Checkout::Unresolved);
    }

    #[test]
    fn oversized_or_malformed_git_file_is_unresolved() {
        let dir = crate::tempdir();
        let tree = dir.path().join("t");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join(".git"), "not a pointer\n").unwrap();
        assert_eq!(resolve(&tree), Checkout::Unresolved);
        fs::write(
            tree.join(".git"),
            format!("gitdir: {}\n", "x".repeat(70_000)),
        )
        .unwrap();
        assert_eq!(resolve(&tree), Checkout::Unresolved);
    }
}
