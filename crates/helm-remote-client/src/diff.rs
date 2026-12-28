//! Diffs as lines to draw: of a tool call's change, and from git's patches.

use similar::{ChangeTag, TextDiff};

/// Unchanged lines kept around each change.
const CONTEXT: usize = 3;
/// Lines drawn of one diff.
const MAX_LINES: usize = 3000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LineKind {
    /// Where the lines after it are.
    Hunk,
    Context,
    Added,
    Removed,
    /// Something about the file, such as that it's binary.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Its number in the file before, and after.
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

impl DiffLine {
    fn note(kind: LineKind, text: &str) -> Self {
        Self {
            kind,
            old: None,
            new: None,
            text: text.into(),
        }
    }
}

fn cut(lines: &mut Vec<DiffLine>) {
    if lines.len() > MAX_LINES {
        let more = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        lines.push(DiffLine::note(
            LineKind::Note,
            &format!("{more} more lines are on your computer"),
        ));
    }
}

/// A file change an agent made or wants to make.
pub(crate) fn change_lines(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for group in diff.grouped_ops(CONTEXT) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let (old, new) = (first.old_range().start, first.new_range().start);
        let whole = group.len() == 1
            && last.old_range().end == diff.old_slices().len()
            && last.new_range().end == diff.new_slices().len()
            && (old, new) == (0, 0);
        if !whole {
            lines.push(DiffLine::note(LineKind::Hunk, &format!("Line {}", new + 1)));
        }
        for op in &group {
            for change in diff.iter_changes(op) {
                lines.push(DiffLine {
                    kind: match change.tag() {
                        ChangeTag::Equal => LineKind::Context,
                        ChangeTag::Delete => LineKind::Removed,
                        ChangeTag::Insert => LineKind::Added,
                    },
                    old: change.old_index().map(|index| index as u32 + 1),
                    new: change.new_index().map(|index| index as u32 + 1),
                    text: change.value().trim_end_matches(['\n', '\r']).into(),
                });
            }
        }
    }
    cut(&mut lines);
    lines
}

/// A patch as git prints it, without the header that repeats the file's name.
pub(crate) fn patch_lines(patch: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    // The next old and new line; none before the first hunk.
    let mut at: Option<(u32, u32)> = None;
    for line in patch.lines() {
        if let Some((old, new)) = hunk_start(line) {
            at = Some((old, new));
            lines.push(DiffLine::note(
                LineKind::Hunk,
                &format!("Line {}", new.max(1)),
            ));
            continue;
        }
        let Some((old, new)) = &mut at else {
            let worth_saying = [
                "Binary files",
                "new file",
                "deleted file",
                "rename ",
                "old mode",
                "new mode",
            ]
            .iter()
            .any(|start| line.starts_with(start));
            if worth_saying {
                lines.push(DiffLine::note(LineKind::Note, line));
            }
            continue;
        };
        let (kind, text) = match line.split_at_checked(1) {
            Some(("+", text)) => (LineKind::Added, text),
            Some(("-", text)) => (LineKind::Removed, text),
            Some((" ", text)) => (LineKind::Context, text),
            None => (LineKind::Context, ""),
            // "\ No newline at end of file", and the mark of a cut patch.
            Some(_) => {
                lines.push(DiffLine::note(
                    LineKind::Note,
                    line.trim_start_matches("\\ "),
                ));
                continue;
            }
        };
        let take = |counts: bool, next: &mut u32| {
            counts.then(|| {
                *next += 1;
                *next - 1
            })
        };
        lines.push(DiffLine {
            old: take(kind != LineKind::Added, old),
            new: take(kind != LineKind::Removed, new),
            kind,
            text: text.into(),
        });
    }
    cut(&mut lines);
    lines
}

/// Where a hunk starts: `@@ -old,n +new,n @@`.
fn hunk_start(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.strip_prefix("@@ -")?.split(' ');
    let first = |range: &str| range.split(',').next()?.parse().ok();
    let old = first(parts.next()?)?;
    let new = first(parts.next()?.strip_prefix('+')?)?;
    Some((old, new))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(lines: &[DiffLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let mark = match line.kind {
                    LineKind::Hunk => "@",
                    LineKind::Context => " ",
                    LineKind::Added => "+",
                    LineKind::Removed => "-",
                    LineKind::Note => "!",
                };
                let number = |n: Option<u32>| n.map_or("_".into(), |n| n.to_string());
                format!(
                    "{mark}{}/{} {}",
                    number(line.old),
                    number(line.new),
                    line.text
                )
            })
            .collect()
    }

    #[test]
    fn a_change_shows_what_is_around_it() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 10\n", "line ten\n");
        assert_eq!(
            short(&change_lines(&old, &new)),
            [
                "@_/_ Line 7",
                " 7/7 line 7",
                " 8/8 line 8",
                " 9/9 line 9",
                "-10/_ line 10",
                "+_/10 line ten",
                " 11/11 line 11",
                " 12/12 line 12",
                " 13/13 line 13",
            ]
        );
        assert_eq!(short(&change_lines("", "a\nb\n")), ["+_/1 a", "+_/2 b"]);
        assert!(change_lines("a\n", "a\n").is_empty());
    }

    #[test]
    fn a_patch_from_git_reads() {
        let patch = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n\
                     @@ -3,3 +3,3 @@ fn main() {\n a\n--- b\n+++ c\n d\n\
                     \\ No newline at end of file\n";
        assert_eq!(
            short(&patch_lines(patch)),
            [
                "@_/_ Line 3",
                " 3/3 a",
                "-4/_ -- b",
                "+_/4 ++ c",
                " 5/5 d",
                "!_/_ No newline at end of file",
            ]
        );
        assert_eq!(
            short(&patch_lines(
                "diff --git a/x b/x\nnew file mode 100644\nBinary files /dev/null and b/x differ\n"
            )),
            [
                "!_/_ new file mode 100644",
                "!_/_ Binary files /dev/null and b/x differ"
            ]
        );
    }

    #[test]
    fn a_change_of_permissions_says_both() {
        let patch = "diff --git a/x b/x\nold mode 100644\nnew mode 100755\n";
        assert_eq!(
            short(&patch_lines(patch)),
            ["!_/_ old mode 100644", "!_/_ new mode 100755"]
        );
    }

    #[test]
    fn a_huge_diff_is_cut() {
        let new = "x\n".repeat(MAX_LINES + 5);
        let lines = change_lines("", &new);
        assert_eq!(lines.len(), MAX_LINES + 1);
        assert_eq!(
            lines.last().unwrap().text,
            "5 more lines are on your computer"
        );
    }
}
