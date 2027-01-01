//! Helm's copies of the pictures attached to messages: a folder per thread
//! beside the database, which goes when the thread does.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::Duration;

use rusqlite::{Connection, params};

/// How long pictures are kept for a thread that was never saved: something
/// was attached, and no message sent. The thread may still be open.
const UNSENT_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// Where they are, for the database at `path`.
pub(crate) fn dir(path: &Path) -> PathBuf {
    path.with_file_name("attachments")
}

/// Removes the pictures of `threads`, which were deleted.
pub(crate) fn remove(dir: &Path, threads: &[String]) {
    for thread in threads {
        remove_folder(&dir.join(thread));
    }
}

/// Removes what no thread has: pictures that were never sent, and those of
/// threads deleted while the disk wouldn't let go of them.
pub(crate) fn sweep(conn: &Connection, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        // Only folders Helm made.
        let Some(thread) = name.to_str().filter(|n| ulid::Ulid::from_str(n).is_ok()) else {
            continue;
        };
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > UNSENT_FOR));
        // Unless it's certain that the thread is gone, they stay.
        let known = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)",
            params![thread],
            |row| row.get::<_, bool>(0),
        );
        if old && matches!(known, Ok(false)) {
            remove_folder(&entry.path());
        }
    }
}

fn remove_folder(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            tracing::warn!(path = %path.display(), %error, "could not remove attachments");
        }
        _ => {}
    }
}
