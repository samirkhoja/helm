//! Log files that stay small: [`CappedLog`] rotates by size.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// An append-only log file with a size cap. Once a write would take
/// `name.log` past `max_bytes`, it becomes `name.1.log` (`name.1.log` becomes
/// `name.2.log`, and so on, up to `keep` old files; the oldest is deleted)
/// and a fresh `name.log` begins. A log at most uses
/// `(keep + 1) × max_bytes` of disk.
///
/// Folders are created owner-only, and files owner read/write.
pub struct CappedLog {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    file: File,
    len: u64,
}

impl CappedLog {
    pub fn open(path: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> io::Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        let file = open_append(&path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            path,
            max_bytes,
            keep,
            file,
            len,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The `index`th older file: `name.<index>.log`.
    pub fn rotated_path(&self, index: usize) -> PathBuf {
        rotated(&self.path, index)
    }

    fn rotate(&mut self) -> io::Result<()> {
        if self.keep == 0 {
            self.file.set_len(0)?;
            self.len = 0;
            return Ok(());
        }
        let _ = std::fs::remove_file(self.rotated_path(self.keep));
        for index in (1..self.keep).rev() {
            let from = self.rotated_path(index);
            if from.exists() {
                std::fs::rename(&from, self.rotated_path(index + 1))?;
            }
        }
        std::fs::rename(&self.path, self.rotated_path(1))?;
        self.file = open_append(&self.path)?;
        self.len = 0;
        Ok(())
    }
}

impl Write for CappedLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.len > 0 && self.len + buf.len() as u64 > self.max_bytes {
            // Whatever goes wrong rotating, the cap holds: start the file over.
            if self.rotate().is_err() {
                self.file.set_len(0)?;
                self.len = 0;
            }
        }
        let written = self.file.write(buf)?;
        self.len += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// `dir/name.log` → `dir/name.<index>.log`.
fn rotated(path: &Path, index: usize) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(extension) => format!("{stem}.{index}.{}", extension.to_string_lossy()),
        None => format!("{stem}.{index}"),
    };
    path.with_file_name(name)
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Creates `dir` and any missing parents, owner-only.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// The time now in UTC, as `2026-12-19T09:30:00.250Z`: the form Helm's own
/// log uses, so the two read side by side.
pub fn utc_timestamp() -> String {
    format_utc(SystemTime::now())
}

fn format_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs();
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60,
        since.subsec_millis()
    )
}

/// Days since 1970-01-01 → (year, month, day), from Howard Hinnant's
/// `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "helm-log-test-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn rotates_past_the_cap_and_keeps_only_so_many_files() {
        let dir = scratch("rotate");
        let path = dir.join("helm.log");
        let mut log = CappedLog::open(&path, 10, 2).unwrap();
        for line in ["aaaaaaaa\n", "bbbbbbbb\n", "cccccccc\n", "dddddddd\n"] {
            log.write_all(line.as_bytes()).unwrap();
        }
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(path.clone()), "dddddddd\n");
        assert_eq!(read(dir.join("helm.1.log")), "cccccccc\n");
        assert_eq!(read(dir.join("helm.2.log")), "bbbbbbbb\n");
        assert!(!dir.join("helm.3.log").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reopening_counts_what_the_file_already_holds() {
        let dir = scratch("reopen");
        let path = dir.join("agent.log");
        CappedLog::open(&path, 10, 1)
            .unwrap()
            .write_all(b"aaaaaaaa\n")
            .unwrap();
        CappedLog::open(&path, 10, 1)
            .unwrap()
            .write_all(b"bbbbbbbb\n")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "bbbbbbbb\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("agent.1.log")).unwrap(),
            "aaaaaaaa\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_old_files_the_log_starts_over() {
        let dir = scratch("keep-none");
        let path = dir.join("helm.log");
        let mut log = CappedLog::open(&path, 10, 0).unwrap();
        log.write_all(b"aaaaaaaa\n").unwrap();
        log.write_all(b"bbbbbbbb\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "bbbbbbbb\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn timestamps_are_utc() {
        let time = UNIX_EPOCH + Duration::from_millis(1_797_672_600_250);
        assert_eq!(format_utc(time), "2026-12-19T09:30:00.250Z");
        assert_eq!(format_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(format_utc(leap), "2000-02-29T00:00:00.000Z");
    }
}
