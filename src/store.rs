//! Reading and writing the structured files. Writes are atomic (temp file + rename) and a read-modify-write
//! of a shared file runs under an exclusive file lock, so parallel sessions never interleave.

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File, OpenOptions};
use std::path::Path;

pub fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

pub fn read_toml<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = toml::to_string_pretty(value)?;
    write_atomic(path, text.as_bytes())
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

/// Hold an exclusive lock on `lock_path` while `f` runs. Blocks until the lock is free.
pub fn with_lock<R>(lock_path: &Path, f: impl FnOnce() -> Result<R>) -> Result<R> {
    let file = open_lock(lock_path)?;
    file.lock()
        .with_context(|| format!("locking {}", lock_path.display()))?;
    let out = f();
    let _ = file.unlock();
    out
}

/// Like `with_lock` but returns `Ok(None)` at once when another process holds the lock.
pub fn try_with_lock<R>(lock_path: &Path, f: impl FnOnce() -> Result<R>) -> Result<Option<R>> {
    let file = open_lock(lock_path)?;
    match file.try_lock() {
        Ok(()) => {
            let out = f();
            let _ = file.unlock();
            out.map(Some)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e).with_context(|| format!("locking {}", lock_path.display())),
    }
}

fn open_lock(lock_path: &Path) -> Result<File> {
    if let Some(dir) = lock_path.parent() {
        fs::create_dir_all(dir)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Tasks;

    #[test]
    fn missing_json_reads_as_default() {
        let dir = tempfile::tempdir().unwrap();
        let t: Tasks = read_json(&dir.path().join("none.json")).unwrap();
        assert!(t.tasks.is_empty());
    }

    #[test]
    fn json_round_trips_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a/b.json");
        write_json(&p, &vec![1, 2, 3]).unwrap();
        let back: Vec<i32> = read_json(&p).unwrap();
        assert_eq!(back, vec![1, 2, 3]);
        let names: Vec<_> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn try_lock_reports_a_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.lock");
        let held = open_lock(&p).unwrap();
        held.lock().unwrap();
        let got = try_with_lock(&p, || Ok(1)).unwrap();
        assert_eq!(got, None);
        held.unlock().unwrap();
        assert_eq!(try_with_lock(&p, || Ok(2)).unwrap(), Some(2));
    }
}
