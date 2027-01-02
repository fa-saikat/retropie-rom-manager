//! Which emulators can run each system, the default first (#85).
//!
//! RetroPie answers this with `/opt/retropie/configs/<system>/emulators.cfg`.
//! This table is ROM Manager's own answer, for machines without RetroPie.
//! No emulator is shipped with the app: users download the ones they want,
//! which is why each entry carries its licence, to show before a download.
//!
//! Emulators are libretro cores, keyed by the same name `bios` uses
//! (`mednafen_psx`, from `mednafen_psx_libretro.so`). Every core here is on
//! libretro's x86_64 build server.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

/// A libretro core.
#[derive(Debug, PartialEq, Eq)]
pub struct Core {
    /// libretro core name: the `.so` file name without `_libretro.so`.
    pub id: &'static str,
    /// Name to show: "Beetle PSX".
    pub name: &'static str,
    /// The licence's name, to show.
    pub licence: &'static str,
    /// The licence's text, in the core's own source code.
    pub licence_url: &'static str,
    /// Free to download and use, but not to sell. A distribution that's
    /// sold can't ship these.
    pub non_commercial: bool,
}

const fn free(id: &'static str, name: &'static str, licence: &'static str, licence_url: &'static str) -> Core {
    Core { id, name, licence, licence_url, non_commercial: false }
}

const fn non_commercial(id: &'static str, name: &'static str, licence: &'static str, licence_url: &'static str) -> Core {
    Core { id, name, licence, licence_url, non_commercial: true }
}

/// Licences are the ones libretro lists for each core, checked against the
/// source. `HEAD` in the links is each project's main branch.
#[rustfmt::skip]
pub const CORES: &[Core] = &[
    free("a5200", "a5200", "GPL-2.0", "https://github.com/libretro/a5200/blob/HEAD/License.txt"),
    free("atari800", "Atari800", "GPL-2.0", "https://github.com/libretro/libretro-atari800/blob/HEAD/atari800/COPYING"),
    free("blastem", "BlastEm", "GPL-3.0", "https://github.com/libretro/blastem/blob/HEAD/COPYING"),
    free("bluemsx", "blueMSX", "GPL-2.0", "https://github.com/libretro/blueMSX-libretro/blob/HEAD/license.txt"),
    free("bsnes", "bsnes", "GPL-3.0", "https://github.com/libretro/bsnes-libretro/blob/HEAD/LICENSE.txt"),
    free("cap32", "Caprice32", "GPL-2.0", "https://github.com/libretro/libretro-cap32/blob/HEAD/cap32/COPYING.txt"),
    free("clownmdemu", "ClownMDEmu", "AGPL-3.0", "https://github.com/Clownacy/clownmdemu-libretro/blob/HEAD/LICENCE.txt"),
    free("dolphin", "Dolphin", "GPL-2.0", "https://github.com/libretro/dolphin/blob/HEAD/COPYING"),
    non_commercial("fbneo", "FinalBurn Neo", "FinalBurn Neo licence", "https://github.com/libretro/FBNeo/blob/HEAD/LICENSE.md"),
    free("fceumm", "FCEUmm", "GPL-2.0", "https://github.com/libretro/libretro-fceumm/blob/HEAD/Copying"),
    free("flycast", "Flycast", "GPL-2.0", "https://github.com/flyinghead/flycast/blob/HEAD/LICENSE"),
    free("freechaf", "FreeChaF", "GPL-3.0", "https://github.com/libretro/FreeChaF/blob/HEAD/LICENSE"),
    free("fuse", "Fuse", "GPL-3.0", "https://github.com/libretro/fuse-libretro/blob/HEAD/LICENSE"),
    free("gambatte", "Gambatte", "GPL-2.0", "https://github.com/libretro/gambatte-libretro/blob/HEAD/COPYING"),
    free("gearcoleco", "Gearcoleco", "GPL-3.0", "https://github.com/drhelius/Gearcoleco/blob/HEAD/LICENSE"),
    free("gearsystem", "Gearsystem", "GPL-3.0", "https://github.com/drhelius/Gearsystem/blob/HEAD/LICENSE"),
    non_commercial("genesis_plus_gx", "Genesis Plus GX", "Genesis Plus GX licence", "https://github.com/libretro/Genesis-Plus-GX/blob/HEAD/LICENSE.txt"),
    free("handy", "Handy", "Zlib", "https://github.com/libretro/libretro-handy/blob/HEAD/lynx/license.txt"),
    free("mame", "MAME", "GPL-2.0", "https://github.com/libretro/mame/blob/HEAD/COPYING"),
    non_commercial("mame2003", "MAME 2003", "old MAME licence", "https://github.com/libretro/mame2003-libretro/blob/HEAD/LICENSE.md"),
    non_commercial("mame2003_plus", "MAME 2003-Plus", "old MAME licence", "https://github.com/libretro/mame2003-plus-libretro/blob/HEAD/LICENSE.md"),
    free("mednafen_lynx", "Beetle Lynx", "GPL-2.0", "https://github.com/libretro/beetle-lynx-libretro/blob/HEAD/COPYING"),
    free("mednafen_ngp", "Beetle NeoPop", "GPL-2.0", "https://github.com/libretro/beetle-ngp-libretro/blob/HEAD/COPYING"),
    free("mednafen_pce", "Beetle PCE", "GPL-2.0", "https://github.com/libretro/beetle-pce-libretro/blob/HEAD/COPYING"),
    free("mednafen_pce_fast", "Beetle PCE Fast", "GPL-2.0", "https://github.com/libretro/beetle-pce-fast-libretro/blob/HEAD/COPYING"),
    free("mednafen_psx", "Beetle PSX", "GPL-2.0", "https://github.com/libretro/beetle-psx-libretro/blob/HEAD/COPYING"),
    free("mednafen_psx_hw", "Beetle PSX HW", "GPL-2.0", "https://github.com/libretro/beetle-psx-libretro/blob/HEAD/COPYING"),
    free("mednafen_supergrafx", "Beetle SuperGrafx", "GPL-2.0", "https://github.com/libretro/beetle-supergrafx-libretro/blob/HEAD/COPYING"),
    free("mesen", "Mesen", "GPL-3.0", "https://github.com/libretro/Mesen/blob/HEAD/LICENSE"),
    free("mgba", "mGBA", "MPL-2.0", "https://github.com/libretro/mgba/blob/HEAD/LICENSE"),
    free("mupen64plus_next", "Mupen64Plus-Next", "GPL-2.0", "https://github.com/libretro/mupen64plus-libretro-nx/blob/HEAD/LICENSE"),
    free("nestopia", "Nestopia", "GPL-2.0", "https://github.com/libretro/nestopia/blob/HEAD/COPYING"),
    free("parallel_n64", "ParaLLEl N64", "GPL-2.0", "https://github.com/libretro/parallel-n64/blob/HEAD/mupen64plus-core/LICENSES"),
    free("pcsx2", "ParaLLEl PS2", "GPL-3.0", "https://github.com/libretro/parallel-ps2/blob/HEAD/COPYING.GPLv3"),
    free("pcsx_rearmed", "PCSX ReARMed", "GPL-2.0", "https://github.com/libretro/pcsx_rearmed/blob/HEAD/COPYING"),
    non_commercial("picodrive", "PicoDrive", "PicoDrive licence", "https://github.com/libretro/picodrive/blob/HEAD/COPYING"),
    free("ppsspp", "PPSSPP", "GPL-2.0", "https://github.com/hrydgard/ppsspp/blob/HEAD/LICENSE.TXT"),
    free("prosystem", "ProSystem", "GPL-2.0", "https://github.com/libretro/prosystem-libretro/blob/HEAD/License.txt"),
    non_commercial("snes9x", "Snes9x", "Snes9x licence", "https://github.com/libretro/snes9x/blob/HEAD/LICENSE"),
    free("stella", "Stella", "GPL-2.0", "https://github.com/stella-emu/stella/blob/HEAD/License.txt"),
    free("swanstation", "SwanStation", "GPL-3.0", "https://github.com/libretro/swanstation/blob/HEAD/LICENSE"),
    free("vecx", "vecx", "GPL-3.0", "https://github.com/libretro/libretro-vecx/blob/HEAD/LICENSE.md"),
];

/// Core ids for each system id, the default first.
///
/// The arcade defaults are the ones ShopnoOS and most RetroPie installs use.
/// Arcade ROM sets are made for one emulator version, so another default
/// would stop games people already have from starting.
#[rustfmt::skip]
const BY_SYSTEM: &[(&str, &[&str])] = &[
    ("amstradcpc", &["cap32"]),
    ("arcade", &["mame2003", "mame2003_plus", "fbneo", "mame"]),
    ("atari2600", &["stella"]),
    ("atari5200", &["atari800", "a5200"]),
    ("atari7800", &["prosystem"]),
    ("atari800", &["atari800"]),
    ("atarilynx", &["handy", "mednafen_lynx"]),
    ("channelf", &["freechaf"]),
    // Not blueMSX: it needs a folder of system files of its own, which has
    // ColecoVision's copyrighted BIOS in it. Gearcoleco needs just the BIOS.
    ("coleco", &["gearcoleco"]),
    ("dreamcast", &["flycast"]),
    ("fba", &["fbneo"]),
    ("fds", &["nestopia", "fceumm", "mesen"]),
    ("gamegear", &["genesis_plus_gx", "gearsystem", "picodrive"]),
    ("gb", &["gambatte", "mgba"]),
    ("gba", &["mgba"]),
    ("gbc", &["gambatte", "mgba"]),
    ("gc", &["dolphin"]),
    ("mame-libretro", &["mame2003", "mame2003_plus", "mame"]),
    ("mastersystem", &["genesis_plus_gx", "gearsystem", "picodrive"]),
    ("megadrive", &["genesis_plus_gx", "blastem", "clownmdemu", "picodrive"]),
    ("msx", &["bluemsx"]),
    ("n64", &["mupen64plus_next", "parallel_n64"]),
    ("neogeo", &["fbneo"]),
    ("nes", &["nestopia", "fceumm", "mesen"]),
    ("ngp", &["mednafen_ngp"]),
    ("ngpc", &["mednafen_ngp"]),
    ("pcengine", &["mednafen_pce", "mednafen_pce_fast", "mednafen_supergrafx"]),
    // Provisional: #93 compares this core with PCSX2 itself.
    ("ps2", &["pcsx2"]),
    ("psp", &["ppsspp"]),
    ("psx", &["pcsx_rearmed", "mednafen_psx", "mednafen_psx_hw", "swanstation"]),
    ("sega32x", &["picodrive"]),
    ("segacd", &["genesis_plus_gx", "clownmdemu", "picodrive"]),
    ("sg-1000", &["genesis_plus_gx", "gearsystem"]),
    ("snes", &["snes9x", "bsnes"]),
    ("vectrex", &["vecx"]),
    ("wii", &["dolphin"]),
    ("zxspectrum", &["fuse"]),
];

pub fn core(id: &str) -> Option<&'static Core> {
    CORES.iter().find(|c| c.id == id)
}

/// The cores that run `system` (an id from `systems`), the default first.
pub fn for_system(system: &str) -> impl Iterator<Item = &'static Core> {
    let ids = BY_SYSTEM.iter().find(|(id, _)| *id == system).map_or(&[][..], |(_, cores)| cores);
    ids.iter().filter_map(|id| core(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bios, support, systems};
    use std::collections::HashSet;

    #[test]
    fn every_system_has_its_own_entry() {
        assert_eq!(BY_SYSTEM.len(), systems::SYSTEMS.len());
        for system in systems::SYSTEMS {
            assert!(for_system(system.id).next().is_some(), "{} has no emulator", system.id);
        }
        assert!(for_system("not-a-system").next().is_none());
    }

    #[test]
    fn core_lists_are_known_and_have_no_repeats() {
        for (system, ids) in BY_SYSTEM {
            let unique: HashSet<_> = ids.iter().collect();
            assert_eq!(unique.len(), ids.len(), "{system} lists a core twice");
            for id in *ids {
                assert!(core(id).is_some(), "{system}: {id} isn't in CORES");
            }
        }
        let unique: HashSet<_> = CORES.iter().map(|c| c.id).collect();
        assert_eq!(unique.len(), CORES.len(), "a core is in CORES twice");
        for core in CORES {
            assert!(BY_SYSTEM.iter().any(|(_, ids)| ids.contains(&core.id)), "nothing uses {}", core.id);
            // The id becomes part of a file name and a download address.
            assert!(core.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'), "{}", core.id);
        }
    }

    #[test]
    fn defaults_come_first() {
        let default = |system| for_system(system).next().unwrap().id;
        assert_eq!(default("snes"), "snes9x");
        assert_eq!(default("arcade"), "mame2003");
        assert_eq!(default("psx"), "pcsx_rearmed");
        let snes: Vec<_> = for_system("snes").map(|c| c.id).collect();
        assert_eq!(snes, ["snes9x", "bsnes"]);
    }

    /// The ones ShopnoOS can't ship (shopno-os#140), and MAME 2003-Plus,
    /// which has the same licence as MAME 2003.
    #[test]
    fn non_commercial_cores_are_marked() {
        let marked: Vec<_> = CORES.iter().filter(|c| c.non_commercial).map(|c| c.id).collect();
        assert_eq!(marked, ["fbneo", "genesis_plus_gx", "mame2003", "mame2003_plus", "picodrive", "snes9x"]);
        for core in CORES {
            assert!(!core.licence.is_empty() && core.licence_url.starts_with("https://"), "{}", core.id);
        }
    }

    /// A default whose BIOS needs nobody has looked up would fail to start
    /// games without saying why.
    #[test]
    fn bios_needs_of_every_default_are_known() {
        // libretro lists no BIOS files for these, or only ones for clones
        // and add-ons.
        const NO_BIOS: &[&str] = &["cap32", "fuse", "mednafen_ngp", "mupen64plus_next", "snes9x", "stella", "vecx"];
        // Any of many PS2 BIOS files, which `bios` can't describe yet (#93).
        const NOT_YET: &[&str] = &["pcsx2"];
        for system in systems::SYSTEMS {
            let core = for_system(system.id).next().unwrap();
            let known = bios::emulator(core.id).is_some()
                // Their free replacements are downloaded with them.
                || support::for_core(core.id).is_some()
                || [NO_BIOS, NOT_YET].iter().any(|list| list.contains(&core.id));
            assert!(known, "{}: look up which BIOS files {} needs", system.id, core.id);
        }
    }

    #[test]
    fn names_match_the_bios_table() {
        for core in CORES {
            if let Some(emulator) = bios::emulator(core.id) {
                assert_eq!(core.name, emulator.name);
            }
        }
    }
}
