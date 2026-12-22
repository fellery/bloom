//! The files bloom-setup.exe installs, carried inside the program itself.
//!
//! The release build appends a zip archive to bloom-setup.exe, then a 16 byte
//! trailer: MAGIC and the archive's length as a little-endian u64. Windows
//! maps an executable by its headers and never reads past the image, so the
//! extra bytes do not change how the program runs. `split` reads the trailer
//! back. A program without one is the bare setup program, which is what gets
//! installed as uninstall.exe.
//!
//! `extract` writes each file beside its target and then swaps it in. Windows
//! will not delete a running exe or a loaded DLL, but it will rename one, so a
//! file in use is renamed to NAME.N.old and the new one takes its place. The
//! old copies are removed by `sweep_old` once nothing holds them, which is the
//! next time Bloom or the setup program starts.

use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};

pub const MAGIC: &[u8; 8] = b"BLOOMPK1";
const TRAILER: usize = 16;

pub fn split(exe: &[u8]) -> (&[u8], Option<&[u8]>) {
    let Some(head_len) = exe.len().checked_sub(TRAILER) else {
        return (exe, None);
    };
    let (head, trailer) = exe.split_at(head_len);
    if &trailer[..8] != MAGIC {
        return (exe, None);
    }
    let len = u64::from_le_bytes(trailer[8..].try_into().expect("eight bytes"));
    match usize::try_from(len)
        .ok()
        .and_then(|n| head.len().checked_sub(n))
    {
        Some(at) => {
            let (stub, archive) = head.split_at(at);
            (stub, Some(archive))
        }
        None => (exe, None),
    }
}

pub fn join(stub: &[u8], archive: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(stub.len() + archive.len() + TRAILER);
    out.extend_from_slice(stub);
    out.extend_from_slice(archive);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(archive.len() as u64).to_le_bytes());
    out
}

pub fn pack_dir(dir: &Path) -> io::Result<Vec<u8>> {
    let mut files = Vec::new();
    collect(dir, dir, &mut files)?;
    files.sort();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for (name, path) in files {
        zip.start_file(name, options).map_err(io::Error::other)?;
        zip.write_all(&fs::read(path)?)?;
    }
    Ok(zip.finish().map_err(io::Error::other)?.into_inner())
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(root, &path, out)?;
        } else {
            let rel = path.strip_prefix(root).map_err(io::Error::other)?;
            let name = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((name, path));
        }
    }
    Ok(())
}

pub fn names(archive: &[u8]) -> Result<Vec<String>, String> {
    let zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for name in zip.file_names() {
        let name = name.map_err(|e| e.to_string())?;
        if !name.ends_with('/') {
            out.push(name.into_owned());
        }
    }
    Ok(out)
}

pub fn unpacked_size(archive: &[u8]) -> Result<u64, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| e.to_string())?;
    let mut total = 0;
    for i in 0..zip.len() {
        total += zip.by_index(i).map_err(|e| e.to_string())?.size();
    }
    Ok(total)
}

/// Writes every file in the archive under dest and returns their names.
/// `progress` gets the fraction of bytes written so far.
pub fn extract(
    archive: &[u8],
    dest: &Path,
    progress: &mut dyn FnMut(f32),
) -> Result<Vec<String>, String> {
    let total = unpacked_size(archive)?.max(1);
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| e.to_string())?;
    let mut written = 0u64;
    let mut names = Vec::new();
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().map_err(|e| e.to_string())?.into_owned();
        let rel = file
            .enclosed_name()
            .ok_or_else(|| format!("unsafe path in archive: {name}"))?;
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let fresh = with_suffix(&target, ".new");
        let mut out = fs::File::create(&fresh).map_err(|e| format!("{}: {e}", fresh.display()))?;
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = file.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("{}: {e}", fresh.display()))?;
            written += n as u64;
            progress(written as f32 / total as f32);
        }
        drop(out);
        swap_in(&fresh, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        names.push(name);
    }
    Ok(names)
}

/// Removes a file, or when something holds it open, renames it aside to be
/// swept up later. Either way the name is free afterward.
pub fn remove_or_set_aside(target: &Path) -> io::Result<()> {
    match fs::remove_file(target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => fs::rename(target, aside(target)),
    }
}

fn swap_in(fresh: &Path, target: &Path) -> io::Result<()> {
    remove_or_set_aside(target)?;
    fs::rename(fresh, target)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn aside(target: &Path) -> PathBuf {
    (0..)
        .map(|n| with_suffix(target, &format!(".{n}.old")))
        .find(|p| !p.exists())
        .expect("some suffix is free")
}

/// Deletes the copies `extract` set aside, wherever they are still not held.
pub fn sweep_old(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sweep_old(&path);
        } else if path.extension().is_some_and(|e| e == "old") {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bloom-payload-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_joined_archive_splits_back_into_the_program_and_the_archive() {
        let exe = join(b"MZ program", b"PK archive");
        let (stub, archive) = split(&exe);
        assert_eq!(stub, b"MZ program");
        assert_eq!(archive, Some(&b"PK archive"[..]));
    }

    #[test]
    fn a_program_with_no_trailer_has_no_archive() {
        let (stub, archive) = split(b"MZ just the program, long enough");
        assert_eq!(stub, b"MZ just the program, long enough");
        assert_eq!(archive, None);
        assert_eq!(split(b"short").1, None);
    }

    #[test]
    fn a_trailer_claiming_more_than_the_file_is_ignored() {
        let mut exe = b"MZ".to_vec();
        exe.extend_from_slice(MAGIC);
        exe.extend_from_slice(&1000u64.to_le_bytes());
        assert_eq!(split(&exe).1, None);
    }

    #[test]
    fn a_packed_folder_extracts_to_the_same_files() {
        let src = folder("src");
        fs::write(src.join("bloom.exe"), b"exe bytes").unwrap();
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub").join("a.dll"), vec![7u8; 100_000]).unwrap();
        let archive = pack_dir(&src).unwrap();
        assert_eq!(names(&archive).unwrap(), ["bloom.exe", "sub/a.dll"]);
        assert_eq!(unpacked_size(&archive).unwrap(), 100_009);

        let dest = folder("dest");
        fs::write(dest.join("bloom.exe"), b"previous version").unwrap();
        let mut last = 0.0;
        let written = extract(&archive, &dest, &mut |p| last = p).unwrap();
        assert_eq!(written, ["bloom.exe", "sub/a.dll"]);
        assert_eq!(last, 1.0);
        assert_eq!(fs::read(dest.join("bloom.exe")).unwrap(), b"exe bytes");
        assert_eq!(
            fs::read(dest.join("sub/a.dll")).unwrap(),
            vec![7u8; 100_000]
        );
        let leftovers: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n != "bloom.exe" && n != "sub")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(src);
        let _ = fs::remove_dir_all(dest);
    }

    #[cfg(windows)]
    #[test]
    fn a_running_program_is_set_aside_and_swept_once_it_exits() {
        let dir = folder("running");
        let target = dir.join("bloom.exe");
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        fs::copy(Path::new(&system).join(r"System32\PING.EXE"), &target).unwrap();
        let mut child = std::process::Command::new(&target)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(
            fs::remove_file(&target).is_err(),
            "a running image cannot be deleted"
        );

        let src = folder("running-src");
        fs::write(src.join("bloom.exe"), b"updated").unwrap();
        let result = extract(&pack_dir(&src).unwrap(), &dir, &mut |_| {});
        let _ = child.kill();
        let _ = child.wait();
        result.unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"updated");
        assert!(dir.join("bloom.exe.0.old").exists());
        sweep_old(&dir);
        assert!(!dir.join("bloom.exe.0.old").exists());
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(src);
    }

    #[test]
    fn an_archive_path_escaping_the_folder_is_refused() {
        let evil = format!("bloom-evil-{}.exe", std::process::id());
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            format!("../{evil}"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"x").unwrap();
        let archive = zip.finish().unwrap().into_inner();
        let dest = folder("evil");
        assert!(extract(&archive, &dest, &mut |_| {}).is_err());
        assert!(!dest.parent().unwrap().join(&evil).exists());
        let _ = fs::remove_dir_all(dest);
    }
}
