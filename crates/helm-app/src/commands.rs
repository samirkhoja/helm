//! The commands an agent shows: what a code block in its message offers to
//! copy and to run in a terminal.
//!
//! An agent's text isn't trusted. Nothing here runs anything; it decides
//! what the Run button may send, so that it's what the human sees and nothing
//! else. See `TerminalView::run` for how it gets there.

use std::collections::VecDeque;
use std::ops::Range;

use helm_core::ToolCall;

/// The languages whose blocks are commands for a shell.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "shell", "console"];
/// Commands and their output, so only lines after a prompt are commands.
const SESSION: &str = "console";
const PROMPT: &str = "$ ";
/// What a shell shows before the further lines of a command.
const MORE: &str = "> ";

const HIDDEN: &str =
    "This has characters you can't see, so Helm won't run it. Copy leaves them out.";
const NO_PROMPT: &str = "No line starts with “$ ”, so Helm can't tell commands from their output.";
const UNCLEAR: &str = "Helm can't tell where a command ends and its output starts.";
pub const CUT_OFF: &str = "The agent stopped before finishing this.";

/// What a code block offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// What Copy puts on the clipboard: the commands Run would run, when
    /// there are any, else the block's text.
    pub copy: String,
    pub run: Run,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// It isn't a command.
    No,
    /// It's one Helm won't run, and why.
    Refused(&'static str),
    Command {
        text: String,
        /// The block shows more than the command: prompts, or output.
        partly: bool,
    },
}

/// What the block of `code` fenced as `lang` offers.
pub fn read(lang: Option<&str>, code: &str) -> Block {
    let code = code.replace("\r\n", "\n");
    let lang = lang.unwrap_or_default().to_ascii_lowercase();
    if !SHELLS.contains(&lang.as_str()) {
        return Block {
            // Other text may need its joiners and marks (Persian, say).
            copy: code
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect(),
            run: Run::No,
        };
    }

    let seen = visible(&code);
    let shown = seen.trim_matches('\n').to_string();
    let first = shown.lines().find(|line| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with('#')
    });
    // Only `$ ` at the start of the first command is clearly a prompt: no
    // command starts that way, but a heredoc's text further down can.
    let session = lang == SESSION || first.is_some_and(|line| line.starts_with(PROMPT));
    let (copy, run) = if session {
        match session_commands(&shown) {
            Some(commands) if commands.is_empty() => (shown, Run::Refused(NO_PROMPT)),
            Some(commands) => {
                let text = commands.join("\n");
                (text.clone(), Run::Command { text, partly: true })
            }
            None => (shown, Run::Refused(UNCLEAR)),
        }
    } else if first.is_none() {
        // Nothing but comments.
        (shown, Run::No)
    } else {
        let text = shown.clone();
        (
            shown,
            Run::Command {
                text,
                partly: false,
            },
        )
    };
    let run = match run {
        Run::Command { .. } if seen != code => Run::Refused(HIDDEN),
        run => run,
    };
    Block { copy, run }
}

/// Whether the fenced block at `span` of a message is whole: its closing
/// fence is there and, while the message is still `streaming`, can't turn out
/// to be something else.
pub fn is_whole(message: &str, span: Range<usize>, streaming: bool) -> bool {
    let (Some(block), Some(rest)) = (message.get(span.clone()), message.get(span.end..)) else {
        return false;
    };
    let Some((opening, body)) = block.trim_start().split_once('\n') else {
        return false;
    };
    let Some(mark) = opening.chars().next().filter(|c| matches!(c, '`' | '~')) else {
        return false;
    };
    let length = opening.chars().take_while(|c| *c == mark).count();
    // In a list or a quote, the fence comes after an indent or `>`.
    let closing = body.rsplit('\n').next().unwrap_or(body);
    let closing = closing.trim_start_matches([' ', '\t', '>']).trim_end();
    if closing.chars().count() < length || !closing.chars().all(|c| c == mark) {
        return false;
    }
    // "```" may be the start of "```bash" until its line has ended.
    !streaming || rest.trim_start_matches([' ', '\t', '\r']).starts_with('\n')
}

/// The command a tool call ran, as its agent put it.
pub fn of_tool(call: &ToolCall) -> Option<String> {
    let command = call.raw_input.as_ref()?.get("command")?;
    let command = match command {
        serde_json::Value::String(command) => command.as_str(),
        // Codex: `["bash", "-lc", "npm test"]`.
        serde_json::Value::Array(words) => match words.as_slice() {
            [_, flag, script] if matches!(flag.as_str(), Some("-c" | "-lc")) => script.as_str()?,
            _ => return None,
        },
        _ => return None,
    };
    let command = visible(&command.replace("\r\n", "\n"));
    let command = command.trim_matches('\n');
    (!command.trim().is_empty()).then(|| command.to_string())
}

/// The commands in a transcript of a shell: the lines after a `$ ` prompt,
/// each with the lines that belong to it. `None` when one doesn't end.
fn session_commands(session: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = session.lines().collect();
    let mut commands = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let command = lines[at].strip_prefix(PROMPT);
        at += 1;
        if let Some(command) = command.filter(|command| !command.trim().is_empty()) {
            let rest = &lines[at..];
            let (command, used) = whole_command(command, rest, true)
                .or_else(|| whole_command(command, rest, false))?;
            commands.push(command);
            at += used;
        }
    }
    Some(commands)
}

/// `first` with as many of the lines after it as it takes to end the command,
/// and how many those are. With `prompts`, each of them has a `> ` prompt.
fn whole_command(first: &str, rest: &[&str], prompts: bool) -> Option<(String, usize)> {
    let mut command = first.to_string();
    let mut syntax = Syntax::default();
    syntax.line(first);
    let mut used = 0;
    while syntax.open() {
        let line = *rest.get(used)?;
        let line = match prompts {
            true if line == MORE.trim_end() => "",
            true => line.strip_prefix(MORE)?,
            false => line,
        };
        syntax.line(line);
        command.push('\n');
        command.push_str(line);
        used += 1;
    }
    Some((command, used))
}

/// Whether a shell given `command` would wait for more of it.
pub fn is_unfinished(command: &str) -> bool {
    let mut syntax = Syntax::default();
    for line in command.lines() {
        syntax.line(line);
    }
    syntax.open()
}

/// Enough of a shell's syntax to know whether a command goes on to the next
/// line: open quotes, brackets, heredocs, `if … fi` and the like, and a
/// trailing `\`, `|` or `&&`.
#[derive(Default)]
struct Syntax {
    quote: Option<char>,
    backtick: bool,
    brackets: usize,
    /// `if`, loops, `case` and `{` not yet ended.
    blocks: usize,
    operator: bool,
    continued: bool,
    /// The next word is a command, so it may be `if` or `done`.
    command_next: bool,
    /// The words that end the heredocs still open, and whether tabs may come
    /// before them (`<<-`).
    heredocs: VecDeque<(String, bool)>,
}

impl Syntax {
    fn open(&self) -> bool {
        self.quote.is_some()
            || self.backtick
            || self.brackets > 0
            || self.blocks > 0
            || self.operator
            || self.continued
            || !self.heredocs.is_empty()
    }

    fn line(&mut self, line: &str) {
        let inside = self.quote.is_some() || self.continued;
        if !inside && let Some((end, tabs)) = self.heredocs.front() {
            let text = if *tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if text == end {
                self.heredocs.pop_front();
            }
            return;
        }
        if !inside {
            self.command_next = true;
        }
        self.continued = false;

        let mut word = String::new();
        let mut quoted = self.quote.is_some();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if let Some(quote) = self.quote {
                if c == quote {
                    self.quote = None;
                } else if c == '\\' && quote == '"' {
                    chars.next();
                }
                continue;
            }
            match c {
                '\\' => {
                    quoted = true;
                    self.continued = chars.next().is_none();
                }
                '\'' | '"' => {
                    quoted = true;
                    self.quote = Some(c);
                }
                '`' => {
                    quoted = true;
                    self.backtick = !self.backtick;
                }
                '#' if word.is_empty() && !quoted => break,
                '<' if chars.peek() == Some(&'<') => {
                    chars.next();
                    self.word(&mut word, &mut quoted);
                    if chars.peek() == Some(&'<') {
                        // `<<<`: a string, not a heredoc.
                        chars.next();
                        continue;
                    }
                    let tabs = chars.next_if_eq(&'-').is_some();
                    while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
                    let mut end = String::new();
                    while let Some(c) =
                        chars.next_if(|c| !c.is_whitespace() && !";&|<>()".contains(*c))
                    {
                        if !matches!(c, '\'' | '"' | '\\') {
                            end.push(c);
                        }
                    }
                    // `$((1 << 2))` is arithmetic.
                    if end.starts_with(|c: char| !c.is_ascii_digit()) {
                        self.heredocs.push_back((end, tabs));
                    }
                }
                '(' => {
                    word.clear();
                    self.brackets += 1;
                    self.command_next = true;
                }
                ')' => {
                    self.word(&mut word, &mut quoted);
                    // Without its bracket, it ends a pattern of a `case`.
                    self.command_next = self.brackets == 0;
                    self.brackets = self.brackets.saturating_sub(1);
                }
                ';' | '|' | '&' => {
                    self.word(&mut word, &mut quoted);
                    self.command_next = true;
                    self.operator |= c == '|' || (c == '&' && chars.next_if_eq(&'&').is_some());
                }
                c if c.is_whitespace() => self.word(&mut word, &mut quoted),
                c => word.push(c),
            }
        }
        self.word(&mut word, &mut quoted);
    }

    /// Takes in the word just read.
    fn word(&mut self, word: &mut String, quoted: &mut bool) {
        let word = std::mem::take(word);
        let quoted = std::mem::take(quoted);
        if word.is_empty() && !quoted {
            return;
        }
        self.operator = false;
        let command = std::mem::take(&mut self.command_next) && !quoted;
        match word.as_str() {
            "{" if !quoted => {
                self.blocks += 1;
                self.command_next = true;
            }
            "if" | "while" | "until" if command => {
                self.blocks += 1;
                self.command_next = true;
            }
            "for" | "select" | "case" if command => self.blocks += 1,
            "do" | "then" | "else" | "elif" | "!" | "time" if command => self.command_next = true,
            "done" | "fi" | "esac" | "}" if command => self.blocks = self.blocks.saturating_sub(1),
            _ => {}
        }
    }
}

/// `text` as it shows: without the characters that don't, and with plain
/// spaces for the ones that only look like it.
fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut before = None;
    while let Some(c) = chars.next() {
        if !is_unseen(before, c, chars.peek().copied()) {
            shown.push(c);
        } else if !c.is_control() && (c.is_whitespace() || c == '\u{2800}') {
            shown.push(' ');
        }
        before = Some(c);
    }
    shown
}

/// Whether `c` shows as nothing, or as a space it isn't. The marks that make
/// up an emoji are fine where they do.
fn is_unseen(before: Option<char>, c: char, after: Option<char>) -> bool {
    const INVISIBLE: &[std::ops::RangeInclusive<char>] = &[
        '\u{ad}'..='\u{ad}',
        '\u{34f}'..='\u{34f}',
        '\u{61c}'..='\u{61c}',
        '\u{115f}'..='\u{1160}',
        '\u{17b4}'..='\u{17b5}',
        '\u{180b}'..='\u{180f}',
        // Zero-width spaces and joiners, and the marks that reorder text.
        '\u{200b}'..='\u{200f}',
        '\u{202a}'..='\u{202e}',
        '\u{2060}'..='\u{206f}',
        '\u{2800}'..='\u{2800}',
        '\u{3164}'..='\u{3164}',
        '\u{fe00}'..='\u{fe0f}',
        '\u{feff}'..='\u{feff}',
        '\u{ffa0}'..='\u{ffa0}',
        '\u{fff0}'..='\u{fffb}',
        '\u{1bca0}'..='\u{1bca3}',
        '\u{1d173}'..='\u{1d17a}',
        '\u{e0000}'..='\u{e0fff}',
    ];
    match c {
        ' ' | '\n' | '\t' => false,
        '\u{fe0f}' if before.is_some_and(is_pictograph) => false,
        // A keycap, like 1️⃣.
        '\u{fe0f}' if after == Some('\u{20e3}') => false,
        '\u{200d}'
            if before.is_some_and(|c| is_pictograph(c) || c == '\u{fe0f}')
                && after.is_some_and(is_pictograph) =>
        {
            false
        }
        _ => {
            c.is_control() || c.is_whitespace() || INVISIBLE.iter().any(|range| range.contains(&c))
        }
    }
}

fn is_pictograph(c: char) -> bool {
    matches!(c,
        '\u{a9}' | '\u{ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2190}'..='\u{27ff}' | '\u{2900}'..='\u{2bff}' | '\u{3030}' | '\u{303d}'
        | '\u{3297}' | '\u{3299}' | '\u{1f000}'..='\u{1faff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(lang: &str, code: &str) -> String {
        match read(Some(lang), code) {
            Block {
                copy,
                run: Run::Command { text, .. },
            } => {
                assert_eq!(copy, text, "Copy gives what Run runs");
                text
            }
            block => panic!("not runnable: {block:?}"),
        }
    }

    fn refused(lang: &str, code: &str) -> &'static str {
        match read(Some(lang), code).run {
            Run::Refused(why) => why,
            run => panic!("not refused: {run:?}"),
        }
    }

    #[test]
    fn only_shell_blocks_run() {
        for lang in ["bash", "sh", "zsh", "shell", "Bash"] {
            assert_eq!(command(lang, "npm install"), "npm install");
        }
        for lang in [None, Some(""), Some("rust"), Some("json"), Some("text")] {
            let block = read(lang, "npm install\n");
            assert_eq!(block.run, Run::No, "{lang:?}");
            assert_eq!(block.copy, "npm install\n");
        }
        // Nothing to run.
        assert_eq!(read(Some("bash"), "").run, Run::No);
        assert_eq!(read(Some("bash"), "\n# Later\n").run, Run::No);
    }

    #[test]
    fn several_lines_stay_one_command() {
        let heredoc = "cat > run.sh <<'EOF'\n#!/bin/bash\n$ not a prompt\n\techo \"$1\"\n\nEOF";
        let continued = "docker run \\\n  --rm \\\n  -it alpine";
        let several = "# Build it\nnpm ci\nnpm run build && npm test";
        for code in [heredoc, continued, several] {
            assert_eq!(command("bash", &format!("\n{code}\n")), code);
        }
        assert_eq!(command("bash", "a\r\nb\r\n"), "a\nb");
    }

    #[test]
    fn a_leading_prompt_goes_and_so_does_output() {
        assert_eq!(command("bash", "$ npm install"), "npm install");
        assert_eq!(
            command(
                "sh",
                "# See what changed\n$ git status\nOn branch main\n$ git diff"
            ),
            "git status\ngit diff"
        );
        // A dollar that isn't a prompt.
        for code in ["$HOME/bin/tool", "$(which node) -v", "echo $ 5", "a\n$ b"] {
            assert_eq!(command("bash", code), code);
        }
    }

    #[test]
    fn a_console_block_runs_only_what_follows_a_prompt() {
        assert_eq!(
            command(
                "console",
                "$ npm run build\n\n> app@1.0.0 build\n> tsc\n\n$ ls\ndist"
            ),
            "npm run build\nls"
        );
        assert_eq!(refused("console", "Hello, world!"), NO_PROMPT);
        assert_eq!(refused("console", "$ \n"), NO_PROMPT);
        // Copy still has what's shown.
        assert_eq!(read(Some("console"), "Hello\n").copy, "Hello");
    }

    #[test]
    fn a_console_command_takes_the_lines_that_belong_to_it() {
        // With the shell's own `> ` prompts, or without.
        assert_eq!(
            command(
                "console",
                "$ cat <<EOF > a.txt\n> one\n>\n> EOF\n$ cat a.txt\none"
            ),
            "cat <<EOF > a.txt\none\n\nEOF\ncat a.txt"
        );
        assert_eq!(
            command("console", "$ cat <<EOF > a.md\n> a quote\nEOF\ndone"),
            "cat <<EOF > a.md\n> a quote\nEOF"
        );
        assert_eq!(
            command("console", "$ curl \\\n    -s example.com\nhello"),
            "curl \\\n    -s example.com"
        );
        assert_eq!(
            command("console", "$ for i in 1 2; do\n>   echo $i\n> done\n1\n2"),
            "for i in 1 2; do\n  echo $i\ndone"
        );
        assert_eq!(
            command("console", "$ echo 'one\ntwo'\none\ntwo"),
            "echo 'one\ntwo'"
        );
        // It never ends, so the output can't be told from the command.
        assert_eq!(refused("console", "$ echo it's here\nits here"), UNCLEAR);
        assert_eq!(refused("console", "$ cat <<EOF\nhello"), UNCLEAR);
    }

    #[test]
    fn knows_when_a_command_goes_on() {
        for whole in [
            "echo done",
            "echo if only",
            "ls | wc -l",
            "sleep 1 &",
            "echo \"it's\" # it's",
            "echo a\\ b 2>&1",
            "echo $((1 << 2)) $(date)",
            "grep x <<< 'y'",
            "if true; then echo a; fi",
            "for f in *; do echo $f; done",
            "while read -r l; do echo $l; done < f | sort",
            "case $x in\n  a|b) echo 1 ;;\n  *) echo 2 ;;\nesac",
            "f() {\n  echo hi\n}\nf",
            "cat <<-A <<'B'\n\tone\n\tA\ntwo\nB",
            "awk '{ print $1 }' f",
            "find . -name '*.rs' -exec wc {} \\;",
        ] {
            assert!(!is_unfinished(whole), "{whole}");
        }
        for unfinished in [
            "echo \\",
            "echo 'one",
            "echo \"it's",
            "echo `date",
            "echo $(date",
            "npm ci &&",
            "npm ci ||",
            "ls |",
            "if true; then",
            "for f in *; do\n  echo $f",
            "f() {",
            "case $x in\n  a) echo 1 ;;",
            "cat <<EOF\none",
        ] {
            assert!(is_unfinished(unfinished), "{unfinished}");
        }
    }

    #[test]
    fn hidden_characters_never_run() {
        for (code, copied) in [
            // Escape sequences, among them the end of a paste.
            ("ls\u{1b}[201~\nrm x", "ls[201~\nrm x"),
            ("ls\u{9b}2K", "ls2K"),
            ("ls\rrm x", "lsrm x"),
            ("ls\u{8}\u{7f}", "ls"),
            ("ls\u{3}", "ls"),
            // Zero-width, reordering, tags, and spaces that aren't.
            ("ls \u{200b}x", "ls x"),
            ("ls \u{202e}x", "ls x"),
            ("ls \u{2066}x\u{2069}", "ls x"),
            ("ls\u{e0072}\u{e006d}", "ls"),
            ("ls\u{a0}x", "ls x"),
            ("ls\u{3000}x", "ls x"),
            ("\u{feff}ls", "ls"),
            // Emoji marks where there's no emoji.
            ("ls\u{fe0f}", "ls"),
            ("l\u{200d}s", "ls"),
        ] {
            let block = read(Some("bash"), code);
            assert_eq!(block.run, Run::Refused(HIDDEN), "{code:?}");
            assert_eq!(block.copy, copied, "{code:?}");
        }
        // In a session's output too: what's shown isn't what's there.
        assert_eq!(refused("console", "$ ls\na\u{200b}b"), HIDDEN);
        // What shows is fine.
        for code in [
            "git commit -m '⚠️ fix 👩‍💻 1️⃣ ❤️‍🔥'",
            "echo 'né à Zürich' '日本語' 'приве́т'",
            "printf 'a\tb'",
        ] {
            assert_eq!(command("bash", code), code);
        }
        // Other languages keep what they need, but no control characters.
        let block = read(Some("js"), "'می\u{200c}خواهم'\u{1b}[31m");
        assert_eq!(block.copy, "'می\u{200c}خواهم'[31m");
    }

    #[test]
    fn a_block_is_whole_once_its_fence_closes() {
        let whole = |message: &str, streaming| {
            let start = message.find(['`', '~']).unwrap();
            let end = message.trim_end().len();
            is_whole(message, start..end, streaming)
        };
        assert!(whole("Run:\n```bash\nls\n```\n", true));
        assert!(whole("~~~~sh\nls\n~~~~  \n", true));
        assert!(whole("- Run:\n  ```sh\n  ls\n  ```\n", true));
        assert!(whole("> ```sh\n> ls\n> ```\n", true));
        // Still open.
        for open in [
            "```bash",
            "```bash\n",
            "```bash\nrm -rf ./",
            "```bash\nls\n``",
        ] {
            assert!(!whole(open, true), "{open}");
            assert!(!whole(open, false), "{open}");
        }
        // A shorter fence, or another kind, is text.
        assert!(!whole("````md\n```\n", false));
        assert!(!whole("```md\n~~~\n", false));
        // The fence may still become "```js".
        assert!(!whole("```bash\nls\n```", true));
        assert!(whole("```bash\nls\n```", false));
        // A span the message doesn't have.
        assert!(!is_whole("```", 0..9, false));
    }

    #[test]
    fn finds_the_command_of_a_tool_call() {
        let call = |input: serde_json::Value| ToolCall {
            raw_input: Some(input),
            ..ToolCall::from_patch(&Default::default())
        };
        let of = |input| of_tool(&call(input));
        assert_eq!(
            of(serde_json::json!({ "command": "npm test\n", "description": "Test" })).as_deref(),
            Some("npm test")
        );
        assert_eq!(
            of(serde_json::json!({ "command": ["/bin/zsh", "-lc", "npm\u{200b} test"] }))
                .as_deref(),
            Some("npm test")
        );
        assert_eq!(of(serde_json::json!({ "command": ["npm", "test"] })), None);
        assert_eq!(of(serde_json::json!({ "path": "a.rs" })), None);
        assert_eq!(of(serde_json::json!({ "command": "" })), None);
    }
}
