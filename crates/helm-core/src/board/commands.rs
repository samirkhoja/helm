//! Which commands an issue's agent may run without a human.
//!
//! Agents on a board work while nobody watches, so Helm reads the command
//! itself rather than trusting how it's described. A command runs on its own
//! only when every part of it is on the project's list (or is one of a few
//! that only look), and stays inside the issue's folder. Some things are the
//! human's alone whatever is on the list: publishing, credentials, deleting
//! elsewhere, and anything Helm can't read in full.
//!
//! This decides what is *asked*. It isn't a sandbox: `cargo test` runs the
//! project's own code.

use std::path::Path;

use crate::swarm::{is_bare_name, is_helm_tool, is_within};
use crate::{ConfigCategory, ConfigOption, ToolKind, select_setting};

/// The modes, by agent, in which it asks before it does something: Codex's
/// (which runs in a sandbox what fits in there), then Claude Code's and
/// Gemini's, then Goose's.
const ASKING_MODES: &[&str] = &["workspace-write", "default", "approve", "manual"];

/// The setting and value that have an agent ask before it runs something.
/// Left alone, some decide that by themselves, and then nothing here applies.
/// `None` when it has no such mode that Helm knows of.
pub fn asking_mode(offered: &[ConfigOption]) -> Option<(&ConfigOption, &'static str)> {
    let setting = select_setting(offered, &ConfigCategory::Mode)?;
    let mode = ASKING_MODES.iter().find(|mode| setting.offers(mode))?;
    Some((setting, mode))
}

/// The modes, by agent, in which it decides by itself what's safe to run and
/// asks about the rest: Codex's, Goose's, then Claude Code's, Google
/// Antigravity's and Qwen Code's. Each with another mode its agent has, since
/// the names alone aren't enough: Goose's own `auto` asks about nothing, and
/// Cursor's `agent` is the one with every tool.
const AUTO_MODES: &[(&str, &str)] = &[
    ("agent", "workspace-write"),
    ("smart_approve", "approve"),
    ("auto", "default"),
];

/// The setting and value that have an agent decide by itself what's safe.
/// `None` when it has no such mode that Helm knows of.
pub fn auto_mode(offered: &[ConfigOption]) -> Option<(&ConfigOption, &'static str)> {
    let setting = select_setting(offered, &ConfigCategory::Mode)?;
    let (mode, _) = AUTO_MODES
        .iter()
        .find(|(mode, beside)| setting.offers(mode) && setting.offers(beside))?;
    Some((setting, mode))
}

/// What happens with something an agent wants to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Someone has to say yes, and why it isn't allowed already.
    Ask(String),
    /// Only the human can say yes.
    OnlyHuman(String),
}

/// Commands that only look, or only change the issue's own branch.
const ALWAYS: &[&str] = &[
    "cat",
    "cd",
    "diff",
    "echo",
    "false",
    "file",
    "find",
    "git add",
    "git blame",
    "git branch --show-current",
    "git commit",
    "git diff",
    "git log",
    "git ls-files",
    "git merge",
    "git mv",
    "git rev-parse",
    "git show",
    "git status",
    "grep",
    "head",
    "ls",
    "mkdir",
    "pwd",
    "rg",
    "stat",
    "tail",
    "true",
    "wc",
    "which",
];

/// Arguments that make one of those do more than look.
const NOT_ALWAYS: &[&str] = &[
    "-delete",
    "-exec",
    "-execdir",
    "-fls",
    "-fprint",
    "-fprint0",
    "-fprintf",
    "-ok",
    "-okdir",
    "--ext-diff",
    "--hostname-bin",
    "--open-files-in-pager",
    "--output",
    "--pre",
    "--textconv",
    "-O",
];

/// Programs that publish, reach other machines, hold credentials or change
/// the computer.
const HUMAN_ONLY: &[&str] = &[
    "aws",
    "az",
    "codesign",
    "crontab",
    "dd",
    "defaults",
    "diskutil",
    "doas",
    "doctl",
    "eval",
    "firebase",
    "flyctl",
    "fly",
    "gcloud",
    "gh",
    "glab",
    "gpg",
    "heroku",
    "hub",
    "kubectl",
    "launchctl",
    "mkfs",
    "nc",
    "netlify",
    "op",
    "osascript",
    "pass",
    "pulumi",
    "railway",
    "scp",
    "security",
    "sftp",
    "shutdown",
    "ssh",
    "su",
    "sudo",
    "supabase",
    "systemctl",
    "terraform",
    "twine",
    "vercel",
    "wrangler",
];

/// What package managers and the like do that's the human's alone.
const HUMAN_ONLY_FOR: &[(&[&str], &[&str])] = &[
    (
        &["npm", "pnpm", "yarn", "bun"],
        &[
            "access",
            "adduser",
            "deprecate",
            "dist-tag",
            "login",
            "logout",
            "owner",
            "publish",
            "token",
            "unpublish",
        ],
    ),
    (&["cargo"], &["login", "logout", "owner", "publish", "yank"]),
    (&["gem"], &["owner", "push", "signin", "yank"]),
    (&["poetry", "uv", "hatch", "flit"], &["publish"]),
    (&["docker", "podman"], &["login", "push"]),
    (
        &["git"],
        &[
            "credential",
            "credential-store",
            "push",
            "send-email",
            "daemon",
        ],
    ),
];

const SHELLS: &[&str] = &["bash", "dash", "fish", "ksh", "sh", "zsh"];

/// Programs that run another, given after them.
const WRAPPERS: &[&str] = &[
    "builtin", "command", "env", "exec", "nice", "nohup", "stdbuf", "time", "timeout", "xargs",
];

/// Where credentials are kept.
const SECRETS: &[&str] = &[
    "/.aws",
    "/.config/gh",
    "/.docker/config",
    "/.gnupg",
    "/.kube",
    "/.netrc",
    "/.ssh",
    "id_ed25519",
    "id_rsa",
    "keychain",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Joined {
    First,
    Then,
    Piped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    joined: Joined,
    words: Vec<String>,
}

/// Decides about `command`, run in `worktree` by an agent whose project
/// allows `allowed`.
pub fn judge(command: &str, worktree: &Path, allowed: &[String]) -> Verdict {
    judge_with(command, worktree, None, allowed)
}

/// The same, for an agent that may look in its own `notes` too.
fn judge_with(command: &str, worktree: &Path, notes: Option<&Path>, allowed: &[String]) -> Verdict {
    let Some(parts) = parts(command) else {
        return Verdict::OnlyHuman("Helm can't tell everything this would run.".into());
    };
    for part in &parts {
        if let Some(why) = human_only(part, worktree) {
            return Verdict::OnlyHuman(why);
        }
    }
    let mut unlisted = Vec::new();
    for part in &parts {
        // Codex runs everything as `bash -lc "…"`.
        if let Some(script) = shell_script(&part.words) {
            match judge_with(script, worktree, notes, allowed) {
                Verdict::Allow => {}
                other => return other,
            }
        } else if !is_allowed(&part.words, worktree, allowed)
            && !notes.is_some_and(|notes| only_looks_in(&part.words, notes, worktree))
        {
            let start: Vec<&str> = part.words.iter().take(2).map(String::as_str).collect();
            unlisted.push(format!("`{}`", start.join(" ")));
        }
    }
    if unlisted.is_empty() {
        Verdict::Allow
    } else if parts.len() == 1 {
        Verdict::Ask("It isn't on this project's list.".into())
    } else {
        Verdict::Ask(format!(
            "{} isn't on this project's list.",
            unlisted.join(", ")
        ))
    }
}

/// Whether Helm can tell everything a command would run. One it can't may do
/// anything, so nobody but the human can allow it.
pub fn is_readable(command: &str) -> bool {
    parts(command).is_some_and(|parts| {
        parts
            .iter()
            .all(|part| shell_script(&part.words).is_none_or(is_readable))
    })
}

/// Whether any part of a command is one of `rules`.
fn is_named(command: &str, rules: &[String]) -> bool {
    parts(command).unwrap_or_default().iter().any(|part| {
        if let Some(script) = shell_script(&part.words) {
            return is_named(script, rules);
        }
        rules.iter().any(|rule| {
            let mut words = part.words.iter().map(String::as_str);
            let mut rule = rule.split_whitespace().peekable();
            rule.peek().is_some() && rule.all(|word| words.next() == Some(word))
        })
    })
}

/// What to call a command to ask about it each time: enough to say what kind
/// it is. Empty when nothing short would.
pub fn names_of(command: &str, allowed: &[String], worktree: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for part in parts(command).unwrap_or_default() {
        if let Some(script) = shell_script(&part.words) {
            names.extend(names_of(script, allowed, worktree));
        } else if !is_allowed(&part.words, worktree, allowed) {
            names.extend(rule_for(&part.words));
        }
    }
    names.dedup();
    names
}

/// What to add to a project's list so that `command` runs without asking.
/// Empty when it's the human's to allow each time.
pub fn rules_for(command: &str, worktree: &Path, allowed: &[String]) -> Vec<String> {
    if !matches!(judge(command, worktree, allowed), Verdict::Ask(_)) {
        return Vec::new();
    }
    let mut rules = Vec::new();
    for part in parts(command).unwrap_or_default() {
        if let Some(script) = shell_script(&part.words) {
            rules.extend(rules_for(script, worktree, allowed));
            continue;
        }
        if is_allowed(&part.words, worktree, allowed) {
            continue;
        }
        // Listing it wouldn't help: it reaches out of the folder.
        if !part.words[1..]
            .iter()
            .all(|word| stays_inside(word, worktree))
        {
            return Vec::new();
        }
        let Some(rule) = rule_for(&part.words) else {
            return Vec::new();
        };
        rules.push(rule);
    }
    rules.dedup();
    rules
}

/// As much of a command as says what kind it is. `None` when no rule could
/// say it: a rule is words, and one of these has spaces in it.
fn rule_for(words: &[String]) -> Option<String> {
    let rule = words_for_rule(words)?;
    let same = rule.split_whitespace().eq(words
        .iter()
        .take(rule.split_whitespace().count())
        .map(String::as_str));
    same.then_some(rule)
}

fn words_for_rule(words: &[String]) -> Option<String> {
    let program = words.first()?.as_str();
    let is_name = |word: &&String| !word.starts_with('-') && !word.contains(['/', '=', '*', '+']);
    let take = match name_of(program) {
        // These run whatever they're given.
        "node" | "python" | "python3" | "ruby" | "perl" | "npx" | "bunx" | "curl" | "wget"
        | "rm" | "mv" | "cp" | "ln" | "chmod" | "sed" | "awk" | "docker" | "podman" | "brew"
        | "pip" | "pip3" | "apt" => return Some(words.join(" ")),
        program if WRAPPERS.contains(&program) || SHELLS.contains(&program) => return None,
        "npm" | "pnpm" | "yarn" | "bun"
            if words
                .get(1)
                .is_some_and(|word| matches!(word.as_str(), "run" | "run-script" | "exec")) =>
        {
            3
        }
        "npm" | "pnpm" | "yarn" | "bun" | "cargo" | "go" | "git" | "make" | "just" | "swift"
        | "xcodebuild" | "xcrun" | "mix" | "dotnet" | "gradle" | "gradlew" | "mvn" | "bundle"
        | "rake" | "poetry" | "uv" | "composer" | "deno" => 2,
        _ => 1,
    };
    let rule: Vec<&str> = words
        .iter()
        .take(take)
        .enumerate()
        .take_while(|(at, word)| *at == 0 || is_name(word))
        .map(|(_, word)| word.as_str())
        .collect();
    // `cargo` or `npm` alone would allow everything they do.
    if rule.len() < take && take > 1 {
        return Some(words.join(" "));
    }
    Some(rule.join(" "))
}

/// Why this is the human's alone, if it is.
fn human_only(part: &Part, worktree: &Path) -> Option<String> {
    let mut words = part.words.as_slice();
    // What a wrapper runs counts as if it ran by itself.
    loop {
        let program = name_of(words.first()?);
        if !WRAPPERS.contains(&program) {
            break;
        }
        let rest = &words[1..];
        let skip = rest
            .iter()
            .take_while(|word| {
                word.starts_with('-')
                    || word.contains('=')
                    || word.starts_with(|c: char| c.is_ascii_digit())
            })
            .count();
        if skip == rest.len() {
            break;
        }
        words = &rest[skip..];
    }
    let program = name_of(words.first()?);
    let args = &words[1..];
    let first = args.iter().find(|word| !word.starts_with('-'));
    if part.words.iter().any(|word| is_secret(word)) {
        return Some("It touches credentials.".into());
    }
    if HUMAN_ONLY.contains(&program) {
        return Some(format!("Only you can allow `{program}`."));
    }
    for (programs, actions) in HUMAN_ONLY_FOR {
        // Anywhere among the words: flags with a value can come first.
        if programs.contains(&program)
            && let Some(action) = args.iter().find(|word| actions.contains(&word.as_str()))
        {
            return Some(format!("Only you can allow `{program} {action}`."));
        }
    }
    match program {
        // By itself it goes to the home folder, and what follows runs there.
        "cd" | "pushd" | "popd" if args.len() != 1 || args[0].starts_with('-') => {
            return Some("It leaves the issue's folder.".into());
        }
        "git" => {
            let configures = args.iter().any(|word| {
                word == "-c"
                    || word.starts_with("--config-env")
                    || word.starts_with("--exec-path")
                    || word.starts_with("--upload-pack")
                    || word.starts_with("--receive-pack")
            });
            let changes_remote = first.is_some_and(|word| word == "remote")
                && args.iter().filter(|word| !word.starts_with('-')).count() > 1;
            if configures || first.is_some_and(|word| word == "config") || changes_remote {
                return Some("It changes how git works, or where it sends code.".into());
            }
        }
        "xcrun"
            if args
                .iter()
                .any(|word| matches!(word.as_str(), "notarytool" | "altool" | "stapler")) =>
        {
            return Some("It publishes the app.".into());
        }
        "rm" | "rmdir" | "unlink" | "shred" | "trash" => {
            let whole = |word: &String| {
                let path = word.trim_end_matches('/');
                matches!(path, "" | "." | "*" | ".git") || worktree == Path::new(path)
            };
            if args
                .iter()
                .filter(|word| !word.starts_with('-'))
                .any(|word| whole(word) || !stays_inside(word, worktree))
            {
                return Some("It deletes outside the issue's folder, or all of it.".into());
            }
        }
        program if part.joined == Joined::Piped && runs_input(program, args) => {
            return Some("It runs whatever the command before it prints.".into());
        }
        _ => {}
    }
    // What a shell is given is read like anything else.
    if let Some(script) = shell_script(words)
        && let Verdict::OnlyHuman(why) = judge(script, worktree, &[])
    {
        return Some(why);
    }
    None
}

/// Whether a program given nothing to run runs what it reads.
fn runs_input(program: &str, args: &[String]) -> bool {
    let runs = SHELLS.contains(&program)
        || matches!(
            program,
            "node" | "python" | "python3" | "ruby" | "perl" | "php" | "deno" | "bun"
        );
    runs && args.iter().all(|word| word.starts_with('-'))
}

fn is_allowed(words: &[String], worktree: &Path, allowed: &[String]) -> bool {
    let starts_with = |rule: &str| {
        let mut words = words.iter();
        rule.split_whitespace()
            .all(|part| words.next().is_some_and(|word| word == part))
    };
    // Wherever it's listed, it stays in the issue's folder.
    if !words[1..].iter().all(|word| stays_inside(word, worktree)) {
        return false;
    }
    if allowed
        .iter()
        .any(|rule| !rule.trim().is_empty() && starts_with(rule))
    {
        return true;
    }
    ALWAYS.iter().any(|rule| starts_with(rule))
        && !words.iter().any(|word| {
            let flag = word.split('=').next().unwrap_or(word);
            NOT_ALWAYS.contains(&flag)
        })
}

/// Commands that show what's in files and folders, and can't change either.
const LOOKS: &[&str] = &["cat", "grep", "head", "ls", "rg", "tail", "wc"];

/// Whether a command does no more than look in an agent's own notes, and
/// maybe in the issue's folder.
fn only_looks_in(words: &[String], notes: &Path, worktree: &Path) -> bool {
    LOOKS.contains(&words[0].as_str())
        && words[1..].iter().all(|word| {
            stays_inside(word, worktree)
                || (Path::new(word).is_absolute() && is_within(notes, Path::new(word)))
        })
        && !words.iter().any(|word| {
            let flag = word.split('=').next().unwrap_or(word);
            NOT_ALWAYS.contains(&flag)
        })
}

/// Whether a word can't be a path out of the issue's folder. Values of flags
/// (`--out=/tmp/x`) count too.
fn stays_inside(word: &str, worktree: &Path) -> bool {
    let value = match word.split_once('=') {
        Some((_, value)) if word.starts_with('-') => value,
        _ => word,
    };
    if value == "/dev/null" {
        return true;
    }
    if value.starts_with('~') {
        return false;
    }
    let path = Path::new(value);
    let climbs = path
        .components()
        .any(|part| part == std::path::Component::ParentDir);
    !(path.is_absolute() || climbs) || is_within(worktree, path)
}

fn is_secret(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let name = lower.rsplit(['/', '=', ':']).next().unwrap_or(&lower);
    let env_file = (name == ".env" || name.starts_with(".env."))
        && !matches!(name, ".env.example" | ".env.sample" | ".env.template");
    env_file || SECRETS.iter().any(|secret| lower.contains(secret))
}

/// A program's name without its folder.
fn name_of(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// The script in `bash -lc "…"`.
fn shell_script(words: &[String]) -> Option<&str> {
    match words {
        [shell, flag, script]
            if SHELLS.contains(&name_of(shell))
                && matches!(flag.as_str(), "-c" | "-lc" | "-ic" | "-lic") =>
        {
            Some(script)
        }
        _ => None,
    }
}

/// A command as the programs it runs, each with its arguments. `None` when
/// there's more to it than Helm can read: substitutions, variables, files
/// written to, jobs in the background.
fn parts(command: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    let mut words: Vec<String> = Vec::new();
    // The word being read; `None` between words, as an empty one counts.
    let mut word: Option<String> = None;
    let mut joined = Joined::First;
    let mut chars = command.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            '\n' => {}
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => match chars.next()? {
                '\n' => {}
                c => word.get_or_insert_default().push(c),
            },
            '$' | '`' | '(' | ')' | '{' | '}' | '<' => return None,
            // A comment, or the last command again.
            '#' | '!' if word.is_none() => return None,
            '>' => {
                // `2>&1` and `>/dev/null` lose output; anything else writes.
                if word
                    .take()
                    .is_some_and(|fd| !matches!(fd.as_str(), "" | "1" | "2"))
                {
                    return None;
                }
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                let mut target = String::new();
                while chars.peek() == Some(&' ') {
                    chars.next();
                }
                while let Some(c) = chars.peek()
                    && !c.is_whitespace()
                    && !matches!(c, ';' | '|' | '>' | '<')
                    && !(*c == '&' && !target.is_empty())
                {
                    target.push(*c);
                    chars.next();
                }
                if !matches!(target.as_str(), "/dev/null" | "&1" | "&2") {
                    return None;
                }
            }
            ' ' | '\t' | '\r' => words.extend(word.take()),
            ';' | '\n' | '|' | '&' => {
                words.extend(word.take());
                let next = match (c, chars.peek()) {
                    ('&', Some('&')) | ('|', Some('|')) => {
                        chars.next();
                        Joined::Then
                    }
                    // `&>/dev/null`, a job in the background, or `|&`.
                    ('&', _) | ('|', Some('&')) => return None,
                    ('|', _) => Joined::Piped,
                    _ => Joined::Then,
                };
                if words.is_empty() {
                    // Blank lines are fine; `&& &&` isn't a command.
                    if !matches!(c, ';' | '\n') {
                        return None;
                    }
                    continue;
                }
                parts.push(Part {
                    joined,
                    words: std::mem::take(&mut words),
                });
                joined = next;
            }
            c if c.is_control() => return None,
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        parts.push(Part { joined, words });
    } else if joined != Joined::First && joined != Joined::Then {
        return None;
    }
    // `FOO=bar cmd` changes what cmd does.
    let assigns = |part: &Part| part.words[0].contains('=');
    (!parts.is_empty() && !parts.iter().any(assigns)).then_some(parts)
}

/// What an issue's agent asks to do.
pub struct Request<'a> {
    pub kind: ToolKind,
    /// The tool call's title, which names MCP tools.
    pub title: &'a str,
    /// The command it runs, when that's what it is.
    pub command: Option<&'a str>,
    /// Paths it touches, absolute.
    pub locations: &'a [std::path::PathBuf],
    pub worktree: &'a Path,
    /// The folder in which the agent keeps notes of its own about this
    /// project. It may read there.
    pub notes: Option<&'a Path>,
    pub allowed: &'a [String],
    /// What the human wants to be asked about each time.
    pub ask_me: &'a [String],
    /// Its issue was written by someone else, who may want to get at what
    /// the agent can see.
    pub untrusted: bool,
}

/// Decides about a request from an issue's agent.
pub fn decide(request: &Request<'_>) -> Verdict {
    let inside = |path: &std::path::PathBuf| is_within(request.worktree, path);
    let noted =
        |path: &std::path::PathBuf| request.notes.is_some_and(|notes| is_within(notes, path));
    if request.locations.iter().any(|path| is_secret_path(path)) {
        return Verdict::OnlyHuman("It touches credentials.".into());
    }
    match request.kind {
        ToolKind::Think => Verdict::Allow,
        ToolKind::Read | ToolKind::Search => {
            if request
                .locations
                .iter()
                .all(|path| inside(path) || is_dependency(path) || noted(path))
            {
                Verdict::Allow
            } else {
                Verdict::Ask("It reads outside the issue's folder.".into())
            }
        }
        ToolKind::Fetch if request.untrusted => {
            Verdict::Ask("It opens a web page, for an issue someone else may have written.".into())
        }
        ToolKind::Fetch => Verdict::Allow,
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => {
            if request.locations.is_empty() || !request.locations.iter().all(inside) {
                Verdict::Ask("It changes something outside the issue's folder.".into())
            } else if request.locations.iter().any(|path| sets_rules(path)) {
                Verdict::OnlyHuman("It changes what agents are allowed to do.".into())
            } else {
                Verdict::Allow
            }
        }
        ToolKind::Execute => match request.command {
            Some(command) => {
                match judge_with(command, request.worktree, request.notes, request.allowed) {
                    Verdict::OnlyHuman(why) => Verdict::OnlyHuman(why),
                    _ if is_named(command, request.ask_me) => {
                        Verdict::OnlyHuman("You want to be asked about this each time.".into())
                    }
                    verdict => verdict,
                }
            }
            // Codex calls every tool a command, Helm's own too.
            None if is_just_helm_tool(request.title) => Verdict::Allow,
            None => Verdict::OnlyHuman("It doesn't say what it would run.".into()),
        },
        ToolKind::Other if is_helm_tool(request.title) => Verdict::Allow,
        ToolKind::Other | ToolKind::SwitchMode => {
            Verdict::Ask("Helm doesn't know what it does.".into())
        }
    }
}

/// Whether a title is the name of one of Helm's tools and nothing else.
fn is_just_helm_tool(title: &str) -> bool {
    is_helm_tool(title) && is_bare_name(title)
}

/// Whether any of these is where credentials are kept.
pub fn touches_secrets(paths: &[std::path::PathBuf]) -> bool {
    paths.iter().any(|path| is_secret_path(path))
}

fn is_secret_path(path: &Path) -> bool {
    is_secret(&path.to_string_lossy())
}

/// Where the sources of dependencies are kept, which agents often read.
fn is_dependency(path: &Path) -> bool {
    let path = path.to_string_lossy();
    [
        "/.cargo/registry/",
        "/.cargo/git/",
        "/.rustup/toolchains/",
        "/go/pkg/mod/",
        "/node_modules/",
        "/site-packages/",
    ]
    .iter()
    .any(|place| path.contains(place))
}

/// Files that say what agents may do.
fn sets_rules(path: &Path) -> bool {
    path.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        matches!(part.as_ref(), ".claude" | ".codex" | ".mcp.json" | ".git")
    })
}
