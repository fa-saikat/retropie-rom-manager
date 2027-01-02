//! Where the emulators a user downloads are kept, and a record of what was
//! installed (#86).
//!
//! RetroPie keeps emulators and their settings in `/opt/retropie`, which
//! belongs to root and is shared by every user. ROM Manager keeps its own
//! in the user's home folder:
//!
//! - `~/.local/share/retropie-rom-manager/cores/`: libretro cores
//! - `~/.local/share/retropie-rom-manager/emulators/<name>/<version>/`:
//!   other programs
//! - `~/.local/share/retropie-rom-manager/installed.json`: the record
//! - `~/.local/share/retropie-rom-manager/artwork/<system>/`: artwork and
//!   game details, when there's no EmulationStation to share them with
//! - `~/.config/retropie-rom-manager/retroarch/`: RetroArch's settings
//! - `~/.cache/retropie-rom-manager/downloads/`: unfinished downloads
//!
//! ROMs and BIOS files aren't kept here: see `library::roms_root` and
//! `config::bios_dir`.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

const APP: &str = "retropie-rom-manager";

/// The folders everything here lives in. Nothing is created until it's
/// written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    data: PathBuf,
    config: PathBuf,
    cache: PathBuf,
}

impl Folders {
    /// The current user's folders. Follows `XDG_DATA_HOME` and the others
    /// when they're set.
    pub fn of_user() -> Result<Self> {
        let app = |dir: Option<PathBuf>| dir.map(|d| d.join(APP)).ok_or_else(|| anyhow!("no home folder found"));
        Ok(Self { data: app(dirs::data_dir())?, config: app(dirs::config_dir())?, cache: app(dirs::cache_dir())? })
    }

    /// Everything under `root`, for tests.
    #[cfg(test)]
    pub fn in_dir(root: &Path) -> Self {
        Self { data: root.join("data"), config: root.join("config"), cache: root.join("cache") }
    }

    pub fn cores(&self) -> PathBuf {
        self.data.join("cores")
    }

    /// The file of the libretro core `id`, installed or not.
    pub fn core(&self, id: &str) -> PathBuf {
        self.cores().join(format!("{id}_libretro.so"))
    }

    /// The build of the core `id` that an update replaced, kept until the new
    /// one has worked.
    pub fn previous_core(&self, id: &str) -> PathBuf {
        self.cores().join("previous").join(format!("{id}_libretro.so"))
    }

    /// The last copy of libretro's list of cores.
    pub fn core_index(&self) -> PathBuf {
        self.cache.join("cores.index")
    }

    /// Where version `version` of the program `name` goes.
    pub fn program(&self, name: &str, version: &str) -> PathBuf {
        self.data.join("emulators").join(name).join(version)
    }

    /// Scraped artwork and game details, by system.
    pub fn artwork(&self) -> PathBuf {
        self.data.join("artwork")
    }

    /// RetroArch's config, core options and controller remaps.
    pub fn retroarch(&self) -> PathBuf {
        self.config.join("retroarch")
    }

    pub fn downloads(&self) -> PathBuf {
        self.cache.join("downloads")
    }

    fn record(&self) -> PathBuf {
        self.data.join("installed.json")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A libretro core.
    Core,
    /// A program of its own, in a folder per version.
    Program,
}

/// One thing ROM Manager installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub kind: Kind,
    /// The core's id, or the program's name.
    pub name: String,
    /// The version, or the build date (`2026-12-30`) for a core.
    pub version: String,
    /// Where it is, from the data folder: `cores/snes9x_libretro.so`.
    path: PathBuf,
    /// Size on disk, in bytes.
    pub size: u64,
    /// The version in `Folders::previous_core`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// A newer version the user went back from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<String>,
}

impl Installed {
    /// `path` is a file or folder inside `folders`' data folder.
    pub fn new(folders: &Folders, kind: Kind, name: &str, version: &str, path: &Path, size: u64) -> Result<Self> {
        let relative = path
            .strip_prefix(&folders.data)
            .ok()
            .filter(|p| stays_inside(p))
            .ok_or_else(|| anyhow!("{} isn't in ROM Manager's folder", path.display()))?;
        Ok(Self { kind, name: name.into(), version: version.into(), path: relative.into(), size, previous: None, rejected: None })
    }

    /// Where it is on disk. None if the record names a place outside the
    /// data folder, so an edited or damaged record can't point an update or
    /// a removal at the user's other files.
    pub fn path(&self, folders: &Folders) -> Option<PathBuf> {
        stays_inside(&self.path).then(|| folders.data.join(&self.path))
    }
}

/// `path` is relative, not empty, and doesn't climb out with `..`.
fn stays_inside(path: &Path) -> bool {
    path.components().next().is_some() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Everything ROM Manager installed for this user. RetroPie's emulators and
/// the distribution's aren't in it.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    installed: Vec<Installed>,
}

impl Record {
    /// The saved record. Empty if there is none yet. A damaged one is kept
    /// as `installed.json.damaged` and also reads as empty.
    pub fn load(folders: &Folders) -> Self {
        let path = folders.record();
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != ErrorKind::NotFound {
                    log::warn!("couldn't read {}: {err}", path.display());
                }
                return Self::default();
            }
        };
        serde_json::from_slice(&text).unwrap_or_else(|err| {
            log::warn!("{} is damaged, so downloaded emulators need installing again: {err}", path.display());
            if let Err(err) = fs::copy(&path, path.with_extension("json.damaged")) {
                log::warn!("couldn't keep a copy of it: {err}");
            }
            Self::default()
        })
    }

    /// Change the record and save it. Waits for any other ROM Manager that
    /// is changing it, so neither loses the other's entry. If `change` or
    /// saving fails, the file stays as it was.
    pub fn update<T>(folders: &Folders, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        fs::create_dir_all(&folders.data).with_context(|| format!("couldn't create {}", folders.data.display()))?;
        // Unlocked when it's dropped, or if the app crashes.
        let lock = fs::File::create(folders.data.join("installed.lock"))?;
        lock.lock()?;
        let mut record = Self::load(folders);
        let result = change(&mut record)?;
        record.save(folders)?;
        Ok(result)
    }

    /// Written to a temporary file first, so a crash can't leave half a
    /// record.
    fn save(&self, folders: &Folders) -> Result<()> {
        let path = folders.record();
        let mut file = tempfile::NamedTempFile::new_in(&folders.data)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&path).with_context(|| format!("couldn't save {}", path.display()))?;
        Ok(())
    }

    pub fn all(&self) -> &[Installed] {
        &self.installed
    }

    pub fn core(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|i| i.kind == Kind::Core && i.name == id)
    }

    /// Add `item`, in place of an older entry for the same path.
    pub fn add(&mut self, item: Installed) {
        self.installed.retain(|i| i.path != item.path);
        self.installed.push(item);
    }

    /// Forget `item`. Its files aren't touched.
    pub fn forget(&mut self, item: &Installed) {
        self.installed.retain(|i| i.path != item.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(root: &Path) -> Folders {
        Folders::in_dir(root)
    }

    fn core(folders: &Folders, id: &str, date: &str) -> Installed {
        Installed::new(folders, Kind::Core, id, date, &folders.core(id), 10).unwrap()
    }

    #[test]
    fn everything_is_in_the_users_own_folders() {
        let root = Path::new("/home/pi");
        let f = folders(root);
        assert_eq!(f.core("snes9x"), root.join("data/cores/snes9x_libretro.so"));
        assert_eq!(f.program("pcsx2", "2.8.2"), root.join("data/emulators/pcsx2/2.8.2"));
        assert_eq!(f.artwork(), root.join("data/artwork"));
        assert_eq!(f.retroarch(), root.join("config/retroarch"));
        assert_eq!(f.downloads(), root.join("cache/downloads"));
        assert_eq!(f.record(), root.join("data/installed.json"));

        let user = Folders::of_user().unwrap();
        for (dir, base) in [
            (user.cores(), dirs::data_dir()),
            (user.retroarch(), dirs::config_dir()),
            (user.downloads(), dirs::cache_dir()),
        ] {
            assert!(dir.starts_with(base.unwrap().join(APP)), "{}", dir.display());
        }
    }

    #[test]
    fn remembers_what_was_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        assert_eq!(Record::load(&f), Record::default());
        assert!(!f.data.exists(), "reading must not create anything");

        Record::update(&f, |r| {
            r.add(core(&f, "snes9x", "2026-11-01"));
            r.add(core(&f, "mgba", "2026-11-01"));
            Ok(())
        })
        .unwrap();
        // A newer build replaces the old entry.
        Record::update(&f, |r| {
            r.add(core(&f, "snes9x", "2026-12-30"));
            Ok(())
        })
        .unwrap();

        let record = Record::load(&f);
        assert_eq!(record.all().len(), 2);
        let snes9x = record.core("snes9x").unwrap();
        assert_eq!(snes9x.version, "2026-12-30");
        assert_eq!(snes9x.path(&f), Some(f.core("snes9x")));

        let snes9x = snes9x.clone();
        Record::update(&f, |r| {
            r.forget(&snes9x);
            Ok(())
        })
        .unwrap();
        assert!(Record::load(&f).core("snes9x").is_none());
        assert!(Record::load(&f).core("mgba").is_some());
    }

    #[test]
    fn versions_of_a_program_are_separate_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        let mut record = Record::default();
        for version in ["2.8.1", "2.8.2"] {
            let dir = f.program("pcsx2", version);
            record.add(Installed::new(&f, Kind::Program, "pcsx2", version, &dir, 1).unwrap());
        }
        assert_eq!(record.all().len(), 2);
        assert!(record.core("pcsx2").is_none(), "a program isn't a core");
    }

    #[test]
    fn a_damaged_record_reads_as_empty_and_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        fs::create_dir_all(&f.data).unwrap();
        fs::write(f.record(), "{\"installed\": [{\"kind\"").unwrap();
        assert_eq!(Record::load(&f), Record::default());

        Record::update(&f, |r| {
            r.add(core(&f, "mgba", "2026-12-30"));
            Ok(())
        })
        .unwrap();
        assert!(Record::load(&f).core("mgba").is_some());
        let kept = fs::read_to_string(f.data.join("installed.json.damaged")).unwrap();
        assert!(kept.starts_with("{\"installed\": [{"));
    }

    #[test]
    fn a_failed_change_leaves_the_record_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        Record::update(&f, |r| {
            r.add(core(&f, "mgba", "2026-12-30"));
            Ok(())
        })
        .unwrap();
        let before = fs::read(f.record()).unwrap();
        let result: Result<()> = Record::update(&f, |r| {
            r.installed.clear();
            Err(anyhow!("download failed"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(f.record()).unwrap(), before);
    }

    #[test]
    fn never_points_outside_its_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        for path in ["/home/pi/RetroPie/roms", "/opt/retropie/libretrocores/lr-snes9x/snes9x_libretro.so"] {
            assert!(Installed::new(&f, Kind::Core, "x", "1", Path::new(path), 0).is_err(), "{path}");
        }
        let climbing = f.cores().join("../../RetroPie");
        assert!(Installed::new(&f, Kind::Core, "x", "1", &climbing, 0).is_err());
        assert!(Installed::new(&f, Kind::Core, "x", "1", &f.data, 0).is_err(), "the whole folder isn't an entry");

        for path in ["/home/pi/RetroPie/roms", "../../RetroPie", "cores/../../..", ""] {
            let edited = Installed { path: path.into(), ..core(&f, "x", "1") };
            assert_eq!(edited.path(&f), None, "{path:?}");
        }
    }

    #[test]
    fn updates_at_the_same_time_keep_every_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let f = folders(tmp.path());
        std::thread::scope(|s| {
            for n in 0..8 {
                let f = &f;
                s.spawn(move || {
                    Record::update(f, |r| {
                        r.add(core(f, &format!("core{n}"), "2026-12-30"));
                        Ok(())
                    })
                    .unwrap()
                });
            }
        });
        assert_eq!(Record::load(&f).all().len(), 8);
    }
}
