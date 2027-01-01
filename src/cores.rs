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
use std::time::SystemTime;

use crate::download::{self, Checksum, Client, Error, OnProgress};
use crate::emulators::Core;
use crate::installs::{Folders, Installed, Kind, Record};

const SERVER: &str = "https://buildbot.libretro.com/nightly/linux/x86_64/latest";

/// A core as the server has it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub core: &'static Core,
    /// The day it was built: `2026-12-30`.
    pub date: String,
    /// Size of the download in bytes, if the server says.
    pub size: Option<u64>,
    /// Of the core itself, not of the zip it's in.
    crc: u32,
}

/// Look `core` up on the server, to show its size or to see whether it's
/// newer. `Error::NotFound` if the server doesn't have it.
pub fn find(core: &'static Core, cancel: &AtomicBool) -> Result<Available, Error> {
    Server::libretro().find(core, cancel)
}

/// Download `core` and install it for this user, in place of an older one.
/// If anything fails, the older one stays.
pub fn install(core: &'static Core, folders: &Folders, cancel: &AtomicBool, on_progress: OnProgress) -> Result<Installed, Error> {
    Server::libretro().install(core, folders, cancel, on_progress)
}

struct Server {
    url: String,
    client: Client,
}

impl Server {
    fn libretro() -> Self {
        Self { url: SERVER.into(), client: Client::https() }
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

    fn find(&self, core: &'static Core, cancel: &AtomicBool) -> Result<Available, Error> {
        let (date, crc) = self.listed(core, false, cancel)?;
        let size = self.client.size(&self.zip_url(core), cancel)?;
        Ok(Available { core, date, size, crc })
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
        let installed = Installed::new(folders, Kind::Core, core.id, &date, &to, size).map_err(other)?;
        // In one step, so the file and its entry change together.
        Record::update(folders, |record| {
            download::install(&file, &to)?;
            record.add(installed.clone());
            Ok(())
        })
        .map_err(|err| err.downcast::<Error>().unwrap_or_else(other))?;
        Ok(installed)
    }
}

fn other(err: anyhow::Error) -> Error {
    Error::Other(format!("{err:#}"))
}

/// Find a core in `.index-extended`, which has lines like
/// `2026-12-30 e67790b8 dolphin_libretro.so.zip`.
fn in_index(index: &str, id: &str) -> Option<(String, u32)> {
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
            Self { files, server: Server { url, client: Client::for_tests() } }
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
            let files: Vec<_> = fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap().path()).collect();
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
        let find = |core| fake.server.find(core, &AtomicBool::new(false));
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
    fn reads_the_list() {
        let index = "2026-12-30 521e6850 mednafen_psx_hw_libretro.so.zip\nodd line\n2026-12-29 00000001 mednafen_psx_libretro.so.zip\n";
        assert_eq!(in_index(index, "mednafen_psx"), Some(("2026-12-29".into(), 1)));
        assert_eq!(in_index(index, "psx"), None);
    }
}
