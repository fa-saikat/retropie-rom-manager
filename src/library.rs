//! Install / list / uninstall logic for a single system's ROM folder.
//!
//! This module has no GPUI dependency on purpose — it's plain filesystem
//! logic, so it can be unit tested with `cargo test` without pulling in a
//! windowing toolkit.

use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::bios::tilde;
use crate::config;
use crate::systems::SystemDef;

/// Where new games go, with a folder per system.
pub fn roms_root() -> PathBuf {
    config::roms_dir()
}

/// RetroPie's folder. Games that are there already are listed and played
/// from there, but nothing is added to it (#110).
pub fn old_roms_root() -> PathBuf {
    config::retropie_dir().join("roms")
}

/// The folder the user chose for games, if it isn't there: most likely it's
/// on a drive that isn't connected.
pub fn missing_root() -> Option<PathBuf> {
    config::chosen_roms_dir().filter(|dir| !dir.is_dir())
}

/// `system`'s folder for new games, for messages.
pub fn shown_dir(system: &SystemDef) -> String {
    tilde(&roms_root().join(system.folder))
}

pub fn ensure_system_dir(system: &SystemDef) -> Result<PathBuf> {
    // Made here, games would go on the wrong drive.
    if let Some(root) = missing_root() {
        return Err(anyhow!("the games folder {} isn't there. If it's on another drive, connect that first", tilde(&root)));
    }
    let dir = roms_root().join(system.folder);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The folders with `system`'s games: the one for new games, then
/// RetroPie's. Only those that exist, and one that links to the other
/// counts once.
pub fn system_dirs(system: &SystemDef) -> Vec<PathBuf> {
    existing_dirs([roms_root().join(system.folder), old_roms_root().join(system.folder)])
}

fn existing_dirs(dirs: [PathBuf; 2]) -> Vec<PathBuf> {
    let [new, old] = dirs.map(|dir| dir.canonicalize().ok().filter(|real| real.is_dir()).map(|real| (dir, real)));
    let old = old.filter(|(_, old)| new.as_ref().is_none_or(|(_, new)| new != old));
    [new, old].into_iter().flatten().map(|(dir, _)| dir).collect()
}

/// One row in the "installed games" list. `files` holds every file on disk
/// that belongs to this entry (cue + all track bins + save file, etc.) so
/// uninstall can delete exactly what listing found, with no re-scan races.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameEntry {
    pub name: String,
    pub files: Vec<PathBuf>,
}

impl GameEntry {
    /// The folder it's in.
    pub fn folder(&self) -> Option<&Path> {
        self.files.first()?.parent()
    }

    /// Split a No-Intro/Redump style name into the title and its
    /// parenthesised tags: `"Doom (USA) (Rev 1)"` → `("Doom", ["USA", "Rev 1"])`.
    pub fn title_and_tags(&self) -> (String, Vec<String>) {
        let mut title = String::new();
        let mut tags = Vec::new();
        let mut rest = self.name.as_str();
        while let Some(open) = rest.find('(') {
            title.push_str(&rest[..open]);
            let Some(close) = rest[open..].find(')') else { break };
            tags.push(rest[open + 1..open + close].trim().to_string());
            rest = &rest[open + close + 1..];
        }
        title.push_str(rest);
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        (if title.is_empty() { self.name.clone() } else { title }, tags)
    }

    /// Two-letter placeholder for games without box art: initials of the
    /// first two words ("Metal Gear Solid" → "MG"), skipping a leading
    /// "The"/"A", or the first two letters of a one-word title.
    pub fn monogram(&self) -> String {
        let (title, _) = self.title_and_tags();
        let words: Vec<&str> = title
            .split(|c: char| c.is_whitespace() || "-:&,".contains(c))
            .filter(|w| w.chars().next().is_some_and(char::is_alphanumeric))
            .collect();
        let words = match words.as_slice() {
            [first, rest @ ..] if !rest.is_empty() && ["the", "a"].contains(&first.to_lowercase().as_str()) => rest,
            all => all,
        };
        let letters: String = match words {
            [one] => one.chars().take(2).collect(),
            [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
            [] => title.chars().take(2).collect(),
        };
        letters.to_uppercase()
    }

    /// Sizes of `files` in bytes (0 for anything that vanished meanwhile).
    pub fn file_sizes(&self) -> Vec<u64> {
        self.files
            .iter()
            .map(|f| fs::metadata(f).map(|m| m.len()).unwrap_or(0))
            .collect()
    }
}

/// "344 B", "80 KB", "2.0 MB", "449 MB", "1.2 GB".
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= 100.0 * MB {
        format!("{:.0} MB", b / MB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// The last part of `path`, as text: `scph5501.bin`.
pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_string()
}

pub fn ext_lower(path: &Path) -> String {
    path.extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn stem_string(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// True if `candidate` is a legitimate prefix of `full` for grouping
/// purposes: either an exact match, or `full` continues past the shared
/// prefix with a clear separator. This is what stops "Doom" from wrongly
/// swallowing an unrelated "Doomsday" — the remainder has to *start* a new
/// token (" (Track 1)", "_disc2", "-2", etc.), not just continue the word.
fn is_grouping_prefix(candidate: &str, full: &str) -> bool {
    if candidate.len() > full.len() || !full.starts_with(candidate) {
        return false;
    }
    let remainder = &full[candidate.len()..];
    remainder.is_empty()
        || remainder.starts_with(' ')
        || remainder.starts_with('_')
        || remainder.starts_with('-')
        || remainder.starts_with('.')
}

/// Every system's installed games, in `SYSTEMS` order.
pub type Libraries = Vec<(&'static SystemDef, Vec<GameEntry>)>;

/// Read every system's ROM folder. A folder that can't be read counts as empty.
pub fn list_all_installed() -> Libraries {
    crate::systems::SYSTEMS
        .iter()
        .map(|s| (s, list_installed_games(s).unwrap_or_default()))
        .collect()
}

/// The games in all of `system`'s folders.
pub fn list_installed_games(system: &SystemDef) -> Result<Vec<GameEntry>> {
    let mut games = Vec::new();
    for dir in system_dirs(system) {
        games.extend(list_games_in(&dir, system)?);
    }
    games.sort_by(|a: &GameEntry, b| a.name.cmp(&b.name));
    Ok(games)
}

/// Scan one folder and collapse multi-file games (multi-track
/// .cue/.bin, .gdi + tracks, a .cue plus its generated .srm save, ...) into
/// one entry per game, the way EmulationStation's game list does it.
///
/// Algorithm:
/// 1. "Anchor" files are the ones whose extension is in
///    `system.primary_exts` (the file that names the game — a .cue, a
///    .gdi, an .m3u). If a system has no `primary_exts` (arcade, gba,
///    megadrive, n64) every file anchors itself: one file, one entry.
/// 2. Every file in the directory (anchors included) is assigned to the
///    anchor whose stem is the *longest* valid grouping-prefix of that
///    file's own stem. Longest-match is what lets "Doom 2 (Track 1).bin"
///    correctly prefer the anchor "Doom 2" over a shorter anchor "Doom" if
///    both exist.
/// 3. A file that matches no anchor becomes a singleton entry under its own
///    stem (this is also how non-anchor systems behave, since every file is
///    its own anchor there).
pub fn list_games_in(dir: &Path, system: &SystemDef) -> Result<Vec<GameEntry>> {
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }

    let anchor_exts: Vec<&str> = system.primary_exts.to_vec();
    let mut anchor_stems: Vec<String> = if anchor_exts.is_empty() {
        // No dedicated anchor extension for this system: every file anchors
        // itself (plain one-file-one-game systems).
        files.iter().map(|f| stem_string(f)).collect()
    } else {
        files
            .iter()
            .filter(|f| anchor_exts.contains(&ext_lower(f).as_str()))
            .map(|f| stem_string(f))
            .collect()
    };
    anchor_stems.sort_by_key(|s| std::cmp::Reverse(s.len())); // longest first
    anchor_stems.dedup();

    let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for file in files {
        let file_stem = stem_string(&file);
        let best_anchor = anchor_stems
            .iter()
            .find(|anchor| is_grouping_prefix(anchor, &file_stem))
            .cloned()
            .unwrap_or_else(|| file_stem.clone());
        groups.entry(best_anchor).or_default().push(file);
    }

    let mut result: Vec<GameEntry> = groups
        .into_iter()
        .map(|(name, mut files)| {
            files.sort();
            GameEntry { name, files }
        })
        .collect();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(result)
}

/// Delete every file recorded on a `GameEntry`. Returns how many files were
/// removed. Uses the file list captured at listing time rather than
/// re-deriving it, so a half-finished install elsewhere can't cause us to
/// delete files from a different game.
pub fn uninstall_game(entry: &GameEntry) -> Result<usize> {
    if entry.files.is_empty() {
        return Err(anyhow!("no files recorded for '{}'", entry.name));
    }
    let mut deleted = 0;
    let mut errors = Vec::new();
    for file in &entry.files {
        match fs::remove_file(file) {
            Ok(()) => deleted += 1,
            Err(e) => errors.push(format!("{}: {e}", file.display())),
        }
    }
    if !errors.is_empty() {
        return Err(anyhow!("errors deleting {}: {}", entry.name, errors.join(", ")));
    }
    Ok(deleted)
}

/// Move every file of `entry` into `to`'s ROM folder, keeping file names
/// as they are (a .cue names its .bins, so renaming any of them would break
/// the game). The one exception is a lone cartridge dump `to` wouldn't
/// otherwise take, which gets its native extension, as on install.
/// Refuses up front, before touching anything, if `to` can't take the game
/// or already has a file by one of these names.
pub fn move_game(entry: &GameEntry, from: &SystemDef, to: &SystemDef) -> Result<Vec<PathBuf>> {
    move_game_into(entry, from, to, &ensure_system_dir(to)?)
}

fn move_game_into(entry: &GameEntry, from: &SystemDef, to: &SystemDef, target_dir: &Path) -> Result<Vec<PathBuf>> {
    let representative = crate::detect::representative(from, entry)
        .ok_or_else(|| anyhow!("no ROM file recorded for '{}'", entry.name))?;
    let ext = ext_lower(&representative);
    let mut rename = None;
    if !to.extensions.contains(&ext.as_str()) {
        match crate::detect::cartridge(&representative) {
            Some((found, native)) if found.id == to.id && entry.files.len() == 1 => {
                rename = Some(format!("{}{native}", stem_string(&representative)));
            }
            _ => return Err(anyhow!("{} doesn't take '{ext}' files", to.display_name)),
        }
    }
    let moves: Vec<(&PathBuf, PathBuf)> = entry
        .files
        .iter()
        .map(|f| {
            let name = rename.clone().unwrap_or_else(|| f.file_name().unwrap_or_default().to_string_lossy().to_string());
            (f, target_dir.join(name))
        })
        .collect();
    if let Some((_, taken)) = moves.iter().find(|(_, dest)| dest.exists()) {
        return Err(anyhow!(
            "{} already has a file named '{}'",
            tilde(target_dir),
            taken.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    fs::create_dir_all(target_dir)?;
    let mut moved = Vec::new();
    for (src, dest) in moves {
        // rename can't cross filesystems (e.g. roms on a USB stick).
        fs::rename(src, &dest).or_else(|_| fs::copy(src, &dest).and_then(|_| fs::remove_file(src)))?;
        moved.push(dest);
    }
    Ok(moved)
}

// ---------------------------------------------------------------------------
// Install
// ---------------------------------------------------------------------------

fn unique_dest(target_dir: &Path, filename: &str) -> PathBuf {
    let dest = target_dir.join(filename);
    if !dest.exists() {
        return dest;
    }
    let path = Path::new(filename);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let suffix = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut i = 1;
    loop {
        let candidate = target_dir.join(format!("{stem}_{i}{suffix}"));
        if !candidate.exists() {
            return candidate;
        }
        i += 1;
    }
}

/// What an install put on disk: a human-readable summary for the status
/// line, plus the exact files written so they can be scraped afterwards.
#[derive(Debug, Clone)]
pub struct Installed {
    pub summary: String,
    pub files: Vec<PathBuf>,
}

/// What an install is doing while it reports progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Copying the file, or the files a zip held, into the ROM folder.
    Copying,
    /// Unpacking a zip.
    Extracting,
}

/// Called as an install goes: the stage, bytes done and bytes in all for
/// that stage. A total of 0 means the size isn't known (an archive that
/// only `unzip` or `7z` can open).
pub type OnProgress<'a> = &'a dyn Fn(Stage, u64, u64);

/// Bytes read between progress reports.
const CHUNK: u64 = 1 << 20;

/// Copy one file into place, reporting bytes done as the Copying stage.
/// Copies a chunk at a time through `io::copy`, which keeps the kernel's
/// file-to-file fast path (`copy_file_range`).
fn copy_file(src: &Path, dest: &Path, on_progress: OnProgress) -> io::Result<()> {
    let from = fs::File::open(src)?;
    let total = from.metadata()?.len();
    let mut to = fs::File::create(dest)?;
    let mut done = 0u64;
    on_progress(Stage::Copying, 0, total);
    loop {
        let n = io::copy(&mut (&from).take(CHUNK), &mut to)?;
        if n == 0 {
            return Ok(());
        }
        done += n;
        on_progress(Stage::Copying, done, total);
    }
}

/// A zip being read, reporting how far into it the reader has got. The
/// zip crate reads entries front to back, so the position is the progress.
/// Reporting starts once the archive's index has been read from its end.
struct ReadProgress<'a> {
    file: fs::File,
    pos: u64,
    len: u64,
    reporting: &'a std::cell::Cell<bool>,
    on_progress: OnProgress<'a>,
}

impl io::Read for ReadProgress<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.pos += n as u64;
        if self.reporting.get() {
            (self.on_progress)(Stage::Extracting, self.pos.min(self.len), self.len);
        }
        Ok(n)
    }
}

impl io::Seek for ReadProgress<'_> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.pos = self.file.seek(to)?;
        Ok(self.pos)
    }
}

/// Install a single downloaded file for `system`. Zips are extracted (or
/// copied as-is if they don't contain a matching rom); anything else is
/// copied verbatim if its extension is accepted.
pub fn install_file(src: &Path, system: &SystemDef, on_progress: OnProgress) -> Result<Installed> {
    install_file_into(src, system, &ensure_system_dir(system)?, on_progress)
}

fn install_file_into(
    src: &Path,
    system: &SystemDef,
    target_dir: &Path,
    on_progress: OnProgress,
) -> Result<Installed> {
    let target_dir = target_dir.to_path_buf();
    let ext = ext_lower(src);

    if ext == ".zip" && system.extensions.contains(&".zip") {
        return install_zip(src, &target_dir, system, on_progress);
    }

    let mut file_name = src
        .file_name()
        .ok_or_else(|| anyhow!("source has no filename"))?
        .to_string_lossy()
        .to_string();
    if !system.extensions.contains(&ext.as_str()) {
        // A cartridge dump under a generic name (an N64 game as .bin) is
        // still welcome once its header proves it's for this system; it
        // just gets the extension the emulator looks for.
        match crate::detect::cartridge(src) {
            Some((found, native)) if found.id == system.id => {
                file_name = format!("{}{native}", stem_string(src));
            }
            _ => {
                return Err(anyhow!(
                    "'{ext}' isn't a supported extension for {}",
                    system.display_name
                ))
            }
        }
    }

    let dest = unique_dest(&target_dir, &file_name);
    copy_file(src, &dest, on_progress)?;
    Ok(Installed {
        summary: format!("copied -> {}", dest.file_name().unwrap().to_string_lossy()),
        files: vec![dest],
    })
}

fn rom_exts_for(system: &SystemDef) -> Vec<&'static str> {
    system.extensions.iter().copied().filter(|e| *e != ".zip").collect()
}

fn zip_contains_rom(src: &Path, rom_exts: &[&str]) -> bool {
    let file = match fs::File::open(src) {
        Ok(f) => f,
        Err(_) => return true, // can't even open it — let the extraction chain decide
    };
    match zip::ZipArchive::new(file) {
        Ok(mut archive) => (0..archive.len()).any(|i| {
            archive
                .by_index(i)
                .ok()
                .filter(|f| !f.is_dir())
                .map(|f| {
                    let name = f.name().to_lowercase();
                    rom_exts.iter().any(|ext| name.ends_with(ext))
                })
                .unwrap_or(false)
        }),
        Err(_) => true, // not parseable by the `zip` crate (split archive etc.) — try anyway
    }
}

/// Extraction chain, tried in order:
///   1. `zip` crate (fast, zero external deps, handles standard zips)
///   2. system `unzip` binary (self-extracting stubs, Zip64 quirks)
///   3. system `7z` binary (split/multi-part archives, everything else)
fn extract_zip(src: &Path, tmp_dir: &Path, on_progress: OnProgress) -> Result<()> {
    let file = fs::File::open(src)?;
    let len = file.metadata()?.len();
    let reporting = std::cell::Cell::new(false);
    let reader = ReadProgress { file, pos: 0, len, reporting: &reporting, on_progress };
    match zip::ZipArchive::new(reader) {
        Ok(mut archive) => {
            on_progress(Stage::Extracting, 0, len);
            reporting.set(true);
            archive.extract(tmp_dir)?;
            return Ok(());
        }
        Err(_) => { /* fall through to unzip */ }
    }
    // The command-line tools don't say how far along they are.
    on_progress(Stage::Extracting, 0, 0);

    let unzip = Command::new("unzip")
        .args(["-q", "-o"])
        .arg(src)
        .arg("-d")
        .arg(tmp_dir)
        .output();
    match unzip {
        Ok(out) if out.status.code() == Some(0) || out.status.code() == Some(1) => return Ok(()),
        _ => { /* fall through to 7z */ }
    }

    let sevenz = Command::new("7z")
        .arg("x")
        .arg(src)
        .arg(format!("-o{}", tmp_dir.display()))
        .arg("-y")
        .output();
    match sevenz {
        Ok(out) if out.status.code().map(|c| c <= 1).unwrap_or(false) => Ok(()),
        Ok(out) => Err(anyhow!(
            "7z exit {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )),
        Err(_) => Err(anyhow!("7z not found — install it with: sudo apt install p7zip-full")),
    }
}

fn install_zip(src: &Path, target_dir: &Path, system: &SystemDef, on_progress: OnProgress) -> Result<Installed> {
    let rom_exts = rom_exts_for(system);

    // Arcade-style systems: the zip *is* the rom, nothing to extract.
    if rom_exts.is_empty() || !zip_contains_rom(src, &rom_exts) {
        let file_name = src.file_name().unwrap().to_string_lossy().to_string();
        let dest = unique_dest(target_dir, &file_name);
        copy_file(src, &dest, on_progress)?;
        return Ok(Installed {
            summary: format!("copied as-is -> {}", dest.file_name().unwrap().to_string_lossy()),
            files: vec![dest],
        });
    }

    // Extract next to the ROM folder, on the same filesystem, so moving
    // the files into place below is a rename and not a second copy. The
    // library only lists system folders, so this hidden one never shows.
    let tmp_dir = tempfile::Builder::new()
        .prefix(".retropie-rom-manager-")
        .tempdir_in(target_dir.parent().unwrap_or(target_dir))?;
    extract_zip(src, tmp_dir.path(), on_progress)?;

    let wanted = files_to_install(&walk_files(tmp_dir.path())?, &rom_exts);
    let is_disc = wanted.iter().any(|f| !crate::detect::sheet_files(f).is_empty());
    if is_disc {
        // A sheet names its tracks, so none of them can be renamed to dodge
        // a clash: refuse before moving anything, as moving a game does.
        if let Some(taken) = wanted.iter().find(|f| target_dir.join(f.file_name().unwrap()).exists()) {
            return Err(anyhow!(
                "{} already has a file named '{}'",
                tilde(target_dir),
                taken.file_name().unwrap().to_string_lossy()
            ));
        }
        fs::create_dir_all(target_dir)?;
    }

    let mut moved = Vec::new();
    for entry in wanted {
        let file_name = entry.file_name().unwrap().to_string_lossy().to_string();
        let dest = unique_dest(target_dir, &file_name);
        fs::rename(&entry, &dest).or_else(|_| fs::copy(&entry, &dest).map(|_| ()))?;
        moved.push(dest);
    }

    if moved.is_empty() {
        let file_name = src.file_name().unwrap().to_string_lossy().to_string();
        let dest = unique_dest(target_dir, &file_name);
        copy_file(src, &dest, on_progress)?;
        return Ok(Installed {
            summary: format!(
                "no matching roms inside, copied as-is -> {}",
                dest.file_name().unwrap().to_string_lossy()
            ),
            files: vec![dest],
        });
    }
    let names: Vec<String> = moved
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    Ok(Installed {
        summary: format!("extracted {} file(s) -> {}", moved.len(), names.join(", ")),
        files: moved,
    })
}

/// The extracted files worth keeping: every file with one of `rom_exts`,
/// plus whatever the disc sheets among them point at (the .bin and .raw
/// tracks of a .cue or .gdi, the sheets of an .m3u), which usually have an
/// extension the system wouldn't take on its own.
fn files_to_install(extracted: &[PathBuf], rom_exts: &[&str]) -> Vec<PathBuf> {
    let mut wanted: Vec<PathBuf> = extracted
        .iter()
        .filter(|f| rom_exts.contains(&ext_lower(f).as_str()))
        .cloned()
        .collect();
    let mut i = 0;
    while i < wanted.len() {
        for track in crate::detect::sheet_files(&wanted[i]) {
            if let Some(found) = extracted.iter().find(|f| same_file(f, &track)) {
                if !wanted.contains(found) {
                    wanted.push(found.clone());
                }
            }
        }
        i += 1;
    }
    wanted
}

/// Sheets are written on Windows as often as not, so `track01.BIN` in a
/// sheet still means the `track01.bin` next to it.
fn same_file(a: &Path, b: &Path) -> bool {
    a.parent() == b.parent()
        && a.file_name().map(|n| n.to_string_lossy().to_lowercase()) == b.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

fn walk_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_files(&path)?);
        } else {
            out.push(path);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tests — the grouping algorithm is the trickiest part, so it's covered
// against real-world file layouts rather than GPUI.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn touch(dir: &Path, name: &str) {
        File::create(dir.join(name)).unwrap();
    }

    fn psx_system() -> SystemDef {
        *crate::systems::by_id("psx").unwrap()
    }

    fn dreamcast_system() -> SystemDef {
        *crate::systems::by_id("dreamcast").unwrap()
    }

    #[test]
    fn games_are_looked_for_in_both_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let (new, old) = (tmp.path().join("new"), tmp.path().join("old"));
        let dirs = || existing_dirs([new.clone(), old.clone()]);
        assert!(dirs().is_empty());
        fs::create_dir(&old).unwrap();
        assert_eq!(dirs(), std::slice::from_ref(&old));
        fs::create_dir(&new).unwrap();
        assert_eq!(dirs(), [new.clone(), old.clone()]);
        fs::remove_dir(&new).unwrap();
        std::os::unix::fs::symlink(&old, &new).unwrap();
        assert_eq!(dirs(), std::slice::from_ref(&new), "the same folder twice");
    }

    #[test]
    fn groups_multi_track_cue_bin_and_save_into_one_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        touch(dir, "Doom (USA) (Rev 1).cue");
        touch(dir, "Doom (USA) (Rev 1).srm");
        for i in 1..=6 {
            touch(dir, &format!("Doom (USA) (Rev 1) (Track {i}).bin"));
        }

        let files: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let group = group_for_test(&psx_system(), files);

        assert_eq!(group.len(), 1);
        assert_eq!(group[0].name, "Doom (USA) (Rev 1)");
        assert_eq!(group[0].files.len(), 8);
    }

    #[test]
    fn does_not_merge_unrelated_games_sharing_a_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        touch(dir, "Doom.cue");
        touch(dir, "Doom.bin");
        touch(dir, "Doomsday.cue");
        touch(dir, "Doomsday.bin");

        let files: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let group = group_for_test(&psx_system(), files);

        assert_eq!(group.len(), 2);
        let names: Vec<&str> = group.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"Doom"));
        assert!(names.contains(&"Doomsday"));
    }

    #[test]
    fn longest_anchor_wins_for_multi_disc_games() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        touch(dir, "Final Fantasy VII (Disc 1).cue");
        touch(dir, "Final Fantasy VII (Disc 1) (Track 1).bin");
        touch(dir, "Final Fantasy VII (Disc 2).cue");
        touch(dir, "Final Fantasy VII (Disc 2) (Track 1).bin");

        let files: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let group = group_for_test(&psx_system(), files);

        // Without an .m3u tying the discs together, each disc is its own
        // entry — which matches how RetroPie would launch them too.
        assert_eq!(group.len(), 2);
        for g in &group {
            assert_eq!(g.files.len(), 2);
        }
    }

    #[test]
    fn single_file_systems_are_one_file_one_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        touch(dir, "Sonic The Hedgehog (USA).zip");
        touch(dir, "Sonic The Hedgehog 2 (USA).zip");

        let genesis = *crate::systems::by_id("megadrive").unwrap();
        let files: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let group = group_for_test(&genesis, files);

        assert_eq!(group.len(), 2);
    }

    #[test]
    fn dreamcast_gdi_groups_its_track_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        touch(dir, "Crazy Taxi (USA).gdi");
        touch(dir, "Crazy Taxi (USA) (Track 1).bin");
        touch(dir, "Crazy Taxi (USA) (Track 2).raw");

        let files: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let group = group_for_test(&dreamcast_system(), files);

        assert_eq!(group.len(), 1);
        assert_eq!(group[0].files.len(), 3);
    }

    #[test]
    fn identified_cartridge_gets_its_native_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let mut rom = vec![0u8; 0x1000];
        rom[..4].copy_from_slice(b"\x37\x80\x40\x12");
        let src = tmp.path().join("Mario.bin");
        fs::write(&src, &rom).unwrap();
        let target = tmp.path().join("n64");
        fs::create_dir_all(&target).unwrap();

        let n64 = *crate::systems::by_id("n64").unwrap();
        let done = install_file_into(&src, &n64, &target, NOOP).unwrap();
        assert_eq!(done.files, vec![target.join("Mario.v64")]);

        // Unidentified files with an unsupported extension are still refused.
        fs::write(tmp.path().join("notes.bin"), b"hello").unwrap();
        assert!(install_file_into(&tmp.path().join("notes.bin"), &n64, &target, NOOP).is_err());
    }

    #[test]
    fn move_keeps_names_and_refuses_collisions_or_wrong_formats() {
        let tmp = tempfile::tempdir().unwrap();
        let (from_dir, to_dir) = (tmp.path().join("megadrive"), tmp.path().join("psx"));
        fs::create_dir_all(&from_dir).unwrap();
        touch(&from_dir, "FF.cue");
        touch(&from_dir, "FF (Track 1).bin");
        let genesis = *crate::systems::by_id("megadrive").unwrap();
        let game = GameEntry {
            name: "FF".into(),
            files: vec![from_dir.join("FF (Track 1).bin"), from_dir.join("FF.cue")],
        };

        // Genesis can't take a .gba, so nothing moves.
        let gba = *crate::systems::by_id("gba").unwrap();
        assert!(move_game_into(&game, &genesis, &gba, &tmp.path().join("gba")).is_err());

        // A name already taken in the target: refuse before touching anything.
        fs::create_dir_all(&to_dir).unwrap();
        touch(&to_dir, "FF.cue");
        assert!(move_game_into(&game, &genesis, &psx_system(), &to_dir).is_err());
        assert!(from_dir.join("FF (Track 1).bin").exists());

        fs::remove_file(to_dir.join("FF.cue")).unwrap();
        let moved = move_game_into(&game, &genesis, &psx_system(), &to_dir).unwrap();
        assert_eq!(moved.len(), 2);
        assert!(to_dir.join("FF (Track 1).bin").exists() && to_dir.join("FF.cue").exists());
        assert_eq!(fs::read_dir(&from_dir).unwrap().count(), 0);

        // An N64 dump named .bin is moved as .z64, since N64 doesn't take .bin.
        let mut rom = vec![0u8; 0x1000];
        rom[..4].copy_from_slice(b"\x80\x37\x12\x40");
        fs::write(from_dir.join("Mario.bin"), &rom).unwrap();
        let mario = GameEntry { name: "Mario".into(), files: vec![from_dir.join("Mario.bin")] };
        let n64 = *crate::systems::by_id("n64").unwrap();
        let n64_dir = tmp.path().join("n64");
        assert_eq!(move_game_into(&mario, &genesis, &n64, &n64_dir).unwrap(), vec![n64_dir.join("Mario.z64")]);
    }

    fn entry(name: &str) -> GameEntry {
        GameEntry { name: name.into(), files: Vec::new() }
    }

    #[test]
    fn splits_title_from_no_intro_tags() {
        let (title, tags) = entry("Metal Gear Solid (USA) (Disc 1) (Rev 1)").title_and_tags();
        assert_eq!(title, "Metal Gear Solid");
        assert_eq!(tags, ["USA", "Disc 1", "Rev 1"]);
        assert_eq!(entry("FIFA Soccer 2005").title_and_tags(), ("FIFA Soccer 2005".into(), vec![]));
        assert_eq!(entry("(Unl)").title_and_tags().0, "(Unl)");
    }

    #[test]
    fn monograms_skip_articles_and_punctuation() {
        assert_eq!(entry("Metal Gear Solid (USA)").monogram(), "MG");
        assert_eq!(entry("The Legend of Zelda - Ocarina of Time (USA)").monogram(), "LO");
        assert_eq!(entry("Doom (USA) (Rev 1)").monogram(), "DO");
        assert_eq!(entry("Tekken 3 (USA)").monogram(), "T3");
    }

    #[test]
    fn formats_sizes_like_a_file_manager() {
        assert_eq!(format_size(344), "344 B");
        assert_eq!(format_size(80 * 1024), "80 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_size(449 * 1024 * 1024), "449 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    fn zip_of(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (inner, bytes) in files {
            zip.start_file(*inner, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        names
    }

    const GDI: &[u8] = b"3\n1 0 4 2352 \"MK Gold (Track 1).bin\" 0\n2 756 0 2352 \"MK Gold (Track 2).raw\" 0\n3 45000 4 2352 \"MK Gold (Track 3).BIN\" 0\n";
    const CUE: &[u8] = b"FILE \"MK Gold (Track 1).bin\" BINARY\n  TRACK 01 MODE1/2352\nFILE \"MK Gold (Track 4).bin\" BINARY\n  TRACK 04 AUDIO\n";

    #[test]
    fn zipped_disc_keeps_the_tracks_its_sheets_name() {
        let tmp = tempfile::tempdir().unwrap();
        let src = zip_of(
            tmp.path(),
            "MK Gold.zip",
            &[
                ("MK Gold/MK Gold.gdi", GDI),
                ("MK Gold/MK Gold.cue", CUE),
                ("MK Gold/MK Gold (Track 1).bin", &[1; 4096]),
                ("MK Gold/MK Gold (Track 2).raw", &[2; 4096]),
                ("MK Gold/MK Gold (Track 3).bin", &[3; 4096]),
                ("MK Gold/MK Gold (Track 4).bin", &[4; 4096]),
                ("MK Gold/readme.txt", b"hi"),
            ],
        );
        let target = tmp.path().join("dreamcast");
        fs::create_dir_all(&target).unwrap();

        let done = install_file_into(&src, &dreamcast_system(), &target, NOOP).unwrap();

        assert_eq!(done.files.len(), 6);
        assert_eq!(
            names_in(&target),
            [
                "MK Gold (Track 1).bin",
                "MK Gold (Track 2).raw",
                "MK Gold (Track 3).bin",
                "MK Gold (Track 4).bin",
                "MK Gold.cue",
                "MK Gold.gdi",
            ]
        );
        assert_eq!(fs::metadata(target.join("MK Gold (Track 3).bin")).unwrap().len(), 4096);
        let files: Vec<PathBuf> = fs::read_dir(&target).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(group_for_test(&dreamcast_system(), files).len(), 1);
    }

    #[test]
    fn zipped_disc_refuses_to_rename_a_track_over_a_clash() {
        let tmp = tempfile::tempdir().unwrap();
        let src = zip_of(
            tmp.path(),
            "Game.zip",
            &[("disc.gdi", b"1\n1 0 4 2352 track01.bin 0\n"), ("track01.bin", &[1; 64])],
        );
        let target = tmp.path().join("dreamcast");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("track01.bin"), b"another game").unwrap();

        assert!(install_file_into(&src, &dreamcast_system(), &target, NOOP).is_err());
        assert_eq!(names_in(&target), ["track01.bin"]);
        assert_eq!(fs::read(target.join("track01.bin")).unwrap(), b"another game");
    }

    /// Test-only helper that runs the same grouping logic as
    /// `list_installed_games` but against an explicit file list instead of
    /// scanning `roms_root()`, so tests don't depend on $HOME.
    fn group_for_test(system: &SystemDef, files: Vec<PathBuf>) -> Vec<GameEntry> {
        let anchor_exts: Vec<&str> = system.primary_exts.to_vec();
        let mut anchor_stems: Vec<String> = if anchor_exts.is_empty() {
            files.iter().map(|f| stem_string(f)).collect()
        } else {
            files
                .iter()
                .filter(|f| anchor_exts.contains(&ext_lower(f).as_str()))
                .map(|f| stem_string(f))
                .collect()
        };
        anchor_stems.sort_by_key(|s| std::cmp::Reverse(s.len()));
        anchor_stems.dedup();

        let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for file in files {
            let file_stem = stem_string(&file);
            let best_anchor = anchor_stems
                .iter()
                .find(|anchor| is_grouping_prefix(anchor, &file_stem))
                .cloned()
                .unwrap_or_else(|| file_stem.clone());
            groups.entry(best_anchor).or_default().push(file);
        }
        let mut result: Vec<GameEntry> = groups
            .into_iter()
            .map(|(name, mut files)| {
                files.sort();
                GameEntry { name, files }
            })
            .collect();
        result.sort_by(|a, b| a.name.cmp(&b.name));
        result
    }

    const NOOP: OnProgress = &|_, _, _| {};

    /// Every (stage, done, total) an install reported, in order.
    fn record(f: impl FnOnce(OnProgress)) -> Vec<(Stage, u64, u64)> {
        let seen = std::cell::RefCell::new(Vec::new());
        f(&|stage, done, total| seen.borrow_mut().push((stage, done, total)));
        seen.into_inner()
    }

    #[test]
    fn copying_a_file_reports_progress_up_to_its_size() {
        let tmp = tempfile::tempdir().unwrap();
        let size = (3 << 20) + 5; // a few chunks and a partial one
        let src = tmp.path().join("Sonic.md");
        fs::write(&src, vec![7u8; size]).unwrap();
        let target = tmp.path().join("megadrive");
        fs::create_dir_all(&target).unwrap();
        let megadrive = *crate::systems::by_id("megadrive").unwrap();

        let seen = record(|on| {
            install_file_into(&src, &megadrive, &target, on).unwrap();
        });

        let size = size as u64;
        assert_eq!(seen.first(), Some(&(Stage::Copying, 0, size)));
        assert_eq!(seen.last(), Some(&(Stage::Copying, size, size)));
        assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1));
        assert_eq!(fs::metadata(target.join("Sonic.md")).unwrap().len(), size);
    }

    #[test]
    fn extracting_a_zip_reports_how_far_into_it_the_reader_is() {
        let tmp = tempfile::tempdir().unwrap();
        let src = zip_of(
            tmp.path(),
            "MK Gold.zip",
            &[
                ("MK Gold/MK Gold.gdi", GDI),
                ("MK Gold/MK Gold (Track 1).bin", &[1; 4096]),
                ("MK Gold/MK Gold (Track 2).raw", &[2; 4096]),
                ("MK Gold/MK Gold (Track 3).bin", &[3; 4096]),
            ],
        );
        let target = tmp.path().join("dreamcast");
        fs::create_dir_all(&target).unwrap();

        let seen = record(|on| {
            install_file_into(&src, &dreamcast_system(), &target, on).unwrap();
        });

        // Progress is how far into the zip the reader is, out of its size.
        let len = fs::metadata(&src).unwrap().len();
        assert_eq!(seen.first(), Some(&(Stage::Extracting, 0, len)));
        assert!(seen.iter().all(|&(stage, done, all)| stage == Stage::Extracting && all == len && done <= len));
        assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1));
        assert!(seen.last().unwrap().1 > len / 2);
    }
}
