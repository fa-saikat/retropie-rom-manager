//! Files some cores need besides the core itself (#92): fonts, game databases
//! and free replacements for a system's own software. They aren't BIOS files
//! people have to find. They're downloaded along with the core and go in the
//! BIOS folder, where RetroArch's cores look for them.
//!
//! Nothing here may contain a console's own, copyrighted software. libretro
//! has a ready-made archive for blueMSX too, but that one has ColecoVision's
//! and dozens of MSX computers' system ROMs in it. So blueMSX's free files
//! are fetched one by one.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::download::{self, Checksum, Client, Error, OnProgress};

/// The files one core needs.
#[derive(Debug)]
pub struct Support {
    core: &'static str,
    source: Source,
}

#[derive(Debug)]
enum Source {
    /// A zip on libretro's server, whose files are all in `folder`. `last` is
    /// the file to put in place last, so the rest is there if it is.
    Zip { name: &'static str, folder: &'static str, last: &'static str },
    /// Single files under `from`, which has to be one fixed version.
    Files { from: &'static str, files: &'static [SupportFile] },
}

#[derive(Debug)]
struct SupportFile {
    /// Where it is under `from`, and where it goes in the BIOS folder.
    path: &'static str,
    size: u64,
    sha256: &'static str,
}

const fn file(path: &'static str, size: u64, sha256: &'static str) -> SupportFile {
    SupportFile { path, size, sha256 }
}

/// Where libretro keeps the zips.
pub const SERVER: &str = "https://buildbot.libretro.com/assets/system";

const SUPPORT: &[Support] = &[
    // Databases that say how each cartridge works, and C-BIOS, a free
    // replacement for an MSX's system ROMs. The core uses it by itself when
    // the real ones aren't there. It runs cartridges, not disks.
    Support {
        core: "bluemsx",
        source: Source::Files {
            from: "https://raw.githubusercontent.com/libretro/blueMSX-libretro/75de53a3c851e1e951f09add6b59314cdf06b46b/system/bluemsx",
            files: BLUEMSX,
        },
    },
    // GameCube and Wii settings for each game, and free replacement fonts.
    Support {
        core: "dolphin",
        source: Source::Zip { name: "Dolphin.zip", folder: "dolphin-emu", last: "dolphin-emu/Sys/codehandler.bin" },
    },
    // Settings for each game, and free replacement fonts.
    Support {
        core: "ppsspp",
        source: Source::Zip { name: "PPSSPP.zip", folder: "PPSSPP", last: "PPSSPP/ppge_atlas.zim" },
    },
];

#[rustfmt::skip]
const BLUEMSX: &[SupportFile] = &[
    file("Databases/msxcaswavdb.xml", 852796, "e7b7371160db93b67e69754a9bf731e53c75142fe1cb5ac26dea34ac5b82f153"),
    file("Databases/msxromdb.xml", 930986, "e78ad4b290fa26705605dfd1d8245cc81beede9cb3e74b9cded15948fe70d5d6"),
    file("Databases/msxsysromdb.xml", 163577, "cbb3ad7c381b7b719cdc613f501665ce712aa2a16aa4c34732bf5ab1314fe6a8"),
    file("Machines/MSX - C-BIOS/cbios.txt", 8924, "2c8e6134c6d76ce7744f9b0e96cb732498da140fc1700761c5ac1f6dcdbb3036"),
    file("Machines/MSX - C-BIOS/cbios_logo_msx1.rom", 16384, "0859615554861142a8262354e1347e67a45016448322f8180f24ea1976a368d2"),
    file("Machines/MSX - C-BIOS/cbios_main_msx1.rom", 32768, "b7cec7c09c4381675050313e822f3e1fe5af07ee83ee58a2fb304afab2f5c8aa"),
    file("Machines/MSX - C-BIOS/config.ini", 424, "a69bbfb1844f5df0e0e30bce2ae2397edda3cde114aca0d61e74f69cd11bf3b6"),
    file("Machines/MSX2 - C-BIOS/cbios.txt", 8924, "2c8e6134c6d76ce7744f9b0e96cb732498da140fc1700761c5ac1f6dcdbb3036"),
    file("Machines/MSX2 - C-BIOS/cbios_logo_msx2.rom", 16384, "ba26b4fa1f47912351dedfb26f883c55d0ec370ca96f745d6fc808bcafe8141d"),
    file("Machines/MSX2 - C-BIOS/cbios_main_msx2.rom", 32768, "0172ae8c78d7164fd2283214e6702ca8812574ec2e1299a3d10096b91c6cfea2"),
    file("Machines/MSX2 - C-BIOS/cbios_sub.rom", 16384, "fa89daa803d4f1f284c530d3e396a3a88ce74f3a45c459339c6ed154f2d836df"),
    file("Machines/MSX2 - C-BIOS/config.ini", 503, "b858d87edb79369fc43208d387d29272826fbcb9815bb6ed718b7e80e47bc018"),
    file("Machines/MSX2+ - C-BIOS/cbios.txt", 8924, "2c8e6134c6d76ce7744f9b0e96cb732498da140fc1700761c5ac1f6dcdbb3036"),
    file("Machines/MSX2+ - C-BIOS/cbios_logo_msx2+.rom", 16384, "3436ed432f8afca2da51e004b895f6e7d3120fbb43ba45e864cc5a4af7e17754"),
    file("Machines/MSX2+ - C-BIOS/cbios_main_msx2+.rom", 32768, "ca2814c8f28d745fba3ba0730d63c29ceb1e18da10747582735dc95d99a11aa1"),
    file("Machines/MSX2+ - C-BIOS/cbios_music.rom", 16384, "8b4adaea1893d8176f32f64fbb87603663b070ee7c0c3f028d141a37d7ed4bc4"),
    file("Machines/MSX2+ - C-BIOS/cbios_sub.rom", 16384, "fa89daa803d4f1f284c530d3e396a3a88ce74f3a45c459339c6ed154f2d836df"),
    file("Machines/MSX2+ - C-BIOS/config.ini", 566, "56c18385ff86abb09a8bc6c584e85d4f35e1b0b40db02c76a3de8db2d1cf3e21"),
];

/// What `core` needs, if it needs anything.
pub fn for_core(core: &str) -> Option<&'static Support> {
    SUPPORT.iter().find(|s| s.core == core)
}

/// `core` has every file it needs in the BIOS folder `bios`.
pub fn is_complete(core: &str, bios: &Path) -> bool {
    for_core(core).is_none_or(|support| match support.source {
        Source::Zip { last, .. } => bios.join(last).is_file(),
        Source::Files { files, .. } => files.iter().all(|f| bios.join(f.path).is_file()),
    })
}

impl Support {
    /// Size of the download in bytes, if it's known. `server` is `SERVER`.
    pub fn size(&self, client: &Client, server: &str, cancel: &AtomicBool) -> Result<Option<u64>, Error> {
        match self.source {
            Source::Zip { name, .. } => client.size(&format!("{server}/{name}"), cancel),
            Source::Files { files, .. } => Ok(Some(files.iter().map(|f| f.size).sum())),
        }
    }

    /// Download the files into the BIOS folder `bios`. Files that are there
    /// already are the user's, or RetroPie's, and stay as they are.
    /// `downloads` is for a zip while it's incomplete.
    pub fn install(
        &self,
        client: &Client,
        server: &str,
        bios: &Path,
        downloads: &Path,
        cancel: &AtomicBool,
        on_progress: OnProgress,
    ) -> Result<(), Error> {
        match self.source {
            Source::Zip { name, folder, last } => {
                let zip = client.fetch(&format!("{server}/{name}"), downloads, None, cancel, on_progress)?;
                let unpacked = download::unpack(&zip, bios, cancel);
                if let Err(err) = fs::remove_file(&zip) {
                    log::warn!("couldn't delete {}: {err}", zip.display());
                }
                let unpacked = unpacked?;
                if !unpacked.path().join(last).is_file() {
                    log::warn!("{last} isn't in {name}");
                    return Err(Error::Damaged);
                }
                let mut files = files_in(unpacked.path(), Path::new(folder))?;
                files.sort_by_key(|f| f == Path::new(last));
                files.iter().try_for_each(|f| add(unpacked.path(), bios, f))
            }
            Source::Files { from, files } => {
                fs::create_dir_all(bios)?;
                let total = files.iter().map(|f| f.size).sum();
                let mut done = 0;
                for file in files {
                    if !bios.join(file.path).exists() {
                        // On the same disk, so it can be renamed into place.
                        let dir = tempfile::Builder::new().prefix(".download-").tempdir_in(bios)?;
                        let checksum = Checksum::Sha256(sha256(file.sha256));
                        let got = client.fetch(&format!("{from}/{}", escaped(file.path)), dir.path(), Some(checksum), cancel, &|n, _| {
                            on_progress(done + n, Some(total))
                        })?;
                        download::install(&got, &bios.join(file.path))?;
                    }
                    done += file.size;
                    on_progress(done, Some(total));
                }
                Ok(())
            }
        }
    }
}

/// Move `file` from `from` to the same place in `to`, unless it's there.
fn add(from: &Path, to: &Path, file: &Path) -> Result<(), Error> {
    let to = to.join(file);
    if to.exists() {
        return Ok(());
    }
    download::install(&from.join(file), &to)
}

/// Every file in `root`'s folder `folder` and below it, from `root`.
fn files_in(root: &Path, folder: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root.join(folder))? {
        let entry = entry?;
        let path = folder.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            found.extend(files_in(root, &path)?);
        } else {
            found.push(path);
        }
    }
    Ok(found)
}

/// For a URL. The paths only have spaces and plus signs to escape.
fn escaped(path: &str) -> String {
    path.replace(' ', "%20").replace('+', "%2B")
}

/// The bytes of a SHA-256 in hexadecimal. The table's are checked by a test.
fn sha256(hex: &str) -> [u8; 32] {
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("a SHA-256"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulators;

    #[test]
    fn the_table_makes_sense() {
        for support in SUPPORT {
            assert!(emulators::core(support.core).is_some(), "{}", support.core);
            match support.source {
                Source::Zip { folder, last, .. } => assert!(Path::new(last).starts_with(folder)),
                Source::Files { from, files } => {
                    assert!(from.starts_with("https://"));
                    for f in files {
                        assert_eq!(f.sha256.len(), 64, "{}", f.path);
                        sha256(f.sha256);
                        assert!(f.path.chars().all(|c| c.is_ascii_alphanumeric() || " +-_./".contains(c)), "{}", f.path);
                    }
                }
            }
        }
    }

    /// blueMSX's folder also has copyrighted system ROMs. Only C-BIOS's and
    /// the databases may be here.
    #[test]
    fn only_free_msx_files() {
        for f in BLUEMSX {
            let free = f.path.starts_with("Databases/msx") || f.path.contains(" - C-BIOS/");
            assert!(free, "{}", f.path);
        }
        assert_eq!(BLUEMSX.iter().filter(|f| f.path.ends_with("/cbios.txt")).count(), 3, "with its licence");
    }

    #[test]
    fn complete_means_every_file() {
        let tmp = tempfile::tempdir().unwrap();
        let bios = tmp.path();
        assert!(is_complete("snes9x", bios));
        for core in ["bluemsx", "ppsspp"] {
            assert!(!is_complete(core, bios), "{core}");
        }
        for path in BLUEMSX.iter().map(|f| f.path).chain(["PPSSPP/ppge_atlas.zim"]) {
            fs::create_dir_all(bios.join(path).parent().unwrap()).unwrap();
            fs::write(bios.join(path), "x").unwrap();
        }
        assert!(is_complete("bluemsx", bios) && is_complete("ppsspp", bios));
        fs::remove_file(bios.join(BLUEMSX[4].path)).unwrap();
        assert!(!is_complete("bluemsx", bios));
    }

    #[test]
    fn escapes_paths() {
        assert_eq!(escaped("Machines/MSX2+ - C-BIOS/a.rom"), "Machines/MSX2%2B%20-%20C-BIOS/a.rom");
    }
}
