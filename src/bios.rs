//! Which BIOS files each emulator needs, and which of them are missing (#74).
//!
//! ROM Manager keeps its own table rather than reading the libretro `.info`
//! files or RetroArch's config, so it doesn't depend on what RetroPie (or
//! anything else) installed. Entries are written by hand from the public
//! per-core documentation: the file names, which are required, and their
//! MD5 sums (used by Add BIOS, #75). No BIOS file is shipped or downloaded.
//!
//! Emulators are keyed by libretro core name (`mednafen_psx`, from
//! `mednafen_psx_libretro.so`), which is the same whatever installed the
//! core. An emulator that isn't in the table gets no notice, so a gap here
//! never blocks a game.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::systems::{self, SystemDef};
use crate::{config, library};

/// How much an emulator needs a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Games won't start without it.
    Required,
    /// The emulator has a built-in replacement, but the real file runs
    /// more games, or runs them better.
    Recommended,
    /// A boot screen or a small compatibility gain.
    Optional,
}

/// A folder the emulator looks in for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The BIOS folder (`config::bios_dir`).
    BiosDir,
    /// A folder inside the BIOS folder: `fbneo` for FinalBurn Neo.
    BiosSubdir(&'static str),
    /// Next to the games, in the system's ROM folder (arcade BIOS sets).
    RomDir,
}

impl Place {
    /// The folder, for messages: `~/Games/retro/BIOS/fbneo`.
    pub fn describe(self, bios_dir: &Path) -> String {
        match self {
            Place::BiosDir => tilde(bios_dir),
            Place::BiosSubdir(sub) => tilde(&bios_dir.join(sub)),
            Place::RomDir => "the ROM folder, next to the games".to_string(),
        }
    }
}

/// The BIOS folder alone, where most files go.
const BIOS_DIR: &[Place] = &[Place::BiosDir];

/// Which games need a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    /// Only CD games (`.cue`, `.chd`, …), not cartridges or HuCards.
    CdGames,
}

/// One file that can satisfy a requirement.
#[derive(Debug)]
pub struct BiosFile {
    /// Path under the BIOS folder (or the ROM folder), exact case.
    pub path: &'static str,
    /// Which region's games it's for, if it matters.
    pub region: Option<&'static str>,
    /// Known-good MD5 sums, lowercase. Empty when versions vary.
    pub md5: &'static [&'static str],
}

/// Something an emulator needs for some systems: any one of `files`.
#[derive(Debug)]
pub struct Requirement {
    /// What it is, for messages: "PlayStation BIOS".
    pub what: &'static str,
    /// The system ids it applies to.
    pub systems: &'static [&'static str],
    pub need: Need,
    /// Where it's looked for, the recommended place first.
    pub places: &'static [Place],
    pub when: When,
    /// Any one of these is enough.
    pub one_of: &'static [BiosFile],
}

#[derive(Debug)]
pub struct Emulator {
    /// libretro core name: the `.so` file name without `_libretro.so`.
    pub core: &'static str,
    /// Name to show: "Beetle PSX".
    pub name: &'static str,
    pub needs: &'static [Requirement],
}

impl Emulator {
    /// Runs `system`'s games with nothing added: it's in the table for
    /// that system, and nothing it needs there is required.
    fn runs_without_bios(&self, system: &str) -> bool {
        let mut needs = self.needs_for(system).peekable();
        needs.peek().is_some() && needs.all(|r| r.need != Need::Required)
    }

    /// What it needs for `system`'s games.
    pub fn needs_for<'a>(&self, system: &'a str) -> impl Iterator<Item = &'static Requirement> + 'a {
        let needs: &'static [Requirement] = self.needs;
        needs.iter().filter(move |r| r.systems.contains(&system))
    }
}

/// Where `file` is, in the first of `requirement`'s places that has it.
/// The notice and the BIOS list both decide "it's there" by this.
pub fn locate(requirement: &Requirement, file: &BiosFile, folders: &Folders) -> Option<PathBuf> {
    requirement.places.iter().map(|p| folders.path(*p, file)).find(|p| p.is_file())
}

/// Make the BIOS files in RetroPie's folders work with ROM Manager's
/// emulators, which only look in its own (#110). Each one that's missing
/// there gets a link, so RetroPie's folder stays as it is and nothing is
/// stored twice. Doesn't matter to a user who chose the BIOS folder.
pub fn link_retropies() {
    let retropie = config::retropie_dir();
    if config::chosen_bios_dir().is_none() {
        link_files(
            &Folders { bios: &retropie.join("BIOS"), roms: &library::old_roms_root() },
            &Folders { bios: &config::bios_dir(), roms: &library::roms_root() },
        );
    }
}

/// Here the `roms` folders are the ones that have a folder per system.
fn link_files(from: &Folders, to: &Folders) {
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    for requirement in EMULATORS.iter().flat_map(|e| e.needs) {
        for (place, file) in requirement.places.iter().flat_map(|p| requirement.one_of.iter().map(move |f| (*p, f))) {
            if place != Place::RomDir {
                links.push((from.path(place, file), to.path(place, file)));
                continue;
            }
            for system in requirement.systems.iter().filter_map(|id| systems::by_id(id)) {
                let (from, to) = (from.roms.join(system.folder), to.roms.join(system.folder));
                // Only needed next to games.
                if to.is_dir() {
                    links.push((from.join(file.path), to.join(file.path)));
                }
            }
        }
    }
    for (from, to) in links {
        if to.is_symlink() && !to.exists() {
            // What it led to was deleted. It would be in Add BIOS's way.
            let _ = fs::remove_file(&to);
        }
        if !from.is_file() || to.exists() {
            continue;
        }
        let made = to.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| {
            // Not every drive can have links.
            std::os::unix::fs::symlink(&from, &to).or_else(|_| fs::copy(&from, &to).map(drop))
        });
        if let Err(err) = made {
            log::warn!("couldn't link {} to {}: {err}", to.display(), from.display());
        }
    }
}

/// Delete a BIOS file, and if it's a link to one in RetroPie's folder, that
/// one too. Otherwise it would be back right away.
pub fn remove(path: &Path) -> io::Result<()> {
    if path.is_symlink() {
        fs::remove_file(fs::canonicalize(path)?)?;
    }
    fs::remove_file(path)
}

const fn file(path: &'static str, region: Option<&'static str>, md5: &'static [&'static str]) -> BiosFile {
    BiosFile { path, region, md5 }
}

/// A requirement kept in the BIOS folder, for every game: most of them.
const fn bios(
    what: &'static str,
    systems: &'static [&'static str],
    need: Need,
    one_of: &'static [BiosFile],
) -> Requirement {
    Requirement { what, systems, need, places: BIOS_DIR, when: When::Always, one_of }
}

const PSX_BIOS: &[BiosFile] = &[
    file("scph5501.bin", Some("USA"), &["490f666e1afb15b7362b406ed1cea246"]),
    file("scph5500.bin", Some("Japan"), &["8dd7d5296a650fac7319bce665a6a53c"]),
    file("scph5502.bin", Some("Europe"), &["32736f17079d0b2b7024407c39bd3050"]),
];

/// Beetle PSX falls back to OpenBIOS and PCSX ReARMed to its own HLE BIOS;
/// SwanStation has no replacement.
const PSX_REQUIRED: Requirement = bios("PlayStation BIOS", &["psx"], Need::Required, PSX_BIOS);
const PSX_RECOMMENDED: Requirement = bios("PlayStation BIOS", &["psx"], Need::Recommended, PSX_BIOS);
const PSX_OPTIONAL: Requirement = bios("PlayStation BIOS", &["psx"], Need::Optional, PSX_BIOS);

const SEGA_CD_BIOS: Requirement = bios(
    "Sega CD BIOS",
    &["segacd"],
    Need::Required,
    &[
        // Two revisions: the PicoDrive and Genesis Plus GX docs each list one.
        file("bios_CD_U.bin", Some("USA"), &["2efd74e3232ff260e371b99f84024f7f", "854b9150240a198070150e4566ae1290"]),
        file("bios_CD_E.bin", Some("Europe"), &["e66fa1dc5820d254611fdcdba0662372"]),
        file("bios_CD_J.bin", Some("Japan"), &["278a9397d192149e84e820ac621a8edd"]),
    ],
);

/// The Flycast docs list both as optional: it has an HLE BIOS. They give no
/// checksum for the flash file; this one is from a real dump.
const DREAMCAST_BIOS: Requirement = bios(
    "Dreamcast BIOS",
    &["dreamcast"],
    Need::Optional,
    &[file("dc/dc_boot.bin", None, &["e10c53c2f8b90bab96ead2d368858623"])],
);
const DREAMCAST_FLASH: Requirement =
    bios("Dreamcast flash memory", &["dreamcast"], Need::Optional, &[file("dc/dc_flash.bin", None, &["0a93f7940c455905bea6e392dfde92a4"])]);

const FDS_BIOS: Requirement = bios(
    "Famicom Disk System BIOS",
    &["fds"],
    Need::Required,
    &[file("disksys.rom", None, &["ca30b50f880eb660a320674ed365ef7a"])],
);

/// The libretro docs list it as required without saying "CD games only",
/// but HuCard games never use it.
const PCE_CD_BIOS: Requirement = Requirement {
    when: When::CdGames,
    ..bios(
        "PC Engine CD System Card",
        &["pcengine"],
        Need::Required,
        &[file("syscard3.pce", None, &["38179df8f4ac870017db21ebcbf53114"])],
    )
};

const LYNX_BIOS: Requirement = bios(
    "Atari Lynx boot ROM",
    &["atarilynx"],
    Need::Required,
    &[file("lynxboot.img", None, &["fcd403db69f54290b51035d82f835e7b"])],
);

/// Neo Geo games need the BIOS set as a zip. Only the `neogeo` system:
/// arcade folders mix games for many boards, and most don't use it.
/// FinalBurn Neo looks in the BIOS folder's `fbneo` folder (where its docs
/// say to put it), next to the games, then the BIOS folder itself. Its
/// contents differ between emulator versions, so there's no single checksum.
const NEOGEO_BIOS: Requirement = Requirement {
    places: &[Place::BiosSubdir("fbneo"), Place::RomDir, Place::BiosDir],
    ..bios("Neo Geo BIOS set", &["neogeo"], Need::Required, &[file("neogeo.zip", None, &[])])
};

/// MAME looks for the BIOS set next to the games only.
const MAME_NEOGEO_BIOS: Requirement = Requirement { places: &[Place::RomDir], ..NEOGEO_BIOS };

const GBA_BIOS: Requirement = bios(
    "Game Boy Advance BIOS",
    &["gba"],
    Need::Optional,
    &[file("gba_bios.bin", None, &["a860e8c0b6d573d191e4ec7db1b1e4f6"])],
);
const GB_BIOS: Requirement = bios(
    "Game Boy boot ROM",
    &["gb"],
    Need::Optional,
    &[file("gb_bios.bin", None, &["32fbbd84168d3482956eb3c5051637f5"])],
);
const GBC_BIOS: Requirement = bios(
    "Game Boy Color boot ROM",
    &["gbc"],
    Need::Optional,
    &[file("gbc_bios.bin", None, &["dbfce9db9deaa2567f6a84fde55f9680"])],
);
const ATARI7800_BIOS: Requirement = bios(
    "Atari 7800 BIOS",
    &["atari7800"],
    Need::Optional,
    &[file("7800 BIOS (U).rom", None, &["0763f1ffb006ddbe32e52d497ee848ae"])],
);
/// Atari800 has the free Altirra ROMs built in.
const ATARI5200_BIOS: Requirement = bios(
    "Atari 5200 BIOS",
    &["atari5200"],
    Need::Optional,
    &[file("5200.rom", None, &["281f20ea4320404ec820fb7ec0693b38"])],
);

/// FreeChaF starts games without these, using its own replacement code,
/// which it calls experimental. The Channel F II's first file works in
/// place of the original's.
const CHANNELF_BIOS_1: Requirement = bios(
    "Channel F BIOS, part 1",
    &["channelf"],
    Need::Recommended,
    &[
        file("sl31253.bin", None, &["ac9804d4c0e9d07e33472e3726ed15c3"]),
        file("sl90025.bin", None, &["95d339631d867c8f1d15a5f2ec26069d"]),
    ],
);
const CHANNELF_BIOS_2: Requirement = bios(
    "Channel F BIOS, part 2",
    &["channelf"],
    Need::Recommended,
    &[file("sl31254.bin", None, &["da98f4bb3242ab80d76629021bb27585"])],
);

/// The `coleco.rom` many people have is the same file, and works too.
const COLECO_BIOS: Requirement = bios(
    "ColecoVision BIOS",
    &["coleco"],
    Need::Required,
    &[
        file("colecovision.rom", None, &["2c66f5911e5b42b8ebe113403548eee7"]),
        file("coleco.rom", None, &["2c66f5911e5b42b8ebe113403548eee7"]),
    ],
);

const fn emu(core: &'static str, name: &'static str, needs: &'static [Requirement]) -> Emulator {
    Emulator { core, name, needs }
}

pub const EMULATORS: &[Emulator] = &[
    emu("mednafen_psx", "Beetle PSX", &[PSX_RECOMMENDED]),
    emu("mednafen_psx_hw", "Beetle PSX HW", &[PSX_RECOMMENDED]),
    emu("swanstation", "SwanStation", &[PSX_REQUIRED]),
    emu("pcsx_rearmed", "PCSX ReARMed", &[PSX_OPTIONAL]),
    emu("genesis_plus_gx", "Genesis Plus GX", &[SEGA_CD_BIOS]),
    emu("picodrive", "PicoDrive", &[SEGA_CD_BIOS]),
    emu("flycast", "Flycast", &[DREAMCAST_BIOS, DREAMCAST_FLASH]),
    emu("nestopia", "Nestopia", &[FDS_BIOS]),
    emu("fceumm", "FCEUmm", &[FDS_BIOS]),
    emu("mesen", "Mesen", &[FDS_BIOS]),
    emu("mednafen_pce_fast", "Beetle PCE Fast", &[PCE_CD_BIOS]),
    emu("mednafen_pce", "Beetle PCE", &[PCE_CD_BIOS]),
    emu("mednafen_supergrafx", "Beetle SuperGrafx", &[PCE_CD_BIOS]),
    emu("handy", "Handy", &[LYNX_BIOS]),
    emu("mednafen_lynx", "Beetle Lynx", &[LYNX_BIOS]),
    emu("fbneo", "FinalBurn Neo", &[NEOGEO_BIOS]),
    emu("fbalpha2012", "FB Alpha 2012", &[NEOGEO_BIOS]),
    emu("mame2003_plus", "MAME 2003-Plus", &[MAME_NEOGEO_BIOS]),
    emu("mame2003", "MAME 2003", &[MAME_NEOGEO_BIOS]),
    emu("mgba", "mGBA", &[GBA_BIOS]),
    emu("gpsp", "gpSP", &[GBA_BIOS]),
    emu("gambatte", "Gambatte", &[GB_BIOS, GBC_BIOS]),
    emu("prosystem", "ProSystem", &[ATARI7800_BIOS]),
    emu("atari800", "Atari800", &[ATARI5200_BIOS]),
    emu("freechaf", "FreeChaF", &[CHANNELF_BIOS_1, CHANNELF_BIOS_2]),
    emu("gearcoleco", "Gearcoleco", &[COLECO_BIOS]),
];

pub fn emulator(core: &str) -> Option<&'static Emulator> {
    EMULATORS.iter().find(|e| e.core == core)
}

/// Everything any emulator in the table needs for `system`, `core`'s
/// requirements first: what Add BIOS matches picked files against.
pub fn requirements_for(system: &str, core: Option<&str>) -> Vec<&'static Requirement> {
    core.and_then(emulator)
        .into_iter()
        .chain(EMULATORS)
        .flat_map(|e| e.needs_for(system))
        .collect()
}

/// Extensions of CD images, for `When::CdGames`.
const CD_EXTS: &[&str] = &[".cue", ".chd", ".ccd", ".iso", ".m3u", ".toc"];

/// `path` is a CD image (by extension).
pub fn is_cd_game(path: &Path) -> bool {
    CD_EXTS.contains(&crate::library::ext_lower(path).as_str())
}

/// Where the files of one requirement are looked for.
pub struct Folders<'a> {
    pub bios: &'a Path,
    pub roms: &'a Path,
}

impl Folders<'_> {
    pub fn path(&self, place: Place, file: &BiosFile) -> PathBuf {
        match place {
            Place::BiosDir => self.bios.join(file.path),
            Place::BiosSubdir(sub) => self.bios.join(sub).join(file.path),
            Place::RomDir => self.roms.join(file.path),
        }
    }
}

/// What's missing for one system's emulator.
#[derive(Debug, Clone)]
pub struct Report {
    pub emulator: &'static Emulator,
    /// Requirements none of whose files are there, most needed first.
    pub missing: Vec<&'static Requirement>,
    /// Whether CD games were included in the check.
    pub cd_games: bool,
    /// What to add, where, and what else would work: for the notice and
    /// the Play check. Empty when only optional files are missing.
    pub advice: String,
}

impl Report {
    /// Games of this system won't start until something is added.
    pub fn blocks(&self) -> bool {
        self.missing.iter().any(|r| r.need == Need::Required)
    }

    /// Only CD games are affected (a PC Engine System Card).
    pub fn cd_games_only(&self) -> bool {
        self.missing.iter().filter(|r| r.need == Need::Required).all(|r| r.when == When::CdGames)
    }

    /// The most needed missing requirement, if any is worth a notice
    /// (optional files are listed quietly, not warned about).
    pub fn worst(&self) -> Option<Need> {
        self.missing.iter().map(|r| r.need).find(|n| *n != Need::Optional)
    }
}

/// Check `core`'s files for `system`. `cd_games` says whether the games in
/// question include CD images, for requirements that only CD games have.
/// `others` are the cores of the system's other emulators, for suggesting
/// one that needs nothing added. None when the core isn't in the table or
/// uses no BIOS for this system.
pub fn check(system: &SystemDef, core: &str, others: &[String], folders: &Folders, cd_games: bool) -> Option<Report> {
    let emulator = emulator(core).filter(|e| e.needs_for(system.id).next().is_some())?;
    let mut missing: Vec<&'static Requirement> = emulator
        .needs_for(system.id)
        .filter(|r| r.when == When::Always || cd_games)
        .filter(|r| !r.one_of.iter().any(|f| locate(r, f, folders).is_some()))
        .collect();
    missing.sort_by_key(|r| r.need as u8);
    let mut report = Report { emulator, missing, cd_games, advice: String::new() };
    let alternative = report
        .blocks()
        .then(|| {
            others
                .iter()
                .filter_map(|c| self::emulator(c))
                .find(|e| e.core != core && e.runs_without_bios(system.id))
        })
        .flatten();
    report.advice = advice(&report.missing, alternative, folders.bios);
    Some(report)
}

/// `path` with the home folder written as `~`.
pub fn tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// One sentence for a missing requirement: its files, whether any one will
/// do, and where it goes, recommended place first:
/// "PlayStation BIOS: scph5501.bin (USA), … Any one of them is enough. Put it in ~/Games/retro/BIOS."
fn describe(requirement: &Requirement, bios_dir: &Path) -> String {
    let files = requirement
        .one_of
        .iter()
        .map(|f| match f.region {
            Some(region) => format!("{} ({region})", f.path),
            None => f.path.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let any = if requirement.one_of.len() > 1 { " Any one of them is enough." } else { "" };
    let places: Vec<String> = requirement.places.iter().map(|place| place.describe(bios_dir)).collect();
    let places = match places.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    };
    format!("{}: {files}.{any} Put it in {places}.", requirement.what)
}

/// Each missing file that isn't merely optional, then an emulator that
/// doesn't need any, if one is set up.
fn advice(missing: &[&Requirement], alternative: Option<&Emulator>, bios_dir: &Path) -> String {
    let mut text = missing
        .iter()
        .filter(|r| r.need != Need::Optional)
        .map(|r| describe(r, bios_dir))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(other) = alternative {
        let _ = write!(text, " Or switch to {}, which includes a free replacement BIOS.", other.name);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fs;

    fn system(id: &str) -> &'static SystemDef {
        crate::systems::by_id(id).unwrap()
    }

    fn folders(dir: &Path) -> (PathBuf, PathBuf) {
        let (bios, roms) = (dir.join("BIOS"), dir.join("roms"));
        fs::create_dir_all(&bios).unwrap();
        fs::create_dir_all(&roms).unwrap();
        (bios, roms)
    }

    #[test]
    fn bios_files_from_retropie_are_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |path: &str| tmp.path().join(path);
        let put = |path: &str, text: &str| {
            fs::create_dir_all(at(path).parent().unwrap()).unwrap();
            fs::write(at(path), text).unwrap();
        };
        for file in ["old/BIOS/scph5501.bin", "old/BIOS/dc/dc_boot.bin", "old/BIOS/gba_bios.bin", "old/BIOS/unknown.bin"] {
            put(file, "old");
        }
        put("new/BIOS/scph5501.bin", "new");
        put("old/roms/neogeo/neogeo.zip", "old");
        let (old, new, old_roms, new_roms) = (at("old/BIOS"), at("new/BIOS"), at("old/roms"), at("new/roms"));
        let link = || link_files(&Folders { bios: &old, roms: &old_roms }, &Folders { bios: &new, roms: &new_roms });
        link();
        assert_eq!(fs::read(at("new/BIOS/scph5501.bin")).unwrap(), b"new", "the newer one stays");
        assert!(at("new/BIOS/dc/dc_boot.bin").is_symlink() && at("new/BIOS/gba_bios.bin").is_file());
        assert!(!at("new/BIOS/unknown.bin").exists() && !at("new/roms").exists());

        fs::create_dir_all(at("new/roms/neogeo")).unwrap();
        link();
        assert!(at("new/roms/neogeo/neogeo.zip").is_symlink(), "next to the games there");

        // Deleting one through the app deletes it for good.
        remove(&at("new/BIOS/gba_bios.bin")).unwrap();
        // And one deleted elsewhere leaves nothing behind.
        fs::remove_file(at("old/BIOS/dc/dc_boot.bin")).unwrap();
        link();
        for file in ["old/BIOS/gba_bios.bin", "new/BIOS/gba_bios.bin", "new/BIOS/dc/dc_boot.bin"] {
            assert!(!at(file).exists() && !at(file).is_symlink(), "{file}");
        }
    }

    #[test]
    fn table_is_well_formed() {
        let mut cores = HashSet::new();
        for emulator in EMULATORS {
            assert!(cores.insert(emulator.core), "{} is listed twice", emulator.core);
            assert!(!emulator.needs.is_empty(), "{} needs nothing; leave it out", emulator.core);
            for requirement in emulator.needs {
                assert!(!requirement.one_of.is_empty(), "{}: {} has no files", emulator.core, requirement.what);
                for id in requirement.systems {
                    assert!(crate::systems::by_id(id).is_some(), "{}: unknown system {id}", emulator.core);
                }
                for file in requirement.one_of {
                    assert!(!file.path.starts_with('/') && !file.path.contains(".."), "{}", file.path);
                    for md5 in file.md5 {
                        assert!(
                            md5.len() == 32 && md5.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                            "{}: bad md5 {md5}",
                            file.path
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn any_one_region_file_is_enough() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };

        let report = check(system("psx"), "swanstation", &[], &f, false).unwrap();
        assert!(report.blocks());
        assert_eq!(report.missing[0].what, "PlayStation BIOS");

        fs::write(bios.join("scph5500.bin"), b"x").unwrap();
        let report = check(system("psx"), "swanstation", &[], &f, false).unwrap();
        assert!(report.missing.is_empty());
    }

    #[test]
    fn names_are_case_sensitive() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        fs::write(bios.join("SCPH5501.BIN"), b"x").unwrap();
        let f = Folders { bios: &bios, roms: &roms };
        assert!(check(system("psx"), "swanstation", &[], &f, false).unwrap().blocks());
    }

    #[test]
    fn cd_only_files_are_needed_only_for_cd_games() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        assert!(check(system("pcengine"), "mednafen_pce_fast", &[], &f, false).unwrap().missing.is_empty());
        assert!(check(system("pcengine"), "mednafen_pce_fast", &[], &f, true).unwrap().blocks());
        assert!(is_cd_game(Path::new("Ys I & II (USA).CUE")));
        assert!(!is_cd_game(Path::new("Bonk's Adventure (USA).pce")));
    }

    #[test]
    fn requirements_follow_the_system_not_just_the_core() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        // Genesis Plus GX needs a BIOS for Sega CD, nothing for Mega Drive.
        assert!(check(system("segacd"), "genesis_plus_gx", &[], &f, false).unwrap().blocks());
        assert!(check(system("megadrive"), "genesis_plus_gx", &[], &f, false).is_none());
        // Nestopia needs one only for Famicom Disk System games.
        assert!(check(system("fds"), "nestopia", &[], &f, false).unwrap().blocks());
        assert!(check(system("nes"), "nestopia", &[], &f, false).is_none());
    }

    #[test]
    fn neo_geo_bios_is_found_in_any_place_fbneo_looks() {
        for place in ["BIOS/fbneo", "roms", "BIOS"] {
            let tmp = tempfile::tempdir().unwrap();
            let (bios, roms) = folders(tmp.path());
            let f = Folders { bios: &bios, roms: &roms };
            assert!(check(system("neogeo"), "fbneo", &[], &f, false).unwrap().blocks());
            fs::create_dir_all(tmp.path().join(place)).unwrap();
            fs::write(tmp.path().join(place).join("neogeo.zip"), b"x").unwrap();
            assert!(check(system("neogeo"), "fbneo", &[], &f, false).unwrap().missing.is_empty(), "{place}");
        }
    }

    #[test]
    fn arcade_folders_are_not_warned_about_the_neo_geo_bios() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        for (sys, core) in [("arcade", "mame2003"), ("fba", "fbneo"), ("arcade", "fbneo")] {
            assert!(check(system(sys), core, &[], &f, false).is_none(), "{sys} {core}");
        }
    }

    #[test]
    fn mame_looks_for_the_neo_geo_bios_next_to_the_games_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        fs::write(bios.join("neogeo.zip"), b"x").unwrap();
        assert!(check(system("neogeo"), "mame2003", &[], &f, false).unwrap().blocks());
        fs::write(roms.join("neogeo.zip"), b"x").unwrap();
        assert!(!check(system("neogeo"), "mame2003", &[], &f, false).unwrap().blocks());
    }

    #[test]
    fn only_missing_required_files_block_and_optional_ones_stay_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };

        // Beetle PSX falls back to OpenBIOS, so a missing BIOS is advice.
        let beetle = check(system("psx"), "mednafen_psx", &[], &f, false).unwrap();
        assert!(!beetle.blocks());
        assert_eq!(beetle.worst(), Some(Need::Recommended));

        let mgba = check(system("gba"), "mgba", &[], &f, false).unwrap();
        assert!(!mgba.blocks());
        assert_eq!(mgba.missing.len(), 1);
        assert_eq!(mgba.worst(), None);
    }

    #[test]
    fn suggests_an_emulator_that_runs_without_the_bios() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        // Beetle PSX and PCSX ReARMed both run without one; the first set up is named.
        let others = ["swanstation".to_string(), "mednafen_psx".to_string(), "pcsx_rearmed".to_string()];
        let report = check(system("psx"), "swanstation", &others, &f, false).unwrap();
        assert!(report.advice.ends_with("Or switch to Beetle PSX, which includes a free replacement BIOS."));
        // An emulator that needs the same file isn't suggested.
        let only_swan = ["swanstation".to_string()];
        assert!(!check(system("psx"), "swanstation", &only_swan, &f, false).unwrap().advice.contains("switch"));
        // No suggestion once nothing required is missing.
        fs::write(bios.join("scph5501.bin"), b"x").unwrap();
        assert!(check(system("psx"), "swanstation", &others, &f, false).unwrap().advice.is_empty());
    }

    #[test]
    fn unknown_emulators_get_no_report() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        assert!(check(system("n64"), "mupen64plus_next", &[], &f, false).is_none());
        // Genesis Plus GX needs a BIOS for Sega CD, but nothing for Game Gear.
        assert!(check(system("gamegear"), "genesis_plus_gx", &[], &f, false).is_none());
    }

    #[test]
    fn advice_says_what_where_and_what_else() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        let others = ["swanstation".to_string(), "pcsx_rearmed".to_string()];
        let report = check(system("psx"), "swanstation", &others, &f, false).unwrap();
        assert_eq!(
            report.advice,
            format!(
                "PlayStation BIOS: scph5501.bin (USA), scph5500.bin (Japan), scph5502.bin (Europe). \
                 Any one of them is enough. Put it in {}. \
                 Or switch to PCSX ReARMed, which includes a free replacement BIOS.",
                bios.display()
            )
        );
        // Optional files aren't mentioned.
        assert_eq!(check(system("gba"), "mgba", &[], &f, false).unwrap().advice, "");
    }

    #[test]
    fn places_are_listed_recommended_first() {
        let bios = Path::new("/srv/BIOS");
        assert_eq!(
            describe(&NEOGEO_BIOS, bios),
            "Neo Geo BIOS set: neogeo.zip. Put it in /srv/BIOS/fbneo, the ROM folder, next to the games, or /srv/BIOS."
        );
        assert_eq!(
            describe(&FDS_BIOS, bios),
            "Famicom Disk System BIOS: disksys.rom. Put it in /srv/BIOS."
        );
    }

    #[test]
    fn pc_engine_notice_is_about_cd_games_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (bios, roms) = folders(tmp.path());
        let f = Folders { bios: &bios, roms: &roms };
        assert!(check(system("pcengine"), "mednafen_pce_fast", &[], &f, true).unwrap().cd_games_only());
        assert!(!check(system("fds"), "nestopia", &[], &f, false).unwrap().cd_games_only());
    }
}
