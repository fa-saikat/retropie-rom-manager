//! Installs libretro cores from libretro's own server (#76).
//!
//! Some cores' licences forbid selling them, so a distribution that's sold
//! can't ship them. People can still download them for themselves, which is
//! why this never uses a distribution's mirror, and why the interface shows
//! the licence (`emulators::Core`) before the download starts.
//!
//! The server rebuilds its cores every night. `.index-extended` lists each
//! one's build date and the CRC-32 of the core inside the zip.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use crate::download::{self, Checksum, Client, Error, OnProgress};
use crate::emulators::Core;
use crate::installs::{Folders, Installed, Kind, Record};
use crate::support::{self, Support};

const SERVER: &str = "https://buildbot.libretro.com/nightly/linux/x86_64/latest";

/// A core as the server has it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub core: &'static Core,
    /// The day it was built: `2026-12-30`.
    pub date: String,
    /// Size of the download in bytes, with the support files that aren't
    /// there yet, if the server says.
    pub size: Option<u64>,
    /// Of the core itself, not of the zip it's in.
    crc: u32,
}

/// Look `core` up on the server, to show its size or to see whether it's
/// newer. `Error::NotFound` if the server doesn't have it.
pub fn find(core: &'static Core, bios: &Path, cancel: &AtomicBool) -> Result<Available, Error> {
    Server::libretro().find(core, bios, cancel)
}

/// Download `core` and install it for this user, in place of an older one,
/// with the support files it needs in the BIOS folder `bios`. If anything
/// fails, the older one stays.
pub fn install(
    core: &'static Core,
    folders: &Folders,
    bios: &Path,
    cancel: &AtomicBool,
    on_progress: OnProgress,
) -> Result<Installed, Error> {
    Server::libretro().install_all(core, folders, bios, cancel, on_progress)
}

/// How long a copy of the list is good for.
const INDEX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// libretro's list of cores, asked for at most once a day. None if there's
/// no copy of today's and the server can't be reached.
pub fn index(folders: &Folders) -> Option<String> {
    Server::libretro().index(folders)
}

/// `file` is the build with this CRC-32.
pub fn is_build(file: &Path, crc: u32) -> bool {
    Checksum::Crc32(crc).check(file).is_ok()
}

struct Server {
    url: String,
    /// Where the support files are.
    support: String,
    client: Client,
}

impl Server {
    fn libretro() -> Self {
        Self { url: SERVER.into(), support: support::SERVER.into(), client: Client::https() }
    }

    fn zip_url(&self, core: &Core) -> String {
        format!("{}/{}_libretro.so.zip", self.url, core.id)
    }

    /// `core`'s build date and CRC-32. `fresh` gets past copies of the list
    /// that caches between us and the server keep for some hours.
    fn listed(&self, core: &Core, fresh: bool, cancel: &AtomicBool) -> Result<(String, u32), Error> {
        let mut url = format!("{}/.index-extended", self.url);
        if fresh {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            url += &format!("?{}", now.as_secs());
        }
        in_index(&self.client.text(&url, cancel)?, core.id).ok_or(Error::NotFound)
    }

    fn index(&self, folders: &Folders) -> Option<String> {
        let copy = folders.core_index();
        // An age in the future is an error, so that's asked for again too.
        let age = fs::metadata(&copy).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age < INDEX_AGE) {
            return fs::read_to_string(&copy).ok();
        }
        let text = self.client.text(&format!("{}/.index-extended", self.url), &AtomicBool::new(false));
        let text = text.inspect_err(|err| log::info!("couldn't look for updates: {err}")).ok()?;
        let saved = copy.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&copy, &text));
        if let Err(err) = saved {
            log::warn!("couldn't save {}: {err}", copy.display());
        }
        Some(text)
    }

    fn find(&self, core: &'static Core, bios: &Path, cancel: &AtomicBool) -> Result<Available, Error> {
        let (date, crc) = self.listed(core, false, cancel)?;
        let mut size = self.client.size(&self.zip_url(core), cancel)?;
        if let Some(support) = self.needed_support(core, bios) {
            size = size.zip(support.size(&self.client, &self.support, cancel)?).map(|(a, b)| a + b);
        }
        Ok(Available { core, date, size, crc })
    }

    fn needed_support(&self, core: &Core, bios: &Path) -> Option<&'static Support> {
        support::for_core(core.id).filter(|_| !support::is_complete(core.id, bios))
    }

    /// The support files, then the core, so a core that's there has them.
    /// The progress counts both as one download.
    fn install_all(
        &self,
        core: &'static Core,
        folders: &Folders,
        bios: &Path,
        cancel: &AtomicBool,
        on_progress: OnProgress,
    ) -> Result<Installed, Error> {
        let Some(support) = self.needed_support(core, bios) else {
            return self.install(core, folders, cancel, on_progress);
        };
        let first = support.size(&self.client, &self.support, cancel)?;
        let second = self.client.size(&self.zip_url(core), cancel)?;
        let total = first.zip(second).map(|(a, b)| a + b);
        support.install(&self.client, &self.support, bios, &folders.downloads(), cancel, &|done, _| on_progress(done, total))?;
        self.install(core, folders, cancel, &|done, _| on_progress(first.unwrap_or(0) + done, total))
    }

    fn install(&self, core: &'static Core, folders: &Folders, cancel: &AtomicBool, on_progress: OnProgress) -> Result<Installed, Error> {
        let (mut date, crc) = self.listed(core, false, cancel)?;
        let zip = self.client.fetch(&self.zip_url(core), &folders.downloads(), None, cancel, on_progress)?;
        let unpacked = download::unpack(&zip, &folders.cores(), cancel);
        // Unpacked or damaged, the zip has done its job.
        if let Err(err) = fs::remove_file(&zip) {
            log::warn!("couldn't delete {}: {err}", zip.display());
        }
        let unpacked = unpacked?;
        let to = folders.core(core.id);
        let file = unpacked.path().join(to.file_name().expect("a core has a file name"));
        if !file.is_file() {
            log::warn!("{core:?} isn't in its zip");
            return Err(Error::Damaged);
        }
        if let Err(err) = Checksum::Crc32(crc).check(&file) {
            // It may have been rebuilt since the list was read.
            let (new_date, new_crc) = self.listed(core, true, cancel)?;
            if new_crc == crc {
                return Err(err);
            }
            Checksum::Crc32(new_crc).check(&file)?;
            date = new_date;
        }
        if !is_x86_64_library(&file)? {
            return Err(Error::Other(format!("The server's {} isn't for this kind of computer.", core.name)));
        }
        let size = fs::metadata(&file)?.len();
        let mut installed = Installed::new(folders, Kind::Core, core.id, &date, &to, size).map_err(other)?;
        // In one step, so the file and its entry change together.
        Record::update(folders, |record| {
            installed.previous = record.core(core.id).and_then(|old| keep_previous(old, &date, folders));
            download::install(&file, &to)?;
            record.add(installed.clone());
            Ok(())
        })
        .map_err(|err| err.downcast::<Error>().unwrap_or_else(other))?;
        Ok(installed)
    }
}

/// Keep a copy of the core `old` before version `new` takes its place. If
/// the copy of an earlier one is still there, `old` never worked, so that
/// one stays. Returns the version kept.
fn keep_previous(old: &Installed, new: &str, folders: &Folders) -> Option<String> {
    let (now, previous) = (folders.core(&old.name), folders.previous_core(&old.name));
    if let Some(kept) = old.previous.as_ref().filter(|_| previous.is_file()) {
        return Some(kept.clone());
    }
    if old.version == new || !now.is_file() {
        return None;
    }
    let _ = fs::remove_file(&previous);
    let kept = fs::create_dir_all(previous.parent()?)
        // Not every drive can have two names for a file.
        .and_then(|()| fs::hard_link(&now, &previous).or_else(|_| fs::copy(&now, &previous).map(drop)));
    match kept {
        Ok(()) => Some(old.version.clone()),
        Err(err) => {
            log::warn!("couldn't keep the previous {}: {err}", old.name);
            None
        }
    }
}

fn other(err: anyhow::Error) -> Error {
    Error::Other(format!("{err:#}"))
}

/// Find a core in `.index-extended`, which has lines like
/// `2026-12-30 e67790b8 dolphin_libretro.so.zip`.
pub fn in_index(index: &str, id: &str) -> Option<(String, u32)> {
    index.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let (date, crc, file) = (words.next()?, words.next()?, words.next()?);
        (file.strip_suffix("_libretro.so.zip") == Some(id)).then_some(())?;
        Some((date.to_string(), u32::from_str_radix(crc, 16).ok()?))
    })
}

/// `file` is a shared library for 64-bit PCs, going by its ELF header.
fn is_x86_64_library(file: &Path) -> Result<bool, Error> {
    let mut head = Vec::new();
    File::open(file)?.take(20).read_to_end(&mut head)?;
    // 64-bit, little-endian; a shared object (3); for x86-64 (62).
    Ok(head.len() == 20 && head.starts_with(b"\x7fELF\x02\x01") && head[16..20] == [3, 0, 62, 0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulators;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// A server with the given files. An address with a `?` gets its own
    /// file if there is one.
    struct Fake {
        files: Files,
        server: Server,
    }

    impl Fake {
        fn new() -> Self {
            let files = Files::default();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let served = files.clone();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                    let Some(first) = lines.next() else { continue };
                    lines.by_ref().take_while(|l| !l.is_empty()).for_each(drop);
                    let mut words = first.split(' ');
                    let (method, path) = (words.next().unwrap(), words.next().unwrap());
                    let files = served.lock().unwrap();
                    let (plain, query) = path.split_once('?').map_or((path, false), |(p, _)| (p, true));
                    let found = files.get(&format!("{plain}?")).filter(|_| query).or_else(|| files.get(plain));
                    let status = if found.is_some() { "200 OK" } else { "404 Not Found" };
                    let body = found.map(Vec::as_slice).unwrap_or_default();
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    if method != "HEAD" {
                        let _ = stream.write_all(body);
                    }
                }
            });
            Self { files, server: Server { support: format!("{url}/system"), url, client: Client::for_tests() } }
        }

        fn put(&self, path: &str, contents: impl Into<Vec<u8>>) {
            self.files.lock().unwrap().insert(path.into(), contents.into());
        }

        /// Snes9x as `contents`, in the list with `crc`.
        fn snes9x(&self, date: &str, contents: &[u8], crc: u32) {
            self.put("/.index-extended", format!("{date} {crc:08x} snes9x_libretro.so.zip\n"));
            self.put("/snes9x_libretro.so.zip", zipped("snes9x_libretro.so", contents));
        }

        fn install(&self, folders: &Folders) -> Result<Installed, Error> {
            self.server.install(snes9x(), folders, &AtomicBool::new(false), &|_, _| {})
        }
    }

    fn snes9x() -> &'static Core {
        emulators::core("snes9x").unwrap()
    }

    fn zipped(name: &str, contents: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(contents).unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// The start of an ELF file for `machine`, then `rest`.
    fn elf(machine: u8, rest: &str) -> Vec<u8> {
        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(16, 0);
        file.extend([3, 0, machine, 0]);
        file.extend(rest.as_bytes());
        file
    }

    /// The installed core's contents and date, after checking that nothing
    /// else is left.
    fn on_disk(folders: &Folders) -> Option<(Vec<u8>, String)> {
        for (dir, most) in [(folders.cores(), 1), (folders.downloads(), 0)] {
            let files = fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap().path());
            let files: Vec<_> = files.filter(|path| !path.ends_with("previous")).collect();
            assert!(files.len() <= most, "{files:?}");
        }
        let date = Record::load(folders).core("snes9x").map(|i| i.version.clone());
        fs::read(folders.core("snes9x")).ok().map(|core| (core, date.expect("in the record")))
    }

    #[test]
    fn installs_and_updates_a_core() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let folders = Folders::in_dir(tmp.path());
        for (date, text) in [("2026-12-30", "one"), ("2026-12-31", "two")] {
            let core = elf(62, text);
            fake.snes9x(date, &core, crc32fast::hash(&core));
            let installed = fake.install(&folders).unwrap();
            assert_eq!((installed.version.as_str(), installed.size), (date, core.len() as u64));
            assert_eq!(installed.path(&folders), Some(folders.core("snes9x")));
            assert_eq!(on_disk(&folders), Some((core, date.into())));
        }
        assert_eq!(Record::load(&folders).all().len(), 1);
    }

    #[test]
    fn an_update_keeps_the_last_build_that_worked() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let folders = Folders::in_dir(tmp.path());
        let install = |date: &str, text: &str| {
            let core = elf(62, text);
            fake.snes9x(date, &core, crc32fast::hash(&core));
            fake.install(&folders).unwrap().previous
        };
        let kept = || fs::read(folders.previous_core("snes9x")).ok();
        assert_eq!(install("2026-10-01", "one"), None);
        assert_eq!(install("2026-10-01", "one"), None, "the same build again");
        assert_eq!(kept(), None);
        assert_eq!(install("2026-11-01", "two").as_deref(), Some("2026-10-01"));
        // "two" never ran, so "one" is still the one to go back to.
        assert_eq!(install("2026-12-01", "three").as_deref(), Some("2026-10-01"));
        assert_eq!(kept(), Some(elf(62, "one")));
        assert_eq!(on_disk(&folders), Some((elf(62, "three"), "2026-12-01".into())));
    }

    #[test]
    fn asks_for_the_list_once_a_day() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let folders = Folders::in_dir(tmp.path());
        let index = || fake.server.index(&folders);
        assert_eq!(index(), None, "no list, and nothing is saved");
        fake.put("/.index-extended", "one");
        assert_eq!(index().as_deref(), Some("one"));
        fake.put("/.index-extended", "two");
        assert_eq!(index().as_deref(), Some("one"));
        for from_now in [-25 * 3600, 3600] {
            let now = SystemTime::now();
            let hours = Duration::from_secs(i64::abs(from_now) as u64);
            let at = if from_now < 0 { now - hours } else { now + hours };
            fs::write(folders.core_index(), "old").unwrap();
            File::options().write(true).open(folders.core_index()).unwrap().set_modified(at).unwrap();
            assert_eq!(index().as_deref(), Some("two"));
        }
    }

    #[test]
    fn a_bad_download_keeps_the_working_core() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let folders = Folders::in_dir(tmp.path());
        let good = elf(62, "good");
        fake.snes9x("2026-12-30", &good, crc32fast::hash(&good));
        fake.install(&folders).unwrap();

        let new = elf(62, "new");
        fake.snes9x("2026-12-31", &new, 1);
        assert!(matches!(fake.install(&folders), Err(Error::Damaged)), "wrong CRC-32");
        let arm = elf(183, "arm64");
        fake.snes9x("2026-12-31", &arm, crc32fast::hash(&arm));
        assert!(matches!(fake.install(&folders), Err(Error::Other(_))), "for another computer");
        fake.put("/snes9x_libretro.so.zip", zipped("other_libretro.so", &new));
        assert!(matches!(fake.install(&folders), Err(Error::Damaged)), "another core");
        fake.put("/snes9x_libretro.so.zip", "<html>");
        assert!(matches!(fake.install(&folders), Err(Error::Damaged)), "not a zip");
        assert_eq!(on_disk(&folders), Some((good, "2026-12-30".into())));
    }

    #[test]
    fn a_core_rebuilt_since_the_list_was_cached_is_fine() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let folders = Folders::in_dir(tmp.path());
        let core = elf(62, "new");
        fake.snes9x("2026-12-30", &core, 1);
        fake.put("/.index-extended?", format!("2026-12-31 {:08x} snes9x_libretro.so.zip", crc32fast::hash(&core)));
        assert_eq!(fake.install(&folders).unwrap().version, "2026-12-31");
    }

    #[test]
    fn finds_what_the_server_has() {
        let fake = Fake::new();
        let find = |core| fake.server.find(core, Path::new("/none"), &AtomicBool::new(false));
        fake.snes9x("2026-12-30", b"x", 0xab);
        let found = find(snes9x()).unwrap();
        assert_eq!((found.date.as_str(), found.crc), ("2026-12-30", 0xab));
        assert_eq!(found.size, Some(zipped("snes9x_libretro.so", b"x").len() as u64));

        assert!(matches!(find(emulators::core("bsnes").unwrap()), Err(Error::NotFound)));
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        fake.files.lock().unwrap().remove("/snes9x_libretro.so.zip");
        assert!(matches!(fake.install(&folders), Err(Error::NotFound)), "listed but gone");
        assert_eq!(on_disk(&folders), None);
    }

    #[test]
    fn installs_support_files_with_the_core() {
        let (tmp, fake) = (tempfile::tempdir().unwrap(), Fake::new());
        let (folders, bios) = (Folders::in_dir(tmp.path()), tmp.path().join("BIOS"));
        let ppsspp = emulators::core("ppsspp").unwrap();
        let core = elf(62, "ppsspp");
        fake.put("/.index-extended", format!("2026-12-30 {:08x} ppsspp_libretro.so.zip", crc32fast::hash(&core)));
        fake.put("/ppsspp_libretro.so.zip", zipped("ppsspp_libretro.so", &core));
        let seen = Mutex::new(Vec::new());
        let install = || {
            let on_progress = |done, total| seen.lock().unwrap().push((done, total));
            fake.server.install_all(ppsspp, &folders, &bios, &AtomicBool::new(false), &on_progress)
        };

        // Without its support files the core isn't installed either.
        assert!(matches!(install(), Err(Error::NotFound)));
        fake.put("/system/PPSSPP.zip", zipped("PPSSPP/compat.ini", b"new"));
        assert!(matches!(install(), Err(Error::Damaged)), "the last file isn't in it");
        assert!(!folders.core("ppsspp").exists() && !bios.join("PPSSPP").exists());

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["PPSSPP/ppge_atlas.zim", "PPSSPP/compat.ini", "PPSSPP/lang/en_US.ini", "stray.rom"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(b"new").unwrap();
        }
        let zip = zip.finish().unwrap().into_inner();
        let size = zip.len() as u64 + zipped("ppsspp_libretro.so", &core).len() as u64;
        fake.put("/system/PPSSPP.zip", zip);
        assert_eq!(fake.server.find(ppsspp, &bios, &AtomicBool::new(false)).unwrap().size, Some(size));
        fs::create_dir_all(bios.join("PPSSPP")).unwrap();
        fs::write(bios.join("PPSSPP/compat.ini"), "the user's").unwrap();
        seen.lock().unwrap().clear();
        install().unwrap();
        assert!(folders.core("ppsspp").is_file() && support::is_complete("ppsspp", &bios));
        assert_eq!(fs::read(bios.join("PPSSPP/compat.ini")).unwrap(), b"the user's");
        assert!(bios.join("PPSSPP/lang/en_US.ini").is_file());
        assert_eq!(fs::read_dir(&bios).unwrap().count(), 1, "nothing else");
        let seen = seen.lock().unwrap();
        assert!(seen.is_sorted() && seen.iter().all(|(_, total)| *total == Some(size)));
        assert_eq!(seen.last().unwrap().0, size);
    }

    #[test]
    fn reads_the_list() {
        let index = "2026-12-30 521e6850 mednafen_psx_hw_libretro.so.zip\nodd line\n2026-12-29 00000001 mednafen_psx_libretro.so.zip\n";
        assert_eq!(in_index(index, "mednafen_psx"), Some(("2026-12-29".into(), 1)));
        assert_eq!(in_index(index, "psx"), None);
    }
}
