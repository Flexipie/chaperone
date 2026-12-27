//! What a Bash command would run, read as the shell reads it, so that a text about a merge is
//! told from a merge (#806).

use std::collections::{HashMap, HashSet};

/// A part of a word the hook cannot read, as a variable set elsewhere. No shell word holds these.
/// Unquoted it can be any number of words, quoted it is one.
const BARE: char = '\0';
const QUOTED: char = '\u{1}';

const DEPTH: usize = 40;
const VALUE_BYTES: usize = 10_000;
const PASSES: usize = 8;
/// Characters and words looked at, so that the hook answers inside its timeout.
const WORK: usize = 400_000;
/// Files with these endings are not run.
const DOCS: &[&str] = &[".md", ".json", ".jsonl", ".txt", ".toml", ".yml", ".rs"];

const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "{", "}", "!",
];
const DECLARES: &[&str] = &["export", "local", "declare", "readonly", "typeset"];
/// Their words and input are text to them. Those of any other program are read as commands too,
/// as it may run them.
const TEXT: &[&str] = &[
    "git",
    "gh",
    "chaperone",
    "daisy-cli",
    "echo",
    "printf",
    "cat",
    "tee",
    "grep",
    "egrep",
    "rg",
    "sed",
    "jq",
    "head",
    "tail",
    "wc",
    "cut",
    "tr",
    "sort",
    "diff",
    "ls",
    "cp",
    "mv",
    "ln",
    "rm",
    "mkdir",
    "touch",
    "chmod",
    "test",
    "[",
    "[[",
    "read",
    "cd",
    "which",
    "type",
    "for",
    "case",
];
const PROGRAMS: &[&str] = &["python", "node", "perl", "ruby", "php", "awk"];
/// How the text of one of [`PROGRAMS`] names what starts a command, alone or as in `execSync`.
const CALLS: &[&str] = &["system", "popen", "exec", "spawn"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];
/// Each reads commands from its input, or runs the command named after it.
const TAKES_INPUT: &[&str] = &["ssh", "at", "batch", "parallel", "su"];
const RUNNERS: &[&str] = &[
    "env",
    "command",
    "exec",
    "flock",
    "nohup",
    "timeout",
    "sudo",
    "xargs",
    "time",
    "nice",
    "chaperone",
];
const STREAMS: &[&str] = &["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty"];
const COPIES: &[&str] = &["tee", "cp", "mv", "ln", "install"];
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
    pub ready: bool,
    pub verify: bool,
}

/// A hook that fails lets the command through, so a panic counts as a command it cannot read.
pub fn runs(command: &str) -> Runs {
    std::panic::catch_unwind(|| settled(command)).unwrap_or_else(|_| unread(command))
}

/// For a command that is not read to its end: whether it names what is denied at all.
fn unread(command: &str) -> Runs {
    let names = |name: &str| command.split(|c| !is_name(c)).any(|w| w == name);
    Runs {
        merge: names("gh"),
        ready: names("ready") && names("yes"),
        verify: false,
    }
}

fn settled(command: &str) -> Runs {
    let mut mixed = HashSet::new();
    for _ in 1..PASSES {
        let read = Read::all(command, mixed.clone());
        if read.mixed.len() == mixed.len() {
            return read.runs;
        }
        mixed = read.mixed;
    }
    Read::all(command, mixed).runs
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Next {
    #[default]
    Word,
    File,
    Input,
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
    inputs: Vec<String>,
    piped: bool,
    feeds: bool,
    guess: bool,
    depth: usize,
    word: Option<String>,
    next: Next,
    quoted: bool,
    braces: bool,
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
    /// What the scripts read before this one set.
    others: HashMap<String, String>,
    /// Variables set to more than one value: which one a command sees is not known.
    mixed: HashSet<String>,
    /// The texts read as commands so far, and whether as a guess: a script can name itself.
    seen: HashSet<(String, bool)>,
    /// The shell would not read it to its end either, or it nests too deep.
    broken: bool,
    /// Commands come from where the hook does not see: any text here may be one.
    unsure: bool,
    /// Reading a text no shell is known to get: it only counts when a merge is written out in it.
    guess: bool,
    says_merge: bool,
    work: usize,
    runs: Runs,
}

impl Read {
    fn all(command: &str, mixed: HashSet<String>) -> Read {
        let mut read = Read {
            mixed,
            says_merge: command.split(|c| !is_name(c)).any(|w| w == "merge"),
            ..Read::default()
        };
        Scan::new(command, 0, &mut read).list(None);
        let mut at = 0;
        loop {
            while at < read.cmds.len() && read.work <= WORK {
                let cmd = read.cmds[at].clone();
                read.judge(at, &cmd);
                at += 1;
            }
            if std::mem::take(&mut read.broken) {
                read.loose(command, 0);
            } else if std::mem::take(&mut read.unsure) {
                for cmd in read.cmds.clone() {
                    read.texts(&cmd, false);
                }
            }
            if read.work > WORK {
                let named = unread(command);
                read.runs.merge |= named.merge;
                read.runs.ready |= named.ready;
                return read;
            }
            if at == read.cmds.len() {
                return read;
            }
        }
    }

    fn script(&mut self, text: &str, depth: usize) {
        if self.work <= WORK && self.seen.insert((text.into(), self.guess)) {
            self.work += text.len();
            self.others.extend(std::mem::take(&mut self.vars));
            Scan::new(text, depth + 1, self).list(None);
        }
    }

    fn guess(&mut self, text: &str, depth: usize) {
        let was = (self.guess, self.broken, self.mixed.clone());
        self.guess = true;
        self.script(text, depth);
        (self.guess, self.broken, self.mixed) = was;
    }

    /// Each line and each quoted part, for a text that is not all shell.
    fn loose(&mut self, text: &str, depth: usize) {
        for part in text.lines().chain(text.split(['\n', '\'', '"', '`'])) {
            self.guess(part, depth);
        }
    }

    fn texts(&mut self, cmd: &Cmd, sure: bool) {
        let words = cmd.words.get(1..).unwrap_or_default();
        let name = cmd.words.first().map_or("", |w| base(w));
        let mut said = match name {
            "echo" | "printf" | "eval" | "ssh" => words.join(" "),
            _ => String::new(),
        };
        if matches!(name, "echo" | "printf") {
            said = said.replace("\\n", "\n").replace("%s", &BARE.to_string());
        }
        let plain = |c: char| is_name(c) || matches!(c, '.' | '/' | '-' | BARE | QUOTED);
        let holds_one = |t: &&String| match sure {
            true => !t.chars().all(plain),
            false => t.contains(char::is_whitespace),
        };
        let texts = cmd.words.iter().chain(&cmd.stdin).filter(holds_one);
        for text in std::iter::once(&said).chain(texts) {
            match sure {
                true => self.script(text, cmd.depth),
                false => self.guess(text, cmd.depth),
            }
        }
    }

    fn judge(&mut self, at: usize, cmd: &Cmd) {
        let mut words = cmd.words.clone();
        let Some(first) = words.first().cloned() else {
            return;
        };
        let name = base(&first);
        self.runs.verify |= words.len() > 1 && words[..2] == ["chaperone", "verify"];
        self.runs.merge |= gh_merges(&words, &cmd.stdin, self.says_merge);
        self.runs.ready |= readies_without_owner(&words);
        let shell = words.iter().position(|w| SHELLS.contains(&base(w)));
        let runs = shell.is_some()
            || [RUNNERS, TAKES_INPUT].iter().any(|l| l.contains(&name))
            || matches!(name, "eval" | "source" | "." | "trap");
        self.unsure |= !cmd.guess && is_unknown(&first);
        if first.contains('/') && !cmd.guess {
            self.written(at, &first);
        }
        if PROGRAMS.iter().any(|p| name.contains(p)) {
            let text = [&words[1..], &cmd.stdin].concat().join("\n");
            let ticks = matches!(name, "perl" | "ruby" | "php") && text.contains('`');
            if ticks || calls(&text) {
                self.loose(&text, cmd.depth);
            }
            return;
        }
        let slot = name == "chaperone" && words.iter().any(|w| w == "slot");
        if DECLARES.contains(&name) || TEXT.contains(&name) && !slot {
            return;
        }
        if words.iter().any(|w| base(w) == "xargs") {
            words.push(BARE.into());
        }
        let shells = shell.is_some() || matches!(name, "source" | ".");
        for start in 1..words.len() {
            self.work += words.len();
            if self.work > WORK {
                return;
            }
            self.runs.merge |= gh_merges(&words[start..], &cmd.stdin, self.says_merge);
            self.runs.ready |= readies_without_owner(&words[start..]);
            let doc = !shells && DOCS.iter().any(|end| words[start].ends_with(end));
            if runs && !cmd.guess && !doc {
                self.written(at, &words[start]);
            }
        }
        if shells && !cmd.guess {
            for file in &cmd.inputs {
                self.written(at, file);
            }
        }
        self.texts(cmd, runs && !cmd.guess);
        if cmd.guess {
            return;
        }
        self.unsure |= RUNNERS.contains(&name) && cmd.words.iter().any(|w| is_unknown(w));
        let unseen = |w: &String| w.starts_with(['-', '+']) || is_unknown(w);
        let bare = match name {
            "source" | "." => words[1..].iter().all(unseen),
            _ => shell.is_some_and(|at| words[at + 1..].iter().all(unseen)),
        };
        if cmd.stdin.is_empty() && (bare || runs && cmd.piped) {
            self.piped_in();
        }
    }

    /// What a pipe brings here: any text, and surely what is printed into one.
    fn piped_in(&mut self) {
        self.unsure = true;
        let prints = |c: &&Cmd| {
            let name = c.words.first().map_or("", String::as_str);
            c.feeds && !c.guess && matches!(name, "echo" | "printf" | "cat")
        };
        let printed: Vec<Cmd> = self.cmds.iter().filter(prints).cloned().collect();
        for cmd in printed {
            self.texts(&cmd, true);
        }
    }

    /// A script file is not read, but what this same command writes to it is.
    fn written(&mut self, at: usize, file: &str) {
        self.work += self.cmds.len();
        let same = |w: &String| base(w) == base(file);
        let (mut writers, mut piped) = (Vec::new(), false);
        for (i, cmd) in self.cmds.iter().enumerate() {
            let name = cmd.words.first().map_or("", |w| base(w));
            if i == at || name.is_empty() {
                continue;
            }
            if COPIES.contains(&name) && cmd.words.iter().any(same) {
                piped |= cmd.stdin.is_empty();
                writers.push((cmd.clone(), false));
            } else if cmd.files.iter().any(same) {
                writers.push((cmd.clone(), false));
            } else if file.contains(['.', '/']) && cmd.stdin.iter().any(|t| t.contains(file)) {
                let program = PROGRAMS.iter().any(|p| name.contains(p));
                writers.extend(program.then(|| (cmd.clone(), true)));
            }
        }
        if piped {
            self.piped_in();
        }
        for (cmd, program) in writers {
            match program {
                true => self.loose(&cmd.stdin.join("\n"), cmd.depth),
                false => self.texts(&cmd, true),
            }
        }
    }

    fn set(&mut self, assignment: &str) {
        let Some((name, value)) = assignment.split_once('=') else {
            return;
        };
        let appends = name.ends_with('+');
        let name = name.trim_end_matches('+');
        let differs = |was: Option<&String>| was.is_some_and(|was| appends || was != value);
        if differs(self.vars.get(name)) || differs(self.others.get(name)) {
            self.mixed.insert(name.into());
        }
        let known = !appends && value.len() < VALUE_BYTES && !self.mixed.contains(name);
        let value = if known { value.into() } else { BARE.into() };
        self.vars.insert(name.into(), value);
    }
}

struct Scan<'a> {
    text: Vec<char>,
    at: usize,
    depth: usize,
    docs: Vec<HereDoc>,
    /// Inside `((`, where `<<` shifts.
    sums: usize,
    read: &'a mut Read,
}

impl Scan<'_> {
    fn new<'a>(text: &str, depth: usize, read: &'a mut Read) -> Scan<'a> {
        Scan {
            text: text.chars().collect(),
            at: 0,
            depth,
            docs: Vec::new(),
            sums: 0,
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
            self.read.broken = true;
            self.at = self.text.len();
        }
        fits
    }

    fn begin(&mut self) -> usize {
        self.read.cmds.push(Cmd {
            depth: self.depth,
            guess: self.read.guess,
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
                self.read.broken |= end.is_some();
                self.finish(id, &mut cases);
                break;
            };
            match c {
                '&' if self.peek(0) == Some('>') => {}
                '\n' | ';' | '&' | '|' | '(' | ')' => {
                    self.finish(id, &mut cases);
                    self.read.cmds[id].feeds = c == '|';
                    match c {
                        '\n' => self.here_docs(),
                        '(' => self.group(),
                        // One more ends a pattern of `case`, not the list.
                        ')' if end == Some(')') && cases == 0 => break,
                        _ => {}
                    }
                    id = self.begin();
                    self.read.cmds[id].piped = c == '|';
                }
                '#' if self.read.cmds[id].word.is_none() && self.starts_word() => {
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
            self.read.broken = true;
        }
        self.depth -= 1;
    }

    /// What stands between `(` and `)`, the first of them taken.
    fn group(&mut self) {
        let sum = self.peek(0) == Some('(');
        self.sums += usize::from(sum);
        self.list(Some(')'));
        self.sums -= usize::from(sum);
    }

    /// Whether a `<` here can start `<<`: in `((` only `<<<` is no shift.
    fn takes_doc(&self) -> bool {
        self.sums == 0 || self.peek(1) == Some('<')
    }

    fn starts_word(&self) -> bool {
        let before = self.at.checked_sub(2).map(|at| self.text[at]);
        before.is_none_or(|c| c.is_whitespace() || ";&|()".contains(c))
    }

    fn end_word(&mut self, id: usize) {
        let cmd = &mut self.read.cmds[id];
        let Some(word) = cmd.word.take() else { return };
        let braces = std::mem::take(&mut cmd.braces);
        match std::mem::take(&mut cmd.next) {
            // `{gh,pr}` is two words, and so is `{gh,{pr}}`.
            Next::Word if braces && word.contains(',') => {
                let parts = word.split(['{', ',', '}']).filter(|w| !w.is_empty());
                cmd.words.extend(parts.map(String::from));
            }
            Next::Word => cmd.words.push(word),
            Next::File | Next::Input if STREAMS.contains(&&*word) => {}
            Next::File => cmd.files.push(word),
            Next::Input => cmd.inputs.push(word),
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
        let next = if c == '<' && self.takes_doc() && self.eat('<') {
            match self.eat('<') {
                true => Next::HereString,
                false => Next::HereDoc {
                    dash: self.eat('-'),
                },
            }
        } else {
            while matches!(self.peek(0), Some('<' | '>' | '&' | '|')) {
                self.at += 1;
            }
            if c == '<' { Next::Input } else { Next::File }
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
                self.read.broken = true;
                return;
            }
            self.at = at.min(self.text.len());
            if !doc.quoted {
                let mut scan = Scan::new(&body, self.depth, self.read);
                let id = scan.begin();
                scan.quoted(id, None, false);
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
                self.quoted(id, Some('"'), false);
            }
            '$' if self.eat('\'') => self.single(id, true),
            '$' if self.peek(0) == Some('"') => {}
            '$' => self.expand(id, false),
            '`' => self.backtick(id, BARE),
            QUOTED => self.push(id, BARE),
            c => {
                self.read.cmds[id].braces |= c == '{';
                self.push(id, c);
            }
        }
    }

    /// The character an escape of `$'..'` gives by its number.
    fn numbered(&mut self, kind: char) -> char {
        let (base, most) = match kind {
            'x' => (16, 2),
            'u' => (16, 4),
            'U' => (16, 8),
            _ => (8, 3),
        };
        self.at -= usize::from(base == 8);
        if !self.peek(0).is_some_and(|c| c.is_digit(base)) {
            return QUOTED;
        }
        let mut value = 0;
        for _ in 0..most {
            let Some(digit) = self.peek(0).and_then(|c| c.to_digit(base)) else {
                break;
            };
            value = value * base + digit;
            self.at += 1;
        }
        let value = if base == 8 { value & 0xff } else { value };
        char::from_u32(value).unwrap_or(QUOTED)
    }

    fn single(&mut self, id: usize, escapes: bool) {
        self.read.cmds[id].quoted = true;
        self.read.cmds[id].word.get_or_insert_default();
        let mut ended = false;
        loop {
            let c = match self.take() {
                Some('\'') => return,
                Some('\\') if escapes => match self.take() {
                    Some('n' | 't' | 'r') => '\n',
                    Some(c @ ('\\' | '\'' | '"')) => c,
                    Some('c') if self.peek(0) != Some('\'') => {
                        self.take().map_or(QUOTED, |c| char::from(c as u8 & 0x1f))
                    }
                    Some(c @ ('x' | 'u' | 'U' | '0'..='7')) => match self.numbered(c) {
                        // It ends the text for bash.
                        '\0' => {
                            ended = true;
                            continue;
                        }
                        c => c,
                    },
                    _ => QUOTED,
                },
                Some(c) => c,
                None => return self.read.broken = true,
            };
            if !ended {
                self.push(id, c);
            }
        }
    }

    /// Text in which the shell still expands `$` and backticks, up to `end`; in `single`, a `'`
    /// quotes there too.
    fn quoted(&mut self, id: usize, end: Option<char>, single: bool) {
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
                '"' if end == Some('}') => self.quoted(id, Some('"'), false),
                '\'' if single => self.single(id, false),
                '$' if single && self.eat('\'') => self.single(id, true),
                '$' => self.expand(id, true),
                '`' => self.backtick(id, QUOTED),
                BARE => self.push(id, QUOTED),
                c => self.push(id, c),
            }
        }
        self.read.broken |= end.is_some();
    }

    fn expand(&mut self, id: usize, quoted: bool) {
        if matches!(self.read.cmds[id].next, Next::HereDoc { .. }) {
            return self.push(id, '$');
        }
        let open = if quoted { QUOTED } else { BARE };
        let from = self.at + usize::from(self.peek(0) == Some('{'));
        let rest = self.text[from.min(self.text.len())..].iter();
        let name: String = rest.take_while(|c| is_name(**c)).collect();
        let after = from + name.chars().count();
        let braced = from > self.at;
        let plain = !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit());
        if plain && (!braced || self.text.get(after) == Some(&'}')) {
            self.at = after + usize::from(braced);
            let value = match name.as_str() {
                "IFS" if !quoted => Some(" ".into()),
                _ => self.read.vars.get(&name).cloned(),
            };
            return self.fill(id, &value.unwrap_or(open.into()), quoted);
        }
        match self.peek(0) {
            Some('(') => {
                self.at += 1;
                let first = self.read.cmds.len();
                self.group();
                let value = self.printed(first).unwrap_or(open.into());
                self.fill(id, &value, quoted);
            }
            Some('{') => {
                self.at += 1;
                let from = self.at;
                if self.enter() {
                    let scratch = self.begin();
                    self.quoted(scratch, Some('}'), !quoted);
                    self.read.cmds[scratch].word = None;
                    self.depth -= 1;
                }
                let many = self.text[from..self.at]
                    .iter()
                    .any(|c| matches!(c, '@' | '*'));
                self.push(id, if many { BARE } else { open });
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
                    self.read.broken = true;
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

fn calls(text: &str) -> bool {
    let mut words = text.split(|c: char| !c.is_ascii_alphanumeric());
    words.any(|word| {
        let after = CALLS.iter().find_map(|name| word.strip_prefix(name));
        word == "subprocess"
            || after.is_some_and(|a| {
                !a.starts_with(|c: char| c.is_ascii_lowercase() && !"vl".contains(c))
            })
    })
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

fn is_unknown(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c == BARE || c == QUOTED)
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
        let at = words.iter().skip(1).position(|w| can_be(w, "api"));
        at.is_some_and(|at| api_merges(&words[at + 2..], stdin))
    };
    let known = if says_merge { 1 } else { 2 };
    can_start(&plain, &["gh", "pr", "merge"], known)
        || can_start(&plain, &["gh", "api"], 1) && api()
}

fn api_merges(args: &[String], stdin: &[String]) -> bool {
    let (mut method, mut endpoint, mut writes, mut flags) = (None, "", false, true);
    let mut bodies: Vec<&str> = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            flags = false;
            continue;
        }
        if !flags || !arg.starts_with('-') {
            endpoint = arg;
            continue;
        }
        let (flag, value) = if arg.starts_with("--") {
            arg.split_once('=')
                .map_or((arg, None), |(f, v)| (f, Some(v)))
        } else {
            // `-iX PUT` is `-i -X PUT`.
            let short = arg[1..].trim_start_matches('i');
            let end = short.chars().next().map_or(0, char::len_utf8);
            let value = short[end..].strip_prefix('=').unwrap_or(&short[end..]);
            (&short[..end], (!value.is_empty()).then_some(value))
        };
        let alone = [
            "",
            "--include",
            "--paginate",
            "--silent",
            "--slurp",
            "--verbose",
        ];
        if alone.contains(&flag) {
            continue;
        }
        let value = value.or_else(|| args.next()).unwrap_or_default();
        match flag {
            "X" | "--method" => method = Some(value.to_uppercase()),
            "f" | "F" | "--field" | "--raw-field" => {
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
        body => hides_mutation(body),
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

/// Whether a part the hook cannot read can be the mutation, not only a value in it.
fn hides_mutation(query: &str) -> bool {
    let mut before = query
        .match_indices([BARE, QUOTED])
        .map(|(at, _)| query[..at].trim_end());
    query.starts_with('@')
        || before.any(|b| {
            b.is_empty() || query.contains("mutation") && b.ends_with(['{', '}', ')', ','])
        })
}

fn readies_without_owner(words: &[String]) -> bool {
    let said = |w: &String| matches!(w.split('=').next(), Some("--said" | "--asked"));
    words.len() > 3
        && words[..3] == ["chaperone", "work", "ready"]
        && words.iter().any(|w| w == "--yes")
        && !words.iter().any(said)
}
