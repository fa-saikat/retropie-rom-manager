//! What the app remembers between launches, in
//! `~/.config/retropie-rom-manager/`:
//!
//! - `systems`: which systems the user keeps in the sidebar, one id per
//!   line. A system that has games on disk is always shown whether it's
//!   listed or not (see `RootView::refresh`), so this file only has to
//!   remember the ones added while still empty.
//! - `theme`: `light` or `dark`, the theme last picked in the app (#57).
//! - `roms_dir` and `bios_dir`: folders to use in place of the usual ones.
//!   Only the user writes these.
//!
//! Like `library`, no GPUI dependency, so it's unit tested with `cargo test`.

use anyhow::{anyhow, Result};
use std::fs;
use std::path::PathBuf;

use crate::cli::Theme;
use crate::systems::{self, DEFAULT_ENABLED};

fn file(name: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("retropie-rom-manager").join(name))
}

fn path() -> Option<PathBuf> {
    file("systems")
}

fn write(path: Option<PathBuf>, text: &str) -> Result<()> {
    let path = path.ok_or_else(|| anyhow!("no config folder found"))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, text)?;
    Ok(())
}

/// Known ids from `text`, in file order, without duplicates.
fn parse(text: &str) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(system) = systems::by_id(line) {
            if !ids.contains(&system.id) {
                ids.push(system.id);
            }
        }
    }
    ids
}

/// The user's saved list, or the defaults if they've never changed it.
pub fn load_enabled() -> Vec<&'static str> {
    match path().and_then(|p| fs::read_to_string(p).ok()) {
        // An emptied-out file means "start over", not "show nothing".
        Some(text) if !parse(&text).is_empty() => parse(&text),
        _ => DEFAULT_ENABLED.to_vec(),
    }
}

pub fn save_enabled(ids: &[&str]) -> Result<()> {
    write(path(), &ids.iter().flat_map(|id| [*id, "\n"]).collect::<String>())
}

fn parse_theme(text: &str) -> Option<Theme> {
    match text.trim() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

/// The theme last picked in the app, if any.
pub fn load_theme() -> Option<Theme> {
    file("theme").and_then(|p| fs::read_to_string(p).ok()).as_deref().and_then(parse_theme)
}

pub fn save_theme(theme: Theme) -> Result<()> {
    write(file("theme"), if theme == Theme::Dark { "dark\n" } else { "light\n" })
}

/// The folder ROM Manager's emulators read BIOS files from:
/// `~/Games/retro/BIOS` unless the user chose another (#74).
pub fn bios_dir() -> PathBuf {
    chosen_bios_dir().unwrap_or_else(|| home().join("Games/retro/BIOS"))
}

/// The folder named in `~/.config/retropie-rom-manager/bios_dir`.
pub fn chosen_bios_dir() -> Option<PathBuf> {
    chosen_dir("bios_dir")
}

/// The folder new games go in, with a folder per system:
/// `~/Games/retro/roms` unless the user chose another (#110).
pub fn roms_dir() -> PathBuf {
    chosen_roms_dir().unwrap_or_else(|| home().join("Games/retro/roms"))
}

/// The folder named in `~/.config/retropie-rom-manager/roms_dir`.
pub fn chosen_roms_dir() -> Option<PathBuf> {
    chosen_dir("roms_dir")
}

/// Make the folders for games and BIOS files, so they're there to copy files
/// into by hand. Not ones the user chose: those can be on a drive that isn't
/// connected.
pub fn create_folders() {
    let folders = [(chosen_roms_dir(), roms_dir()), (chosen_bios_dir(), bios_dir())];
    for (_, dir) in folders.iter().filter(|(chosen, _)| chosen.is_none()) {
        if let Err(err) = fs::create_dir_all(dir) {
            log::warn!("couldn't create {}: {err}", dir.display());
        }
    }
}

/// RetroPie's folder, where ROM Manager kept games and BIOS files before
/// 3.0.0. What's in its `roms` and `BIOS` is still used.
pub fn retropie_dir() -> PathBuf {
    home().join("RetroPie")
}

fn home() -> PathBuf {
    dirs::home_dir().expect("no home directory found")
}

fn chosen_dir(name: &str) -> Option<PathBuf> {
    parse_dir(&fs::read_to_string(file(name)?).ok()?)
}

/// The first line of `text` as a folder, with a leading `~/` expanded.
fn parse_dir(text: &str) -> Option<PathBuf> {
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    match line.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map(|home| home.join(rest)),
        None => Some(PathBuf::from(line)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bios_dir_setting_takes_the_first_line_and_expands_home() {
        assert_eq!(parse_dir("/srv/bios\nignored\n"), Some(PathBuf::from("/srv/bios")));
        assert_eq!(parse_dir("~/BIOS\n"), dirs::home_dir().map(|h| h.join("BIOS")));
        assert_eq!(parse_dir("  \n"), None);
    }

    use super::*;

    #[test]
    fn keeps_known_ids_in_order_once() {
        assert_eq!(parse("snes\n  gb \nnot-a-system\nsnes\n\n"), ["snes", "gb"]);
        assert!(parse("").is_empty());
    }

    #[test]
    fn reads_the_theme() {
        assert_eq!(parse_theme("dark\n"), Some(Theme::Dark));
        assert_eq!(parse_theme(" light "), Some(Theme::Light));
        assert_eq!(parse_theme("blue"), None);
        assert_eq!(parse_theme(""), None);
    }
}
