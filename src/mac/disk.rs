//! Writing files so that they survive a crash, and reading them back.
//!
//! On macOS `File::sync_all` uses `F_FULLFSYNC`, which waits until the drive
//! itself has stored the data. Plain `fsync` does not.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::core::reconcile::Paper;

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("/"))
}

fn sibling(path: &Path, tag: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    // Two threads may be writing the same file.
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{tag}.{}.{count}", std::process::id()));
    path.with_file_name(name)
}

pub fn sync_folder(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Hand the data to the drive without waiting for it to be stored. Enough when
/// a later full sync, such as the ledger's, covers it.
fn plain_sync(file: &File) -> io::Result<()> {
    // SAFETY: valid descriptor.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)?;
    Ok(file)
}

pub fn to_json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let mut data = serde_json::to_vec(value).map_err(io::Error::other)?;
    data.push(b'\n');
    Ok(data)
}

/// Replace a file in one step. Not forced to the drive: for files that are
/// useless after a restart anyway.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = sibling(path, "tmp");
    let done = write_new(&tmp, data).and_then(|_| fs::rename(&tmp, path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// The same, and safely stored.
pub fn replace_for_good(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = sibling(path, "tmp");
    let done = finish(&tmp, path, data);
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// A new version of a file, safely stored but not in its place yet.
pub struct Prepared {
    tmp: PathBuf,
    path: PathBuf,
}

impl Prepared {
    pub fn new(path: &Path, data: &[u8], rights: fs::Permissions) -> io::Result<Self> {
        let new = Prepared {
            tmp: sibling(path, "tmp"),
            path: path.to_owned(),
        };
        let file = write_new(&new.tmp, data)?;
        file.set_permissions(rights)?;
        file.sync_all()?;
        Ok(new)
    }

    /// It becomes the same as `from`, with its rights and whatever else belongs to it, but
    /// not locked, or nobody could put it in place or remove it.
    pub fn copy(path: &Path, from: &Path) -> io::Result<Self> {
        let new = Prepared {
            tmp: sibling(path, "tmp"),
            path: path.to_owned(),
        };
        fs::copy(from, &new.tmp)?;
        unlock(&new.tmp)?;
        File::open(&new.tmp)?.sync_all()?;
        Ok(new)
    }

    pub fn tmp(&self) -> &Path {
        &self.tmp
    }

    pub fn put_in_place(self) -> io::Result<()> {
        fs::rename(&self.tmp, &self.path)?;
        sync_folder(parent(&self.path))
    }
}

/// As in the Finder: "Locked".
fn unlock(path: &Path) -> io::Result<()> {
    use std::os::macos::fs::MetadataExt;
    let flags = fs::symlink_metadata(path)?.st_flags();
    let open = flags & !(libc::UF_IMMUTABLE | libc::UF_APPEND);
    if open == flags {
        return Ok(());
    }
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a path that ends with a zero.
    match unsafe { libc::chflags(name.as_ptr(), open) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        // Not there any more if it has taken its place.
        let _ = fs::remove_file(&self.tmp);
    }
}

/// Write a file that a later full sync will make safe.
pub fn write_plain(path: &Path, data: &[u8]) -> io::Result<()> {
    plain_sync(&write_new(path, data)?)
}

pub fn plain_sync_folder(path: &Path) -> io::Result<()> {
    plain_sync(&File::open(path)?)
}

/// Create a file that must not exist yet, complete and safely stored, or not
/// at all. Fails with `AlreadyExists` if it is there.
pub fn create_once(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = sibling(path, "new");
    let mut linked = false;
    let done = (|| {
        write_new(&tmp, data)?.sync_all()?;
        // Unlike `rename`, `link` refuses to replace an existing file.
        fs::hard_link(&tmp, path)?;
        linked = true;
        sync_folder(parent(path))
    })();
    let _ = fs::remove_file(&tmp);
    if done.is_err() && linked {
        let _ = fs::remove_file(path);
    }
    done
}

/// Move a finished temporary file into place and make both safe.
pub fn finish(tmp: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    write_over(tmp, data)?;
    fs::rename(tmp, path)?;
    sync_folder(parent(path))
}

/// Overwrite in place, so that space reserved earlier is used again.
fn write_over(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)?;
    file.set_len(data.len() as u64)?;
    file.sync_all()
}

/// Occupy some space now, so that there is room for the result later.
pub fn reserve(path: &Path, bytes: usize) -> io::Result<()> {
    write_new(path, &vec![b' '; bytes])?.sync_all()
}

/// `Unreadable` means that the file was read in full and makes no sense. Not
/// being able to read it at the moment is an error, and says nothing about it.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Paper<T>> {
    match fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data).map_or(Paper::Unreadable, Paper::Read)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Paper::Missing),
        Err(error) => Err(error),
    }
}

/// A value together with a checksum. Used for files that say which processes
/// are ours: a single wrong digit in one of those must not go unnoticed.
#[derive(Serialize, Deserialize)]
struct Sealed {
    sum: u64,
    value: serde_json::Value,
}

/// FNV-1a. Good against accidents, which is all it is for.
fn checksum(value: &serde_json::Value) -> u64 {
    value
        .to_string()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |sum, byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

pub fn to_sealed_json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let value = serde_json::to_value(value).map_err(io::Error::other)?;
    let sum = checksum(&value);
    to_json(&Sealed { sum, value })
}

pub fn read_sealed_json<T: DeserializeOwned>(path: &Path) -> io::Result<Paper<T>> {
    Ok(match read_json::<Sealed>(path)? {
        Paper::Read(file) if file.sum == checksum(&file.value) => {
            serde_json::from_value(file.value).map_or(Paper::Unreadable, Paper::Read)
        }
        Paper::Missing => Paper::Missing,
        _ => Paper::Unreadable,
    })
}

/// Add one line to a file that several processes write to.
pub fn append_line(path: &Path, mut line: Vec<u8>) -> io::Result<()> {
    line.push(b'\n');
    append(path, &line)
}

pub fn append(path: &Path, data: &[u8]) -> io::Result<()> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)
}

/// Make a file that really takes so much space.
pub fn fill(path: &Path, bytes: u64) -> io::Result<()> {
    let mut file = write_new(path, &[])?;
    let piece = vec![0x5a; 1 << 20];
    let mut left = bytes;
    while left > 0 {
        let now = left.min(piece.len() as u64);
        file.write_all(&piece[..usize::try_from(now).unwrap_or(piece.len())])?;
        left -= now;
    }
    file.sync_all()
}

/// Space is given back in pieces of this size.
const BLOCK: u64 = 4096;

/// How much space a file really takes. Less than its length if the beginning
/// has been given back.
pub fn taken(file: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    file.blocks() * 512
}

/// Give back the beginning of a file that holds more than `most` bytes, while
/// others go on adding to its end. Its length stays as it is, and whoever
/// reads the beginning finds zeros there.
pub fn keep_end(file: &File, most: u64) -> io::Result<bool> {
    let now = file.metadata()?;
    if now.len() <= most {
        return Ok(false);
    }
    // Not `taken`: macOS sets space aside for a file that is growing. Whoever
    // adds to the file does not care where we are in it.
    // SAFETY: a valid descriptor.
    let begins = unsafe { libc::lseek(file.as_raw_fd(), 0, libc::SEEK_DATA) };
    let begins = u64::try_from(begins).map_err(|_| io::Error::last_os_error())?;
    if now.len() - begins <= most + BLOCK {
        return Ok(false);
    }
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: 0,
        fp_length: i64::try_from(now.len().saturating_sub(most) / BLOCK * BLOCK)
            .map_err(io::Error::other)?,
    };
    if hole.fp_length == 0 {
        return Ok(false);
    }
    // SAFETY: a valid descriptor and a plain struct that outlives the call.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &raw const hole) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

pub fn is_full(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free_mb: u64,
    pub total_mb: u64,
}

/// The space on the disk that holds this file or folder. Free is what an
/// ordinary user can really fill: not what macOS keeps for itself, and not
/// what it could still clear away.
pub fn space(path: &Path) -> io::Result<Space> {
    let info = volume(path)?;
    let mb = |blocks: u64| blocks.saturating_mul(u64::from(info.f_bsize)) >> 20;
    Ok(Space {
        free_mb: mb(info.f_bavail),
        total_mb: mb(info.f_blocks),
    })
}

/// Whether this file is on the volume that macOS itself is on and that nobody
/// can write to. `None`: that cannot be read.
///
/// Anything outside of `/System` is not even looked at. It could be on a network
/// drive that is gone, and then macOS may take for ever to answer.
pub fn is_part_of_macos(file: &Path) -> Option<bool> {
    if !file.starts_with("/System") || file.starts_with("/System/Volumes") {
        return Some(false);
    }
    let both = (libc::MNT_RDONLY | libc::MNT_ROOTFS) as u32;
    let flags = volume(file).ok()?.f_flags;
    Some(flags & both == both)
}

fn volume(path: &Path) -> io::Result<libc::statfs> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a valid path and a plain struct to fill in.
    let (rc, info) = unsafe {
        let mut info: libc::statfs = std::mem::zeroed();
        (libc::statfs(path.as_ptr(), &raw mut info), info)
    };
    if rc == 0 {
        Ok(info)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_a_locked_file_is_not_locked() {
        let folder = std::env::temp_dir().join(format!("sq-copy-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (from, to) = (folder.join("from"), folder.join("to"));
        fs::write(&from, "x").unwrap();
        let lock = |flags| {
            let name = CString::new(from.as_os_str().as_bytes()).unwrap();
            // SAFETY: a path that ends with a zero.
            assert_eq!(unsafe { libc::chflags(name.as_ptr(), flags) }, 0);
        };
        lock(libc::UF_IMMUTABLE);
        let done = Prepared::copy(&to, &from).and_then(Prepared::put_in_place);
        lock(0);
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(fs::read(&to).unwrap(), b"x");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_long_file_keeps_its_end() {
        let folder = crate::testing::TempDir::new("disk-end");
        let path = folder.path().join("log");
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .unwrap();
        let line = |n: usize| format!("{n:0>1023}\n");
        for n in 0..3_000 {
            file.write_all(line(n).as_bytes()).unwrap();
        }
        file.sync_all().unwrap();
        assert!(!keep_end(&file, 4 << 20).unwrap(), "it is short enough");
        assert!(keep_end(&file, 1 << 20).unwrap());
        let now = file.metadata().unwrap();
        assert_eq!(now.len(), 3_000 << 10);
        assert!(taken(&now) < 2 << 20, "{}", taken(&now));
        assert!(!keep_end(&file, 1 << 20).unwrap(), "once is enough");
        // Whoever writes goes on where it was.
        file.write_all(line(3_000).as_bytes()).unwrap();
        let text = fs::read(&path).unwrap();
        assert!(text[..1 << 20].iter().all(|&b| b == 0));
        let end: String = (1_978..=3_000).map(line).collect();
        assert!(text.ends_with(end.as_bytes()));
    }

    #[test]
    fn create_once_never_replaces() {
        let dir = crate::testing::TempDir::new("disk");
        let path = dir.path().join("start.json");
        create_once(&path, b"1").unwrap();
        let again = create_once(&path, b"2").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"1");
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }

    #[test]
    fn a_result_shorter_than_the_reserved_space_is_read_back_whole() {
        let dir = crate::testing::TempDir::new("disk");
        let (tmp, path) = (dir.path().join("r.tmp"), dir.path().join("r.json"));
        reserve(&tmp, 4096).unwrap();
        finish(&tmp, &path, b"{\"a\":1}\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"a\":1}\n");
        assert!(!tmp.exists());
    }

    #[test]
    fn damaged_and_missing_files_are_told_apart() {
        let dir = crate::testing::TempDir::new("disk");
        let path = dir.path().join("x.json");
        assert_eq!(read_json::<u32>(&path).unwrap(), Paper::Missing);
        replace(&path, b"{oops").unwrap();
        assert_eq!(read_json::<u32>(&path).unwrap(), Paper::Unreadable);
        replace(&path, b"7").unwrap();
        assert_eq!(read_json::<u32>(&path).unwrap(), Paper::Read(7));
        // A folder cannot be read as a file. That does not make it damaged.
        assert!(read_json::<u32>(dir.path()).is_err());
    }

    #[test]
    fn one_wrong_digit_is_noticed() {
        let dir = crate::testing::TempDir::new("disk");
        let path = dir.path().join("x.json");
        let value = vec![(4711u32, 812_345u64)];
        replace(&path, &to_sealed_json(&value).unwrap()).unwrap();
        assert_eq!(read_sealed_json(&path).unwrap(), Paper::Read(value));
        let text = fs::read_to_string(&path).unwrap();
        replace(&path, text.replace("812345", "812335").as_bytes()).unwrap();
        let damaged = read_sealed_json::<Vec<(u32, u64)>>(&path).unwrap();
        assert_eq!(damaged, Paper::Unreadable);
    }

    #[test]
    fn the_space_is_the_one_that_df_names() {
        let dir = crate::testing::TempDir::new("disk");
        let space = space(dir.path()).unwrap();
        assert!(space.free_mb <= space.total_mb, "{space:?}");
        let df = std::process::Command::new("/bin/df")
            .arg("-P")
            .arg(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8(df.stdout).unwrap();
        let numbers: Vec<u64> = text
            .lines()
            .last()
            .unwrap()
            .split_whitespace()
            .filter_map(|word| word.parse().ok())
            .collect();
        // It counts in blocks of 512 bytes, 2048 of them to a MB.
        let (total_mb, free_mb) = (numbers[0] / 2048, numbers[2] / 2048);
        assert_eq!(total_mb, space.total_mb, "{text}");
        // Others are writing at the same time.
        assert!(free_mb.abs_diff(space.free_mb) < 4096, "{text}{space:?}");
    }

    #[test]
    fn a_missing_folder_has_no_space() {
        let dir = crate::testing::TempDir::new("disk");
        let error = space(&dir.path().join("missing")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
