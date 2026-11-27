//! Files inside a project: safe paths, directory listing, reads and search.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::{Error, Result};

/// Resolves `relative` inside `root`, refusing absolute paths, `..` and
/// symlinks that lead outside the project.
pub fn resolve_within(root: &Path, relative: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => {
                return Err(Error::Invalid(format!(
                    "{relative} is not a path inside the project"
                )));
            }
        }
    }
    // An existing path must still be inside once symlinks are resolved.
    if let (Ok(real), Ok(real_root)) = (path.canonicalize(), root.canonicalize())
        && !real.starts_with(&real_root)
    {
        return Err(Error::Invalid(format!(
            "{relative} points outside the project"
        )));
    }
    Ok(path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    /// Relative to the project root, with `/` separators.
    pub path: String,
    pub is_dir: bool,
}

/// One level of a folder, folders first, hiding `.git`.
pub fn list_dir(root: &Path, relative: &str) -> Result<Vec<DirEntry>> {
    let dir = resolve_within(root, relative)?;
    let mut entries: Vec<DirEntry> = fs::read_dir(&dir)
        .map_err(|error| Error::Invalid(format!("could not read {relative}: {error}")))?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                return None;
            }
            let is_dir = entry.file_type().ok()?.is_dir();
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{}/{name}", relative.trim_end_matches('/'))
            };
            Some(DirEntry { name, path, is_dir })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// Reads a text file inside the project, up to `max_bytes`.
pub fn read_text_file(root: &Path, relative: &str, max_bytes: u64) -> Result<String> {
    let path = resolve_within(root, relative)?;
    let metadata = fs::metadata(&path)
        .map_err(|error| Error::Invalid(format!("could not open {relative}: {error}")))?;
    if metadata.len() > max_bytes {
        return Err(Error::Invalid(format!(
            "{relative} is too large to preview ({} KB)",
            metadata.len() / 1024
        )));
    }
    let bytes = fs::read(&path)
        .map_err(|error| Error::Invalid(format!("could not read {relative}: {error}")))?;
    if bytes.iter().take(8000).any(|byte| *byte == 0) {
        return Err(Error::Invalid(format!("{relative} is a binary file")));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepHit {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// Parses `git grep -z -n` output: `path\0line\0text\n` per hit.
pub(crate) fn parse_grep(bytes: &[u8], limit: usize) -> Vec<GrepHit> {
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\0');
            let path = parts.next()?.to_string();
            let number = parts.next()?.parse().ok()?;
            let text = parts
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(200)
                .collect();
            Some(GrepHit {
                path,
                line: number,
                text,
            })
        })
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_paths_outside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_within(dir.path(), "src/main.rs").is_ok());
        assert!(resolve_within(dir.path(), "../secret").is_err());
        assert!(resolve_within(dir.path(), "/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_that_escape() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        assert!(resolve_within(root.path(), "link/secret.txt").is_err());
        assert!(read_text_file(root.path(), "link/secret.txt", 1000).is_err());
    }

    #[test]
    fn lists_folders_first_and_hides_git() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("README.md"), "x").unwrap();
        std::fs::write(root.path().join("src/lib.rs"), "x").unwrap();
        let top = list_dir(root.path(), "").unwrap();
        let names: Vec<_> = top.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["src", "README.md"]);
        let nested = list_dir(root.path(), "src").unwrap();
        assert_eq!(nested[0].path, "src/lib.rs");
    }

    #[test]
    fn reads_text_but_not_binary_or_huge_files() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "hello").unwrap();
        std::fs::write(root.path().join("b.bin"), [0u8, 1, 2]).unwrap();
        assert_eq!(read_text_file(root.path(), "a.txt", 100).unwrap(), "hello");
        assert!(read_text_file(root.path(), "b.bin", 100).is_err());
        assert!(read_text_file(root.path(), "a.txt", 2).is_err());
    }

    #[test]
    fn parses_grep_output() {
        let hits = parse_grep(b"src/a.rs\x0012\x00  let x = 1;\nb.rs\x003\x00fn x()\n", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].line, 12);
        assert_eq!(hits[0].text, "let x = 1;");
        assert_eq!(parse_grep(b"a\x001\x00x\nb\x002\x00y\n", 1).len(), 1);
    }
}
