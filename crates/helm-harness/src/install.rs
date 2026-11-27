//! Installs agents published as downloadable binaries (the ACP registry's
//! `binary` distribution): download, verify the SHA-256, unpack into a
//! temporary folder that refuses paths escaping it, then move into place.

use std::fs;
use std::io::{Cursor, Read as _};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// One platform's build of a binary agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryTarget {
    /// `darwin-aarch64`, `linux-x86_64`, … as in the ACP registry.
    pub platform: String,
    pub archive: String,
    /// Path of the program inside the archive.
    pub cmd: String,
    pub args: Vec<String>,
    pub sha256: String,
}

/// The registry's name for this machine.
pub fn current_platform() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => return None,
    })
}

/// Largest archive Helm will download.
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;

/// Downloads and installs `target` into `dir`, returning the program path.
pub fn install(target: &BinaryTarget, dir: &Path) -> Result<PathBuf, String> {
    let bytes = download(&target.archive)?;
    install_bytes(target, &bytes, dir)
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let response = ureq::get(url)
        .call()
        .map_err(|error| format!("downloading {url}: {error}"))?;
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_DOWNLOAD)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("downloading {url}: {error}"))?;
    Ok(bytes)
}

/// Verifies and unpacks an archive already in memory.
pub(crate) fn install_bytes(
    target: &BinaryTarget,
    bytes: &[u8],
    dir: &Path,
) -> Result<PathBuf, String> {
    let digest = hex(&Sha256::digest(bytes));
    if !digest.eq_ignore_ascii_case(&target.sha256) {
        return Err(format!(
            "the download's checksum did not match (expected {}, got {digest})",
            target.sha256
        ));
    }

    let parent = dir.parent().ok_or("invalid install folder")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let staging = parent.join(format!(
        ".{}.partial-{}",
        dir.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("install"),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|error| error.to_string())?;

    let result = unpack(target, bytes, &staging).and_then(|()| {
        let program = safe_join(&staging, &target.cmd)?;
        if !program.is_file() {
            return Err(format!("the archive does not contain {}", target.cmd));
        }
        make_executable(&program)?;
        let _ = fs::remove_dir_all(dir);
        fs::rename(&staging, dir).map_err(|error| error.to_string())?;
        safe_join(dir, &target.cmd)
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn unpack(target: &BinaryTarget, bytes: &[u8], into: &Path) -> Result<(), String> {
    let url = target.archive.to_ascii_lowercase();
    if url.ends_with(".zip") {
        unzip(bytes, into)
    } else if url.ends_with(".tar.gz") || url.ends_with(".tgz") {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(Cursor::new(bytes)));
        for entry in archive.entries().map_err(|error| error.to_string())? {
            let mut entry = entry.map_err(|error| error.to_string())?;
            // `unpack_in` refuses entries that would land outside `into`.
            if !entry.unpack_in(into).map_err(|error| error.to_string())? {
                return Err("the archive tried to write outside its folder".into());
            }
        }
        Ok(())
    } else if url.ends_with(".tar.bz2") || url.ends_with(".tbz2") {
        Err("bzip2 archives are not supported yet".into())
    } else {
        // A bare executable.
        let program = safe_join(into, &target.cmd)?;
        fs::write(program, bytes).map_err(|error| error.to_string())
    }
}

fn unzip(bytes: &[u8], into: &Path) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|error| error.to_string())?;
        let relative = file
            .enclosed_name()
            .ok_or("the archive tried to write outside its folder")?;
        let path = into.join(relative);
        if file.is_dir() {
            fs::create_dir_all(&path).map_err(|error| error.to_string())?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut out = fs::File::create(&path).map_err(|error| error.to_string())?;
        std::io::copy(&mut file, &mut out).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        if let Some(mode) = file.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o755))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Joins a relative archive path, refusing anything that climbs out.
pub(crate) fn safe_join(base: &Path, relative: &str) -> Result<PathBuf, String> {
    let mut path = base.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return Err(format!("unsafe path in archive: {relative}")),
        }
    }
    Ok(path)
}

fn make_executable(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(permissions.mode() | 0o755);
        fs::set_permissions(path, permissions).map_err(|error| error.to_string())?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn zip_with(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            for (name, contents, mode) in entries {
                let options = zip::write::SimpleFileOptions::default().unix_permissions(*mode);
                writer.start_file(*name, options).unwrap();
                writer.write_all(contents).unwrap();
            }
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    fn target(archive: &str, sha256: &str) -> BinaryTarget {
        BinaryTarget {
            platform: "test".into(),
            archive: archive.into(),
            cmd: "./bin/agent".into(),
            args: Vec::new(),
            sha256: sha256.into(),
        }
    }

    #[test]
    fn installs_a_verified_zip() {
        let bytes = zip_with(&[("bin/agent", b"#!/bin/sh\necho hi\n", 0o644)]);
        let sha = hex(&Sha256::digest(&bytes));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent/1.0.0");
        let program = install_bytes(&target("https://x/agent.zip", &sha), &bytes, &dir).unwrap();
        assert_eq!(program, dir.join("bin/agent"));
        assert!(program.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&program).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        // No staging folder is left behind.
        let leftovers: Vec<_> = fs::read_dir(root.path().join("agent")).unwrap().collect();
        assert_eq!(leftovers.len(), 1);
    }

    #[test]
    fn rejects_a_checksum_mismatch() {
        let bytes = zip_with(&[("bin/agent", b"x", 0o755)]);
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent/1.0.0");
        let error = install_bytes(&target("https://x/agent.zip", "00"), &bytes, &dir).unwrap_err();
        assert!(error.contains("checksum"));
        assert!(!dir.exists());
    }

    #[test]
    fn rejects_paths_that_escape_the_folder() {
        let bytes = zip_with(&[("../evil", b"x", 0o755)]);
        let sha = hex(&Sha256::digest(&bytes));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent/1.0.0");
        assert!(install_bytes(&target("https://x/agent.zip", &sha), &bytes, &dir).is_err());
        assert!(!root.path().join("agent/evil").exists());
        assert!(safe_join(Path::new("/base"), "../x").is_err());
        assert!(safe_join(Path::new("/base"), "/etc/passwd").is_err());
    }

    #[test]
    fn reports_a_missing_program() {
        let bytes = zip_with(&[("README", b"x", 0o644)]);
        let sha = hex(&Sha256::digest(&bytes));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent/1.0.0");
        let error = install_bytes(&target("https://x/agent.zip", &sha), &bytes, &dir).unwrap_err();
        assert!(error.contains("does not contain"));
    }

    #[test]
    fn installs_a_tar_gz() {
        let mut tar_bytes = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut tar_bytes, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let contents = b"#!/bin/sh\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "bin/agent", &contents[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let sha = hex(&Sha256::digest(&tar_bytes));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent/2.0.0");
        let program =
            install_bytes(&target("https://x/agent.tar.gz", &sha), &tar_bytes, &dir).unwrap();
        assert!(program.is_file());
    }
}
