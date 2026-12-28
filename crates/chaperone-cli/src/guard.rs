//! Whether a Bash command may merge a PR by gh, or run `work ready --yes`. One whose text names
//! either is blocked, unless each place that does is surely text: an argument or here-document of
//! a command in [`Cmd::text`], and nothing in the command could run it. [`Lex`] knows a small part
//! of the shell's grammar; a command that names a merge and uses more of it is blocked.

/// They print or filter their words and input, and run none of it.
const PRINT: &[&str] = &[
    "echo", "printf", "cat", "grep", "head", "tail", "wc", "cut", "tr", "jq",
];
/// They run no file the same command wrote.
const TAME: &[&str] = &[
    "", ":", "true", "cd", "ls", "mkdir", "rm", "date", "test", "[", "}", "fi", "done",
];
const GH: &[&str] = &["pr", "issue", "run", "search"];
/// `gh pr` subcommands that merge nothing.
const PR: &[&str] = &[
    "checkout",
    "checks",
    "close",
    "comment",
    "create",
    "diff",
    "edit",
    "list",
    "ready",
    "reopen",
    "review",
    "status",
    "update-branch",
    "view",
];
const LEDGER: &[&str] = &[
    "decide",
    "work",
    "check",
    "finding",
    "attention",
    "ask",
    "merge",
];
const KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "do", "while", "until", "!", "{", "time", "export",
];
/// What they start or change is out of the grammar.
const UNREAD: &[&str] = &["case", "function", "select", "coproc", "alias", "exec"];
/// Python modules that start no program, and names that reach one that does.
const MODULES: &[&str] = &[
    "re",
    "json",
    "sys",
    "pathlib",
    "collections",
    "textwrap",
    "itertools",
    "difflib",
];
const REACH: &[&str] = &[
    "os",
    "subprocess",
    "system",
    "popen",
    "Popen",
    "exec",
    "eval",
    "compile",
    "getattr",
    "vars",
    "globals",
    "locals",
    "builtins",
    "modules",
    "importlib",
    "attrgetter",
    "pty",
    "posix",
    "asyncio",
    "runpy",
    "ctypes",
    "methodcaller",
];
/// The shell or `printf` puts something in their place.
const FILLED: [char; 7] = ['$', '`', '{', '*', '?', '%', '['];
const DEPTH: usize = 20;

pub struct Runs {
    pub merge: bool,
    pub ready: bool,
    pub verify: bool,
}

pub fn runs(command: &str) -> Runs {
    let blocked = |what| std::panic::catch_unwind(|| blocks(command, what, 0)).unwrap_or(true);
    Runs {
        merge: blocked(What::Merge),
        ready: blocked(What::Ready),
        verify: command
            .split(['&', '|', ';', '\n', '(', ')', '`'])
            .any(|p| {
                let mut words = p.split_whitespace().skip_while(|w| w.contains('='));
                words.next() == Some("chaperone") && words.next() == Some("verify")
            }),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Merge,
    Ready,
}

impl What {
    /// Whether `text`, all or a part of `command`, can hold it.
    fn named(self, text: &str, command: &str) -> bool {
        let text = &joined(text);
        match self {
            Self::Merge => {
                let split = command.split("IFS=").nth(1).and_then(|v| {
                    let by = v.trim_start_matches(['\'', '"']).chars().next()?;
                    by.is_ascii_punctuation().then(|| text.replace(by, " "))
                });
                pr_merge(text)
                    || split.is_some_and(|t| pr_merge(&t))
                    || api_merge(text)
                    || hidden(text, command)
            }
            Self::Ready => {
                let words: Vec<_> = text.split_whitespace().collect();
                words.windows(2).any(|w| w == ["work", "ready"]) && text.contains("--yes")
            }
        }
    }
}

fn blocks(command: &str, what: What, depth: usize) -> bool {
    if !what.named(command, command) {
        return false;
    }
    let Some(cmds) = Lex::read(command).filter(|_| depth < DEPTH) else {
        return true;
    };
    cmds.iter().any(|cmd| {
        let unread = match what {
            What::Merge => cmd.name() == "gh" && cmd.gh().is_none(),
            What::Ready => cmd.words.iter().any(|w| w == "ready") && !cmd.text(command),
        };
        if unread {
            return true;
        }
        if !what.named(&cmd.all(), command) {
            return false;
        }
        let (mut at, mut files) = (cmd, cmd.files.clone());
        while let Some(next) = at.to.filter(|_| at.text(command)) {
            at = &cmds[next];
            files.extend(at.files.iter().cloned());
        }
        if !at.text(command) {
            return true;
        }
        let python = cmd.name() == "python3";
        let harmless_script =
            cmd.words == ["cat"] && cmd.input.iter().all(|i| !blocks(i, what, depth + 1));
        if files.is_empty() && !python || harmless_script {
            return false;
        }
        // What a written script writes in turn, the command around it may run.
        if depth > 0 {
            return true;
        }
        let runs_it = |other: &Cmd| {
            let own = other.name() == "python3"
                && other.words.get(1).is_some_and(|w| files.contains(w))
                && cmd.input.iter().all(|i| tame_python(i));
            !(own || other.tame() || other.text(command))
        };
        files.iter().any(|f| f.contains("hooks")) || cmds.iter().any(runs_it)
    })
}

/// The text as the shell joins it, without quotes. A character written as its code (`\x6d`,
/// `\155`, `\cI`) becomes a `$`, as it may be any.
fn joined(text: &str) -> String {
    let text = text.replace("\\\n", "").replace(['\'', '"'], "");
    let mut parts = text.split('\\');
    let mut all = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let digits = |from: usize, most: usize, base: u32| {
            let digits = part.chars().skip(from).take(most);
            from + digits.take_while(|c| c.is_digit(base)).count()
        };
        let (put, skip) = match part.chars().next() {
            Some('n' | 't') => (" ", 1),
            Some('c') => ("$", part.chars().take(2).map(char::len_utf8).sum()),
            Some('x') => ("$", digits(1, 2, 16)),
            Some('u') => ("$", digits(1, 4, 16)),
            Some('U') => ("$", digits(1, 8, 16)),
            Some('0'..='7') => ("$", digits(0, 3, 8)),
            _ => ("", 0),
        };
        all.push_str(put);
        all.push_str(&part[skip..]);
    }
    all
}

fn has(text: &str, word: &str) -> bool {
    places(text, word).next().is_some()
}

/// `pr` and then `merge`, but for flags, whatever stands between them: also `{gh,pr,merge}`.
fn pr_merge(text: &str) -> bool {
    let words = || text.split(|c| !(in_word(c) || "-/.".contains(c)));
    let words: Vec<_> = words().filter(|w| !w.is_empty()).collect();
    words.iter().enumerate().any(|(at, w)| {
        let mut value = false;
        *w == "pr"
            && words[at + 1..]
                .iter()
                .take_while(|w| {
                    let flag = w.starts_with('-');
                    let goes_on = flag || value || **w == "merge";
                    value = flag;
                    goes_on
                })
                .any(|w| *w == "merge")
    })
}

/// The path or the GraphQL mutation of a merge.
fn api_merge(text: &str) -> bool {
    let path = |w: &str| {
        let w = w.trim_end_matches(|c| !in_word(c));
        (w.ends_with("/merge") || w.ends_with("/merges"))
            && ["repos/", "pulls/", "$"].iter().any(|p| w.contains(p))
    };
    let mutations = [
        "mergePullRequest",
        "mergeBranch",
        "PullRequestAutoMerge",
        "enqueuePullRequest",
    ];
    has(text, "api") && text.split_whitespace().any(path)
        || has(text, "gh") && mutations.iter().any(|m| text.contains(m))
}

fn in_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Where `word` stands as a whole word.
fn places<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(word)
        .map(|(at, _)| at)
        .filter(move |at| {
            !text[..*at].ends_with(|c| in_word(c) || c == '-')
                && !text[at + word.len()..].starts_with(|c| in_word(c) || c == '-')
        })
}

/// A gh call whose subcommand, API path or GraphQL body cannot be read where a merge could stand.
fn hidden(text: &str, command: &str) -> bool {
    let calls: Vec<usize> = places(text, "gh").collect();
    let ends = calls.iter().skip(1).copied().chain([text.len()]);
    calls.iter().zip(ends).any(|(at, end)| {
        let call = &text[at + 2..end];
        let mut words = call.split_whitespace().map(|w| {
            let ends = |c| !in_word(c) && (c == '`' || !FILLED.contains(&c));
            if w.starts_with('-') {
                w
            } else {
                w.trim_end_matches(ends)
            }
        });
        // xargs adds words that stand elsewhere.
        let xargs = text[..*at].rsplit_once("xargs");
        let added = xargs.is_some_and(|(_, w)| !prints(w.split_whitespace()));
        let mut skip_flags = |takes: &[&str]| loop {
            match words.next()? {
                w if takes.contains(&w) => {
                    if words.next().is_some_and(|v| v.ends_with(':')) {
                        words.next();
                    }
                }
                w if w.starts_with('-') => {}
                w => return Some(w),
            }
        };
        let repo = ["-R", "--repo"];
        match skip_flags(&repo) {
            Some("pr") => match skip_flags(&repo) {
                Some(w) => !PR.contains(&w) && (merges(command) || unknown(w, command)),
                None => merges(command),
            },
            Some("api") => {
                let takes = [
                    "-X",
                    "--method",
                    "-H",
                    "--header",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                    "-f",
                    "-F",
                    "--field",
                    "--raw-field",
                    "--input",
                    "--cache",
                    "--hostname",
                    "-p",
                ];
                match skip_flags(&takes) {
                    Some(path) => hidden_api(path, call, command),
                    None => added,
                }
            }
            Some(w) => w.contains(FILLED) && merges(command),
            None => added && merges(command),
        }
    })
}

/// Whether the program in xargs' words, the first that is no flag or number, only prints.
fn prints<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    let program = words.find(|w| w.starts_with(|c: char| c.is_ascii_alphabetic()));
    program.is_some_and(|w| w == "rg" || PRINT.contains(&w))
}

/// Whether `merge` is a word of it, but for `git merge`.
fn merges(text: &str) -> bool {
    places(text, "merge").any(|at| !text[..at].ends_with("git "))
}

fn hidden_api(path: &str, call: &str, command: &str) -> bool {
    let mut words = call.split_whitespace();
    if !words.clone().any(|w| w == "graphql") {
        let last = |path: &str| unknown(path.rsplit('/').next().unwrap_or(path), command);
        let put = words
            .clone()
            .any(|w| w.to_lowercase().ends_with("put") && !w.contains('/'));
        let writes = [
            " -X",
            " -f",
            " -F",
            " --method",
            " --field",
            " --raw-field",
            " --input",
        ];
        let posts = path.split('/').count() <= 4
            && !call.contains("PATCH")
            && writes.iter().any(|w| call.contains(w));
        let paths = |w: &str| (w.contains('/') || w.starts_with('$')) && !w.contains('=');
        return posts && last(path) || put && words.any(|w| paths(w) && last(w));
    }
    let shown = call.contains("<<");
    let Some((_, query)) = call.split_once("query=") else {
        return !shown;
    };
    let query = query.trim_start();
    if query.starts_with(['@', '`', '$']) {
        let word = query.split_whitespace().next().unwrap_or_default();
        return !shown && (word.starts_with('@') || unknown(word, command));
    }
    query.contains("mutation")
        && query.match_indices('$').any(|(at, _)| {
            let before = query[..at].trim_end();
            before.ends_with(['{', '}']) || before.ends_with("mutation")
        })
}

/// A word the shell or `printf` fills in, unless it is a variable the command sets to a plain
/// text before its first use, and nowhere to anything else.
fn unknown(word: &str, command: &str) -> bool {
    if !word.contains(FILLED) {
        return false;
    }
    let name = word.trim_start_matches("${").trim_start_matches('$');
    let name = name.trim_end_matches('}');
    if name.is_empty() || !name.chars().all(in_word) {
        return true;
    }
    let mut set = false;
    for (at, _) in command.match_indices(name) {
        let (before, after) = (&command[..at], &command[at + name.len()..]);
        if before.ends_with(in_word) || after.starts_with(in_word) {
            continue;
        }
        let used = before.ends_with('$') || before.ends_with("${");
        let value = after.strip_prefix('=').filter(|_| !used).and_then(|v| {
            let quote = v.chars().next().filter(|c| matches!(c, '\'' | '"'));
            match quote {
                Some(q) => v[1..].split_once(q),
                None => Some(v.split_at(v.find(|c| !in_word(c)).unwrap_or(v.len()))),
            }
            .filter(|(v, _)| q_plain(v, quote))
            .filter(|(_, rest)| {
                !rest.starts_with(|c: char| !c.is_whitespace() && !";&|)".contains(c))
            })
        });
        match value {
            Some(_) => set = true,
            None if used && set => {}
            None => return true,
        }
    }
    !set
}

fn q_plain(value: &str, quote: Option<char>) -> bool {
    !merges(value) && (quote == Some('\'') || !value.contains(['$', '`', '\\']))
}

/// A script that only edits text: no way to start a program is named in it, not even in prose.
fn tame_python(script: &str) -> bool {
    let names_none = script
        .split(|c| !in_word(c))
        .all(|w| !REACH.contains(&w) && !w.starts_with("__"));
    names_none
        && script.split(['\n', ';']).all(|line| {
            let mut words = line
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|w| !w.is_empty());
            match words.next() {
                Some("import") => words.all(|w| MODULES.contains(&w)),
                Some("from") => words.next().is_some_and(|w| MODULES.contains(&w)),
                _ => true,
            }
        })
}

/// A simple command: its words without quotes, `$X` as written and `$(..)` as `$`.
#[derive(Default)]
struct Cmd {
    sets: Vec<String>,
    words: Vec<String>,
    /// Here-documents and here-strings.
    input: Vec<String>,
    /// Files its output goes to.
    files: Vec<String>,
    /// The command that gets its output, by a pipe or `$(..)`.
    to: Option<usize>,
}

impl Cmd {
    fn name(&self) -> &str {
        self.words.first().map_or("", String::as_str)
    }

    fn all(&self) -> String {
        let parts = [&self.sets[..], &self.words, &self.input, &self.files];
        parts.concat().join(" ")
    }

    fn word(&self, at: usize) -> &str {
        self.words.get(at).map_or("", String::as_str)
    }

    fn flag(&self, name: &str) -> bool {
        self.words.iter().any(|w| w.split('=').next() == Some(name))
    }

    /// gh's command and subcommand, when both are written out.
    fn gh(&self) -> Option<(&str, &str)> {
        let mut words = self.words[1..].iter().map(String::as_str);
        let mut next = || {
            let mut word = words.next().unwrap_or_default();
            while matches!(word, "-R" | "--repo") {
                words.next();
                word = words.next().unwrap_or_default();
            }
            word
        };
        let (group, sub) = (next(), next());
        let plain = |w: &str| w.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        let known = plain(group) && !group.starts_with('-') && (group == "api" || plain(sub));
        known.then_some((group, sub))
    }

    /// Whether its words and input are only text to it.
    fn text(&self, command: &str) -> bool {
        match self.name() {
            "printf" => !self.words.iter().any(|w| w.starts_with("-v")),
            "git" => match self.word(1) {
                "commit" => true,
                "log" => !self.flag("--output"),
                "grep" => !self
                    .words
                    .iter()
                    .any(|w| w.starts_with("-O") || w.starts_with("--op")),
                _ => false,
            },
            "rg" => !self.flag("--pre"),
            "chaperone" => {
                let ready = self.words.iter().any(|w| w == "ready");
                LEDGER.contains(&self.word(1))
                    && !(self.flag("--run") || self.flag("--smoke"))
                    && (!ready || self.flag("--said") || self.flag("--asked"))
            }
            "gh" => match self.gh() {
                Some(("api", _)) => self.api_text(command),
                Some((group, sub)) => GH.contains(&group) && (group, sub) != ("pr", "merge"),
                None => false,
            },
            "python3" => match self.word(1) {
                "-c" => tame_python(self.word(2)),
                "" | "-" => !self.input.is_empty() && self.input.iter().all(|i| tame_python(i)),
                _ => false,
            },
            name => PRINT.contains(&name),
        }
    }

    /// `gh api` that names a merge only in a title or body, or only reads.
    fn api_text(&self, command: &str) -> bool {
        let field = |w: &str| matches!(w, "-f" | "-F" | "--field" | "--raw-field");
        let mut rest = vec!["gh"];
        for (at, word) in self.words.iter().enumerate().skip(1) {
            let prose = word.starts_with("body=") || word.starts_with("title=");
            if !(prose && field(self.word(at - 1))) {
                rest.push(word);
            }
        }
        let reads = |w: &&str| !w.starts_with('-') || matches!(*w, "-q" | "--jq" | "--paginate");
        let named = What::Merge.named(&rest.join(" "), command);
        self.input.is_empty() && (!named || self.word(2) != "graphql" && rest.iter().all(reads))
    }

    fn tame(&self) -> bool {
        match self.name() {
            "cargo" => !(self.flag("run") && self.flag("--")),
            "git" => matches!(
                self.word(1),
                "add" | "status" | "diff" | "show" | "rev-parse"
            ),
            "sed" => {
                let lines = |c: char| c.is_ascii_digit() || ",;p$".contains(c);
                self.word(1) == "-n" && self.word(2).chars().all(lines)
            }
            name => TAME.contains(&name),
        }
    }

    /// Takes off what stands before the command itself. `None`: out of the grammar.
    fn settle(&mut self) -> Option<()> {
        let keywords = self.words.iter().take_while(|w| KEYWORDS.contains(&&***w));
        self.words.drain(..keywords.count());
        let is_set = |w: &&String| {
            w.split_once('=')
                .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(in_word))
        };
        let sets = self.words.iter().take_while(is_set).count();
        self.sets = self.words.drain(..sets).collect();
        if self
            .words
            .starts_with(&["chaperone", "slot", "run", "--"].map(String::from))
        {
            self.words.drain(..4);
        }
        if self.name() == "python3" && self.word(1) == "-I" {
            self.words.remove(1);
        }
        if self.name() == "xargs" && prints(self.words[1..].iter().map(String::as_str)) {
            let prints = |w: &String| w == "rg" || PRINT.contains(&&**w);
            let program = self.words.iter().position(prints).unwrap_or(0);
            self.words.drain(..program);
        }
        if self.name() == "timeout" && self.word(1).starts_with(|c: char| c.is_ascii_digit()) {
            self.words.drain(..2);
        }
        let alone = self.words.len() == 1
            && self.to.is_none()
            && self.files.is_empty()
            && self.input.is_empty();
        let closes = matches!(self.name(), "}" | "fi" | "done");
        (!UNREAD.contains(&self.name()) && (!closes || alone)).then_some(())
    }
}

/// A here-document whose body has not come yet.
struct Doc {
    cmd: usize,
    end: String,
    quoted: bool,
    tabs: bool,
}

/// Reads simple commands. Every `None` is a command out of the grammar.
struct Lex {
    text: Vec<char>,
    at: usize,
    cmds: Vec<Cmd>,
    docs: Vec<Doc>,
    depth: usize,
}

impl Lex {
    fn read(command: &str) -> Option<Vec<Cmd>> {
        let mut lex = Self {
            text: command.chars().collect(),
            at: 0,
            cmds: vec![],
            docs: vec![],
            depth: 0,
        };
        lex.list(None)?;
        for cmd in &mut lex.cmds {
            cmd.settle()?;
        }
        Some(lex.cmds)
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.text.get(self.at + ahead).copied()
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = text
            .chars()
            .enumerate()
            .all(|(n, c)| self.peek(n) == Some(c));
        if found {
            self.at += text.chars().count();
        }
        found
    }

    /// Up to `end`, which is passed too.
    fn until(&mut self, end: &str) -> Option<String> {
        let from = self.at;
        while !self.eat(end) {
            self.peek(0)?;
            self.at += 1;
        }
        Some(self.text[from..self.at - end.len()].iter().collect())
    }

    fn blanks(&mut self) {
        while self.eat(" ") || self.eat("\t") || self.eat("\\\n") {}
    }

    /// The commands up to the end, or up to the `)` of the `$(..)` whose output `outer` gets.
    fn list(&mut self, outer: Option<usize>) -> Option<()> {
        let from_pipe = |lex: &mut Self, cmd: usize| {
            lex.blanks();
            while lex.eat("\n") {
                lex.bodies()?;
                lex.blanks();
            }
            lex.cmds[cmd].to = Some(lex.cmds.len());
            (lex.peek(0)? != '#').then_some(())
        };
        loop {
            let cmd = self.cmds.len();
            self.cmds.push(Cmd {
                to: outer,
                ..Cmd::default()
            });
            loop {
                self.blanks();
                let Some(c) = self.peek(0) else {
                    return (outer.is_none() && self.docs.is_empty()).then_some(());
                };
                if self.eat("&>") {
                    self.eat(">");
                    self.output(cmd, false)?;
                } else if self.eat("&&") || self.eat("||") || self.eat("&") {
                    break;
                } else if self.eat("|") {
                    self.eat("&");
                    from_pipe(self, cmd)?;
                    break;
                } else if self.eat("\n") {
                    self.bodies()?;
                    break;
                } else if self.eat(";") {
                    if self.peek(0) == Some(';') {
                        return None;
                    }
                    break;
                } else if c == ')' {
                    self.at += 1;
                    return (outer.is_some() && self.docs.is_empty()).then_some(());
                } else if c == '#' {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                } else if c == '<' {
                    self.input(cmd)?;
                } else if self.eat(">") {
                    let _ = self.eat(">") || self.eat("|");
                    let copy = self.eat("&");
                    self.output(cmd, copy)?;
                } else {
                    let from = self.at;
                    let word = self.word(cmd)?;
                    let number = self.text[from..self.at].iter().all(char::is_ascii_digit);
                    if !(number && matches!(self.peek(0), Some('<' | '>'))) {
                        self.cmds[cmd].words.push(word);
                    }
                }
            }
        }
    }

    fn output(&mut self, cmd: usize, copy: bool) -> Option<()> {
        self.blanks();
        let file = self.word(cmd)?;
        if !(file == "/dev/null" || copy && matches!(&*file, "1" | "2" | "-")) {
            self.cmds[cmd].files.push(file);
        }
        Some(())
    }

    fn input(&mut self, cmd: usize) -> Option<()> {
        if self.eat("<<<") {
            self.blanks();
            let word = self.word(cmd)?;
            self.cmds[cmd].input.push(word);
        } else if self.eat("<<") {
            let tabs = self.eat("-");
            self.blanks();
            let quote = self.peek(0).filter(|c| matches!(c, '\'' | '"'));
            self.at += usize::from(quote.is_some());
            let from = self.at;
            while self.peek(0).is_some_and(in_word) {
                self.at += 1;
            }
            let end: String = self.text[from..self.at].iter().collect();
            if end.is_empty() || quote.is_some_and(|q| !self.eat(&q.to_string())) {
                return None;
            }
            if self.peek(0).is_some_and(|c| !" \t\n;&|<>)".contains(c)) {
                return None;
            }
            self.docs.push(Doc {
                cmd,
                end,
                quoted: quote.is_some(),
                tabs,
            });
        } else {
            self.at += 1;
            let _ = self.eat("&") || self.eat(">");
            self.blanks();
            self.word(cmd)?;
        }
        Some(())
    }

    /// The here-documents that start after this line.
    fn bodies(&mut self) -> Option<()> {
        for doc in std::mem::take(&mut self.docs) {
            let mut body = String::new();
            while self.peek(0).is_some() {
                let from = self.at;
                while self.peek(0).is_some_and(|c| c != '\n') {
                    self.at += 1;
                }
                let line: String = self.text[from..self.at].iter().collect();
                self.at += 1;
                let line = line.trim_start_matches(|c| doc.tabs && c == '\t');
                if line == doc.end {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            let runs = ["`", "$(", "${", "\\\n"].iter().any(|r| body.contains(r));
            if runs && !doc.quoted {
                return None;
            }
            self.cmds[doc.cmd].input.push(body);
        }
        Some(())
    }

    fn word(&mut self, cmd: usize) -> Option<String> {
        let (from, mut word, mut quoted) = (self.at, String::new(), false);
        while let Some(c) = self.peek(0) {
            if !quoted && " \t\n;&|()<>".contains(c) {
                break;
            }
            self.at += 1;
            match c {
                '"' => quoted = !quoted,
                '\'' if !quoted => word.push_str(&self.until("'")?),
                '`' => return None,
                '$' => self.dollar(cmd, &mut word, quoted)?,
                '\\' if self.eat("\n") => {}
                '\\' => {
                    let next = self.peek(0)?;
                    if quoted && !"$`\"\\".contains(next) {
                        word.push('\\');
                    }
                    word.push(next);
                    self.at += 1;
                }
                c => word.push(c),
            }
        }
        (self.at > from && !quoted).then_some(word)
    }

    fn dollar(&mut self, cmd: usize, word: &mut String, quoted: bool) -> Option<()> {
        word.push('$');
        if self.eat("((") {
            let sum = self.until("))")?;
            return (!sum.contains(['(', ')', '\'', '"', '`', '\\'])).then_some(());
        }
        if self.eat("(") {
            if !self.docs.is_empty() || self.depth == DEPTH {
                return None;
            }
            self.depth += 1;
            self.list(Some(cmd))?;
            self.depth -= 1;
            return Some(());
        }
        if self.eat("{") {
            word.push('{');
            loop {
                let c = self.peek(0)?;
                self.at += 1;
                match c {
                    '\'' if !quoted => word.push_str(&self.until("'")?),
                    '\'' | '"' | '$' | '`' | '\\' | '{' => return None,
                    c => word.push(c),
                }
                if c == '}' {
                    return Some(());
                }
            }
        }
        let last_word = self.peek(0) == Some('_') && !self.peek(1).is_some_and(in_word);
        let escapes = !quoted && matches!(self.peek(0), Some('\'' | '"'));
        (!last_word && !escapes).then_some(())
    }
}
