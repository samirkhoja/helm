//! Completions in the thread composer: `/` at the start of a message for the
//! agent's slash commands, `@` anywhere for the project's files. A message's
//! `@` mentions of files that exist go to the agent as links beside the text.

use std::ops::Range;
use std::path::Path;

use helm_acp::FileLink;
use helm_core::SlashCommand;

use crate::command_palette::fuzzy_score;

/// The most files the `@` menu lists.
pub const MAX_FILES: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    /// `/name` at the start of the message.
    Command,
    /// `@path` anywhere.
    File,
}

/// The word at the caret, when it asks for completions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub kind: TriggerKind,
    /// The bytes a pick replaces: the `/` or `@` through the end of the word.
    pub range: Range<usize>,
    /// What's typed after the `/` or `@`, up to the caret.
    pub query: String,
}

/// What the word around byte `cursor` of `text` completes, if anything.
pub fn trigger_at(text: &str, cursor: usize) -> Option<Trigger> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let start = before
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let end = text[cursor..]
        .char_indices()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(text.len(), |(index, _)| cursor + index);
    let word = &text[start..cursor];
    let (kind, query) = if let Some(query) = word.strip_prefix('/') {
        // Only the message's first word is a command.
        if !text[..start].trim().is_empty() {
            return None;
        }
        (TriggerKind::Command, query)
    } else {
        let query = word.strip_prefix('@')?;
        // A quoted mention is already complete.
        if query.starts_with('"') {
            return None;
        }
        (TriggerKind::File, query)
    };
    Some(Trigger {
        kind,
        range: start..end,
        query: query.to_string(),
    })
}

/// The agent's commands that match `query`, best first; all of them, in the
/// agent's order, for an empty query.
pub fn matching_commands<'a>(commands: &'a [SlashCommand], query: &str) -> Vec<&'a SlashCommand> {
    let query_lower = query.to_lowercase();
    let mut scored: Vec<(i64, usize, &SlashCommand)> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            let mut score = fuzzy_score(query, &command.name)?;
            if command.name.to_lowercase().starts_with(&query_lower) {
                score += 100;
            }
            Some((score, index, command))
        })
        .collect();
    scored.sort_by(|(a, a_index, _), (b, b_index, _)| b.cmp(a).then(a_index.cmp(b_index)));
    scored.into_iter().map(|(_, _, command)| command).collect()
}

/// Up to `limit` of `files` that match `query`, best first. Ties go to the
/// shorter path, so an empty query lists files near the top of the project.
pub fn matching_files<'a>(files: &'a [String], query: &str, limit: usize) -> Vec<&'a str> {
    let mut scored: Vec<(i64, &String)> = files
        .iter()
        .filter_map(|path| fuzzy_score(query, path).map(|score| (score, path)))
        .collect();
    scored.sort_by(|(a, path_a), (b, path_b)| {
        b.cmp(a)
            .then(path_a.len().cmp(&path_b.len()))
            .then(path_a.cmp(path_b))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, path)| path.as_str())
        .collect()
}

/// How a file is mentioned in a message: `@path`, or `@"path"` when the path
/// has a space in it.
pub fn mention(path: &str) -> String {
    if path.chars().any(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// The edit that picks `pick` for `trigger` in `text`: the range to replace
/// and what goes there. The pick is followed by one space, so the caret
/// lands after it, ready for the next word.
pub fn completion_edit(text: &str, trigger: &Trigger, pick: &str) -> (Range<usize>, String) {
    let mut range = trigger.range.clone();
    if text[range.end..].starts_with(' ') {
        range.end += 1;
    }
    (range, format!("{pick} "))
}

/// The `@` mentions in `text`, as written: each `@` at the start of a word,
/// up to the next space or the closing quote of `@"…"`.
pub fn mentions(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut previous: Option<char> = None;
    for (index, ch) in text.char_indices() {
        let at_word_start = previous.is_none_or(char::is_whitespace);
        previous = Some(ch);
        if ch != '@' || !at_word_start {
            continue;
        }
        let rest = &text[index + 1..];
        let mention = if let Some(quoted) = rest.strip_prefix('"') {
            match quoted.find('"') {
                Some(close) => &quoted[..close],
                None => continue,
            }
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            &rest[..end]
        };
        if !mention.is_empty() {
            found.push(mention);
        }
    }
    found
}

/// Trailing characters that end a sentence rather than a path.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"', '`'];

/// The files in `root` that `text` mentions and that exist, each once, in
/// the order they're mentioned. A mention followed by punctuation (`@a.rs,`)
/// still finds its file; paths outside the project are ignored.
pub fn mentioned_files(root: &Path, text: &str) -> Vec<FileLink> {
    let mut links: Vec<FileLink> = Vec::new();
    for mention in mentions(text) {
        let mut candidate = mention;
        let found = loop {
            if let Some(link) = existing_file(root, candidate) {
                break Some(link);
            }
            let trimmed = candidate.strip_suffix(TRAILING);
            match trimmed {
                Some(trimmed) if !trimmed.is_empty() => candidate = trimmed,
                _ => break None,
            }
        };
        if let Some(link) = found
            && !links.iter().any(|known| known.path == link.path)
        {
            links.push(link);
        }
    }
    links
}

fn existing_file(root: &Path, relative: &str) -> Option<FileLink> {
    let path = helm_git::resolve_within(root, relative).ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let path = std::path::absolute(&path).unwrap_or(path);
    Some(FileLink {
        size: Some(metadata.len()),
        ..FileLink::new(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: format!("{name} things"),
            input_hint: None,
        }
    }

    #[test]
    fn a_slash_starts_a_command_only_at_the_start() {
        let trigger = trigger_at("/rev", 4).unwrap();
        assert_eq!(trigger.kind, TriggerKind::Command);
        assert_eq!(trigger.query, "rev");
        assert_eq!(trigger.range, 0..4);
        assert_eq!(trigger_at("/", 1).unwrap().query, "");
        assert_eq!(trigger_at("  /re", 5).unwrap().range, 2..5);
        // Mid-word, the whole word is replaced.
        assert_eq!(trigger_at("/review now", 3).unwrap().range, 0..7);
        assert_eq!(trigger_at("please /review", 14), None);
        assert_eq!(trigger_at("/review now", 11), None);
    }

    #[test]
    fn an_at_starts_a_mention_anywhere_at_a_word_start() {
        let trigger = trigger_at("look at @src/ma", 15).unwrap();
        assert_eq!(trigger.kind, TriggerKind::File);
        assert_eq!(trigger.query, "src/ma");
        assert_eq!(trigger.range, 8..15);
        assert_eq!(trigger_at("@", 1).unwrap().query, "");
        assert_eq!(trigger_at("line one\n@x", 11).unwrap().range, 9..11);
        assert_eq!(trigger_at("mail me@example.com", 19), None);
        assert_eq!(trigger_at("@\"a b.txt\"", 3), None);
        assert_eq!(trigger_at("@a ", 3), None);
        assert_eq!(trigger_at("héllo @é", "héllo @é".len()).unwrap().query, "é");
        assert_eq!(trigger_at("é", 1), None, "not a char boundary");
        assert_eq!(trigger_at("ab", 3), None, "past the end");
    }

    #[test]
    fn commands_match_by_prefix_first() {
        let commands = [
            command("compact"),
            command("review"),
            command("pr-comments"),
        ];
        let names = |query| -> Vec<&str> {
            matching_commands(&commands, query)
                .into_iter()
                .map(|command| command.name.as_str())
                .collect()
        };
        assert_eq!(names(""), ["compact", "review", "pr-comments"]);
        assert_eq!(names("re"), ["review", "pr-comments"]);
        assert_eq!(names("com"), ["compact", "pr-comments"]);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn files_match_fuzzily_and_shorter_paths_first() {
        let files: Vec<String> = [
            "crates/app/src/main.rs",
            "src/main.rs",
            "README.md",
            "docs/animation.md",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            matching_files(&files, "main", 10),
            ["src/main.rs", "crates/app/src/main.rs", "docs/animation.md"]
        );
        assert_eq!(matching_files(&files, "", 2), ["README.md", "src/main.rs"]);
        assert!(matching_files(&files, "xyz", 10).is_empty());
    }

    #[test]
    fn a_pick_replaces_the_word_and_adds_a_space() {
        let text = "see @src/ma please";
        let trigger = trigger_at(text, 11).unwrap();
        let (range, insert) = completion_edit(text, &trigger, &mention("src/main.rs"));
        assert_eq!((range.clone(), insert.as_str()), (4..12, "@src/main.rs "));
        let mut edited = text.to_string();
        edited.replace_range(range, &insert);
        assert_eq!(edited, "see @src/main.rs please");

        let trigger = trigger_at("/re", 3).unwrap();
        assert_eq!(
            completion_edit("/re", &trigger, "/review"),
            (0..3, "/review ".to_string())
        );
        assert_eq!(mention("my notes/a b.txt"), "@\"my notes/a b.txt\"");
    }

    #[test]
    fn mentions_are_words_that_start_with_an_at() {
        assert_eq!(
            mentions("compare @a.rs and @\"b c.txt\", not me@x.com or @\"open"),
            ["a.rs", "b c.txt"]
        );
        assert_eq!(
            mentions("@src/main.rs,\n@lib.rs"),
            ["src/main.rs,", "lib.rs"]
        );
        assert!(mentions("@ alone").is_empty());
    }

    #[test]
    fn mentioned_files_that_exist_are_linked_once() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.path().join("a b.txt"), "x").unwrap();
        let text = "fix @src/main.rs, see @\"a b.txt\" and @src/main.rs again; \
                    not @missing.rs, @src (a folder) or @../outside.txt";
        let links = mentioned_files(root.path(), text);
        let names: Vec<_> = links
            .iter()
            .map(|link| link.path.strip_prefix(root.path()).unwrap().to_path_buf())
            .collect();
        assert_eq!(names, [Path::new("src/main.rs"), Path::new("a b.txt")]);
        assert_eq!(links[0].size, Some(13));
        assert!(links.iter().all(|link| link.path.is_absolute()));
    }
}
