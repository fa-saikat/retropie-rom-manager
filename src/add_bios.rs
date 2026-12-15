//! Add BIOS (#75): recognise the files the user picks, by checksum first
//! and then by name, and copy each one under the name and into the folder
//! its emulator looks in. Also what the BIOS list shows: each file the
//! emulator uses, and whether it's there.
//!
//! What a file is and where it goes come from the table in `bios`. Nothing
//! is downloaded, and nothing already there is replaced unless the user
//! says so.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context as _, Result};
use md5::{Digest, Md5};

use crate::bios::{self, BiosFile, Folders, Requirement};
use crate::library::{self, file_name};

/// Files bigger than this aren't BIOS files, so they aren't read to be
/// matched. The biggest in the table are a few MB.
const MAX_SIZE: u64 = 16 << 20;

fn md5_of(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Md5::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn file_md5(path: &Path) -> Option<String> {
    md5_of(fs::File::open(path).ok()?).ok()
}

/// The last part of a table path or zip member name: `dc_boot.bin`.
fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// How well a file fits the table entry it was matched to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// A known-good checksum, or the right name where none is known.
    Good,
    /// The right name with another checksum: a different revision, which
    /// may not work.
    OtherRevision,
}

impl Fit {
    fn of(file: &BiosFile, md5: Option<&str>) -> Self {
        match md5 {
            Some(md5) if !file.md5.is_empty() && !file.md5.contains(&md5) => Fit::OtherRevision,
            _ => Fit::Good,
        }
    }
}

/// The table entry a picked file was recognised as.
#[derive(Debug, Clone, Copy)]
pub struct Found {
    pub requirement: &'static Requirement,
    pub file: &'static BiosFile,
    pub fit: Fit,
}

/// Which of `requirements` (the first fitting one) a file named `name`
/// with checksum `md5` is. The checksum wins, so a correct file with the
/// wrong name (`SCPH-5501.BIN`) is still found; then the name, ignoring case.
fn identify(name: &str, md5: Option<&str>, requirements: &[&'static Requirement]) -> Option<Found> {
    let files = || requirements.iter().flat_map(|r| r.one_of.iter().map(move |f| (*r, f)));
    if let Some((requirement, file)) = md5.and_then(|m| files().find(|(_, f)| f.md5.contains(&m))) {
        return Some(Found { requirement, file, fit: Fit::Good });
    }
    files()
        .find(|(_, f)| base_name(f.path).eq_ignore_ascii_case(name))
        .map(|(requirement, file)| Found { requirement, file, fit: Fit::of(file, md5) })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    File(PathBuf),
    /// A file inside a zip, by its index there.
    Member { zip: PathBuf, index: usize },
}

/// What's already where a file would go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Nothing,
    /// The same file: nothing to do.
    Same,
    /// A different file, replaced only if the user says so.
    Different,
}

impl Existing {
    /// What's at `dest`, for a file of `size` bytes whose checksum `md5`
    /// gives. Hashed only when the sizes match.
    fn at(dest: &Path, size: u64, md5: impl FnOnce() -> Option<String>) -> Self {
        match fs::metadata(dest) {
            Err(_) => Existing::Nothing,
            Ok(meta) if meta.len() == size && md5().is_some_and(|m| file_md5(dest).as_deref() == Some(m.as_str())) => {
                Existing::Same
            }
            Ok(_) => Existing::Different,
        }
    }
}

/// One file to add, and what adding it would do.
#[derive(Debug, Clone)]
pub struct Item {
    /// What the user picked: `SCPH-5501.BIN`, or `bios.zip: SCPH-5501.BIN`.
    pub name: String,
    source: Source,
    /// None when no emulator for the system uses it.
    pub found: Option<Found>,
    /// Where it goes. An unknown file keeps its name, in the BIOS folder.
    pub dest: PathBuf,
    pub existing: Existing,
}

impl Item {
    /// The name it's copied under, with any folder: `dc/dc_boot.bin`.
    pub fn dest_name(&self) -> String {
        match self.found {
            Some(found) => found.file.path.to_string(),
            None => file_name(&self.dest),
        }
    }
}

/// Extensions of the files any emulator for `system` uses, and `.zip`:
/// what the file browser shows for Add BIOS.
pub fn extensions(system: &str) -> Vec<&'static str> {
    let mut exts: Vec<&'static str> = bios::requirements_for(system, None)
        .iter()
        .flat_map(|r| r.one_of)
        .filter_map(|f| f.path.rfind('.').map(|i| &f.path[i..]))
        .chain([".zip"])
        .collect();
    exts.sort_unstable();
    exts.dedup();
    exts
}

/// What to do with each picked file, for `system` whose emulator is `core`.
/// A zip is looked inside, unless the zip itself is a file the table lists
/// (an arcade BIOS set like `neogeo.zip`) or nothing inside it is known.
pub fn plan(paths: &[PathBuf], system: &str, core: Option<&str>, folders: &Folders) -> Vec<Item> {
    plan_with(paths, &bios::requirements_for(system, core), folders)
}

fn plan_with(paths: &[PathBuf], requirements: &[&'static Requirement], folders: &Folders) -> Vec<Item> {
    let mut items = Vec::new();
    for path in paths {
        let Ok(meta) = fs::metadata(path) else { continue };
        let name = file_name(path);
        let is_zip = library::ext_lower(path) == ".zip";
        // A zip is known by its name (BIOS sets vary, so none has a checksum);
        // anything else is hashed, unless it's too big to be a BIOS.
        let md5 = (!is_zip && meta.len() <= MAX_SIZE).then(|| file_md5(path)).flatten();
        let found = identify(&name, md5.as_deref(), requirements);
        if found.is_none() && is_zip {
            let inside = zip_members(path, requirements, folders);
            if !inside.is_empty() {
                items.extend(inside);
                continue;
            }
        }
        let dest = match found {
            Some(f) => folders.path(f.requirement.places[0], f.file),
            None => folders.bios.join(&name),
        };
        let existing = Existing::at(&dest, meta.len(), || md5.clone().or_else(|| file_md5(path)));
        items.push(Item { name, source: Source::File(path.clone()), found, dest, existing });
    }
    // The same BIOS picked twice, or two copies of it: the first one goes.
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.dest.clone()));
    items
}

/// The files inside the zip at `path` that the table knows. Others are
/// left in the zip.
fn zip_members(path: &Path, requirements: &[&'static Requirement], folders: &Folders) -> Vec<Item> {
    let Some(mut archive) = fs::File::open(path).ok().and_then(|f| zip::ZipArchive::new(f).ok()) else {
        return Vec::new();
    };
    let zip_name = file_name(path);
    let mut items = Vec::new();
    for index in 0..archive.len() {
        let Ok(member) = archive.by_index(index) else { continue };
        if member.is_dir() || member.size() > MAX_SIZE {
            continue;
        }
        let (name, size) = (base_name(member.name()).to_string(), member.size());
        let Ok(md5) = md5_of(member) else { continue };
        if let Some(found) = identify(&name, Some(&md5), requirements) {
            let dest = folders.path(found.requirement.places[0], found.file);
            let existing = Existing::at(&dest, size, || Some(md5));
            let source = Source::Member { zip: path.to_path_buf(), index };
            items.push(Item { name: format!("{zip_name}: {name}"), source, found: Some(found), dest, existing });
        }
    }
    items
}

/// Copy `item` into place, making its folder if needed. A file already
/// there is replaced only when `replace` is set.
pub fn install(item: &Item, replace: bool) -> Result<()> {
    let dir = item.dest.parent().context("no folder to copy into")?;
    fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    // Copied next to its final name first, so a failed copy leaves nothing.
    let mut tmp = tempfile::Builder::new().prefix(".retropie-rom-manager-").tempfile_in(dir)?;
    match &item.source {
        Source::File(path) => io::copy(&mut fs::File::open(path)?, &mut tmp)?,
        Source::Member { zip, index } => {
            let mut archive = zip::ZipArchive::new(fs::File::open(zip)?)?;
            let mut member = archive.by_index(*index)?;
            io::copy(&mut member, &mut tmp)?
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file().set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    let persisted = if replace { tmp.persist(&item.dest) } else { tmp.persist_noclobber(&item.dest) };
    persisted.map_err(|err| match err.error.kind() {
        io::ErrorKind::AlreadyExists => anyhow!("{} is already there", item.dest_name()),
        _ => err.error.into(),
    })?;
    Ok(())
}

/// One file an emulator uses, as the BIOS list shows it.
#[derive(Debug, Clone)]
pub struct FileStatus {
    pub file: &'static BiosFile,
    /// Where it is and how well it fits, if it's there.
    pub found: Option<(PathBuf, Fit)>,
}

/// Each requirement `core` has for `system`, with its files and whether
/// each is there. Reads and hashes the files: call it off the UI thread.
pub fn statuses(system: &str, core: &str, folders: &Folders) -> Vec<(&'static Requirement, Vec<FileStatus>)> {
    let Some(emulator) = bios::emulator(core) else { return Vec::new() };
    emulator
        .needs_for(system)
        .map(|requirement| {
            let files = requirement
                .one_of
                .iter()
                .map(|file| FileStatus {
                    file,
                    found: bios::locate(requirement, file, folders).map(|at| {
                        let fit = Fit::of(file, file_md5(&at).as_deref());
                        (at, fit)
                    }),
                })
                .collect();
            (requirement, files)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::bios::{Need, Place, When};

    const ABC: &str = "900150983cd24fb0d6963f7d28e17f72"; // md5("abc")
    const XYZ: &str = "d16fb36f0911f878998c136191af705e"; // md5("xyz")

    static PSX: Requirement = Requirement {
        what: "PlayStation BIOS",
        systems: &["psx"],
        need: Need::Required,
        places: &[Place::BiosDir],
        when: When::Always,
        one_of: &[BiosFile { path: "scph5501.bin", region: Some("USA"), md5: &[ABC] }],
    };
    static DREAMCAST: Requirement = Requirement {
        what: "Dreamcast BIOS",
        systems: &["dreamcast"],
        need: Need::Optional,
        places: &[Place::BiosDir],
        when: When::Always,
        one_of: &[BiosFile { path: "dc/dc_boot.bin", region: None, md5: &[XYZ] }],
    };
    static NEOGEO: Requirement = Requirement {
        what: "Neo Geo BIOS set",
        systems: &["neogeo"],
        need: Need::Required,
        places: &[Place::BiosSubdir("fbneo"), Place::RomDir],
        when: When::Always,
        one_of: &[BiosFile { path: "neogeo.zip", region: None, md5: &[] }],
    };
    fn table() -> Vec<&'static Requirement> {
        vec![&PSX, &DREAMCAST, &NEOGEO]
    }

    struct Setup {
        _tmp: tempfile::TempDir,
        picked: PathBuf,
        bios: PathBuf,
        roms: PathBuf,
    }

    fn setup() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let (picked, bios, roms) = (tmp.path().join("Downloads"), tmp.path().join("BIOS"), tmp.path().join("roms"));
        for dir in [&picked, &roms] {
            fs::create_dir_all(dir).unwrap();
        }
        // The BIOS folder may not exist yet.
        Setup { _tmp: tmp, picked, bios, roms }
    }

    impl Setup {
        fn folders(&self) -> Folders<'_> {
            Folders { bios: &self.bios, roms: &self.roms }
        }

        fn pick(&self, name: &str, body: &[u8]) -> PathBuf {
            let path = self.picked.join(name);
            fs::write(&path, body).unwrap();
            path
        }

        fn pick_zip(&self, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
            let path = self.picked.join(name);
            let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            for (member, body) in members {
                zip.start_file(*member, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(body).unwrap();
            }
            zip.finish().unwrap();
            path
        }

        fn plan(&self, paths: &[PathBuf]) -> Vec<Item> {
            plan_with(paths, &table(), &self.folders())
        }
    }

    #[test]
    fn a_correctly_named_file_is_copied_into_the_bios_folder() {
        let s = setup();
        let items = s.plan(&[s.pick("scph5501.bin", b"abc")]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].found.unwrap().fit, Fit::Good);
        assert_eq!(items[0].existing, Existing::Nothing);
        install(&items[0], false).unwrap();
        assert_eq!(fs::read(s.bios.join("scph5501.bin")).unwrap(), b"abc");
    }

    #[test]
    fn a_misnamed_file_with_a_known_checksum_gets_the_expected_name() {
        let s = setup();
        let items = s.plan(&[s.pick("PSX - SCPH-5501.BIN", b"abc")]);
        assert_eq!(items[0].dest, s.bios.join("scph5501.bin"));
        assert_eq!(items[0].dest_name(), "scph5501.bin");
        install(&items[0], false).unwrap();
        assert!(s.bios.join("scph5501.bin").is_file());
    }

    #[test]
    fn subfolders_from_the_table_are_kept() {
        let s = setup();
        let items = s.plan(&[s.pick("Dreamcast BIOS.bin", b"xyz")]);
        assert_eq!(items[0].dest, s.bios.join("dc").join("dc_boot.bin"));
        install(&items[0], false).unwrap();
        assert!(s.bios.join("dc/dc_boot.bin").is_file());
    }

    #[test]
    fn the_right_name_with_another_checksum_is_another_revision() {
        let s = setup();
        let items = s.plan(&[s.pick("SCPH5501.BIN", b"not the one")]);
        assert_eq!(items[0].found.unwrap().fit, Fit::OtherRevision);
        assert_eq!(items[0].dest, s.bios.join("scph5501.bin"));
    }

    #[test]
    fn an_arcade_bios_set_is_copied_as_the_zip_itself() {
        let s = setup();
        let zip = s.pick_zip("NEOGEO.ZIP", &[("sp-s2.sp1", b"abc")]);
        let items = s.plan(&[zip]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].found.unwrap().fit, Fit::Good);
        assert_eq!(items[0].dest, s.bios.join("fbneo").join("neogeo.zip"));
        install(&items[0], false).unwrap();
        // Still a zip, not what was inside it.
        assert!(zip::ZipArchive::new(fs::File::open(s.bios.join("fbneo/neogeo.zip")).unwrap()).is_ok());
    }

    #[test]
    fn known_files_inside_a_zip_are_copied_and_the_rest_left() {
        let s = setup();
        let zip = s.pick_zip(
            "bios pack.zip",
            &[("PSX/SCPH-5501.BIN", b"abc"), ("dc_boot.bin", b"xyz"), ("readme.txt", b"hello")],
        );
        let items = s.plan(&[zip]);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["bios pack.zip: SCPH-5501.BIN", "bios pack.zip: dc_boot.bin"]);
        for item in &items {
            install(item, false).unwrap();
        }
        assert_eq!(fs::read(s.bios.join("scph5501.bin")).unwrap(), b"abc");
        assert_eq!(fs::read(s.bios.join("dc/dc_boot.bin")).unwrap(), b"xyz");
        assert!(!s.bios.join("readme.txt").exists());
    }

    #[test]
    fn an_unknown_file_keeps_its_name_and_a_zip_of_unknowns_stays_whole() {
        let s = setup();
        let items = s.plan(&[s.pick("notes.txt", b"hello"), s.pick_zip("game.zip", &[("game.sfc", b"rom")])]);
        assert!(items.iter().all(|i| i.found.is_none()));
        assert_eq!(items[0].dest, s.bios.join("notes.txt"));
        assert_eq!(items[1].dest, s.bios.join("game.zip"));
    }

    #[test]
    fn nothing_is_replaced_unless_asked() {
        let s = setup();
        fs::create_dir_all(&s.bios).unwrap();
        fs::write(s.bios.join("scph5501.bin"), b"older").unwrap();
        let items = s.plan(&[s.pick("scph5501.bin", b"abc")]);
        assert_eq!(items[0].existing, Existing::Different);
        assert!(install(&items[0], false).is_err());
        assert_eq!(fs::read(s.bios.join("scph5501.bin")).unwrap(), b"older");
        install(&items[0], true).unwrap();
        assert_eq!(fs::read(s.bios.join("scph5501.bin")).unwrap(), b"abc");
        // Now it's the same file.
        assert_eq!(s.plan(&[s.pick("scph5501.bin", b"abc")])[0].existing, Existing::Same);
        // No stray temporary files are left behind.
        assert_eq!(fs::read_dir(&s.bios).unwrap().count(), 1);
    }

    #[test]
    fn the_same_bios_picked_twice_is_added_once() {
        let s = setup();
        let items = s.plan(&[s.pick("scph5501.bin", b"abc"), s.pick("SCPH-5501 copy.bin", b"abc")]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "scph5501.bin");
    }

    #[test]
    fn real_table_recognises_files_for_the_selected_emulator_first() {
        let s = setup();
        // Neo Geo with MAME: the BIOS set goes next to the games.
        let items = plan(&[s.pick_zip("neogeo.zip", &[])], "neogeo", Some("mame2003"), &s.folders());
        assert_eq!(items[0].dest, s.roms.join("neogeo.zip"));
        // With FinalBurn Neo: in the BIOS folder's fbneo folder.
        let items = plan(&[s.pick_zip("neogeo.zip", &[])], "neogeo", Some("fbneo"), &s.folders());
        assert_eq!(items[0].dest, s.bios.join("fbneo").join("neogeo.zip"));
    }

    #[test]
    fn the_browser_shows_the_kinds_of_file_a_system_uses() {
        assert_eq!(extensions("psx"), [".bin", ".zip"]);
        assert_eq!(extensions("atarilynx"), [".img", ".zip"]);
        assert_eq!(extensions("n64"), [".zip"]);
    }

    #[test]
    fn the_list_says_which_files_are_there_and_which_are_another_revision() {
        let s = setup();
        fs::create_dir_all(&s.bios).unwrap();
        fs::write(s.bios.join("scph5501.bin"), b"another revision").unwrap();
        let list = statuses("psx", "swanstation", &s.folders());
        assert_eq!(list.len(), 1);
        let files = &list[0].1;
        let usa = files.iter().find(|f| f.file.path == "scph5501.bin").unwrap();
        assert_eq!(usa.found, Some((s.bios.join("scph5501.bin"), Fit::OtherRevision)));
        let japan = files.iter().find(|f| f.file.path == "scph5500.bin").unwrap();
        assert!(japan.found.is_none());
        assert!(statuses("n64", "mupen64plus_next", &s.folders()).is_empty());
    }
}
