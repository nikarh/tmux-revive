//! The save directory: one JSON file per save, a `last` link to the newest, scrollback files in
//! `contents/` named by their contents. An identical save isn't written again, and old saves are
//! pruned.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::{Error, Result, io};
use crate::snapshot::{Snapshot, Taken};
use crate::time::file_stamp;

pub const LAST: &str = "last";
pub const CONTENTS: &str = "contents";

pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    /// `$XDG_DATA_HOME/tmux-revive/<socket name>`, so a test server (`tmux -L test`) never sees
    /// the saves of the real one.
    pub fn default_dir(socket_name: &str) -> Option<PathBuf> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?;
        Some(data.join("tmux-revive").join(socket_name))
    }

    /// Opens (and creates) the directory. It is private: commands and scrollback can hold secrets.
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join(CONTENTS)).map_err(io(dir))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io(dir))?;
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    /// The saves, oldest first (their names sort by time).
    pub fn saves(&self) -> Vec<PathBuf> {
        let mut saves: Vec<PathBuf> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "json")
                    && p.file_name()
                        .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
            })
            .collect();
        saves.sort();
        saves
    }

    /// The newest save: where `last` points, else the newest file.
    pub fn last(&self) -> Option<PathBuf> {
        let link = self.dir.join(LAST);
        fs::read_link(&link)
            .ok()
            .map(|t| self.dir.join(t))
            .filter(|p| p.is_file())
            .or_else(|| self.saves().pop())
    }

    pub fn load(path: &Path) -> Result<Snapshot> {
        let raw = fs::read(path).map_err(io(path))?;
        serde_json::from_slice(&raw).map_err(|source| Error::Json {
            path: path.to_owned(),
            source,
        })
    }

    pub fn contents_path(&self, name: &str) -> PathBuf {
        self.dir.join(CONTENTS).join(name)
    }

    /// An exclusive lock on `<dir>/<name>`, waiting for it.
    pub fn lock(&self, name: &str) -> Result<File> {
        let path = self.dir.join(name);
        let f = lock_file(&path)?;
        f.lock().map_err(io(&path))?;
        Ok(f)
    }

    /// An exclusive lock on `<dir>/<name>`, or None if another process holds it.
    pub fn try_lock(&self, name: &str) -> Result<Option<File>> {
        let path = self.dir.join(name);
        let f = lock_file(&path)?;
        match f.try_lock() {
            Ok(()) => Ok(Some(f)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(Error::Io { path, source: e }),
        }
    }

    /// Writes a save, unless it is identical to the newest one, then prunes old saves, keeping
    /// `keep`. Returns the new file, if one was written.
    pub fn write(&self, taken: &Taken, keep: usize) -> Result<Option<PathBuf>> {
        let _lock = self.lock("save.lock")?;
        let mut json =
            serde_json::to_vec_pretty(&taken.snapshot).map_err(|source| Error::Json {
                path: self.dir.clone(),
                source,
            })?;
        json.push(b'\n');
        if self
            .last()
            .and_then(|p| fs::read(p).ok())
            .is_some_and(|old| old == json)
        {
            return Ok(None);
        }
        for (name, bytes) in &taken.contents {
            let path = self.contents_path(name);
            if !path.exists() {
                write_atomic(&path, bytes)?;
            }
        }
        let path = self.new_path();
        write_atomic(&path, &json)?;
        self.point_last(&path)?;
        self.prune(keep.max(1))?;
        Ok(Some(path))
    }

    /// A file name for a new save, after every existing one.
    fn new_path(&self) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let newest = self.saves().pop();
        let mut t = now;
        loop {
            let path = self.dir.join(format!("{}.json", file_stamp(t)));
            if newest.as_ref().is_none_or(|n| &path > n) && !path.exists() {
                return path;
            }
            t += Duration::from_millis(1);
        }
    }

    fn point_last(&self, target: &Path) -> Result<()> {
        let name = target.file_name().unwrap_or_default();
        let tmp = self.dir.join(".last.tmp");
        let _ = fs::remove_file(&tmp);
        symlink(name, &tmp).map_err(io(&tmp))?;
        let link = self.dir.join(LAST);
        fs::rename(&tmp, &link).map_err(io(&link))
    }

    /// Keeps the newest `keep` saves, and the scrollback files they refer to.
    fn prune(&self, keep: usize) -> Result<()> {
        let saves = self.saves();
        let old = saves.len().saturating_sub(keep);
        let (remove, kept) = saves.split_at(old);
        for p in remove {
            fs::remove_file(p).map_err(io(p))?;
        }
        let mut used = HashSet::new();
        for p in kept {
            // An unreadable save keeps every scrollback file: nothing is deleted on a guess.
            let Ok(s) = Self::load(p) else { return Ok(()) };
            used.extend(
                s.sessions
                    .iter()
                    .flat_map(|s| &s.windows)
                    .flat_map(|w| &w.panes)
                    .filter_map(|p| p.contents.clone()),
            );
        }
        let dir = self.dir.join(CONTENTS);
        for e in fs::read_dir(&dir).map_err(io(&dir))?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !used.contains(&name) {
                fs::remove_file(e.path()).map_err(io(&e.path()))?;
            }
        }
        Ok(())
    }
}

fn lock_file(path: &Path) -> Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(io(path))
}

/// Writes through a temporary file and a rename, so a crash never leaves half a file. Mode 0600.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let mut f = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io(&tmp))?;
    f.write_all(bytes).map_err(io(&tmp))?;
    f.sync_all().map_err(io(&tmp))?;
    fs::rename(&tmp, path).map_err(io(path))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::snapshot::{Pane, Session, VERSION, Window};
    use crate::testutil::TempDir;

    fn snap(cwd: &str, contents: Option<&str>) -> Taken {
        let mut files = BTreeMap::new();
        if let Some(c) = contents {
            files.insert(format!("{c}.txt"), c.as_bytes().to_vec());
        }
        Taken {
            snapshot: Snapshot {
                version: VERSION,
                sessions: vec![Session {
                    name: "main".into(),
                    group_with: None,
                    windows: vec![Window {
                        index: 1,
                        name: "w".into(),
                        automatic_rename: false,
                        layout: String::new(),
                        active: true,
                        last: false,
                        zoomed: false,
                        panes: vec![Pane {
                            index: 1,
                            cwd: cwd.into(),
                            active: true,
                            command: None,
                            agent: None,
                            resume: None,
                            venv: None,
                            contents: contents.map(|c| format!("{c}.txt")),
                        }],
                    }],
                }],
            },
            contents: files,
        }
    }

    #[test]
    fn dedupes_prunes_and_links() {
        let tmp = TempDir::new("store");
        let store = Store::open(tmp.path()).unwrap();
        let a = store.write(&snap("/a", Some("A")), 2).unwrap().unwrap();
        assert!(store.write(&snap("/a", Some("A")), 2).unwrap().is_none());
        let b = store.write(&snap("/b", Some("B")), 2).unwrap().unwrap();
        assert!(b > a);
        assert_eq!(store.last().unwrap(), b);
        let c = store.write(&snap("/c", None), 2).unwrap().unwrap();
        assert_eq!(store.saves(), [b.clone(), c.clone()]);
        assert!(!store.contents_path("A.txt").exists());
        assert!(store.contents_path("B.txt").exists());
        assert_eq!(
            Store::load(&store.last().unwrap()).unwrap(),
            snap("/c", None).snapshot
        );
        let mode = fs::metadata(&c).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mode = fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn locks() {
        let tmp = TempDir::new("lock");
        let store = Store::open(tmp.path()).unwrap();
        let held = store.try_lock("daemon.lock").unwrap();
        assert!(held.is_some());
        assert!(store.try_lock("daemon.lock").unwrap().is_none());
        drop(held);
        assert!(store.try_lock("daemon.lock").unwrap().is_some());
    }
}
