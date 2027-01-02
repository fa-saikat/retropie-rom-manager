//! Start a game straight from the app, without EmulationStation.
//!
//! What runs a system's games, the first of these that's installed (#88):
//!
//! 1. The emulator the user chose for it (#77).
//! 2. An emulator ROM Manager installed, in the order of `emulators`.
//! 3. RetroPie's default: the `default` command line in
//!    `/opt/retropie/configs/<system>/emulators.cfg`, with its `%ROM%` token
//!    filled in the way RetroPie's `runcommand.sh` does. Same emulator, same
//!    config files, same saves.
//! 4. Any other emulator in `emulators` that RetroPie installed a core for.
//!
//! The ones from `emulators` are libretro cores. RetroArch runs them with
//! ROM Manager's own settings (see `retroarch`).
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::emulators::{self, Core};
use crate::installs::Folders;
use crate::systems::SystemDef;
use crate::{assets, config, retroarch, support};

const RETROPIE: &str = "/opt/retropie";

/// Where emulators are looked for.
struct Places {
    /// ROM Manager's own folders.
    folders: Folders,
    /// RetroPie's folder, there or not.
    retropie: PathBuf,
    /// The folder with RetroPie's `<system>/emulators.cfg` files.
    configs: PathBuf,
    /// `PATH`, for RetroArch.
    path: OsString,
    /// The BIOS folder, which also has the files some cores need.
    bios: PathBuf,
}

impl Places {
    /// Debug builds can point at a stand-in for RetroPie's configs with
    /// ROM_MANAGER_CONFIGS=<dir>.
    fn of_user() -> Result<Self> {
        let custom = cfg!(debug_assertions).then(|| std::env::var_os("ROM_MANAGER_CONFIGS")).flatten();
        let retropie = PathBuf::from(RETROPIE);
        Ok(Self {
            folders: Folders::of_user()?,
            configs: custom.map(PathBuf::from).unwrap_or_else(|| retropie.join("configs")),
            retropie,
            path: std::env::var_os("PATH").unwrap_or_default(),
            bios: config::bios_dir(),
        })
    }

    /// The distribution's RetroArch, or else RetroPie's.
    fn retroarch(&self) -> Option<PathBuf> {
        std::env::split_paths(&self.path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("retroarch"))
            .chain([self.retropie.join("emulators/retroarch/bin/retroarch")])
            .find(|file| fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
    }

    /// The file of a core ROM Manager installed. One whose support files
    /// are gone counts as missing, so installing it again brings them back.
    fn own_core(&self, core: &Core) -> Option<PathBuf> {
        Some(self.folders.core(core.id)).filter(|file| file.is_file() && support::is_complete(core.id, &self.bios))
    }

    /// The file of a core RetroPie installed, each of which has a folder of
    /// its own: `libretrocores/lr-snes9x/snes9x_libretro.so`.
    fn retropie_core(&self, core: &Core) -> Option<PathBuf> {
        let name = format!("{}_libretro.so", core.id);
        let folders = fs::read_dir(self.retropie.join("libretrocores")).ok()?;
        // Sorted, so it's the same one every time.
        folders.flatten().map(|folder| folder.path().join(&name)).filter(|file| file.is_file()).min()
    }

    /// What `emulators.cfg` has for `system`, if RetroPie set it up.
    fn emulators_cfg(&self, system: &SystemDef) -> Emulators {
        let path = self.configs.join(system.folder).join("emulators.cfg");
        fs::read_to_string(path).map(|text| parse_emulators(&text)).unwrap_or_default()
    }
}

/// What runs a system's games.
#[derive(Debug, PartialEq, Eq)]
enum Pick {
    /// A command line from RetroPie's `emulators.cfg`.
    RetroPie { name: String, command: String },
    /// A core, run with ROM Manager's settings.
    Core { core: &'static Core, file: PathBuf, retroarch: PathBuf },
}

/// Nothing installed can run a system's games. Says what to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The system's name.
    pub system: &'static str,
    /// The system's default emulator. None if one is installed and only
    /// RetroArch is missing.
    pub core: Option<&'static Core>,
    /// RetroArch isn't installed.
    pub retroarch: bool,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} needs ", self.system)?;
        match (self.core, self.retroarch) {
            (Some(core), false) => write!(f, "the {} emulator, which isn't installed.", core.name),
            (Some(core), true) => write!(
                f,
                "the {} emulator and RetroArch, which aren't installed. RetroArch is in the \"retroarch\" package.",
                core.name
            ),
            (None, _) => write!(f, "RetroArch, which isn't installed. It's in the \"retroarch\" package."),
        }
    }
}

impl std::error::Error for Missing {}

/// Choose what runs `system`'s games, in the order at the top of this file.
/// `choice` is the user's: a core's id, or a name from `emulators.cfg`. One
/// that isn't installed is skipped.
fn pick(system: &SystemDef, choice: Option<&str>, places: &Places) -> Result<Pick, Missing> {
    let cfg = places.emulators_cfg(system);
    let retroarch = places.retroarch();
    let own = |core| places.own_core(core);
    let any = |core| places.own_core(core).or_else(|| places.retropie_core(core));
    let run = |core, file: Option<PathBuf>| Some(Pick::Core { core, file: file?, retroarch: retroarch.clone()? });
    let retropie = |name: &str| {
        let (name, command) = cfg.commands.iter().find(|(n, c)| n == name && is_installed(c))?;
        Some(Pick::RetroPie { name: name.clone(), command: command.clone() })
    };
    let cores = || emulators::for_system(system.id);

    choice
        .and_then(|choice| cores().find(|c| c.id == choice).and_then(|c| run(c, any(c))).or_else(|| retropie(choice)))
        .or_else(|| cores().find_map(|c| run(c, own(c))))
        .or_else(|| cfg.default.as_deref().and_then(retropie))
        .or_else(|| cores().find_map(|c| run(c, any(c))))
        .ok_or_else(|| Missing {
            system: system.display_name,
            core: if cores().any(|c| any(c).is_some()) { None } else { cores().next() },
            retroarch: retroarch.is_none(),
        })
}

/// What `system`'s games run with now.
fn current(system: &SystemDef) -> Result<Pick> {
    // No choice to pass yet: #77 saves one.
    Ok(pick(system, None, &Places::of_user()?)?)
}

/// A system's `emulators.cfg`: which emulator is the default, and the
/// command line for each one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Emulators {
    pub default: Option<String>,
    pub commands: Vec<(String, String)>,
}

/// `key = "value"` lines; `default` names the emulator, the rest are
/// emulator → command.
pub fn parse_emulators(text: &str) -> Emulators {
    let mut emulators = Emulators::default();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value)
            .to_string();
        if key == "default" {
            emulators.default = Some(value);
        } else if !key.is_empty() {
            emulators.commands.push((key.to_string(), value));
        }
    }
    emulators
}

/// What has to be installed before `system`'s games can run, if anything.
pub fn missing(system: &SystemDef) -> Option<Missing> {
    current(system).err()?.downcast().ok()
}

/// The libretro core a command runs, by its file name: `mednafen_psx` for
/// `… -L /opt/retropie/libretrocores/lr-beetle-psx/mednafen_psx_libretro.so …`.
/// None for standalone emulators.
pub fn core_from_command(command: &str) -> Option<String> {
    let path = core_path(command)?;
    let name = Path::new(path.trim_matches(|c| c == '"' || c == '\'')).file_name()?.to_str()?;
    name.strip_suffix("_libretro.so").map(str::to_string)
}

/// The word after `-L` in a command, as it's written there.
fn core_path(command: &str) -> Option<&str> {
    let mut words = command.split_whitespace();
    loop {
        let word = words.next()?;
        if word == "-L" || word == "--libretro" {
            return words.next();
        }
        if let Some(path) = word.strip_prefix("--libretro=") {
            return Some(path);
        }
    }
}

/// False if a program or core that `command` runs isn't there: a
/// distribution may ship RetroPie's configs without the cores it can't
/// redistribute. Commands are shell text, so only plain full paths are
/// looked at, and anything else counts as installed.
fn is_installed(command: &str) -> bool {
    let command = without_prefix(command);
    let programs = command.split([';', '&', '|']).filter_map(|part| part.split_whitespace().next());
    programs
        .chain(core_path(command))
        .filter(|word| word.starts_with('/') && !word.contains(['"', '\'', '\\', '$', '`', '*', '?', '%']))
        .all(|path| Path::new(path).exists())
}

/// The core that runs `system`'s games, and the cores of all the emulators
/// installed for it. None when that isn't a libretro core, or there is none.
pub fn cores_for(system: &SystemDef) -> Option<(String, Vec<String>)> {
    cores_in(system, None, &Places::of_user().ok()?)
}

fn cores_in(system: &SystemDef, choice: Option<&str>, places: &Places) -> Option<(String, Vec<String>)> {
    let picked = match pick(system, choice, places).ok()? {
        Pick::Core { core, .. } => core.id.to_string(),
        Pick::RetroPie { command, .. } => core_from_command(&command)?,
    };
    let cfg = places.emulators_cfg(system);
    let mut all: Vec<String> =
        cfg.commands.iter().filter(|(_, c)| is_installed(c)).filter_map(|(_, c)| core_from_command(c)).collect();
    let installed = |core: &&Core| places.own_core(core).or_else(|| places.retropie_core(core)).is_some();
    all.extend(emulators::for_system(system.id).filter(installed).map(|c| c.id.to_string()));
    let mut seen = HashSet::new();
    all.retain(|core| seen.insert(core.clone()));
    Some((picked, all))
}

/// The folder `system`'s emulator reads BIOS files from. RetroPie's
/// emulators have settings of their own, which name RetroPie's folder.
pub fn bios_dir(system: &SystemDef) -> PathBuf {
    match current(system) {
        Ok(Pick::RetroPie { .. }) if config::chosen_bios_dir().is_none() => config::retropie_dir().join("BIOS"),
        _ => config::bios_dir(),
    }
}

/// Single-quote for bash.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Drop runcommand's prefixes: CON: (console app), XINIT…: (needs its own X
/// server). We're already on a desktop, so they aren't needed.
fn without_prefix(command: &str) -> &str {
    ["CON:", "XINIT-WMC:", "XINIT-WM:", "XINIT:"].iter().find_map(|p| command.strip_prefix(p)).unwrap_or(command)
}

/// The shell command for `rom`, built the way runcommand.sh builds it.
pub fn command_line(command: &str, rom: &Path) -> Result<String> {
    let command = without_prefix(command);
    // Anything besides %ROM% / %BASENAME% (%XRES%, %YRES%, …) depends on
    // runcommand's video-mode handling, which we don't reproduce.
    if let Some(token) = tokens(command).find(|t| *t != "%ROM%" && *t != "%BASENAME%") {
        return Err(anyhow!(
            "this emulator needs RetroPie's launcher ({token}); start the game from EmulationStation"
        ));
    }
    let basename = rom.file_stem().unwrap_or_default().to_string_lossy();
    let line = command
        .replace("%ROM%", &quote(&rom.to_string_lossy()))
        .replace("%BASENAME%", &quote(&basename));
    Ok(line)
}

/// `%UPPER_CASE%` placeholders in a command template.
fn tokens(command: &str) -> impl Iterator<Item = &str> {
    let mut rest = command;
    std::iter::from_fn(move || loop {
        let start = rest.find('%')?;
        let after = &rest[start + 1..];
        let len = after.find('%')?;
        let name = &after[..len];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
            let token = &rest[start..start + len + 2];
            rest = &after[len + 1..];
            return Some(token);
        }
        rest = after;
    })
}

/// A game that's been started.
pub struct Running {
    pub emulator: String,
    pub child: Child,
    /// The emulator's output, for explaining a crash.
    pub log: PathBuf,
    /// The core it runs, if that's one ROM Manager downloaded.
    pub own_core: Option<&'static str>,
}

/// The program to start for `rom`. RetroPie's commands are shell text, so
/// they need bash. Ours run directly.
fn command_for(pick: &Pick, settings: impl FnOnce() -> Result<PathBuf>, rom: &Path) -> Result<Command> {
    Ok(match pick {
        Pick::RetroPie { command, .. } => {
            let mut bash = Command::new("bash");
            bash.arg("-c").arg(command_line(command, rom)?);
            bash
        }
        Pick::Core { file, retroarch, .. } => {
            let mut command = Command::new(retroarch);
            // RetroArch only says why it failed with --verbose.
            command.arg("--verbose").arg("--config").arg(settings()?).arg("-L").arg(file).arg(rom);
            command
        }
    })
}

/// Start `rom`. The error is a `Missing` when nothing installed can run it.
pub fn start(system: &SystemDef, rom: &Path) -> Result<Running> {
    let pick = current(system)?;
    let emulator = match &pick {
        Pick::RetroPie { name, .. } => name.clone(),
        Pick::Core { core, .. } => core.name.to_string(),
    };
    let settings = || {
        let controllers = assets::controller_profiles();
        retroarch::prepare(&Folders::of_user()?, system.id, &config::bios_dir(), controllers.as_deref())
    };
    let mut command = command_for(&pick, settings, rom)?;
    log::info!("starting {emulator}: {command:?}");

    let log = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("retropie-rom-manager")
        .join("last-run.log");
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    let out = fs::File::create(&log)?;
    let child = command
        .current_dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")))
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .with_context(|| format!("couldn't start {emulator}"))?;
    let own_core = match &pick {
        Pick::Core { core, file, .. } if *file == Folders::of_user()?.core(core.id) => Some(core.id),
        _ => None,
    };
    Ok(Running { emulator, child, log, own_core })
}

/// Last few lines of a run's output, for an error message: the errors if
/// RetroArch or the core marked any, or else whatever came last.
pub fn log_tail(log: &Path, lines: usize) -> String {
    // A game's title in the output can be in any encoding.
    let text = fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let error = |l| str::strip_prefix(l, "[ERROR]").or_else(|| l.strip_prefix("[libretro ERROR]"));
    let mut all: Vec<&str> = text.lines().filter_map(error).map(str::trim).collect();
    if all.is_empty() {
        all = text.lines().filter(|l| !l.trim().is_empty()).collect();
    }
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systems;

    #[test]
    fn finds_the_core_a_command_runs() {
        let cmd = "/opt/retropie/emulators/retroarch/bin/retroarch -L /opt/retropie/libretrocores/lr-beetle-psx/mednafen_psx_libretro.so --config /opt/retropie/configs/psx/retroarch.cfg %ROM%";
        assert_eq!(core_from_command(cmd).as_deref(), Some("mednafen_psx"));
        assert_eq!(
            core_from_command("retroarch --libretro=/usr/lib/libretro/flycast_libretro.so %ROM%").as_deref(),
            Some("flycast")
        );
        assert_eq!(core_from_command("/opt/retropie/emulators/mupen64plus/bin/mupen64plus.sh %ROM%"), None);
    }

    const SNES_CFG: &str = r#"
lr-snes9x2010 = "/opt/retropie/emulators/retroarch/bin/retroarch -L /opt/retropie/libretrocores/lr-snes9x2010/snes9x2010_libretro.so --config /opt/retropie/configs/snes/retroarch.cfg %ROM%"
lr-snes9x = "/opt/retropie/emulators/retroarch/bin/retroarch -L /opt/retropie/libretrocores/lr-snes9x/snes9x_libretro.so --config /opt/retropie/configs/snes/retroarch.cfg %ROM%"
default = "lr-snes9x"
"#;

    #[test]
    fn picks_the_default_emulator() {
        let emulators = parse_emulators(SNES_CFG);
        assert_eq!(emulators.default.as_deref(), Some("lr-snes9x"));
        assert_eq!(emulators.commands.len(), 2);
        assert!(emulators.commands[1].1.contains("lr-snes9x/snes9x_libretro.so"));
        assert_eq!(parse_emulators("lr-x = \"x %ROM%\"").default, None);
    }

    #[test]
    fn fills_in_the_rom_safely() {
        let rom = Path::new("/home/pi/RetroPie/roms/snes/Kirby's Dream Land $(rm -rf).sfc");
        let line = command_line("retroarch -L core.so %ROM%", rom).unwrap();
        assert_eq!(line, r"retroarch -L core.so '/home/pi/RetroPie/roms/snes/Kirby'\''s Dream Land $(rm -rf).sfc'");
        let line = command_line("XINIT:dosbox %BASENAME%", Path::new("/r/Doom.exe")).unwrap();
        assert_eq!(line, "dosbox 'Doom'");
    }

    #[test]
    fn refuses_tokens_only_runcommand_understands() {
        assert!(command_line("drastic --res %XRES%x%YRES% %ROM%", Path::new("/r/a.nds")).is_err());
        // A literal percent sign in a path is fine.
        assert!(command_line("emu %ROM%", Path::new("/r/100% Orange Juice.iso")).is_ok());
    }

    /// A machine with nothing installed, in a temporary folder.
    struct Machine {
        root: tempfile::TempDir,
        places: Places,
    }

    impl Machine {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let retropie = root.path().join("retropie");
            let places = Places {
                folders: Folders::in_dir(root.path()),
                configs: retropie.join("configs"),
                retropie,
                path: root.path().join("bin").into(),
                bios: root.path().join("BIOS"),
            };
            Self { root, places }
        }

        fn add(&self, file: &Path) {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn retroarch(self) -> Self {
            self.add(&self.root.path().join("bin/retroarch"));
            self
        }

        fn own(self, core: &str) -> Self {
            self.add(&self.places.folders.core(core));
            self
        }

        fn retropie_file(self, file: &str) -> Self {
            self.add(&self.places.retropie.join(file));
            self
        }

        /// RetroPie's `emulators.cfg` for SNES: lr-snes9x is the default,
        /// bsnes the other one.
        fn snes_cfg(self) -> Self {
            let line = |name: &str, core: &str| format!("{name} = \"{}\"\n", self.snes_command(name, core));
            let text = line("lr-bsnes", "bsnes") + &line("lr-snes9x", "snes9x") + "default = \"lr-snes9x\"\n";
            let dir = self.places.configs.join("snes");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("emulators.cfg"), text).unwrap();
            self
        }

        fn snes_command(&self, name: &str, core: &str) -> String {
            let r = self.places.retropie.display();
            format!("{r}/emulators/retroarch/bin/retroarch -L {r}/libretrocores/{name}/{core}_libretro.so --config {r}/configs/snes/retroarch.cfg %ROM%")
        }

        /// The name of what runs SNES games, and whether it's RetroPie's
        /// own command.
        fn snes(&self, choice: Option<&str>) -> Result<(String, bool), Missing> {
            pick(systems::by_id("snes").unwrap(), choice, &self.places).map(|pick| match pick {
                Pick::RetroPie { name, .. } => (name, true),
                Pick::Core { core, .. } => (core.id.to_string(), false),
            })
        }
    }

    /// A working RetroPie, with both SNES emulators.
    fn retropie() -> Machine {
        Machine::new()
            .snes_cfg()
            .retropie_file("emulators/retroarch/bin/retroarch")
            .retropie_file("libretrocores/lr-snes9x/snes9x_libretro.so")
            .retropie_file("libretrocores/lr-bsnes/bsnes_libretro.so")
    }

    fn ours(name: &str) -> Result<(String, bool), Missing> {
        Ok((name.to_string(), false))
    }

    fn theirs(name: &str) -> Result<(String, bool), Missing> {
        Ok((name.to_string(), true))
    }

    #[test]
    fn the_users_choice_comes_first() {
        let m = retropie().own("snes9x");
        assert_eq!(m.snes(Some("bsnes")), ours("bsnes"), "a core RetroPie installed");
        assert_eq!(m.snes(Some("lr-bsnes")), theirs("lr-bsnes"), "a name from emulators.cfg");
        assert_eq!(m.snes(Some("gone")), ours("snes9x"), "not installed any more");
        assert_eq!(m.snes(Some("mgba")), ours("snes9x"), "not for this system");
    }

    #[test]
    fn own_emulators_come_before_retropies() {
        assert_eq!(retropie().own("bsnes").snes(None), ours("bsnes"));
        let both = Machine::new().retroarch().own("bsnes").own("snes9x");
        assert_eq!(both.snes(None), ours("snes9x"), "the table's default");
    }

    #[test]
    fn retropies_command_stays_the_same() {
        let m = retropie().retroarch();
        let snes = systems::by_id("snes").unwrap();
        let picked = pick(snes, None, &m.places).unwrap();
        let command = m.snes_command("lr-snes9x", "snes9x");
        assert_eq!(picked, Pick::RetroPie { name: "lr-snes9x".into(), command: command.clone() });

        let no_settings = || panic!("RetroPie has its own settings");
        let run = command_for(&picked, no_settings, Path::new("/roms/A Game.sfc")).unwrap();
        assert_eq!(run.get_program(), "bash");
        let args: Vec<_> = run.get_args().collect();
        assert_eq!(args, ["-c", command.replace("%ROM%", "'/roms/A Game.sfc'").as_str()]);
    }

    #[test]
    fn a_retropie_default_without_its_core_is_skipped() {
        let m = Machine::new().snes_cfg().retropie_file("emulators/retroarch/bin/retroarch");
        let missing = m.snes(None).unwrap_err();
        assert_eq!((missing.core.unwrap().id, missing.retroarch), ("snes9x", false));

        let m = m.retropie_file("libretrocores/lr-bsnes/bsnes_libretro.so");
        assert_eq!(m.snes(None), ours("bsnes"), "another core RetroPie installed");
        assert_eq!(m.own("snes9x").snes(None), ours("snes9x"));
    }

    #[test]
    fn says_what_is_missing() {
        let text = |m: &Machine| m.snes(None).unwrap_err().to_string();
        let name = systems::by_id("snes").unwrap().display_name;
        assert_eq!(
            text(&Machine::new()),
            format!("{name} needs the Snes9x emulator and RetroArch, which aren't installed. RetroArch is in the \"retroarch\" package.")
        );
        assert_eq!(text(&Machine::new().retroarch()), format!("{name} needs the Snes9x emulator, which isn't installed."));
        assert_eq!(
            text(&Machine::new().own("bsnes")),
            format!("{name} needs RetroArch, which isn't installed. It's in the \"retroarch\" package.")
        );

        // The interface has to get at it through `start`'s error.
        let err = anyhow::Error::from(Machine::new().snes(None).unwrap_err());
        assert!(err.downcast_ref::<Missing>().is_some_and(|m| m.retroarch));
    }

    #[test]
    fn names_an_emulator_for_every_system() {
        let m = Machine::new();
        for system in systems::SYSTEMS {
            assert!(pick(system, None, &m.places).unwrap_err().core.is_some(), "{}", system.id);
        }
    }

    #[test]
    fn a_core_runs_without_a_shell() {
        let m = Machine::new().retroarch().own("snes9x");
        let picked = pick(systems::by_id("snes").unwrap(), None, &m.places).unwrap();
        let rom = Path::new("/roms/Kirby's $(x) \"Land\".sfc");
        let run = command_for(&picked, || Ok("/cfg/retroarch.cfg".into()), rom).unwrap();
        assert_eq!(run.get_program(), m.root.path().join("bin/retroarch"));
        let args: Vec<_> = run.get_args().map(Path::new).collect();
        let core = m.places.folders.core("snes9x");
        assert_eq!(args, [Path::new("--verbose"), Path::new("--config"), Path::new("/cfg/retroarch.cfg"), Path::new("-L"), &core, rom]);
    }

    #[test]
    fn a_core_without_its_support_files_is_missing() {
        let m = Machine::new().retroarch().own("ppsspp");
        let psp = systems::by_id("psp").unwrap();
        assert_eq!(pick(psp, None, &m.places).unwrap_err().core.unwrap().id, "ppsspp");
        m.add(&m.places.bios.join("PPSSPP/ppge_atlas.zim"));
        assert!(pick(psp, None, &m.places).is_ok());
    }

    #[test]
    fn finds_retroarch() {
        let m = Machine::new();
        assert_eq!(m.places.retroarch(), None);
        let m = m.retropie_file("emulators/retroarch/bin/retroarch");
        assert_eq!(m.places.retroarch(), Some(m.places.retropie.join("emulators/retroarch/bin/retroarch")));
        let m = m.retroarch();
        let on_path = m.root.path().join("bin/retroarch");
        assert_eq!(m.places.retroarch(), Some(on_path.clone()));
        fs::set_permissions(&on_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_ne!(m.places.retroarch(), Some(on_path), "not a program");
    }

    #[test]
    fn the_bios_check_gets_the_core_that_runs() {
        let snes = systems::by_id("snes").unwrap();
        let cores = |m: &Machine, choice| cores_in(snes, choice, &m.places);
        assert_eq!(cores(&Machine::new().retroarch(), None), None);
        let m = retropie();
        assert_eq!(cores(&m, None).unwrap().0, "snes9x");
        assert_eq!(cores(&m, Some("bsnes")).unwrap().0, "bsnes");
        let (core, all) = cores(&m.own("bsnes"), None).unwrap();
        assert_eq!(core, "bsnes");
        assert_eq!(all, ["bsnes", "snes9x"], "each one once");
    }

    #[test]
    fn an_error_message_has_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("run.log");
        fs::write(&log, b"[INFO] Title: \xff\n[ERROR] [Content]: Could not read it\n[INFO] Unloading core..\n").unwrap();
        assert_eq!(log_tail(&log, 6), "[Content]: Could not read it");
        fs::write(&log, "[libretro ERROR] BIOS missing.\n[libretro INFO] x\n[ERROR] [Content]: Failed\n").unwrap();
        assert_eq!(log_tail(&log, 6), "BIOS missing.\n[Content]: Failed");
        fs::write(&log, "one\n\ntwo\nthree\n").unwrap();
        assert_eq!(log_tail(&log, 2), "two\nthree");
        assert_eq!(log_tail(&tmp.path().join("none"), 2), "");
    }

    #[test]
    fn looks_only_at_paths_it_can_be_sure_of() {
        let tmp = tempfile::tempdir().unwrap();
        let here = tmp.path().join("emulator");
        fs::write(&here, "").unwrap();
        let here = here.display();
        for command in [
            format!("{here} -L {here} %ROM%"),
            format!("XINIT:{here} --config /not/there.cfg %ROM%"),
            format!("pushd /not/there; {here} %ROM%; popd"),
            "dosbox %BASENAME%".into(),
            "\"/not/My Emulator\" %ROM%".into(),
            "$HOME/emulator %ROM%".into(),
        ] {
            assert!(is_installed(&command), "{command}");
        }
        for command in [
            "/not/there %ROM%".into(),
            "CON:/not/there %ROM%".into(),
            format!("{here} -L /not/there_libretro.so %ROM%"),
            format!("{here} --libretro=/not/there_libretro.so %ROM%"),
            "pushd /tmp; /not/there %ROM%; popd".into(),
        ] {
            assert!(!is_installed(&command), "{command}");
        }
    }
}
