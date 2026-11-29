//! What a shell command did to a pull request or an issue: the kind of the
//! command, read from its first words, and the GitHub URLs in its output.
//! Nothing else of the command or of its output leaves this module.

/// The kinds the wire knows, in the server's order.
pub(crate) const KINDS: [&str; 8] = [
    "git_push",
    "gh_pr_create",
    "gh_pr_merge",
    "gh_pr_comment",
    "gh_pr_review",
    "gh_issue_create",
    "gh_issue_comment",
    "gh_issue_close",
];
pub(crate) const MAX_URLS: usize = 8;
const MAX_URL: usize = 300;
const HOST: &str = "https://github.com/";
const FRAGMENTS: [&str; 3] = ["issuecomment-", "pullrequestreview-", "discussion_r"];

// Words past these limits change no kind: a kind is in the first words.
const MAX_WORDS: usize = 16;
const MAX_WORD: usize = 64;
const MAX_DEPTH: usize = 32;
/// Stands for the output of a command inside a word: the word is not known.
const UNKNOWN: u8 = 0;

/// A command that makes or changes a pull request or an issue: its output
/// names the record. A push names none.
pub(crate) fn acts_on_github(kind: &str) -> bool {
    kind.starts_with("gh_")
}

fn number(s: &str) -> Option<&str> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let valid = (1..=19).contains(&digits) && !s.starts_with('0');
    valid.then(|| &s[digits..])
}
fn name<'a>(s: &'a str, more: &[u8]) -> Option<(&'a str, &'a str)> {
    let len = s
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || more.contains(b))
        .count();
    (len > 0).then(|| s.split_at(len))
}
// The length of the outcome URL that `s` starts with.
fn url_len(s: &str) -> Option<usize> {
    let rest = s.strip_prefix(HOST)?;
    let (_, rest) = name(rest, b"_-")?;
    let (repository, rest) = name(rest.strip_prefix('/')?, b"_.-")?;
    if [".", ".."].contains(&repository) {
        return None;
    }
    let rest = rest.strip_prefix('/')?;
    let rest = rest
        .strip_prefix("pull/")
        .or_else(|| rest.strip_prefix("issues/"))?;
    let mut rest = number(rest)?;
    if let Some(fragment) = rest.strip_prefix('#') {
        let id = FRAGMENTS.iter().find_map(|f| fragment.strip_prefix(f))?;
        rest = number(id)?;
    }
    let len = s.len() - rest.len();
    (len <= MAX_URL).then_some(len)
}
/// The server's rule for the URL of a pull request, an issue, or a comment or
/// review on one.
pub(crate) fn outcome_url(s: &str) -> bool {
    url_len(s) == Some(s.len())
}
// A URL goes on where its text goes on: `/pull/12/files` is not pull request
// 12, and neither is `/pull/12.diff`. A full stop that ends a sentence is not
// part of the URL.
fn goes_on(rest: &str) -> bool {
    let mut bytes = rest.bytes();
    match bytes.next() {
        Some(b'.') => bytes.next().is_some_and(|b| b.is_ascii_alphanumeric()),
        Some(b) => b.is_ascii_alphanumeric() || b"/_#?&=%~+@:-".contains(&b),
        None => false,
    }
}
/// `gh pr create` fails with this text when the branch has an open pull
/// request, and names that pull request on the next line. The session did not
/// make it. Codex gives no exit code, so the text is the only sign.
const EXISTS: &str = "already exists:";
// The URL starts the line after the one that ends with `EXISTS`.
fn existing(before: &str) -> bool {
    let line = before.trim_end_matches([' ', '\t']);
    line.strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .and_then(|lines| lines.rsplit('\n').next())
        .is_some_and(|line| line.trim_end().ends_with(EXISTS))
}
/// The outcome URLs in a command's output, each one time, the first ones first.
/// A URL that names a record the command found already there is left out.
pub(crate) fn urls(output: &str) -> Vec<String> {
    let mut found = Vec::<String>::new();
    let mut rest = output;
    while let Some(at) = rest.find(HOST) {
        let before = &output[..output.len() - rest.len() + at];
        rest = &rest[at..];
        let len = url_len(rest).filter(|len| !goes_on(&rest[*len..]));
        if let Some(len) = len
            && !existing(before)
            && !found.iter().any(|seen| seen == &rest[..len])
        {
            found.push(rest[..len].to_owned());
            if found.len() == MAX_URLS {
                break;
            }
        }
        rest = &rest[len.unwrap_or(HOST.len())..];
    }
    found
}

fn assignment(word: &[u8]) -> bool {
    let name = word.split(|b| *b == b'=').next().unwrap_or_default();
    name.len() < word.len()
        && name
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}
fn option(word: &[u8]) -> bool {
    word.first() == Some(&b'-')
}
// The words of one simple command, after the shell words that can stand before
// its program.
fn kind(words: &[Vec<u8>]) -> Option<&'static str> {
    const BEFORE: [&[u8]; 13] = [
        b"if", b"then", b"else", b"elif", b"do", b"while", b"until", b"!", b"{", b"time",
        b"command", b"exec", b"env",
    ];
    let mut words = words
        .iter()
        .map(Vec::as_slice)
        .skip_while(|word| BEFORE.contains(word) || assignment(word));
    let program = words.next()?;
    let program = program.rsplit(|b| *b == b'/').next()?;
    let rest: Vec<&[u8]> = words.collect();
    // With one of these words the command shows help, opens a browser or only
    // says what it would do.
    const NO_ACT: [&[u8]; 6] = [b"--help", b"-h", b"--web", b"-w", b"--dry-run", b"-n"];
    match program {
        b"git" => {
            // These options of git itself take the next word as their value.
            const VALUED: [&[u8]; 6] = [
                b"-C",
                b"-c",
                b"--git-dir",
                b"--work-tree",
                b"--namespace",
                b"--config-env",
            ];
            let mut args = rest.iter();
            let command = loop {
                let word = args.next()?;
                if VALUED.contains(word) {
                    args.next()?;
                } else if !option(word) {
                    break word;
                }
            };
            (*command == b"push" && !args.any(|word| NO_ACT.contains(word))).then_some("git_push")
        }
        b"gh" => {
            if rest.iter().any(|word| NO_ACT[..5].contains(word)) {
                return None;
            }
            const REPOSITORY: [&[u8]; 2] = [b"-R", b"--repo"];
            let mut args = rest.iter();
            let mut named = Vec::new();
            while named.len() < 2 {
                let word = args.next()?;
                if REPOSITORY.contains(word) {
                    args.next()?;
                } else if !option(word) {
                    named.push(*word);
                }
            }
            match (named[0], named[1]) {
                (b"pr", b"create" | b"new") => Some("gh_pr_create"),
                (b"pr", b"merge") => Some("gh_pr_merge"),
                (b"pr", b"comment") => Some("gh_pr_comment"),
                (b"pr", b"review") => Some("gh_pr_review"),
                (b"issue", b"create" | b"new") => Some("gh_issue_create"),
                (b"issue", b"comment") => Some("gh_issue_comment"),
                (b"issue", b"close") => Some("gh_issue_close"),
                _ => None,
            }
        }
        _ => None,
    }
}

// One command line that the shell reads: the top level, or the inside of
// `$(...)` or of backquotes. Each has its own words and its own quotes.
#[derive(Default)]
struct Level {
    words: Vec<Vec<u8>>,
    word: Option<Vec<u8>>,
    quoted: bool,
    close: u8,
    // Open `(` of this level: its `)` does not end the level.
    groups: usize,
}
impl Level {
    fn inside(close: u8) -> Self {
        Self {
            close,
            ..Self::default()
        }
    }
    fn push(&mut self, byte: u8) {
        let word = self.word.get_or_insert_with(Vec::new);
        if word.len() < MAX_WORD {
            word.push(byte);
        }
    }
    fn end_word(&mut self) {
        if let Some(word) = self.word.take()
            && self.words.len() < MAX_WORDS
        {
            self.words.push(word);
        }
    }
    fn end_command(&mut self, found: &mut Vec<&'static str>) {
        self.end_word();
        if let Some(kind) = kind(&self.words)
            && !found.contains(&kind)
        {
            found.push(kind);
        }
        self.words.clear();
    }
}

// After `<<`: the word that ends the here-document, without its quotes, and
// where the command line goes on.
fn delimiter(line: &[u8], mut at: usize) -> (Vec<u8>, usize) {
    if line.get(at) == Some(&b'-') {
        at += 1;
    }
    while matches!(line.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    let mut word = Vec::new();
    let mut quote = None;
    while let Some(byte) = line.get(at).copied() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), b) => word.push(b),
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'\\') => {
                at += 1;
                word.extend(line.get(at));
            }
            (None, b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')') => break,
            (None, b) => word.push(b),
        }
        at += 1;
    }
    (word, at)
}
// The text of a here-document is not a command. It ends at the line that is
// its delimiter. Bash also takes a delimiter with `)` after it, inside `$(...)`.
fn after_document(line: &[u8], mut at: usize, delimiter: &[u8]) -> usize {
    while at < line.len() {
        let end = line[at..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(line.len(), |n| at + n);
        let text = &line[at..end];
        let text = &text[text.iter().take_while(|b| **b == b'\t').count()..];
        let indent = end - at - text.len();
        if text == delimiter {
            return end;
        }
        if !delimiter.is_empty()
            && text.strip_prefix(delimiter).and_then(|rest| rest.first()) == Some(&b')')
        {
            return at + indent + delimiter.len();
        }
        at = end + 1;
    }
    line.len()
}

/// The kinds of the commands that a shell command line runs, each one time.
/// A command inside quotes is text, and so is a here-document. A command that
/// the shell would find through an alias, a variable or a script is not seen.
pub(crate) fn command_kinds(line: &str) -> Vec<&'static str> {
    let line = line.as_bytes();
    let mut found = Vec::new();
    let mut levels = vec![Level::default()];
    let mut documents = Vec::<Vec<u8>>::new();
    let mut at = 0;
    while let Some(byte) = line.get(at).copied() {
        let next = line.get(at + 1).copied();
        let substitution = byte == b'$' && next == Some(b'(') && line.get(at + 2) != Some(&b'(');
        let depth = levels.len();
        let Some(level) = levels.last_mut() else {
            break;
        };
        at += 1;
        // Backquotes do not nest: the next one ends the command, also inside
        // double quotes.
        if byte == b'`' && level.close == b'`' {
            level.end_command(&mut found);
            levels.pop();
            continue;
        }
        if substitution || byte == b'`' {
            // The word goes on after the inner command, with an unknown part.
            level.push(UNKNOWN);
            if depth == MAX_DEPTH {
                break;
            }
            levels.push(Level::inside(if substitution { b')' } else { b'`' }));
            at += usize::from(substitution);
            continue;
        }
        if level.quoted {
            match byte {
                b'"' => level.quoted = false,
                b'\\' => {
                    level.push(next.unwrap_or(b'\\'));
                    at += 1;
                }
                _ => level.push(byte),
            }
            continue;
        }
        match byte {
            b' ' | b'\t' => level.end_word(),
            b'\n' => {
                level.end_command(&mut found);
                for document in documents.drain(..) {
                    at = after_document(line, at, &document);
                    at += usize::from(line.get(at) == Some(&b'\n'));
                }
            }
            b';' | b'&' | b'|' => level.end_command(&mut found),
            b'(' => {
                level.end_command(&mut found);
                level.groups += 1;
            }
            b')' => {
                level.end_command(&mut found);
                if level.groups > 0 {
                    level.groups -= 1;
                } else if depth > 1 && level.close == b')' {
                    levels.pop();
                }
            }
            b'\'' => {
                let end = line[at..].iter().position(|b| *b == b'\'');
                let text = &line[at..at + end.unwrap_or(line.len() - at)];
                level.word.get_or_insert_with(Vec::new);
                text.iter().for_each(|b| level.push(*b));
                at += text.len() + 1;
            }
            b'"' => {
                level.word.get_or_insert_with(Vec::new);
                level.quoted = true;
            }
            b'\\' => {
                if next != Some(b'\n') {
                    level.push(next.unwrap_or(b'\\'));
                }
                at += 1;
            }
            b'#' if level.word.is_none() => {
                at += line[at..].iter().take_while(|b| **b != b'\n').count();
            }
            b'<' if next == Some(b'<') && line.get(at + 1) != Some(&b'<') => {
                level.end_word();
                let (document, after) = delimiter(line, at + 1);
                documents.push(document);
                at = after;
            }
            b'<' | b'>' => {
                level.end_word();
                at += line[at..].iter().take_while(|b| **b == byte).count();
            }
            _ => level.push(byte),
        }
    }
    for level in &mut levels {
        level.end_command(&mut found);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_named_by_its_first_words() {
        for (line, kinds) in [
            ("git push", vec!["git_push"]),
            ("git push -u origin HEAD", vec!["git_push"]),
            (
                "git -C ../other -c user.name=a push --force",
                vec!["git_push"],
            ),
            ("/usr/bin/git push", vec!["git_push"]),
            ("GIT_TRACE=1 git push", vec!["git_push"]),
            ("gh pr create --fill", vec!["gh_pr_create"]),
            ("gh pr new --fill", vec!["gh_pr_create"]),
            ("gh -R acme/demo pr merge 12 --squash", vec!["gh_pr_merge"]),
            (
                "gh pr --repo acme/demo comment 12 -b hi",
                vec!["gh_pr_comment"],
            ),
            ("gh pr review 12 --approve", vec!["gh_pr_review"]),
            ("gh issue create -t a -b b", vec!["gh_issue_create"]),
            ("gh issue comment 5 -b hi", vec!["gh_issue_comment"]),
            ("gh issue close 5", vec!["gh_issue_close"]),
            ("git status", vec![]),
            ("git stash push", vec![]),
            ("git push --dry-run", vec![]),
            ("gh pr view 12", vec![]),
            ("gh pr list", vec![]),
            ("gh pr create --web", vec![]),
            ("gh pr create --help", vec![]),
            ("gh issue list --search close", vec![]),
            ("gh", vec![]),
            ("gh pr", vec![]),
            ("echo git push", vec![]),
            ("mygit push", vec![]),
            ("", vec![]),
        ] {
            assert_eq!(command_kinds(line), kinds, "{line}");
        }
    }

    #[test]
    fn each_command_of_a_line_is_read() {
        for (line, kinds) in [
            (
                "git add -A && git commit -m x && git push",
                vec!["git_push"],
            ),
            (
                "git push; gh pr create --fill | cat",
                vec!["git_push", "gh_pr_create"],
            ),
            ("cd repo\ngit push\n", vec!["git_push"]),
            ("(cd repo && gh issue close 5)", vec!["gh_issue_close"]),
            (
                "if git push; then gh pr create -f; fi",
                vec!["git_push", "gh_pr_create"],
            ),
            ("{ git push; }", vec!["git_push"]),
            ("git push 2>&1 | tail -3", vec!["git_push"]),
            ("git push || git push", vec!["git_push"]),
            ("echo \"$(gh pr create --fill)\"", vec!["gh_pr_create"]),
            ("url=$(gh pr create --fill)", vec!["gh_pr_create"]),
            ("echo `gh pr merge 3`", vec!["gh_pr_merge"]),
            (
                "git push origin \"$(git branch --show-current)\"",
                vec!["git_push"],
            ),
            ("git commit -m one \\\n  && git push", vec!["git_push"]),
        ] {
            assert_eq!(command_kinds(line), kinds, "{line}");
        }
    }

    #[test]
    fn text_in_quotes_or_in_a_here_document_is_not_a_command() {
        for line in [
            "echo 'git push'",
            "echo \"run git push; gh pr create\"",
            "git commit -m \"fix; gh issue close 5\"",
            "git commit -m 'one\ngh pr merge 3\n'",
            "echo git\\ push",
            "# git push",
            "echo done # && git push",
            "cat <<EOF\ngit push\ngh pr create\nEOF",
            "cat <<'EOF'\ngit push\nEOF\n",
            "cat <<-EOF\n\tgit push\n\tEOF\n",
            "cat <<EOF\ngit push",
            "$(which git) push",
            "\"$tool\" pr create",
        ] {
            assert_eq!(command_kinds(line), Vec::<&str>::new(), "{line}");
        }
    }

    #[test]
    fn a_command_with_a_here_document_keeps_its_kind_and_its_text_adds_none() {
        let body = "Summary\n\n- \"quoted\" text; git push\n- gh issue close 5\n";
        for (line, kinds) in [
            (
                format!("gh pr create --title t --body \"$(cat <<'EOF'\n{body}EOF\n)\""),
                vec!["gh_pr_create"],
            ),
            (
                format!("git commit -m \"$(cat <<'EOF'\n{body}EOF\n)\" && git push"),
                vec!["git_push"],
            ),
            (
                format!("git commit -m \"$(cat <<EOF\n{body}EOF)\" && git push"),
                vec!["git_push"],
            ),
            (
                format!("gh issue comment 5 --body-file - <<EOF\n{body}EOF\ngh issue close 5"),
                vec!["gh_issue_comment", "gh_issue_close"],
            ),
        ] {
            assert_eq!(command_kinds(&line), kinds, "{line}");
        }
    }

    #[test]
    fn a_line_the_reader_cannot_follow_ends_without_a_panic() {
        for line in [
            "\"",
            "'",
            "`",
            "$(",
            "$((1+2))",
            "\\",
            "<<",
            "<<'",
            "a <<- ",
            ")",
            "))`)",
            "<<<x",
            "git push \"",
            "é 'ü' \"ß\" git",
            "\0",
        ] {
            command_kinds(line);
        }
        let deep = "$(".repeat(200) + "git push";
        assert_eq!(command_kinds(&deep), Vec::<&str>::new());
        let long = "x".repeat(100_000) + " push; git push";
        assert_eq!(command_kinds(&long), vec!["git_push"]);
    }

    #[test]
    fn an_outcome_url_names_a_pull_request_an_issue_or_a_comment() {
        for url in [
            "https://github.com/acme/demo/pull/12",
            "https://github.com/acme/demo/issues/5",
            "https://github.com/a-b_c/d.e-f_g/pull/1",
            "https://github.com/acme/demo/pull/12#issuecomment-123456",
            "https://github.com/acme/demo/pull/12#pullrequestreview-9",
            "https://github.com/acme/demo/pull/12#discussion_r77",
            "https://github.com/acme/demo/issues/5#issuecomment-1",
        ] {
            assert!(outcome_url(url), "{url}");
            assert_eq!(urls(url), vec![url]);
        }
        for url in [
            "http://github.com/acme/demo/pull/12",
            "https://github.com/acme/demo/pull/0",
            "https://github.com/acme/demo/pull/012",
            "https://github.com/acme/demo/pull/12/files",
            "https://github.com/acme/demo/pull/12#diff-abc",
            "https://github.com/acme/demo/pull/12#issuecomment-",
            "https://github.com/acme/demo/pull/new/topic",
            "https://github.com/acme/demo/pulls",
            "https://github.com/acme/demo/commit/12",
            "https://github.com/acme/../pull/12",
            "https://github.com/acme/demo/pull/12345678901234567890",
            "https://github.example.com/acme/demo/pull/12",
            "https://github.com/acme/demo/pull/12 ",
            "",
        ] {
            assert!(!outcome_url(url), "{url}");
        }
        let long = format!("https://github.com/{}/demo/pull/12", "a".repeat(300));
        assert!(!outcome_url(&long));
    }

    #[test]
    fn the_urls_of_an_output_are_read_once_each_and_at_most_eight() {
        let output = "Creating pull request for topic into main in acme/demo\n\n\
            https://github.com/acme/demo/pull/12\n\
            See https://github.com/acme/demo/pull/12.\n\
            (https://github.com/acme/demo/issues/5#issuecomment-9), and\n\
            https://github.com/acme/demo/pull/12/files https://github.com/acme/demo/pull/13.diff\n\
            https://github.com/acme/demo/pull/new/topic https://github.com/acme/demo\n\
            \"https://github.com/acme/demo/issues/7\"https://github.com/acme/demo/issues/8";
        assert_eq!(
            urls(output),
            vec![
                "https://github.com/acme/demo/pull/12",
                "https://github.com/acme/demo/issues/5#issuecomment-9",
                "https://github.com/acme/demo/issues/7",
                "https://github.com/acme/demo/issues/8",
            ]
        );
        let exists = "a pull request for branch \"topic\" into branch \"main\" already exists:\n\
            https://github.com/acme/demo/pull/7\n";
        assert_eq!(urls(exists), Vec::<String>::new());
        let both = format!("https://github.com/acme/demo/pull/8\n{exists}");
        assert_eq!(urls(&both), vec!["https://github.com/acme/demo/pull/8"]);
        assert_eq!(
            urls("already exists:\r\n  \nhttps://github.com/acme/demo/pull/9").len(),
            1
        );
        assert_eq!(
            urls("already exists:  \r\nhttps://github.com/acme/demo/pull/9"),
            Vec::<String>::new()
        );
        assert_eq!(
            urls("already exists: https://github.com/acme/demo/pull/9").len(),
            1
        );
        let many: String = (1..=20)
            .map(|n| format!("https://github.com/acme/demo/pull/{n}\n"))
            .collect();
        assert_eq!(urls(&many).len(), MAX_URLS);
        assert_eq!(urls("no url é here"), Vec::<String>::new());
    }
}
