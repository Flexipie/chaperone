//! What a Bash command would run, read as the shell reads it, so that a text about a merge is
//! told from a merge (#806).

use std::collections::{HashMap, HashSet};

/// A part of a word the hook cannot read, as a variable set elsewhere. No shell word holds these.
/// Unquoted it can be any number of words, quoted it is one.
const BARE: char = '\0';
const QUOTED: char = '\u{1}';

const DEPTH: usize = 40;
const VALUE_BYTES: usize = 10_000;

const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "{", "}", "!",
];
const DECLARES: &[&str] = &["export", "local", "declare", "readonly", "typeset"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];
/// Each runs a command that stands among its own words.
const RUNNERS: &[&str] = &[
    "env",
    "command",
    "builtin",
    "exec",
    "nohup",
    "timeout",
    "gtimeout",
    "sudo",
    "doas",
    "xargs",
    "time",
    "nice",
    "ionice",
    "setsid",
    "stdbuf",
    "find",
    "fd",
    "function",
    "coproc",
    "caffeinate",
];
/// Each runs a command that is one of its words, or its input.
const TAKES_SCRIPT: &[&str] = &[
    "trap", "watch", "tmux", "screen", "su", "script", "at", "batch", "parallel",
];
const MERGES: &[&str] = &[
    "mergePullRequest",
    "enablePullRequestAutoMerge",
    "enqueuePullRequest",
    "mergeBranch",
];

#[derive(Default)]
pub struct Runs {
    /// `gh pr merge`, or the same by `gh api`; also when the command cannot be read and names one.
    pub merge: bool,
    /// `chaperone work ready --yes` without the owner's words.
    pub ready: bool,
    pub verify: bool,
}

pub fn runs(command: &str) -> Runs {
    let mut read = Read {
        says_merge: command.split(|c| !is_name(c)).any(|w| w == "merge"),
        ..Read::default()
    };
    read.script(command, &[], 0);
    let mut at = 0;
    while at < read.cmds.len() {
        let cmd = read.cmds[at].clone();
        read.judge(at, &cmd);
        at += 1;
    }
    if read.unsure {
        read.runs.merge |= names_merge(command);
        read.runs.ready |= pieces(command).iter().any(|words| overrides(words));
    }
    read.runs
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Next {
    #[default]
    Word,
    File,
    HereString,
    HereDoc {
        dash: bool,
    },
}

#[derive(Clone, Default)]
struct Cmd {
    words: Vec<String>,
    stdin: Vec<String>,
    files: Vec<String>,
    depth: usize,
    word: Option<String>,
    next: Next,
    quoted: bool,
}

struct HereDoc {
    cmd: usize,
    end: String,
    dash: bool,
    quoted: bool,
}

#[derive(Default)]
struct Read {
    cmds: Vec<Cmd>,
    vars: HashMap<String, String>,
    /// The files and printed texts read so far: one can name itself.
    seen: HashSet<String>,
    unsure: bool,
    says_merge: bool,
    runs: Runs,
}

impl Read {
    fn script(&mut self, text: &str, stdin: &[String], depth: usize) {
        let from = self.cmds.len();
        Scan::new(text, depth, self).list(None);
        for cmd in &mut self.cmds[from..] {
            let shell = cmd.words.first().is_some_and(|w| SHELLS.contains(&base(w)));
            if shell && cmd.stdin.is_empty() {
                cmd.stdin = stdin.to_vec();
            }
        }
    }

    fn judge(&mut self, at: usize, cmd: &Cmd) {
        let mut words = cmd.words.clone();
        let Some(name) = words.first().map(|w| base(w).to_string()) else {
            return;
        };
        let runs_words = RUNNERS.contains(&&*name) || TAKES_SCRIPT.contains(&&*name);
        let starts: Vec<usize> = (0..words.len())
            .filter(|&n| {
                let after_dashes = n > 0 && words[n - 1] == "--";
                n == 0 || runs_words || after_dashes || SHELLS.contains(&base(&words[n]))
            })
            .collect();
        if starts.iter().any(|&n| base(&words[n]) == "xargs") {
            words.push(BARE.into());
        }
        for start in starts {
            self.judge_words(at, cmd, &words[start..]);
        }
    }

    fn judge_words(&mut self, at: usize, cmd: &Cmd, words: &[String]) {
        self.runs.merge |= gh_merges(words, &cmd.stdin, self.says_merge);
        self.runs.verify |= words.len() > 1 && words[..2] == ["chaperone", "verify"];
        self.runs.ready |= overrides(words);
        let (first, args) = (&words[0], &words[1..]);
        let name = base(first);
        self.unsure |= is_open(first);
        if SHELLS.contains(&name) {
            self.shell(at, cmd, args);
        } else if name == "eval" {
            self.script(&args.join(" "), &cmd.stdin, cmd.depth + 1);
        } else if TAKES_SCRIPT.contains(&name) {
            for script in args.iter().chain(&cmd.stdin) {
                self.script(script, &[], cmd.depth + 1);
            }
        } else if name == "ssh" {
            self.ssh(cmd, args);
        } else if matches!(name, "source" | ".") {
            self.file(at, args.first());
        } else if ["python", "node", "perl", "ruby", "php"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            let text = [args, &cmd.stdin].concat().join("\n");
            let calls = ["system(", "subprocess", "popen", "execSync"];
            let ticks = !name.starts_with("python") && !name.starts_with("node");
            let starts_one = calls.iter().any(|c| text.contains(c)) || ticks && text.contains('`');
            self.unsure |= starts_one && names_one(&text);
        } else if first.contains('/') {
            self.file(at, Some(first));
        }
    }

    fn shell(&mut self, at: usize, cmd: &Cmd, args: &[String]) {
        let (mut script, mut from_stdin) = (false, false);
        let mut args = args.iter();
        let mut named = None;
        while let Some(arg) = args.next() {
            if !arg.starts_with(['-', '+']) {
                named = Some(arg);
                break;
            }
            if !arg.starts_with("--") {
                script |= arg.contains('c');
                from_stdin |= arg.contains('s');
                if arg.ends_with(['o', 'O']) {
                    args.next();
                }
            }
        }
        match named {
            Some(text) if script => self.script(text, &cmd.stdin, cmd.depth + 1),
            Some(file) if !from_stdin && file != "/dev/stdin" => self.file(at, Some(file)),
            _ => self.input(cmd),
        }
    }

    /// A shell that reads its commands from its input, which a pipe can have from an `echo`.
    fn input(&mut self, cmd: &Cmd) {
        let mut texts = cmd.stdin.clone();
        if texts.is_empty() {
            self.unsure = true;
            let prints = |c: &&Cmd| {
                c.words
                    .first()
                    .is_some_and(|w| w == "echo" || w == "printf")
            };
            let printed = self.cmds.iter().filter(prints);
            texts = printed.map(|c| c.words[1..].join(" ")).collect();
            texts.retain(|text| self.seen.insert(text.clone()));
        }
        for text in &texts {
            self.script(text, &[], cmd.depth + 1);
        }
    }

    fn ssh(&mut self, cmd: &Cmd, args: &[String]) {
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(flag) = arg.strip_prefix('-') else {
                break;
            };
            if flag.len() == 1 && "BbcDEeFIiJLlmOopQRSWw".contains(flag) {
                args.next();
            }
        }
        let script: Vec<&str> = args.map(String::as_str).collect();
        match script.is_empty() {
            true => self.input(cmd),
            false => self.script(&script.join(" "), &cmd.stdin, cmd.depth + 1),
        }
    }

    /// A script file is not read, but what this same command writes to it is.
    fn file(&mut self, at: usize, file: Option<&String>) {
        let Some(file) = file else { return };
        self.unsure |= is_open(file);
        if !self.seen.insert(file.clone()) {
            return;
        }
        let same = |w: &String| base(w) == base(file);
        let others = self.cmds.iter().enumerate().filter(|(i, _)| *i != at);
        let others: Vec<Cmd> = others.map(|(_, cmd)| cmd.clone()).collect();
        for cmd in &others {
            let Some(first) = cmd.words.first() else {
                continue;
            };
            let named = cmd.words[1..].iter().any(same);
            if cmd.files.iter().any(same) || named && base(first) == "tee" {
                for text in cmd.words[1..].iter().chain(&cmd.stdin) {
                    self.script(text, &[], cmd.depth + 1);
                }
            } else if named && ["cp", "mv", "ln", "install"].contains(&base(first)) {
                self.unsure = true;
            } else {
                let mut texts = cmd.stdin.iter();
                self.unsure |= texts.any(|t| (named || t.contains(file.as_str())) && names_one(t));
            }
        }
    }

    fn set(&mut self, assignment: &str) {
        let Some((name, value)) = assignment.split_once('=') else {
            return;
        };
        let known = self.vars.get(name).is_none_or(|was| was == value);
        let (name, value) = match name.strip_suffix('+') {
            None if known && value.len() < VALUE_BYTES => (name, value.to_string()),
            appended => (appended.unwrap_or(name), BARE.into()),
        };
        self.vars.insert(name.into(), value);
    }
}

struct Scan<'a> {
    text: Vec<char>,
    at: usize,
    depth: usize,
    docs: Vec<HereDoc>,
    read: &'a mut Read,
}

impl Scan<'_> {
    fn new<'a>(text: &str, depth: usize, read: &'a mut Read) -> Scan<'a> {
        Scan {
            text: text.chars().collect(),
            at: 0,
            depth,
            docs: Vec::new(),
            read,
        }
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.text.get(self.at + ahead).copied()
    }

    fn take(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.at += 1;
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        let there = self.peek(0) == Some(c);
        self.at += usize::from(there);
        there
    }

    /// One level down, unless the text nests deeper than a person writes.
    fn enter(&mut self) -> bool {
        let fits = self.depth < DEPTH;
        if fits {
            self.depth += 1;
        } else {
            self.read.unsure = true;
            self.at = self.text.len();
        }
        fits
    }

    fn begin(&mut self) -> usize {
        self.read.cmds.push(Cmd {
            depth: self.depth,
            ..Cmd::default()
        });
        self.read.cmds.len() - 1
    }

    fn push(&mut self, id: usize, c: char) {
        self.read.cmds[id].word.get_or_insert_default().push(c);
    }

    /// Commands up to `end`, or to the end of the text.
    fn list(&mut self, end: Option<char>) {
        if !self.enter() {
            return;
        }
        let mut id = self.begin();
        let mut cases = 0;
        loop {
            let Some(c) = self.take() else {
                self.read.unsure |= end.is_some();
                self.finish(id, &mut cases);
                break;
            };
            match c {
                '&' if self.peek(0) == Some('>') => {}
                '\n' | ';' | '&' | '|' | '(' | ')' => {
                    self.finish(id, &mut cases);
                    match c {
                        '\n' => self.here_docs(),
                        '(' => self.list(Some(')')),
                        // One more ends a pattern of `case`, not the list.
                        ')' if end == Some(')') && cases == 0 => break,
                        _ => {}
                    }
                    id = self.begin();
                }
                '#' if self.read.cmds[id].word.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '<' | '>' => self.redirect(id, c),
                c if c.is_whitespace() => self.end_word(id),
                c => self.word(id, c),
            }
        }
        if end.is_none() && !self.docs.is_empty() {
            self.read.unsure = true;
        }
        self.depth -= 1;
    }

    fn end_word(&mut self, id: usize) {
        let cmd = &mut self.read.cmds[id];
        let Some(word) = cmd.word.take() else { return };
        match std::mem::take(&mut cmd.next) {
            Next::Word => cmd.words.push(word),
            Next::File => cmd.files.push(word),
            Next::HereString => cmd.stdin.push(word),
            Next::HereDoc { dash } => self.docs.push(HereDoc {
                cmd: id,
                end: word,
                dash,
                quoted: cmd.quoted,
            }),
        }
    }

    fn finish(&mut self, id: usize, cases: &mut usize) {
        self.end_word(id);
        let mut words = std::mem::take(&mut self.read.cmds[id].words);
        let lead = words
            .iter()
            .take_while(|w| RESERVED.contains(&w.as_str()) || is_assignment(w))
            .count();
        let mut sets: Vec<String> = words.drain(..lead).collect();
        match words.first().map_or("", String::as_str) {
            "" => {}
            "case" => *cases += 1,
            "esac" => *cases = cases.saturating_sub(1),
            "for" | "select" => {
                sets = words[1..]
                    .iter()
                    .take(1)
                    .map(|w| w.clone() + "+=")
                    .collect()
            }
            "read" => sets = words[1..].iter().map(|w| w.clone() + "+=").collect(),
            w if DECLARES.contains(&w) => sets = words[1..].to_vec(),
            _ => sets.clear(),
        }
        for set in sets.iter().filter(|s| is_assignment(s)) {
            self.read.set(set);
        }
        self.read.cmds[id].words = words;
    }

    fn redirect(&mut self, id: usize, c: char) {
        if self.peek(0) == Some('(') {
            self.at += 1;
            self.list(Some(')'));
            return self.push(id, QUOTED);
        }
        let word = &mut self.read.cmds[id].word;
        if word
            .as_ref()
            .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
        {
            *word = None;
        }
        self.end_word(id);
        let next = if c == '<' && self.eat('<') {
            match self.eat('<') {
                true => Next::HereString,
                false => Next::HereDoc {
                    dash: self.eat('-'),
                },
            }
        } else {
            while matches!(self.peek(0), Some('>' | '&' | '|')) {
                self.at += 1;
            }
            Next::File
        };
        self.read.cmds[id].next = next;
        self.read.cmds[id].quoted = false;
    }

    /// The texts of the here-documents the line just ended began. One with no end stays
    /// unread, so that what follows it is read as commands.
    fn here_docs(&mut self) {
        for doc in std::mem::take(&mut self.docs) {
            let (mut at, mut body, mut ended) = (self.at, String::new(), false);
            while at < self.text.len() && !ended {
                let rest = &self.text[at..];
                let len = rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
                let line: String = rest[..len].iter().collect();
                let line = match doc.dash {
                    true => line.trim_start_matches('\t'),
                    false => &line,
                };
                ended = line == doc.end;
                if !ended {
                    body += line;
                    body.push('\n');
                }
                at += len + 1;
            }
            if !ended {
                self.read.unsure = true;
                return;
            }
            self.at = at.min(self.text.len());
            if !doc.quoted {
                let mut scan = Scan::new(&body, self.depth, self.read);
                let id = scan.begin();
                scan.quoted(id, None);
                body = self.read.cmds[id].word.take().unwrap_or_default();
            }
            self.read.cmds[doc.cmd].stdin.push(body);
        }
    }

    fn word(&mut self, id: usize, c: char) {
        match c {
            '\\' => match self.take() {
                Some('\n') | None => {}
                Some(c) => {
                    self.read.cmds[id].quoted = true;
                    self.push(id, c);
                }
            },
            '\'' => self.single(id, false),
            '"' => {
                self.read.cmds[id].quoted = true;
                self.read.cmds[id].word.get_or_insert_default();
                self.quoted(id, Some('"'));
            }
            '$' if self.eat('\'') => self.single(id, true),
            '$' if self.peek(0) == Some('"') => {}
            '$' => self.expand(id, false),
            '`' => self.backtick(id, BARE),
            QUOTED => self.push(id, BARE),
            c => self.push(id, c),
        }
    }

    fn single(&mut self, id: usize, escapes: bool) {
        self.read.cmds[id].quoted = true;
        self.read.cmds[id].word.get_or_insert_default();
        loop {
            match self.take() {
                Some('\'') => return,
                Some('\\') if escapes => match self.take() {
                    Some('n' | 't' | 'r') => self.push(id, '\n'),
                    Some(c @ ('\\' | '\'' | '"')) => self.push(id, c),
                    _ => self.push(id, QUOTED),
                },
                Some(c) => self.push(id, c),
                None => return self.read.unsure = true,
            }
        }
    }

    /// Text in which the shell still expands `$` and backticks, up to `end`.
    fn quoted(&mut self, id: usize, end: Option<char>) {
        while let Some(c) = self.take() {
            match c {
                c if Some(c) == end => return,
                '\\' => match self.take() {
                    Some('\n') | None => {}
                    Some(c) => {
                        if !matches!(c, '$' | '`' | '"' | '\\') {
                            self.push(id, '\\');
                        }
                        self.push(id, c);
                    }
                },
                '"' if end == Some('}') => self.quoted(id, Some('"')),
                '$' => self.expand(id, true),
                '`' => self.backtick(id, QUOTED),
                BARE => self.push(id, QUOTED),
                c => self.push(id, c),
            }
        }
        self.read.unsure |= end.is_some();
    }

    fn expand(&mut self, id: usize, quoted: bool) {
        let open = if quoted { QUOTED } else { BARE };
        let from = self.at + usize::from(self.peek(0) == Some('{'));
        let rest = self.text[from.min(self.text.len())..].iter();
        let name: String = rest.take_while(|c| is_name(**c)).collect();
        let after = from + name.chars().count();
        let braced = from > self.at;
        let plain = !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit());
        if plain && (!braced || self.text.get(after) == Some(&'}')) {
            self.at = after + usize::from(braced);
            let value = self.read.vars.get(&name).cloned();
            return self.fill(id, &value.unwrap_or(open.into()), quoted);
        }
        match self.peek(0) {
            Some('(') => {
                self.at += 1;
                let first = self.read.cmds.len();
                self.list(Some(')'));
                let value = self.printed(first).unwrap_or(open.into());
                self.fill(id, &value, quoted);
            }
            Some('{') => {
                self.at += 1;
                if self.enter() {
                    let scratch = self.begin();
                    self.quoted(scratch, Some('}'));
                    self.read.cmds[scratch].word = None;
                    self.depth -= 1;
                }
                self.push(id, open);
            }
            Some('@' | '*') => {
                self.at += 1;
                self.push(id, BARE);
            }
            Some(c) if c.is_ascii_digit() || "#?!-$".contains(c) => {
                self.at += 1;
                self.push(id, open);
            }
            _ => self.push(id, '$'),
        }
    }

    /// What `$(cat <<'E' ...)` prints: its here-document.
    fn printed(&self, first: usize) -> Option<String> {
        let ran = self.read.cmds[first..]
            .iter()
            .filter(|c| !c.words.is_empty());
        let [cat] = ran.collect::<Vec<_>>()[..] else {
            return None;
        };
        match (&cat.words[..], &cat.stdin[..], &cat.files[..]) {
            ([name], [text], []) if name == "cat" => Some(text.trim_end_matches('\n').into()),
            _ => None,
        }
    }

    fn fill(&mut self, id: usize, value: &str, quoted: bool) {
        let assigns = |w: &String| is_assignment(w);
        let splits = !quoted && !self.read.cmds[id].word.as_ref().is_some_and(assigns);
        for c in value.chars() {
            match c {
                c if splits && c.is_whitespace() => self.end_word(id),
                BARE | QUOTED if quoted => self.push(id, QUOTED),
                QUOTED => self.push(id, BARE),
                c => self.push(id, c),
            }
        }
    }

    fn backtick(&mut self, id: usize, open: char) {
        let mut script = String::new();
        loop {
            match self.take() {
                Some('`') => break,
                Some('\\') if matches!(self.peek(0), Some('`' | '\\' | '$')) => {
                    script.extend(self.take());
                }
                Some(c) => script.push(c),
                None => {
                    self.read.unsure = true;
                    break;
                }
            }
        }
        Scan::new(&script, self.depth, self.read).list(None);
        self.push(id, open);
    }
}

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_assignment(word: &str) -> bool {
    let name = word
        .split_once('=')
        .map(|(name, _)| name.strip_suffix('+').unwrap_or(name));
    name.is_some_and(|n| !n.is_empty() && n.chars().all(is_name))
}

fn is_open(word: &str) -> bool {
    word.contains([BARE, QUOTED])
}

/// Whether `word` is `text`, or can be with what the hook cannot read in it.
fn can_be(word: &str, text: &str) -> bool {
    let mut parts = word.split([BARE, QUOTED]);
    let first = parts.next().unwrap_or_default();
    match parts.next_back() {
        None => word == text,
        Some(last) => text
            .strip_prefix(first)
            .is_some_and(|rest| rest.ends_with(last)),
    }
}

/// Whether the words can start with `seq`, at least `known` of them read in full.
fn can_start(words: &[&str], seq: &[&str], known: usize) -> bool {
    let (Some(want), Some(word)) = (seq.first(), words.first()) else {
        return seq.is_empty() && known == 0;
    };
    if word.chars().all(|c| c == BARE) && !word.is_empty() {
        return (0..=seq.len()).any(|n| can_start(&words[1..], &seq[n..], known));
    }
    let known = known.saturating_sub(usize::from(!is_open(word)));
    can_be(word, want) && can_start(&words[1..], &seq[1..], known)
}

/// `gh $X` alone is no sign of a merge: then the command has to say the word somewhere.
fn gh_merges(words: &[String], stdin: &[String], says_merge: bool) -> bool {
    let mut plain = vec![base(&words[0])];
    let mut args = words[1..].iter();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "-R" | "--repo" | "--hostname") {
            args.next();
        } else if !arg.starts_with('-') {
            plain.push(arg);
        }
        if plain.len() == 8 {
            break;
        }
    }
    let api = || {
        let at = words.iter().position(|w| w == "api");
        at.is_some_and(|at| api_merges(&words[at + 1..], stdin))
    };
    let known = if says_merge { 1 } else { 2 };
    can_start(&plain, &["gh", "pr", "merge"], known)
        || can_start(&plain, &["gh", "api"], 1) && api()
}

fn api_merges(args: &[String], stdin: &[String]) -> bool {
    let (mut method, mut endpoint, mut writes) = (None, "", false);
    let mut bodies: Vec<&str> = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) if arg.starts_with("--") => (flag, Some(value)),
            _ if arg.starts_with('-') && !arg.starts_with("--") => match arg.split_at_checked(2) {
                Some((flag, value)) if !value.is_empty() => (flag, Some(value)),
                _ => (arg.as_str(), None),
            },
            _ => (arg.as_str(), None),
        };
        if !flag.starts_with('-') {
            endpoint = arg;
            continue;
        }
        if [
            "-i",
            "--include",
            "--paginate",
            "--silent",
            "--slurp",
            "--verbose",
        ]
        .contains(&flag)
        {
            continue;
        }
        let value = value
            .or_else(|| args.next().map(String::as_str))
            .unwrap_or_default();
        match flag {
            "-X" | "--method" => method = Some(value.to_uppercase()),
            "-f" | "-F" | "--field" | "--raw-field" => {
                writes = true;
                bodies.extend(value.strip_prefix("query="));
            }
            "--input" => {
                writes = true;
                bodies.push(if value == "-" { "@-" } else { "@" });
            }
            _ => {}
        }
    }
    let path = endpoint.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let last = segments[segments.len() - 1];
    let merges = |text: &str| MERGES.iter().any(|m| text.contains(m));
    let hides = |body: &&str| match *body {
        "@-" if !stdin.is_empty() => stdin.iter().any(|text| merges(text)),
        body => body.starts_with(['@', BARE, QUOTED]),
    };
    if bodies.iter().any(|b| merges(b)) || can_be(last, "graphql") && bodies.iter().any(hides) {
        return true;
    }
    let method = method.unwrap_or_else(|| if writes { "POST" } else { "GET" }.into());
    let of_pull = segments.len() < 3 || can_be(segments[segments.len() - 3], "pulls");
    let put = !is_open(last) || can_be(&method, "PUT");
    !matches!(method.as_str(), "GET" | "HEAD")
        && (last == "merges" || of_pull && put && can_be(last, "merge"))
}

/// For a command that cannot be read: the words of each piece of it that could be one.
fn pieces(text: &str) -> Vec<Vec<String>> {
    let text = text.replace("\\\n", " ");
    let words = |piece: &str| {
        let words = piece.split_whitespace().skip_while(|w| w.contains('='));
        words.map(String::from).collect()
    };
    text.split(|c| "\n;|&()`'\"".contains(c))
        .map(words)
        .collect()
}

fn names_merge(text: &str) -> bool {
    pieces(text).iter().any(|words| match &words[..] {
        [gh, pr, rest @ ..] if base(gh) == "gh" && pr == "pr" => rest.iter().any(|w| w == "merge"),
        [gh, api, rest @ ..] if base(gh) == "gh" && api == "api" => {
            rest.iter().any(|w| w.ends_with("/merge")) || MERGES.iter().any(|m| text.contains(m))
        }
        _ => false,
    })
}

fn names_one(text: &str) -> bool {
    names_merge(text) || pieces(text).iter().any(|words| overrides(words))
}

/// `chaperone work ready --yes` without the owner's words.
fn overrides(words: &[String]) -> bool {
    let said = |w: &String| matches!(w.split('=').next(), Some("--said" | "--asked"));
    words.len() > 3
        && words[..3] == ["chaperone", "work", "ready"]
        && words.iter().any(|w| w == "--yes")
        && !words.iter().any(said)
}
