//! Parsing `git status --porcelain=v2 --branch -z` and `--numstat -z`.

use crate::{Error, Result};

/// What happened to a file on one side (index or working tree).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

impl Change {
    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            b'M' => Change::Modified,
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' => Change::Renamed,
            b'C' => Change::Copied,
            b'T' => Change::TypeChanged,
            _ => return None,
        })
    }

    /// One letter, as git shows it.
    pub fn letter(self) -> char {
        match self {
            Change::Modified => 'M',
            Change::Added => 'A',
            Change::Deleted => 'D',
            Change::Renamed => 'R',
            Change::Copied => 'C',
            Change::TypeChanged => 'T',
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    /// The old path of a rename or copy.
    pub orig_path: Option<String>,
    /// The staged change, if any.
    pub index: Option<Change>,
    /// The unstaged change, if any.
    pub worktree: Option<Change>,
    pub untracked: bool,
    pub conflicted: bool,
    /// Lines added and removed, per side; `None` for binary files.
    pub staged_lines: Option<(u64, u64)>,
    pub unstaged_lines: Option<(u64, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<FileChange>,
}

impl Status {
    pub fn staged(&self) -> impl Iterator<Item = &FileChange> {
        self.files
            .iter()
            .filter(|file| file.index.is_some() && !file.conflicted)
    }

    pub fn unstaged(&self) -> impl Iterator<Item = &FileChange> {
        self.files
            .iter()
            .filter(|file| file.worktree.is_some() && !file.conflicted)
    }

    pub fn untracked(&self) -> impl Iterator<Item = &FileChange> {
        self.files.iter().filter(|file| file.untracked)
    }

    pub fn conflicted(&self) -> impl Iterator<Item = &FileChange> {
        self.files.iter().filter(|file| file.conflicted)
    }

    pub fn is_clean(&self) -> bool {
        self.files.is_empty()
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let mut status = Status::default();
        let mut records = bytes.split(|byte| *byte == 0).filter(|r| !r.is_empty());
        while let Some(record) = records.next() {
            let line = String::from_utf8_lossy(record);
            let bad = || Error::Git(format!("unexpected git status line: {line}"));
            match record[0] {
                b'#' => {
                    let mut parts = line.splitn(3, ' ');
                    let (_, key, value) = (parts.next(), parts.next(), parts.next().unwrap_or(""));
                    match key {
                        Some("branch.head") if value != "(detached)" => {
                            status.branch = Some(value.to_string())
                        }
                        Some("branch.upstream") => status.upstream = Some(value.to_string()),
                        Some("branch.ab") => {
                            for part in value.split(' ') {
                                if let Some(n) = part.strip_prefix('+') {
                                    status.ahead = n.parse().unwrap_or(0);
                                } else if let Some(n) = part.strip_prefix('-') {
                                    status.behind = n.parse().unwrap_or(0);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                b'1' => {
                    // 1 XY sub mH mI mW hH hI path
                    let fields: Vec<&str> = line.splitn(9, ' ').collect();
                    let [_, xy, .., path] = fields.as_slice() else {
                        return Err(bad());
                    };
                    status.files.push(entry(xy, path, None, false)?);
                }
                b'2' => {
                    // 2 XY sub mH mI mW hH hI Xscore path, then the original path.
                    let fields: Vec<&str> = line.splitn(10, ' ').collect();
                    let [_, xy, .., path] = fields.as_slice() else {
                        return Err(bad());
                    };
                    let orig = records
                        .next()
                        .map(|orig| String::from_utf8_lossy(orig).into_owned());
                    status.files.push(entry(xy, path, orig, false)?);
                }
                b'u' => {
                    // u XY sub m1 m2 m3 mW h1 h2 h3 path
                    let fields: Vec<&str> = line.splitn(11, ' ').collect();
                    let [_, xy, .., path] = fields.as_slice() else {
                        return Err(bad());
                    };
                    status.files.push(entry(xy, path, None, true)?);
                }
                b'?' => {
                    let path = line.get(2..).ok_or_else(bad)?.to_string();
                    status.files.push(FileChange {
                        path,
                        orig_path: None,
                        index: None,
                        worktree: None,
                        untracked: true,
                        conflicted: false,
                        staged_lines: None,
                        unstaged_lines: None,
                    });
                }
                // Ignored files and anything new.
                _ => {}
            }
        }
        Ok(status)
    }

    /// The files in `git diff --name-status -z` output, as staged changes.
    pub(crate) fn parse_names(bytes: &[u8]) -> Result<Self> {
        let mut status = Status::default();
        let mut records = bytes
            .split(|byte| *byte == 0)
            .map(|record| String::from_utf8_lossy(record).into_owned());
        while let Some(code) = records.next().filter(|code| !code.is_empty()) {
            let change = Change::from_code(code.as_bytes()[0])
                .ok_or_else(|| Error::Git(format!("unexpected change {code}")))?;
            let mut path = || {
                records
                    .next()
                    .ok_or_else(|| Error::Git(format!("{code} without a file")))
            };
            // The old path comes first.
            let orig_path = matches!(change, Change::Renamed | Change::Copied)
                .then(&mut path)
                .transpose()?;
            status.files.push(FileChange {
                path: path()?,
                orig_path,
                index: Some(change),
                worktree: None,
                untracked: false,
                conflicted: false,
                staged_lines: None,
                unstaged_lines: None,
            });
        }
        Ok(status)
    }

    /// Adds line counts from `git diff --numstat -z` output.
    pub(crate) fn apply_numstat(&mut self, bytes: &[u8], staged: bool) {
        let mut records = bytes.split(|byte| *byte == 0);
        while let Some(record) = records.next() {
            if record.is_empty() {
                continue;
            }
            let text = String::from_utf8_lossy(record);
            let mut parts = text.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            // A rename is "added\tremoved\t" followed by the old and new paths.
            let path = if path.is_empty() {
                let _old = records.next();
                match records.next() {
                    Some(new) => String::from_utf8_lossy(new).into_owned(),
                    None => continue,
                }
            } else {
                path.to_string()
            };
            let lines = match (added.parse(), removed.parse()) {
                (Ok(added), Ok(removed)) => Some((added, removed)),
                // Binary files show "-".
                _ => None,
            };
            if let Some(file) = self.files.iter_mut().find(|file| file.path == path) {
                if staged {
                    file.staged_lines = lines;
                } else {
                    file.unstaged_lines = lines;
                }
            }
        }
    }
}

fn entry(xy: &str, path: &str, orig_path: Option<String>, conflicted: bool) -> Result<FileChange> {
    let bytes = xy.as_bytes();
    if bytes.len() != 2 {
        return Err(Error::Git(format!("unexpected status code {xy}")));
    }
    let (index, worktree) = if conflicted {
        (None, None)
    } else {
        (Change::from_code(bytes[0]), Change::from_code(bytes[1]))
    };
    Ok(FileChange {
        path: path.to_string(),
        orig_path,
        index,
        worktree,
        untracked: false,
        conflicted,
        staged_lines: None,
        unstaged_lines: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_and_entries() {
        let raw = b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb src/lib.rs\0\
1 A. N... 000000 100644 100644 000 ccc new file.rs\0\
2 R. N... 100644 100644 100644 ddd eee R100 renamed.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 a b c both.rs\0\
? notes.txt\0";
        let status = Status::parse(raw).unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        assert_eq!(status.files.len(), 5);
        assert_eq!(status.files[0].worktree, Some(Change::Modified));
        assert_eq!(status.files[1].path, "new file.rs");
        assert_eq!(status.files[1].index, Some(Change::Added));
        assert_eq!(status.files[2].index, Some(Change::Renamed));
        assert_eq!(status.files[2].orig_path.as_deref(), Some("old.rs"));
        assert!(status.files[3].conflicted);
        assert!(status.files[4].untracked);
        assert_eq!(status.staged().count(), 2);
        assert_eq!(status.unstaged().count(), 1);
        assert_eq!(status.conflicted().count(), 1);
        assert_eq!(status.untracked().count(), 1);
    }

    #[test]
    fn detached_head_has_no_branch() {
        let status = Status::parse(b"# branch.oid abc\0# branch.head (detached)\0").unwrap();
        assert_eq!(status.branch, None);
    }

    #[test]
    fn numstat_fills_line_counts_including_renames_and_binaries() {
        let mut status = Status::parse(
            b"1 .M N... 100644 100644 100644 a b src/lib.rs\0\
2 R. N... 100644 100644 100644 d e R90 renamed.rs\0old.rs\0\
1 .M N... 100644 100644 100644 a b logo.png\0",
        )
        .unwrap();
        status.apply_numstat(b"3\t1\tsrc/lib.rs\0-\t-\tlogo.png\0", false);
        status.apply_numstat(b"4\t2\t\0old.rs\0renamed.rs\0", true);
        assert_eq!(status.files[0].unstaged_lines, Some((3, 1)));
        assert_eq!(status.files[1].staged_lines, Some((4, 2)));
        assert_eq!(status.files[2].unstaged_lines, None);
    }
}
