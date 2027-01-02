//! RetroArch's settings, for starting games without RetroPie (#87).
//!
//! RetroPie has a `retroarch.cfg` per system under `/opt/retropie/configs`.
//! ROM Manager keeps one of its own in the user's config folder and makes
//! sure of it before each game:
//!
//! - folders are set every time, so a moved BIOS folder is picked up, and
//!   so are the controller profiles, which depend on the game's system
//! - everything else is set only when the file is new, so what the user
//!   changes in RetroArch's own menu stays changed
//!
//! RetroArch rewrites the whole file when it closes, to about 3,300 lines.
//! So a setting is changed on the line it's already on: a second line for
//! it isn't reliably the one RetroArch uses.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use anyhow::{anyhow, Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::installs::Folders;

/// From Debian's `libretro-core-info` and `retroarch-assets` packages. The
/// second has the menu's icons, which are black boxes without it.
const CORE_INFO: &str = "/usr/share/libretro/info";
const MENU_ASSETS: &str = "/usr/share/libretro/assets";

/// Systems that use libretro's own controller profiles, which go by where a
/// button is: RetroArch's B is the bottom one. Their emulators put the
/// game's A, or Cross, on it. Mega Drive's A, B and C run from left to
/// right, and an arcade game's first button is at the bottom.
///
/// On the others the letters count: RetroArch's A is the game's A. An Xbox
/// pad has its A at the bottom, so there it needs profiles with the letters
/// swapped (`letters` in `assets/controllers`).
#[rustfmt::skip]
const BY_POSITION: &[&str] = &[
    "arcade", "coleco", "dreamcast", "fba", "mame-libretro", "megadrive", "n64", "neogeo",
    "ngp", "ngpc", "ps2", "psp", "psx", "sega32x", "segacd",
];

/// Set only in a new file.
const FIRST_SETTINGS: &[(&str, &str)] = &[
    ("video_fullscreen", "true"),
    // Select + Start leaves the game, L3 + R3 opens the menu. The Guide
    // button does neither: on ShopnoOS it opens the hub.
    ("input_quit_gamepad_combo", "4"),
    ("input_menu_toggle_gamepad_combo", "2"),
    ("all_users_control_menu", "true"),
    // Saves go next to the game, where RetroPie keeps them. Sorting would
    // put them in a folder named after the core.
    ("savefiles_in_content_dir", "true"),
    ("savestates_in_content_dir", "true"),
    ("sort_savefiles_enable", "false"),
    ("sort_savestates_enable", "false"),
];

/// Write the settings and return the file for RetroArch's `--config`.
///
/// `system` is the id of the game's system, `bios` the BIOS folder, and
/// `controllers` the folder with the controller profiles, if it was found.
pub fn prepare(folders: &Folders, system: &str, bios: &Path, controllers: Option<&Path>) -> Result<PathBuf> {
    let own = folders.retroarch();
    let settings = own.join("retroarch.cfg");
    let mut set: Vec<(&str, PathBuf)> = vec![
        ("system_directory", bios.into()),
        ("libretro_directory", folders.cores()),
        ("libretro_info_path", CORE_INFO.into()),
        ("assets_directory", MENU_ASSETS.into()),
        ("core_options_path", own.join("core-options.cfg")),
    ];
    // RetroArch would use `~/.config/retroarch` for these.
    for (key, name) in [
        ("rgui_config_directory", "config"),
        ("input_remapping_directory", "remaps"),
        ("playlist_directory", "playlists"),
        ("runtime_log_directory", "logs"),
        ("cache_directory", "cache"),
    ] {
        let dir = own.join(name);
        fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
        set.push((key, dir));
    }
    if let Some(dir) = controllers {
        let dir = if BY_POSITION.contains(&system) { dir.into() } else { dir.join("letters") };
        // RetroArch isn't started in the folder ROM Manager was.
        set.push(("joypad_autoconfig_dir", std::path::absolute(dir)?));
    }
    // Keep "OK" in RetroArch's menu on the same button of an Xbox pad.
    set.push(("menu_swap_ok_cancel_buttons", BY_POSITION.contains(&system).to_string().into()));

    let before = match fs::read(&settings) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err).with_context(|| format!("couldn't read {}", settings.display())),
    };
    let mut text = before.clone();
    // Also covers a file left empty by a crash.
    if text.trim_ascii().is_empty() {
        for (key, value) in FIRST_SETTINGS {
            text = with_setting(&text, key, OsStr::new(value))?;
        }
    }
    for (key, value) in &set {
        text = with_setting(&text, key, value.as_os_str())?;
    }
    if text != before {
        save(&settings, &text)?;
    }
    Ok(settings)
}

/// Written to a temporary file first, so a crash can't leave half of the
/// user's settings.
fn save(path: &Path, text: &[u8]) -> Result<()> {
    // Keep a link to a file elsewhere (someone's dotfiles) a link.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let dir = path.parent().ok_or_else(|| anyhow!("{} has no folder", path.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text)?;
    file.as_file().sync_all()?;
    file.persist(&path).with_context(|| format!("couldn't save {}", path.display()))?;
    Ok(())
}

/// `text` with `key` set to `value`, on the line it's already on, or on a
/// new line at the end. Bytes, not a string: paths needn't be UTF-8.
fn with_setting(text: &[u8], key: &str, value: &OsStr) -> Result<Vec<u8>> {
    let value = value.as_bytes();
    // RetroArch has no way to write these inside a value.
    if value.iter().any(|b| matches!(b, b'"' | b'\n' | b'\r')) {
        return Err(anyhow!("RetroArch can't use a path with a quote or a line break in it: {}", value.escape_ascii()));
    }
    let line = [key.as_bytes(), b" = \"", value, b"\""].concat();
    let mut out = Vec::with_capacity(text.len() + line.len() + 1);
    let mut found = false;
    for old in text.split_inclusive(|b| *b == b'\n') {
        if key_of(old) != Some(key.as_bytes()) {
            out.extend_from_slice(old);
        } else if !found {
            // Any further line for the same key is dropped.
            found = true;
            out.extend_from_slice(&line);
            out.push(b'\n');
        }
    }
    if !found {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    Ok(out)
}

/// The setting a line is for. None for comments and blank lines.
fn key_of(line: &[u8]) -> Option<&[u8]> {
    let end = line.iter().position(|b| *b == b'=')?;
    let key = line[..end].trim_ascii();
    (!key.is_empty() && !key.starts_with(b"#")).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(text: &str, key: &str, value: &str) -> String {
        String::from_utf8(with_setting(text.as_bytes(), key, OsStr::new(value)).unwrap()).unwrap()
    }

    fn value(text: &str, key: &str) -> Option<String> {
        let mut lines = text.lines().filter(|l| key_of(l.as_bytes()) == Some(key.as_bytes()));
        let line = lines.next()?;
        assert!(lines.next().is_none(), "{key} is in the file twice");
        Some(line.split_once('=').unwrap().1.trim().trim_matches('"').to_string())
    }

    #[test]
    fn changes_a_setting_in_place() {
        let text = "a = \"1\"\nab = \"2\"\nb = \"3\"\n";
        assert_eq!(set(text, "ab", "9"), "a = \"1\"\nab = \"9\"\nb = \"3\"\n");
        assert_eq!(set(text, "c", "9"), "a = \"1\"\nab = \"2\"\nb = \"3\"\nc = \"9\"\n");
        assert_eq!(set("a = 1", "b", "2"), "a = 1\nb = \"2\"\n", "no line break at the end");
        assert_eq!(set("a=1\nb = 2\n a = 3\n", "a", "9"), "a = \"9\"\nb = 2\n", "only one line is left");
        assert_eq!(set("# a = 1\n\n", "a", "9"), "# a = 1\n\na = \"9\"\n", "comments aren't settings");
        assert_eq!(set("", "a", "/x/My Games = fun"), "a = \"/x/My Games = fun\"\n");
    }

    #[test]
    fn refuses_values_retroarch_cannot_read() {
        for bad in ["a\"b", "a\nb", "a\rb"] {
            assert!(with_setting(b"", "a", OsStr::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_new_file_gets_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(&tmp.path().join("My Home"));
        let file = prepare(&folders, "snes", Path::new("/games/My BIOS"), Some(Path::new("assets/controllers"))).unwrap();
        assert_eq!(file, folders.retroarch().join("retroarch.cfg"));

        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(value(&text, "system_directory").unwrap(), "/games/My BIOS");
        assert_eq!(value(&text, "libretro_directory").unwrap(), folders.cores().to_str().unwrap());
        let profiles = value(&text, "joypad_autoconfig_dir").unwrap();
        assert!(profiles.starts_with('/') && profiles.ends_with("assets/controllers/letters"), "{profiles}");
        for (key, expected) in FIRST_SETTINGS {
            assert_eq!(value(&text, key).as_deref(), Some(*expected));
        }
        let remaps = value(&text, "input_remapping_directory").unwrap();
        assert!(remaps.contains("My Home") && Path::new(&remaps).is_dir());
    }

    #[test]
    fn what_the_user_changed_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let file = prepare(&folders, "snes", Path::new("/old/BIOS"), None).unwrap();

        // The way RetroArch leaves it: sorted, with every other setting too.
        let mut lines: Vec<String> = fs::read_to_string(&file)
            .unwrap()
            .lines()
            .map(str::to_string)
            .chain((0..3000).map(|n| format!("other_setting_{n} = \"nul\"")))
            .collect();
        lines.sort();
        let mut text = lines.join("\n") + "\n";
        for (key, theirs) in [("video_fullscreen", "false"), ("input_quit_gamepad_combo", "0"), ("fps_show", "true")] {
            text = set(&text, key, theirs);
        }
        fs::write(&file, &text).unwrap();

        prepare(&folders, "snes", Path::new("/new/BIOS"), None).unwrap();
        let after = fs::read_to_string(&file).unwrap();
        assert_eq!(after, set(&text, "system_directory", "/new/BIOS"), "nothing else may change");
    }

    #[test]
    fn an_unchanged_file_is_not_written_again() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let modified = |file: &Path| fs::metadata(file).unwrap().modified().unwrap();
        let file = prepare(&folders, "snes", Path::new("/BIOS"), None).unwrap();
        let before = modified(&file);
        prepare(&folders, "snes", Path::new("/BIOS"), None).unwrap();
        assert_eq!(modified(&file), before);
    }

    #[test]
    fn a_linked_file_stays_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let real = tmp.path().join("dotfiles.cfg");
        fs::write(&real, "fps_show = \"true\"\n").unwrap();
        fs::create_dir_all(folders.retroarch()).unwrap();
        let file = folders.retroarch().join("retroarch.cfg");
        std::os::unix::fs::symlink(&real, &file).unwrap();

        prepare(&folders, "snes", Path::new("/BIOS"), None).unwrap();
        assert!(fs::symlink_metadata(&file).unwrap().is_symlink());
        let text = fs::read_to_string(&real).unwrap();
        assert!(text.starts_with("fps_show = \"true\"\n") && text.contains("system_directory = \"/BIOS\""));
    }

    #[test]
    fn controller_profiles_follow_the_system() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let profiles = |system| {
            let file = prepare(&folders, system, Path::new("/BIOS"), Some(Path::new("/c"))).unwrap();
            let text = fs::read_to_string(file).unwrap();
            (value(&text, "joypad_autoconfig_dir").unwrap(), value(&text, "menu_swap_ok_cancel_buttons").unwrap())
        };
        assert_eq!(profiles("snes"), ("/c/letters".into(), "false".into()));
        assert_eq!(profiles("psx"), ("/c".into(), "true".into()));
        assert_eq!(profiles("megadrive").0, "/c");
        assert_eq!(profiles("gba"), ("/c/letters".into(), "false".into()));
        for system in BY_POSITION {
            assert!(crate::systems::by_id(system).is_some(), "unknown system {system}");
        }
    }

    fn shipped(dir: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/controllers").join(dir).join("udev")
    }

    #[test]
    fn xbox_pads_have_their_letters_swapped_and_others_do_not() {
        let buttons = |dir: &str, name: &str| {
            let text = fs::read_to_string(shipped(dir).join(name)).unwrap();
            ["a", "b", "x", "y"].map(|b| value(&text, &format!("input_{b}_btn")).unwrap())
        };
        let f310 = "Logitech_Gamepad_F310.cfg";
        assert_eq!(buttons("", f310), ["1", "0", "3", "2"]);
        assert_eq!(buttons("letters", f310), ["0", "1", "2", "3"]);
        // A PlayStation pad and a Nintendo one.
        for name in ["Sony-PlayStation4-DualShock4v2-Wireless-Crystal-Controller.cfg", "Nintendo Switch Pro Controller.cfg"] {
            assert_eq!(buttons("", name), buttons("letters", name), "{name}");
        }
    }

    #[test]
    fn select_with_the_shoulder_buttons_saves_and_loads() {
        for dir in ["", "letters"] {
            let text = fs::read_to_string(shipped(dir).join("Logitech_Gamepad_F310.cfg")).unwrap();
            for (shortcut, button) in [("enable_hotkey", "select"), ("save_state", "r"), ("load_state", "l")] {
                let of = |name: &str| value(&text, &format!("input_{name}_btn")).unwrap();
                assert_eq!(of(shortcut), of(button));
            }
        }
    }

    /// The Guide button belongs to ShopnoOS's hub, and RetroArch takes it
    /// from these files.
    #[test]
    fn no_controller_profile_opens_the_menu() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/controllers");
        assert!(dir.join("COPYING").is_file(), "the profiles' licence has to ship with them");
        let names = |dir: &str| {
            let mut names: Vec<_> = fs::read_dir(shipped(dir)).unwrap().map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        let profiles = names("");
        assert!(profiles.len() > 400, "only {} profiles", profiles.len());
        assert_eq!(profiles, names("letters"));
        for path in ["", "letters"].iter().flat_map(|dir| profiles.iter().map(|name| shipped(dir).join(name))) {
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).to_lowercase();
            assert!(!text.contains("menu_toggle"), "{} sets a menu button", path.display());
            assert!(text.contains("input_device"), "{} isn't a controller profile", path.display());
        }
    }
}
