//! What ROM Manager downloaded: listing it, finding updates, going back to
//! the previous build and removing it (#91).
//!
//! Only what's in ROM Manager's own record and folder. RetroPie's emulators
//! and the distribution's are never listed or touched, and neither are
//! games, BIOS files, saves and settings.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use anyhow::{anyhow, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::cores;
use crate::emulators::{self, Core};
use crate::installs::{Folders, Installed, Kind, Record};
use crate::skyscraper_setup;
use crate::systems;

/// libretro rebuilds its cores every night. An update is offered when the
/// installed one is at least this much older.
const UPDATE_DAYS: i64 = 30;

/// Something ROM Manager downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub kind: Kind,
    /// As in the record: the core's id, or the program's name.
    pub id: String,
    pub name: String,
    pub version: String,
    /// Bytes on disk, with the previous build.
    pub size: u64,
    /// The systems it can run.
    pub systems: Vec<&'static str>,
    /// The newer version there is, if it's worth offering.
    pub update: Option<String>,
    /// The build it replaced, kept until this one has worked.
    pub previous: Option<String>,
}

impl Download {
    /// The core it is, if the app still knows it.
    pub fn core(&self) -> Option<&'static Core> {
        emulators::core(&self.id).filter(|_| self.kind == Kind::Core)
    }
}

/// Everything ROM Manager downloaded, by name. `index` is libretro's list
/// of cores (`cores::index`); without it no core shows an update.
pub fn list(folders: &Folders, index: Option<&str>) -> Vec<Download> {
    let record = Record::load(folders);
    let mut all: Vec<Download> = record.all().iter().map(|item| describe(item, folders, index)).collect();
    all.sort_by_key(|d| d.name.to_lowercase());
    all
}

fn describe(item: &Installed, folders: &Folders, index: Option<&str>) -> Download {
    let mut download = Download {
        kind: item.kind,
        id: item.name.clone(),
        name: item.name.clone(),
        version: item.version.clone(),
        size: item.size,
        systems: Vec::new(),
        update: None,
        previous: None,
    };
    if item.kind == Kind::Program {
        if item.name == skyscraper_setup::NAME {
            download.name = "Skyscraper".into();
            download.update = Some(skyscraper_setup::VERSION).filter(|v| *v != item.version).map(String::from);
        }
        return download;
    }
    if let Some(old) = fs::metadata(folders.previous_core(&item.name)).ok().filter(|m| m.is_file()) {
        download.size += old.len();
        download.previous = item.previous.clone();
    }
    if let Some(core) = emulators::core(&item.name) {
        download.name = core.name.into();
        download.systems = systems::SYSTEMS
            .iter()
            .filter(|s| emulators::for_system(s.id).any(|c| c.id == core.id))
            .map(|s| s.short_name)
            .collect();
        download.update = index.and_then(|index| core_update(item, core, folders, index));
    }
    download
}

fn core_update(item: &Installed, core: &Core, folders: &Folders, index: &str) -> Option<String> {
    let (date, crc) = cores::in_index(index, core.id)?;
    // Going back from a build that didn't work shouldn't offer it again.
    let newest_tried = item.rejected.as_deref().map_or(day(&item.version), |r| day(r).max(day(&item.version)))?;
    let due = day(&date)? - newest_tried >= UPDATE_DAYS;
    // A rebuild can also be the same file with a new date.
    (due && !cores::is_build(&item.path(folders)?, crc)).then_some(date)
}

/// `2026-12-30` as a number of days.
fn day(date: &str) -> Option<i64> {
    let mut parts = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Years that start in March, so a leap day is a year's last day.
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    Some(365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + (153 * month + 2) / 5 + day)
}

/// Delete a download and its entry in the record. Only at the place ROM
/// Manager itself puts it: if the record names another, just the entry goes.
pub fn remove(folders: &Folders, download: &Download) -> Result<()> {
    Record::update(folders, |record| {
        let is_it = |i: &&Installed| i.kind == download.kind && i.name == download.id && i.version == download.version;
        let Some(item) = record.all().iter().find(is_it).cloned() else { return Ok(()) };
        delete_files(folders, &item)?;
        record.forget(&item);
        Ok(())
    })
}

/// The files of `item`, if they're where ROM Manager puts them.
pub fn delete_files(folders: &Folders, item: &Installed) -> Result<()> {
    let own = match item.kind {
        Kind::Core => folders.core(&item.name),
        Kind::Program => folders.program(&item.name, &item.version),
    };
    if item.name.is_empty() || item.version.is_empty() || item.path(folders).as_ref() != Some(&own) {
        log::warn!("{item:?} isn't where ROM Manager installs it, so its files stay");
        return Ok(());
    }
    delete(&own)?;
    if item.kind == Kind::Core {
        delete(&folders.previous_core(&item.name))?;
    }
    Ok(())
}

/// Delete a file, or a folder with what's in it. Of a link, only the link.
fn delete(path: &Path) -> Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) => Err(err),
    };
    match result {
        Err(err) if err.kind() != ErrorKind::NotFound => Err(err).with_context(|| format!("couldn't delete {}", path.display())),
        _ => Ok(()),
    }
}

/// Put the build that an update replaced back.
pub fn go_back(folders: &Folders, id: &str) -> Result<()> {
    Record::update(folders, |record| {
        let item = record.core(id).cloned().ok_or_else(|| anyhow!("it isn't installed any more"))?;
        let version = item.previous.clone().ok_or_else(|| anyhow!("there's no previous build"))?;
        let (from, to) = (folders.previous_core(id), folders.core(id));
        let size = fs::metadata(&from).context("the previous build is gone")?.len();
        let mut old = Installed::new(folders, Kind::Core, id, &version, &to, size)?;
        old.rejected = Some(item.version);
        fs::rename(&from, &to)?;
        record.add(old);
        Ok(())
    })
}

/// A game ran with the core `id` and closed normally, so its previous build
/// isn't needed any more.
pub fn worked(folders: &Folders, id: &str) -> Result<()> {
    if !has_previous(folders, id) {
        return Ok(());
    }
    Record::update(folders, |record| {
        if let Some(mut item) = record.core(id).cloned() {
            delete(&folders.previous_core(id))?;
            item.previous = None;
            record.add(item);
        }
        Ok(())
    })
}

/// The core `id` was updated and hasn't worked yet.
pub fn has_previous(folders: &Folders, id: &str) -> bool {
    Record::load(folders).core(id).is_some_and(|i| i.previous.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Every file under `dir` and what's in it.
    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all = Vec::new();
        for entry in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
            if entry.is_dir() && !entry.is_symlink() {
                all.extend(files(&entry));
            } else {
                all.push((entry.clone(), fs::read(&entry).unwrap()));
            }
        }
        all.sort();
        all
    }

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn install(folders: &Folders, id: &str, date: &str) {
        put(&folders.core(id), date);
        let item = Installed::new(folders, Kind::Core, id, date, &folders.core(id), 10).unwrap();
        Record::update(folders, |r| { r.add(item); Ok(()) }).unwrap();
    }

    fn index(date: &str, crc: u32) -> String {
        format!("{date} {crc:08x} snes9x_libretro.so.zip\n")
    }

    #[test]
    fn counts_days() {
        let between = |a, b| day(b).unwrap() - day(a).unwrap();
        assert_eq!(between("2026-12-31", "2027-01-01"), 1);
        assert_eq!(between("2027-02-28", "2027-03-01"), 1);
        assert_eq!(between("2028-02-28", "2028-03-01"), 2, "a leap year");
        assert_eq!(between("2026-01-01", "2027-01-01"), 365);
        for bad in ["", "3.21.2", "2026-13-01", "2026-12", "today"] {
            assert_eq!(day(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_update_is_offered_after_a_month() {
        let tmp = tempfile::tempdir().unwrap();
        let f = Folders::in_dir(tmp.path());
        install(&f, "snes9x", "2026-12-01");
        let update = |index: Option<&str>| list(&f, index).remove(0).update;
        assert_eq!(update(None), None);
        assert_eq!(update(Some(&index("2026-12-30", 1))), None, "29 days");
        assert_eq!(update(Some(&index("2026-12-31", 1))), Some("2026-12-31".into()));
        assert_eq!(update(Some(&index("2026-12-31", crc32fast::hash(b"2026-12-01")))), None, "the same file");
        assert_eq!(update(Some("2026-12-31 00000001 mgba_libretro.so.zip")), None);
    }

    #[test]
    fn says_which_systems_use_a_core() {
        let tmp = tempfile::tempdir().unwrap();
        let f = Folders::in_dir(tmp.path());
        install(&f, "genesis_plus_gx", "2026-12-01");
        install(&f, "gone_from_the_app", "2026-12-01");
        let all = list(&f, None);
        assert_eq!(all[0].name, "Genesis Plus GX");
        assert!(all[0].systems.len() >= 5, "{:?}", all[0].systems);
        assert_eq!((all[1].name.as_str(), all[1].systems.len()), ("gone_from_the_app", 0));
    }

    #[test]
    fn goes_back_to_the_previous_build_until_the_new_one_worked() {
        let tmp = tempfile::tempdir().unwrap();
        let f = Folders::in_dir(tmp.path());
        let update = || {
            install(&f, "snes9x", "2026-12-31");
            put(&f.previous_core("snes9x"), "2026-11-01");
            Record::update(&f, |r| {
                let mut item = r.core("snes9x").unwrap().clone();
                item.previous = Some("2026-11-01".into());
                r.add(item);
                Ok(())
            })
            .unwrap();
        };
        update();
        assert_eq!(list(&f, None)[0].previous.as_deref(), Some("2026-11-01"));
        go_back(&f, "snes9x").unwrap();
        assert_eq!(fs::read(f.core("snes9x")).unwrap(), b"2026-11-01");
        let item = list(&f, Some(&index("2027-01-15", 1))).remove(0);
        assert_eq!((item.version.as_str(), item.previous, item.update), ("2026-11-01", None, None), "not offered again so soon");
        assert!(list(&f, Some(&index("2027-01-30", 1)))[0].update.is_some());
        assert!(go_back(&f, "snes9x").is_err());

        update();
        worked(&f, "snes9x").unwrap();
        assert!(!f.previous_core("snes9x").exists() && !has_previous(&f, "snes9x"));
        assert_eq!(fs::read(f.core("snes9x")).unwrap(), b"2026-12-31");
        worked(&f, "never_installed").unwrap();
    }

    #[test]
    fn removing_deletes_only_its_own_files() {
        let tmp = tempfile::tempdir().unwrap();
        let f = Folders::in_dir(tmp.path());
        for file in ["RetroPie/roms/snes/Game.srm", "RetroPie/BIOS/gba_bios.bin", "data/artwork/snes/gamelist.xml", "config/retroarch/retroarch.cfg"] {
            put(&tmp.path().join(file), "the user's");
        }
        install(&f, "mgba", "2026-12-01");
        let keep: Vec<_> = files(tmp.path()).into_iter().filter(|(p, _)| !p.ends_with("installed.json")).collect();

        install(&f, "snes9x", "2026-12-01");
        put(&f.previous_core("snes9x"), "old");
        let skyscraper = f.program("skyscraper", "1");
        put(&skyscraper.join("AppRun"), "");
        // A link inside it leads out of the folder.
        std::os::unix::fs::symlink(tmp.path().join("RetroPie"), skyscraper.join("roms")).unwrap();
        let item = Installed::new(&f, Kind::Program, "skyscraper", "1", &skyscraper, 1).unwrap();
        Record::update(&f, |r| { r.add(item); Ok(()) }).unwrap();

        for download in list(&f, None).iter().filter(|d| d.id != "mgba") {
            remove(&f, download).unwrap();
        }
        let left: Vec<_> = files(tmp.path()).into_iter().filter(|(p, _)| !p.ends_with("installed.json")).collect();
        assert_eq!(left, keep);
        assert_eq!(list(&f, None).len(), 1);
    }

    #[test]
    fn a_recorded_path_that_points_elsewhere_deletes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let f = Folders::in_dir(tmp.path());
        let rom = tmp.path().join("RetroPie/roms/snes/Game.sfc");
        put(&rom, "game");
        put(&f.artwork().join("snes/gamelist.xml"), "artwork");
        let outside = rom.display().to_string();
        for path in [outside.as_str(), "../RetroPie/roms", "../RetroPie", "artwork", "artwork/snes", "cores", "installed.json", ""] {
            for (kind, name, version) in [("core", "snes9x", "1"), ("program", "skyscraper", "1"), ("program", "..", ".."), ("core", "../../RetroPie/x", "1"), ("program", "", "")] {
                let json = serde_json::json!({ "installed": [{ "kind": kind, "name": name, "version": version, "path": path, "size": 1 }] });
                put(&tmp.path().join("data/installed.json"), &json.to_string());
                let before: Vec<_> = files(tmp.path()).into_iter().filter(|(p, _)| !p.ends_with("installed.json")).collect();
                remove(&f, &list(&f, None)[0]).unwrap();
                let after: Vec<_> = files(tmp.path()).into_iter().filter(|(p, _)| !p.ends_with("installed.json")).collect();
                let lock = tmp.path().join("data/installed.lock");
                let same = |v: Vec<(PathBuf, Vec<u8>)>| v.into_iter().filter(|(p, _)| *p != lock).collect::<Vec<_>>();
                assert_eq!(same(after), same(before), "{kind} {name} {path}");
                assert!(list(&f, None).is_empty());
            }
        }
    }
}
