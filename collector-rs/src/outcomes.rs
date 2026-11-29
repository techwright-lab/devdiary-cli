//! What a shell command did to a pull request or an issue: the kind of the
//! command, read from its first words, the GitHub URLs in its output, and the
//! record that a command which prints no URL names by its argument.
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

// Words past these limits change no kind: a kind is in the first words. A
// word holds an outcome URL whole; a longer one ends in `UNKNOWN`.
const MAX_WORDS: usize = 16;
const MAX_WORD: usize = 320;
const MAX_DEPTH: usize = 32;
/// Stands for the output of a command inside a word, or for the cut end of a
/// long word: the word is not known.
const UNKNOWN: u8 = 0;
/// `gh` takes the repository from these variables when no option names one.
pub(crate) const AMBIENT: [&str; 2] = ["GH_REPO", "GH_HOST"];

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
/// The kinds of the commands of a line, each one time, and the records that
/// its `gh pr merge`, `gh pr review` and `gh issue close` name.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Commands {
    pub kinds: Vec<&'static str>,
    /// Each with the kind of its command: a URL, or a path such as `pull/12`
    /// in the repository that `gh` finds from the checkout.
    pub records: Vec<(&'static str, String)>,
    moved: bool,
    ambient: bool,
}
impl Commands {
    fn read(&mut self, words: &[Vec<u8>]) {
        self.ambient |= words.iter().any(|word| {
            AMBIENT
                .iter()
                .any(|name| word.windows(name.len()).any(|w| w == name.as_bytes()))
        });
        let Some((program, rest)) = program(words) else {
            return;
        };
        let (kind, record) = match program {
            b"cd" | b"pushd" | b"popd" => {
                self.moved = true;
                return;
            }
            b"git" => (git(&rest), None),
            b"gh" => gh(&rest).map_or((None, None), |(kind, record)| (Some(kind), record)),
            _ => return,
        };
        if let Some(kind) = kind
            && !self.kinds.contains(&kind)
        {
            self.kinds.push(kind);
        }
        if let (Some(kind), Some(record)) = (kind, record)
            && !self.records.contains(&(kind, record.clone()))
        {
            self.records.push((kind, record));
        }
    }
    // A bare number names a record of the checkout's repository only where the
    // line does not move to another checkout. A variable that names another
    // repository or host can come from anywhere, so it ends every record.
    fn finish(mut self) -> Self {
        if self.ambient {
            self.records.clear();
        }
        if self.moved {
            self.records.retain(|(_, record)| record.starts_with(HOST));
        }
        self
    }
}

// The program of one simple command and its words, after the shell words that
// can stand before it.
fn program(words: &[Vec<u8>]) -> Option<(&[u8], Vec<&[u8]>)> {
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
    Some((program, words.collect()))
}
// With one of these words the command shows help, opens a browser or only
// says what it would do.
const NO_ACT: [&[u8]; 6] = [b"--help", b"-h", b"--web", b"-w", b"--dry-run", b"-n"];
fn git(rest: &[&[u8]]) -> Option<&'static str> {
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
fn gh(rest: &[&[u8]]) -> Option<(&'static str, Option<String>)> {
    if rest.iter().any(|word| NO_ACT[..5].contains(word)) {
        return None;
    }
    let (words, repository) = without_repository(rest)?;
    let mut args = words.into_iter();
    let mut named = Vec::new();
    while named.len() < 2 {
        let word = args.next()?;
        if !option(word) {
            named.push(word);
        }
    }
    let kind = match (named[0], named[1]) {
        (b"pr", b"create" | b"new") => "gh_pr_create",
        (b"pr", b"merge") => "gh_pr_merge",
        (b"pr", b"comment") => "gh_pr_comment",
        (b"pr", b"review") => "gh_pr_review",
        (b"issue", b"create" | b"new") => "gh_issue_create",
        (b"issue", b"comment") => "gh_issue_comment",
        (b"issue", b"close") => "gh_issue_close",
        _ => return None,
    };
    let record = match kind {
        "gh_pr_merge" => record("pull", &MERGE, args.as_slice(), repository),
        "gh_pr_review" => record("pull", &REVIEW, args.as_slice(), repository),
        "gh_issue_close" => record("issues", &CLOSE, args.as_slice(), repository),
        _ => None,
    };
    Some((kind, record))
}
type Word<'a> = &'a [u8];
// `-R` and `--repo` can stand anywhere after `gh`, and the last one counts.
fn without_repository<'a>(rest: &[Word<'a>]) -> Option<(Vec<Word<'a>>, Option<Word<'a>>)> {
    let (mut words, mut repository) = (Vec::new(), None);
    let mut rest = rest.iter().copied();
    while let Some(word) = rest.next() {
        if word == b"-R" || word == b"--repo" {
            repository = Some(rest.next()?);
        } else if let Some(value) = word
            .strip_prefix(b"--repo=")
            .or_else(|| word.strip_prefix(b"-R"))
        {
            repository = Some(value);
        } else {
            words.push(word);
        }
    }
    Some((words, repository))
}

// The options of a command that names its record by argument. A word that
// none of the three lists names may take a value, so it ends the reading.
struct Options {
    valued: &'static [&'static [u8]],
    switches: &'static [&'static [u8]],
    refused: &'static [&'static [u8]],
}
const MERGE: Options = Options {
    valued: &[
        b"-b",
        b"--body",
        b"-F",
        b"--body-file",
        b"-t",
        b"--subject",
        b"-A",
        b"--author-email",
        b"--match-head-commit",
    ],
    switches: &[
        b"--admin",
        b"-d",
        b"--delete-branch",
        b"-m",
        b"--merge",
        b"-r",
        b"--rebase",
        b"-s",
        b"--squash",
    ],
    // These merge later, or never: the command made no merge.
    refused: &[b"--auto", b"--disable-auto"],
};
const REVIEW: Options = Options {
    valued: &[b"-b", b"--body", b"-F", b"--body-file"],
    switches: &[
        b"-a",
        b"--approve",
        b"-r",
        b"--request-changes",
        b"-c",
        b"--comment",
    ],
    refused: &[],
};
const CLOSE: Options = Options {
    valued: &[b"-c", b"--comment", b"-r", b"--reason", b"--duplicate-of"],
    switches: &[],
    refused: &[],
};
// How many of the next words an option takes: `-sd` is two switches and `-b5`
// is an option with its value.
fn takes(word: &[u8], options: &Options) -> Option<usize> {
    let known = |name: &[u8]| {
        if options.valued.contains(&name) {
            Some(1)
        } else if options.switches.contains(&name) {
            Some(0)
        } else {
            None
        }
    };
    if word.starts_with(b"--") {
        return match word.iter().position(|b| *b == b'=') {
            Some(at) => known(&word[..at]).map(|_| 0),
            None => known(word),
        };
    }
    if word.len() == 2 {
        return known(word);
    }
    let short = |b: &u8| [b'-', *b];
    match known(&short(&word[1])) {
        Some(1) => Some(0),
        Some(_) if word[1..].iter().all(|b| known(&short(b)) == Some(0)) => Some(0),
        _ => None,
    }
}
// The one argument of the command: a number, `#` and a number, or a URL.
// Without one, `gh` asks GitHub for the pull request of the current branch, and
// a branch name it asks GitHub about too: neither is known here.
fn record(
    path: &str,
    options: &Options,
    words: &[&[u8]],
    repository: Option<&[u8]>,
) -> Option<String> {
    let (mut argument, mut ended) = (None, false);
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        if !ended && word == b"--" {
            ended = true;
        } else if !ended && word.len() > 1 && word[0] == b'-' {
            let name = word.split(|b| *b == b'=').next()?;
            if options.refused.contains(&name) {
                return None;
            }
            for _ in 0..takes(word, options)? {
                words.next()?;
            }
        } else if argument.replace(word).is_some() {
            return None;
        }
    }
    let argument = std::str::from_utf8(argument?).ok()?;
    match argued_number(argument.strip_prefix('#').unwrap_or(argument)) {
        Some(number) => match repository {
            Some(repository) => Some(format!("{}/{path}/{number}", named_repository(repository)?)),
            None => Some(format!("{path}/{number}")),
        },
        None => linked(argument, path),
    }
}
// `gh` reads the number as a decimal integer, so `012` is 12.
fn argued_number(s: &str) -> Option<u64> {
    let number = s
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse::<u64>().ok())??;
    (number > 0).then_some(number)
}
// A URL that names the record: `gh` reads `http` too, and passes what follows
// the number, so `/pull/12/files` is pull request 12.
fn linked(argument: &str, path: &str) -> Option<String> {
    let rest = argument
        .strip_prefix("https://")
        .or_else(|| argument.strip_prefix("http://"))?
        .strip_prefix("github.com/")?;
    let mut parts = rest.splitn(5, '/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next()? != path {
        return None;
    }
    let number = argued_number(parts.next()?.split(['?', '#']).next()?)?;
    let repository = format!("{HOST}{owner}/{name}");
    crate::repository_ref(&repository).then(|| format!("{repository}/{path}/{number}"))
}
// `-R` takes `OWNER/REPO`, `github.com/OWNER/REPO` or a URL of the repository.
fn named_repository(value: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(value).ok()?;
    let rest = match value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    {
        Some(url) => url.strip_prefix("github.com/")?,
        None => value.strip_prefix("github.com/").unwrap_or(value),
    };
    let repository = format!("{HOST}{rest}");
    crate::repository_ref(&repository).then_some(repository)
}

/// The URL of a record that a command named: as it is, or in the checkout's
/// repository.
pub(crate) fn record_url(record: &str, checkout: Option<&str>) -> Option<String> {
    let url = if record.starts_with(HOST) {
        record.to_owned()
    } else {
        format!("{}/{record}", checkout?)
    };
    outcome_url(&url).then_some(url)
}
/// `gh issue close` names the issue that it closed on its error output. It
/// says "is already closed" when it closed none.
const CLOSED: &str = "Closed issue ";
/// The issues that a command's output says were closed, as `owner/repo#n`.
pub(crate) fn closed(output: &str) -> Vec<String> {
    output
        .match_indices(CLOSED)
        .filter_map(|(at, _)| {
            let (owner, rest) = name(&output[at + CLOSED.len()..], b"_-")?;
            let (repository, rest) = name(rest.strip_prefix('/')?, b"_.-")?;
            let rest = rest.strip_prefix('#')?;
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let number = rest[..digits].parse::<u64>().ok()?;
            Some(format!("{owner}/{repository}#{number}").to_ascii_lowercase())
        })
        .take(MAX_URLS)
        .collect()
}
/// Whether the output shows that the command acted on the record. Away from a
/// terminal, `gh pr merge` and `gh pr review` print nothing when they act. An
/// error, "was already merged" and "is already queued to merge" are printed.
pub(crate) fn confirmed(kind: &str, url: &str, quiet: bool, closed: &[String]) -> bool {
    match kind {
        "gh_issue_close" => url
            .strip_prefix(HOST)
            .and_then(|rest| rest.split_once("/issues/"))
            .is_some_and(|(repository, number)| {
                closed.contains(&format!("{repository}#{number}").to_ascii_lowercase())
            }),
        _ => quiet,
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
        match word.len().cmp(&MAX_WORD) {
            std::cmp::Ordering::Less => word.push(byte),
            std::cmp::Ordering::Equal => word.push(UNKNOWN),
            std::cmp::Ordering::Greater => {}
        }
    }
    fn end_word(&mut self) {
        if let Some(word) = self.word.take()
            && self.words.len() < MAX_WORDS
        {
            self.words.push(word);
        }
    }
    fn end_command(&mut self, found: &mut Commands) {
        self.end_word();
        found.read(&self.words);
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

/// The commands that a shell command line runs. A command inside quotes is
/// text, and so is a here-document. A command that the shell would find
/// through an alias, a variable or a script is not seen.
pub(crate) fn commands(line: &str) -> Commands {
    let line = line.as_bytes();
    let mut found = Commands::default();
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
    found.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command_kinds(line: &str) -> Vec<&'static str> {
        commands(line).kinds
    }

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

    fn records(line: &str) -> Vec<(&'static str, String)> {
        commands(line).records
    }

    #[test]
    fn a_merge_a_review_or_a_close_names_its_record_by_its_argument() {
        let other = "https://github.com/acme/other";
        for (line, kind, record) in [
            (
                "gh pr merge 12 --squash",
                "gh_pr_merge",
                "pull/12".to_owned(),
            ),
            ("gh pr merge '#12' -d", "gh_pr_merge", "pull/12".into()),
            ("gh pr merge 012", "gh_pr_merge", "pull/12".into()),
            ("gh pr merge -sd 12", "gh_pr_merge", "pull/12".into()),
            ("gh pr merge -b5 12", "gh_pr_merge", "pull/12".into()),
            (
                "gh pr merge --subject=5 12",
                "gh_pr_merge",
                "pull/12".into(),
            ),
            ("gh pr merge -t 5 -- 12", "gh_pr_merge", "pull/12".into()),
            ("gh pr review 7 --approve", "gh_pr_review", "pull/7".into()),
            ("gh pr review -c -b 5 7", "gh_pr_review", "pull/7".into()),
            (
                "gh issue close 5 -r 'not planned'",
                "gh_issue_close",
                "issues/5".into(),
            ),
            ("gh issue close -c 9 5", "gh_issue_close", "issues/5".into()),
            (
                "gh -R acme/other pr merge 12",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
            (
                "gh pr merge 12 --repo github.com/acme/other",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
            (
                "gh pr merge 12 -Rhttps://github.com/acme/other",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
            (
                "gh pr merge https://github.com/acme/other/pull/12/files",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
            (
                "gh pr merge http://github.com/acme/other/pull/12#top",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
            (
                "gh -R acme/x pr review -a https://github.com/acme/other/pull/3",
                "gh_pr_review",
                format!("{other}/pull/3"),
            ),
            (
                "gh issue close https://github.com/acme/other/issues/5",
                "gh_issue_close",
                format!("{other}/issues/5"),
            ),
            (
                "cd .. && gh pr merge https://github.com/acme/other/pull/12",
                "gh_pr_merge",
                format!("{other}/pull/12"),
            ),
        ] {
            assert_eq!(records(line), vec![(kind, record)], "{line}");
        }
        assert_eq!(
            records("gh pr merge 3 -s && gh issue close 4 && gh pr merge 3 -s"),
            vec![
                ("gh_pr_merge", "pull/3".to_owned()),
                ("gh_issue_close", "issues/4".to_owned()),
            ]
        );
    }

    #[test]
    fn a_record_that_the_line_does_not_settle_is_left_out_and_the_kind_stays() {
        let long = format!(
            "gh pr merge https://github.com/{}/demo/pull/12",
            "a".repeat(400)
        );
        for line in [
            "gh pr merge",
            "gh pr merge --squash",
            "gh pr merge #12",
            "gh pr merge topic",
            "gh pr merge $PR",
            "gh pr merge \"$(gh pr list -q .)\"",
            "gh pr merge 12 --auto",
            "gh pr merge --disable-auto 12",
            "gh pr merge --unknown 5 12",
            "gh pr merge -sx 12",
            "gh pr merge 12 13",
            "gh pr merge 0",
            "gh pr merge 99999999999999999999",
            "gh pr merge 12 -b",
            "gh pr merge -R acme 12",
            "gh pr merge -R ghe.example.com/acme/demo 12",
            "gh pr merge -R https://ghe.example.com/acme/demo 12",
            "gh pr merge https://github.com/acme/demo/issues/5",
            "gh pr merge https://gitlab.com/acme/demo/pull/5",
            "gh pr merge https://github.com/acme/demo/pull/5x",
            "gh issue close https://github.com/acme/demo/pull/5",
            "cd ../other && gh pr merge 12",
            "(pushd ../other; gh issue close 5)",
            "GH_REPO=acme/other gh pr merge 12",
            "export GH_HOST=ghe.example.com; gh pr merge https://github.com/acme/demo/pull/12",
            &long,
        ] {
            assert_eq!(records(line), Vec::new(), "{line}");
            assert_eq!(commands(line).kinds.len(), 1, "{line}");
        }
        for line in [
            "gh pr comment 12 -b hi",
            "gh pr create -f",
            "gh issue comment 5 -b x",
        ] {
            assert_eq!(records(line), Vec::new(), "{line}");
        }
    }

    #[test]
    fn a_named_record_settles_only_where_the_output_shows_it() {
        let demo = Some("https://github.com/acme/demo");
        let pull = "https://github.com/acme/demo/pull/12".to_owned();
        assert_eq!(record_url("pull/12", demo), Some(pull.clone()));
        assert_eq!(record_url("pull/12", None), None);
        assert_eq!(record_url(&pull, None), Some(pull.clone()));
        assert!(confirmed("gh_pr_merge", &pull, true, &[]));
        assert!(!confirmed("gh_pr_merge", &pull, false, &[]));
        assert!(!confirmed("gh_pr_review", &pull, false, &[]));

        let output = "\u{2713} Closed issue Acme/demo#5 (Fix: a bug)\n\
            ! Issue acme/demo#6 (Other) is already closed\n\
            \u{2713} Closed issue acme/other#7 (x)\n";
        assert_eq!(closed(output), vec!["acme/demo#5", "acme/other#7"]);
        let closed = closed(output);
        let issue = |n| format!("https://github.com/acme/demo/issues/{n}");
        assert!(confirmed("gh_issue_close", &issue(5), false, &closed));
        assert!(confirmed("gh_issue_close", &issue(5), true, &closed));
        assert!(!confirmed("gh_issue_close", &issue(6), true, &closed));
        assert!(!confirmed("gh_issue_close", &issue(7), true, &closed));
        assert_eq!(
            super::closed("Closed issue acme/demo#"),
            Vec::<String>::new()
        );
    }
}
