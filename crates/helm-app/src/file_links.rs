//! The files an agent names in a message, as links.
//!
//! An agent's text isn't trusted. A name becomes a link only when there is
//! such a file, hovering tells where the link really goes, and a click never
//! starts a program: Helm shows those in the Finder instead.

use std::fs::{self, File, Metadata};
use std::io::Read as _;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, TextMergeWithOffset};

use crate::files::MAX_PREVIEW_BYTES;
use crate::items::home_path;

/// The longest name worth looking for.
const LONGEST_NAME: usize = 1024;
/// What can be around a name in a sentence, and isn't part of it.
const OPENING: &[char] = &['(', '[', '{', '<', '"', '\'', '“', '‘', '*'];
const CLOSING: &[char] = &[
    ')', ']', '}', '>', '"', '\'', '”', '’', '*', '.', ',', ';', ':', '!', '?', '…',
];
/// Files that start something when they're opened, whatever their permissions.
const PROGRAMS: &[&str] = &[
    "app", "com", "command", "exe", "fileloc", "inetloc", "jar", "lnk", "msi", "scr", "terminal",
    "tool", "webloc",
];

/// A file or folder that's there, and the line its name ended with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub line: Option<u32>,
}

/// What a click on a link does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Click {
    /// Shows a file in Helm.
    Read(Found),
    /// Opens a file with its app.
    Open(PathBuf),
    /// Shows a folder or a program in the Finder.
    Reveal(PathBuf),
    /// It's no file: a web page, say.
    Url,
}

/// `text`, an agent's Markdown, with the names of files made links. While it
/// is still `growing`, the word it ends with may not be all of it.
pub fn mark(text: &str, growing: bool, mut is_file: impl FnMut(&str) -> bool) -> String {
    let mut names: Vec<(Range<usize>, String)> = Vec::new();
    // Inside a link, a picture or a block of code, names stay as they are.
    let mut inside = 0_usize;
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let events = Parser::new_ext(text, options).into_offset_iter();
    for (event, range) in TextMergeWithOffset::new(events) {
        match event {
            Event::Start(Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_)) => inside += 1,
            Event::End(TagEnd::Link | TagEnd::Image | TagEnd::CodeBlock) => {
                inside = inside.saturating_sub(1);
            }
            Event::Code(name) if inside == 0 => {
                if may_name(&name) && is_file(&name) {
                    names.push((range, name.into_string()));
                }
            }
            Event::Text(_) if inside == 0 => {
                for word in words(text, range) {
                    let name = &text[word.clone()];
                    if !(growing && text[word.end..].trim_matches(CLOSING).is_empty())
                        && may_name(name)
                        && is_file(name)
                    {
                        names.push((word, name.to_string()));
                    }
                }
            }
            _ => {}
        }
    }

    let mut marked = String::with_capacity(text.len() + names.len() * 48);
    let mut done = 0;
    for (range, name) in names {
        marked.push_str(&text[done..range.start]);
        marked.push('[');
        marked.push_str(&text[range.clone()]);
        marked.push_str("](");
        encode(&name, &mut marked);
        marked.push(')');
        done = range.end;
    }
    marked.push_str(&text[done..]);
    marked
}

/// The file that `name` is, as seen from the folder `root`: `src/main.rs`,
/// `~/notes.md` or `/tmp/out.log`, with or without a line (`:12`, `#L12`).
pub fn find(root: &Path, name: &str) -> Option<Found> {
    let name = name.strip_prefix("file://").unwrap_or(name);
    // Only looking for one of these has Windows go to that computer.
    if name.starts_with("//") || name.starts_with("\\\\") {
        return None;
    }
    let at = |name: &str| {
        let path = place(root, name)?;
        path.exists().then_some(path)
    };
    if let Some(path) = at(name) {
        return Some(Found { path, line: None });
    }
    let (name, line) = split_line(name)?;
    Some(Found {
        path: at(name)?,
        line: Some(line),
    })
}

/// What a click on a link to `url` does, in a thread in the folder `root`.
pub fn click(root: &Path, url: &str) -> Click {
    let elsewhere = url.starts_with('#')
        || (url.contains("://") && !url.starts_with("file://"))
        || url.starts_with("//");
    if elsewhere {
        return Click::Url;
    }
    let name = decode(url);
    let Some(found) = find(root, &name).or_else(|| find(root, url)) else {
        // `mailto:` and the like, but not `main.rs:12`.
        let scheme = url.split_once(':').is_some_and(|(scheme, rest)| {
            scheme.len() > 1
                && scheme.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
                && !rest.starts_with(|c: char| c.is_ascii_digit())
        });
        if scheme && !url.starts_with("file://") {
            return Click::Url;
        }
        // It's gone, which is what Helm then says in its place.
        let name = name.strip_prefix("file://").unwrap_or(&name);
        let (name, line) = match split_line(name) {
            Some((name, line)) => (name, Some(line)),
            None => (name, None),
        };
        let path = place(root, name).unwrap_or_else(|| root.join(name));
        return Click::Read(Found { path, line });
    };
    match fs::metadata(&found.path) {
        Ok(metadata) if !metadata.is_file() => Click::Reveal(found.path),
        Ok(metadata) if is_readable(&found.path, &metadata) => Click::Read(found),
        Ok(metadata) if is_program(&found.path, &metadata) => Click::Reveal(found.path),
        Ok(_) => Click::Open(found.path),
        Err(_) => Click::Read(found),
    }
}

/// Where a link to `url` goes and what a click on it does, for a tooltip.
pub fn describe(root: &Path, url: &str) -> (String, Option<&'static str>) {
    let place = |path: &Path| inside(root, path).unwrap_or_else(|| home_path(path));
    match click(root, url) {
        Click::Read(found) => {
            let line = found.line.map(|line| format!(":{line}"));
            let shown = place(&found.path) + &line.unwrap_or_default();
            let does = if found.path.exists() {
                "Shows it in Helm"
            } else {
                "It isn't there anymore"
            };
            (shown, Some(does))
        }
        Click::Open(path) => (place(&path), Some("Opens it with its app")),
        Click::Reveal(path) => (place(&path), Some("Shows it in the Finder")),
        Click::Url => (url.to_string(), None),
    }
}

/// `path` from `root`, with `/` between folders, when it's really in there.
pub fn inside(root: &Path, path: &Path) -> Option<String> {
    let from = |root: &Path, path: &Path| {
        let parts = path.strip_prefix(root).ok()?.components();
        let parts = parts.map(|part| match part {
            Component::Normal(part) => part.to_str(),
            _ => None,
        });
        let parts: Vec<&str> = parts.collect::<Option<_>>()?;
        (!parts.is_empty()).then(|| parts.join("/"))
    };
    from(root, path)
        .or_else(|| from(&root.canonicalize().ok()?, &path.canonicalize().ok()?))
        // Not a link in the folder that leads out of it.
        .filter(|relative| helm_git::resolve_within(root, relative).is_ok())
}

fn place(root: &Path, name: &str) -> Option<PathBuf> {
    match name.strip_prefix("~/") {
        Some(rest) => Some(dirs::home_dir()?.join(rest)),
        None => Some(root.join(name)),
    }
}

/// Whether `name` could be one. A word alone (`build`, `main`) is more likely
/// a command or a branch, even when there's a folder called that.
fn may_name(name: &str) -> bool {
    name.len() <= LONGEST_NAME
        && name.contains(['/', '.'])
        && name.contains(char::is_alphanumeric)
        && !name.contains("://")
}

/// The words of `text[range]`, without the punctuation around them.
fn words(text: &str, range: Range<usize>) -> impl Iterator<Item = Range<usize>> {
    let mut at = range.start;
    text[range]
        .split_inclusive(char::is_whitespace)
        .filter_map(move |piece| {
            let start = at + (piece.len() - piece.trim_start_matches(OPENING).len());
            at += piece.len();
            let word = piece
                .trim_start_matches(OPENING)
                .trim_end()
                .trim_end_matches(CLOSING);
            (!word.is_empty()).then(|| start..start + word.len())
        })
}

/// `src/main.rs:12`, `:12:5`, `:12-20`, `#L12` or `#L12-L20` as the name and
/// the first line.
fn split_line(name: &str) -> Option<(&str, u32)> {
    name.match_indices([':', '#']).find_map(|(at, _)| {
        let rest = name[at + 1..].trim_start_matches('L');
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let (line, more) = rest.split_at(digits);
        let more = more
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ':' | '-' | '–' | 'L' | 'C'));
        let line = line.parse().ok().filter(|line| *line > 0)?;
        (more && at > 0).then_some((&name[..at], line))
    })
}

/// Whether Helm's own viewer can show it: text, and not too much.
fn is_readable(path: &Path, metadata: &Metadata) -> bool {
    if metadata.len() > MAX_PREVIEW_BYTES {
        return false;
    }
    let mut start = Vec::new();
    let read = File::open(path).and_then(|file| file.take(8000).read_to_end(&mut start));
    // One that can't be read is Helm's to say so.
    read.is_err() || !(start.contains(&0) || start.starts_with(b"%PDF"))
}

fn is_program(path: &Path, metadata: &Metadata) -> bool {
    #[cfg(unix)]
    let runs = {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = {
        let _ = metadata;
        false
    };
    let kind = path.extension().and_then(|kind| kind.to_str());
    runs || kind.is_some_and(|kind| PROGRAMS.contains(&kind.to_ascii_lowercase().as_str()))
}

/// Adds `name` to `url` so that Markdown and [`decode`] read it back.
fn encode(name: &str, url: &mut String) {
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-~:+@,=".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
}

fn decode(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut name = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| url.get(at + 1..at + 3))
            .flatten()
            .filter(|code| code.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        name.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8(name).unwrap_or_else(|_| url.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{Click, Found, click, decode, describe, encode, find, inside, mark};

    const FILES: &[&str] = &[
        "build/bin/Helm-0.2.4-test.dmg",
        "src/my_file.rs",
        "src/my_file.rs:12",
        "README.md",
        "app/[id]/page.tsx",
        "My notes/to do.md",
    ];

    fn marked(text: &str) -> String {
        mark(text, false, |name| FILES.contains(&name))
    }

    #[test]
    fn names_of_files_become_links() {
        for (text, link) in [
            (
                "**The build:** `build/bin/Helm-0.2.4-test.dmg`",
                "**The build:** [`build/bin/Helm-0.2.4-test.dmg`](build/bin/Helm-0.2.4-test.dmg)",
            ),
            (
                "The build: build/bin/Helm-0.2.4-test.dmg",
                "The build: [build/bin/Helm-0.2.4-test.dmg](build/bin/Helm-0.2.4-test.dmg)",
            ),
            (
                "Fixed (see src/my_file.rs:12).",
                "Fixed (see [src/my_file.rs:12](src/my_file.rs:12)).",
            ),
            (
                "- “README.md”, and\n- **src/my_file.rs**: new",
                "- “[README.md](README.md)”, and\n- **[src/my_file.rs](src/my_file.rs)**: new",
            ),
            (
                "| File |\n|---|\n| `README.md` |",
                "| File |\n|---|\n| [`README.md`](README.md) |",
            ),
            (
                "`My notes/to do.md` `app/[id]/page.tsx`",
                "[`My notes/to do.md`](My%20notes/to%20do.md) \
                 [`app/[id]/page.tsx`](app/%5Bid%5D/page.tsx)",
            ),
        ] {
            assert_eq!(marked(text), link);
        }
    }

    #[test]
    fn everything_else_stays_as_it_is() {
        for text in [
            "Not `src/missing.rs` and/or e.g. this…",
            "[README.md](https://example.com) ![README.md](README.md)",
            "```sh\ncat README.md\n```\n\n    README.md\n",
            "https://example.com/README.md",
            "`cat README.md` ~ / . .. ``",
        ] {
            assert_eq!(marked(text), text);
        }
        // Whatever it's asked about, a word alone isn't a file's name.
        assert_eq!(
            mark("`build` main ...", false, |_| true),
            "`build` main ..."
        );
    }

    #[test]
    fn a_name_still_being_written_waits_for_its_end() {
        let mark = |text| mark(text, true, |name| FILES.contains(&name));
        assert_eq!(mark("See README.md"), "See README.md");
        assert_eq!(mark("See README.md."), "See README.md.");
        assert_eq!(mark("See `README.md"), "See `README.md");
        assert_eq!(mark("See README.md for"), "See [README.md](README.md) for");
        assert_eq!(mark("See `README.md`"), "See [`README.md`](README.md)");
    }

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        (dir, root)
    }

    fn found(path: PathBuf, line: Option<u32>) -> Found {
        Found { path, line }
    }

    #[test]
    fn a_file_is_found_with_or_without_a_line() {
        let (_dir, root) = folder();
        let main = root.join("src/main.rs");
        for (name, line) in [
            ("src/main.rs", None),
            ("src/main.rs:12", Some(12)),
            ("src/main.rs:12:5", Some(12)),
            ("src/main.rs:12-20", Some(12)),
            ("src/main.rs#L12", Some(12)),
            ("src/main.rs#L12-L20", Some(12)),
        ] {
            assert_eq!(find(&root, name), Some(found(main.clone(), line)), "{name}");
            let whole = format!("{}/{name}", root.display());
            assert_eq!(find(&root, &whole), Some(found(main.clone(), line)));
            assert_eq!(
                find(&root, &format!("file://{whole}")),
                Some(found(main.clone(), line))
            );
        }
        for name in ["src/other.rs", "src/main.rs:0", "src/main.rs:x", "//host/a"] {
            assert_eq!(find(&root, name), None, "{name}");
        }
        fs::write(root.join("a:1"), "").unwrap();
        assert_eq!(find(&root, "a:1"), Some(found(root.join("a:1"), None)));
    }

    #[test]
    fn a_click_never_starts_a_program() {
        let (dir, root) = folder();
        let file = |name: &str, content: &[u8]| {
            fs::write(root.join(name), content).unwrap();
            root.join(name)
        };
        let main = found(root.join("src/main.rs"), Some(3));
        assert_eq!(click(&root, "src/main.rs:3"), Click::Read(main));
        let spaced = file("to do.md", b"- it");
        let read = Click::Read(found(spaced, None));
        assert_eq!(click(&root, "to%20do.md"), read);
        assert_eq!(click(&root, "to do.md"), read);
        let image = file("Helm.dmg", b"\0\x01");
        assert_eq!(click(&root, "Helm.dmg"), Click::Open(image));
        let paper = file("paper.pdf", b"%PDF-1.7");
        assert_eq!(click(&root, "paper.pdf"), Click::Open(paper));

        assert_eq!(click(&root, "src"), Click::Reveal(root.join("src")));
        let starts = file("Start.JAR", b"\0");
        assert_eq!(click(&root, "Start.JAR"), Click::Reveal(starts));
        // A script is text to read, unless there's too much of it.
        let script = file("go.command", b"echo");
        assert_eq!(
            click(&root, "go.command"),
            Click::Read(found(script.clone(), None))
        );
        let long = vec![b'#'; super::MAX_PREVIEW_BYTES as usize + 1];
        file("go.command", &long);
        assert_eq!(click(&root, "go.command"), Click::Reveal(script));
        fs::create_dir(root.join("Evil.app")).unwrap();
        let app = format!("file://{}/Evil.app", root.display());
        assert_eq!(click(&root, &app), Click::Reveal(root.join("Evil.app")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let tool = file("tool", b"\0");
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(click(&root, "./tool"), Click::Reveal(root.join("./tool")));
        }

        for url in [
            "https://example.com/src/main.rs",
            "mailto:me@example.com",
            "vscode://file/x",
            "#top",
        ] {
            assert_eq!(click(&root, url), Click::Url, "{url}");
        }
        let gone = found(root.join("src/gone.rs"), Some(4));
        assert_eq!(click(&root, "src/gone.rs:4"), Click::Read(gone));
        drop(dir);
    }

    #[test]
    fn hovering_tells_where_a_link_really_goes() {
        let (dir, root) = folder();
        let tells = |url: &str| describe(&root, url);
        let main = format!("{}:7", root.join("src/main.rs").display());
        assert_eq!(
            tells(&main),
            ("src/main.rs:7".into(), Some("Shows it in Helm"))
        );
        assert_eq!(tells("src").1, Some("Shows it in the Finder"));
        assert_eq!(tells("src/no.rs").1, Some("It isn't there anymore"));
        let web = "https://example.com";
        assert_eq!(tells(web), (web.into(), None));

        let outside = dir.path().canonicalize().unwrap().join("out.log");
        fs::write(&outside, "x").unwrap();
        assert_eq!(tells("../out.log").1, Some("Shows it in Helm"));
        assert_eq!(inside(&root, &outside), None);
        assert_eq!(inside(&root, &root), None);
        let around = root.join("src/../src/main.rs");
        assert_eq!(inside(&root, &around).as_deref(), Some("src/main.rs"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("in.log")).unwrap();
            assert_eq!(inside(&root, &root.join("in.log")), None);
        }
    }

    #[test]
    fn a_name_comes_back_as_it_was() {
        for name in ["a b/ü (1)#%20.md", "src/main.rs:12", "a%zz%"] {
            let mut url = String::new();
            encode(name, &mut url);
            assert_eq!(decode(&url), name);
            assert!(!url.contains([' ', '(', ')', '#']));
        }
        assert_eq!(decode("a%2"), "a%2");
        assert_eq!(find(Path::new("/"), "\\\\host\\share"), None);
    }
}
