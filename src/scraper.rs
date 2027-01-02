//! Game metadata + artwork, fetched through RetroPie's own scraper,
//! Skyscraper (https://github.com/Gemba/skyscraper).
//!
//! Why Skyscraper instead of calling ScreenScraper / TheGamesDB directly:
//! both APIs require developer credentials issued to the calling app, and
//! Skyscraper already ships its own. It's an official RetroPie package, so
//! running it here gives byte-for-byte the same result as scraping from the
//! RetroPie menu. `skyscraper_setup` installs it, with or without RetroPie.
//!
//! The flow mirrors RetroPie-Setup's `scriptmodules/supplementary/skyscraper.sh`:
//!
//! 1. *gather*: `Skyscraper -p <sys> -s <source> --flags … <rom files>`
//!    downloads data + media into Skyscraper's local cache.
//! 2. *generate*: `Skyscraper -p <sys> --flags … -g <gamelists> -o <media>`
//!    writes gamelist.xml + media from the cache (offline).
//!
//! The user's choices are read from the same `skyscraper.cfg` that the
//! RetroPie menu edits, so both stay in agreement.
//!
//! Artwork goes where EmulationStation finds it, if it's installed, and
//! otherwise in ROM Manager's own folder (#96). It's read from both, so it
//! still shows after EmulationStation is installed or removed.
//!
//! Like `library`, this module has no GPUI dependency so it's unit-testable.

use anyhow::{anyhow, Result};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::installs::Folders;
use crate::library::{self, GameEntry};
use crate::skyscraper_setup;
use crate::systems::SystemDef;

const RETROPIE_SKYSCRAPER_CFG: &str = "/opt/retropie/configs/all/skyscraper.cfg";

/// Mirror of RetroPie's `skyscraper.cfg`. Defaults match
/// `_load_config_skyscraper` in RetroPie-Setup, so a box where the user
/// never opened the Skyscraper menu behaves exactly like one where they did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScraperSettings {
    pub scrape_source: String,
    pub use_rom_folder: bool,
    pub download_videos: bool,
    pub cache_marquees: bool,
    pub cache_covers: bool,
    pub cache_wheels: bool,
    pub cache_screenshots: bool,
    pub rom_name: bool,
    pub remove_brackets: bool,
    pub force_refresh: bool,
    pub only_missing: bool,
    pub bypass_all_flags: bool,
}

impl Default for ScraperSettings {
    fn default() -> Self {
        Self {
            scrape_source: "screenscraper".into(),
            use_rom_folder: false,
            download_videos: false,
            cache_marquees: true,
            cache_covers: true,
            cache_wheels: true,
            cache_screenshots: true,
            rom_name: false,
            remove_brackets: false,
            force_refresh: false,
            only_missing: false,
            bypass_all_flags: false,
        }
    }
}

/// Parse `key = "value"` lines (RetroPie's iniConfig format). Unknown keys
/// and malformed lines are ignored; missing keys keep their defaults.
pub fn parse_settings(text: &str) -> ScraperSettings {
    let mut s = ScraperSettings::default();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"');
        let flag = value == "1";
        match key.trim() {
            "scrape_source" if !value.is_empty() => s.scrape_source = value.to_string(),
            "use_rom_folder" => s.use_rom_folder = flag,
            "download_videos" => s.download_videos = flag,
            "cache_marquees" => s.cache_marquees = flag,
            "cache_covers" => s.cache_covers = flag,
            "cache_wheels" => s.cache_wheels = flag,
            "cache_screenshots" => s.cache_screenshots = flag,
            "rom_name" => s.rom_name = flag,
            "remove_brackets" => s.remove_brackets = flag,
            "force_refresh" => s.force_refresh = flag,
            "only_missing" => s.only_missing = flag,
            "bypass_all_flags" => s.bypass_all_flags = flag,
            _ => {}
        }
    }
    s
}

pub fn load_settings() -> ScraperSettings {
    fs::read_to_string(RETROPIE_SKYSCRAPER_CFG)
        .map(|t| parse_settings(&t))
        .unwrap_or_default()
}

/// RetroPie's Skyscraper, or the distribution's on `$PATH`, or else the one
/// ROM Manager downloaded. That's last because nothing updates it.
pub fn skyscraper_binary() -> Option<PathBuf> {
    let known = [
        PathBuf::from("/usr/local/bin/Skyscraper"),
        PathBuf::from("/opt/retropie/supplementary/skyscraper/Skyscraper"),
    ];
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join("Skyscraper")).collect::<Vec<_>>())
        .unwrap_or_default();
    known
        .into_iter()
        .chain(on_path)
        .find(|p| p.is_file())
        .or_else(|| skyscraper_setup::own_copy(&Folders::of_user().ok()?))
}

/// Where game lists and artwork can be.
struct Places {
    roms: PathBuf,
    /// `~/.emulationstation`: on RetroPie a symlink to
    /// `/opt/retropie/configs/all/emulationstation`.
    es: PathBuf,
    /// ROM Manager's own folder, for when there's no EmulationStation.
    own: PathBuf,
    /// EmulationStation is installed, so it gets to see new artwork.
    use_es: bool,
}

impl Places {
    fn of_user() -> Self {
        let es = dirs::home_dir().expect("no home directory found").join(".emulationstation");
        let own = Folders::of_user().expect("no home directory found").artwork();
        let use_es = skyscraper_setup::on_path("emulationstation")
            || Path::new("/opt/retropie/supplementary/emulationstation").is_dir()
            || used_by_es(&es);
        Self { roms: library::roms_root(), es, own, use_es }
    }

    /// (gamelist folder, media folder), with EmulationStation exactly as
    /// RetroPie's Skyscraper menu picks them.
    fn output(&self, system: &SystemDef, settings: &ScraperSettings) -> (PathBuf, PathBuf) {
        if settings.use_rom_folder {
            let dir = self.roms.join(system.folder);
            (dir.clone(), dir.join("media"))
        } else if self.use_es {
            (self.es.join("gamelists").join(system.folder), self.es.join("downloaded_media").join(system.folder))
        } else {
            let dir = self.own.join(system.folder);
            (dir.clone(), dir.join("media"))
        }
    }

    /// The game lists there are. First the one EmulationStation would read,
    /// which looks in the ROM folder before its own, unless new artwork goes
    /// in ROM Manager's folder.
    fn gamelists(&self, system: &SystemDef) -> Vec<PathBuf> {
        let list = |dir: PathBuf| Some(dir.join("gamelist.xml")).filter(|file| file.is_file());
        let es = list(self.roms.join(system.folder)).or_else(|| list(self.es.join("gamelists").join(system.folder)));
        let own = list(self.own.join(system.folder));
        let lists = if self.use_es { [es, own] } else { [own, es] };
        lists.into_iter().flatten().collect()
    }

    fn read(&self, system: &SystemDef) -> HashMap<PathBuf, GameMeta> {
        let home = dirs::home_dir().unwrap_or_default();
        let mut games: HashMap<PathBuf, GameMeta> = HashMap::new();
        for file in self.gamelists(system) {
            let Ok(text) = fs::read_to_string(&file) else { continue };
            for (rom, meta) in parse_gamelist(&text, &self.roms.join(system.folder), &home) {
                match games.entry(rom) {
                    Entry::Vacant(entry) => {
                        entry.insert(meta);
                    }
                    Entry::Occupied(mut entry) => entry.get_mut().add_copy(meta),
                }
            }
        }
        games.values_mut().for_each(GameMeta::check_art);
        games
    }

    fn remove_media(&self, system: &SystemDef, meta: &GameMeta, settings: &ScraperSettings) -> usize {
        let allowed = [
            self.output(system, settings).1,
            self.es.join("downloaded_media").join(system.folder),
            self.es.join("downloaded_images").join(system.folder),
            self.own.join(system.folder).join("media"),
        ];
        meta.media_files()
            .filter(|f| allowed.iter().any(|dir| f.starts_with(dir)))
            .filter(|f| fs::remove_file(f).is_ok())
            .count()
    }
}

/// EmulationStation has run with the folder `es`, going by the settings it
/// saves there. The folder alone doesn't tell: ROM Manager used to put
/// artwork there without EmulationStation too.
fn used_by_es(es: &Path) -> bool {
    ["es_settings.cfg", "es_systems.cfg", "es_input.cfg"].iter().any(|file| es.join(file).is_file())
}

/// New artwork also shows in EmulationStation.
pub fn shares_with_emulationstation() -> bool {
    Places::of_user().use_es
}

/// (gamelist folder, media folder) for new artwork.
pub fn output_dirs(system: &SystemDef, settings: &ScraperSettings) -> (PathBuf, PathBuf) {
    Places::of_user().output(system, settings)
}

/// Command line for one Skyscraper run. `source: Some(..)` = gather step
/// (network → cache) for `roms`, `None` = generate step (cache → gamelist).
/// Same parameter order and flag set as `_get_clioptions_skyscraper`.
pub fn skyscraper_args(
    system: &SystemDef,
    settings: &ScraperSettings,
    source: Option<&str>,
    roms: &[PathBuf],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-p".into(), system.folder.into()];
    if let Some(source) = source {
        args.push("-s".into());
        args.push(source.into());
    }

    if !settings.bypass_all_flags {
        let mut flags = vec!["unattend", "skipped", "nohints"];
        if settings.download_videos {
            flags.push("videos");
        }
        if !settings.cache_marquees {
            flags.push("nomarquees");
        }
        if !settings.cache_covers {
            flags.push("nocovers");
        }
        if !settings.cache_screenshots {
            flags.push("noscreenshots");
        }
        if !settings.cache_wheels {
            flags.push("nowheels");
        }
        if settings.only_missing {
            flags.push("onlymissing");
        }
        if settings.rom_name {
            flags.push("forcefilename");
        }
        if settings.remove_brackets {
            flags.push("nobrackets");
        }
        if settings.use_rom_folder {
            flags.push("relative");
        }

        let (gamelist_dir, media_dir) = output_dirs(system, settings);
        args.push("-g".into());
        args.push(gamelist_dir.into());
        args.push("-o".into());
        args.push(media_dir.into());
        args.push("--flags".into());
        args.push(flags.join(",").into());
    }
    if settings.force_refresh {
        args.push("--refresh".into());
    }
    args.extend(roms.iter().map(|r| r.as_os_str().to_owned()));
    args
}

/// EmulationStation rewrites gamelist.xml from memory when it exits, which
/// would silently throw away anything written while it's running — the
/// same reason RetroPie only offers scraping from outside ES. The kernel
/// truncates `comm` to 15 chars, hence "emulationstatio".
pub fn emulationstation_running() -> bool {
    let Ok(procs) = fs::read_dir("/proc") else { return false };
    procs.flatten().any(|p| {
        fs::read_to_string(p.path().join("comm"))
            .map(|c| c.trim().starts_with("emulationstatio"))
            .unwrap_or(false)
    })
}

/// The files Skyscraper should be pointed at for a set of freshly installed
/// files: anchors (.cue/.gdi/.m3u) when there are any, so a multi-track
/// game is scraped once rather than once per .bin, otherwise every file
/// with an accepted ROM extension.
pub fn scrape_targets(system: &SystemDef, files: &[PathBuf]) -> Vec<PathBuf> {
    let has_ext = |f: &PathBuf, exts: &[&str]| exts.contains(&library::ext_lower(f).as_str());
    let anchors: Vec<PathBuf> = files
        .iter()
        .filter(|f| has_ext(f, system.primary_exts))
        .cloned()
        .collect();
    if !anchors.is_empty() {
        return anchors;
    }
    files
        .iter()
        .filter(|f| has_ext(f, system.extensions))
        .cloned()
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct ScrapeReport {
    /// Requested ROMs that ended up with metadata in gamelist.xml.
    pub matched: usize,
    pub requested: usize,
    /// True if gather ran but gamelist generation was skipped because
    /// EmulationStation is running.
    pub gamelist_deferred: bool,
}

impl ScrapeReport {
    pub fn summary(&self) -> String {
        if self.gamelist_deferred {
            return "artwork cached — quit EmulationStation and scrape again to update its game list"
                .into();
        }
        if self.requested == 0 {
            return "game list updated".into();
        }
        format!("found metadata for {} of {} game(s)", self.matched, self.requested)
    }
}

/// Drop ANSI colour/cursor sequences (`ESC [ … final-byte`) from a line of
/// terminal output.
pub fn strip_ansi(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) && c != '[' {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

/// Skyscraper reports each finished game as `#<n>/<total> <details>`,
/// wrapped in ANSI colour codes. Returns `(n, total)` for those lines.
pub fn parse_progress(line: &str) -> Option<(usize, usize)> {
    let plain = strip_ansi(line);
    let counter = plain.trim_start().strip_prefix('#')?.split_whitespace().next()?;
    let (done, total) = counter.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

/// Run Skyscraper to completion, feeding per-game progress to `progress`.
fn run_skyscraper(bin: &Path, args: &[OsString], progress: &dyn Fn(usize, usize)) -> Result<()> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("couldn't run Skyscraper: {e}"))?;

    // Drain stderr on its own thread so a chatty run can't fill the pipe
    // and stall Skyscraper while we're blocked reading stdout.
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let mut last_line = String::new();
    for line in BufReader::new(child.stdout.take().expect("piped stdout")).lines() {
        let Ok(line) = line else { break };
        if let Some((done, total)) = parse_progress(&line) {
            progress(done, total);
        }
        if !line.trim().is_empty() {
            last_line = line;
        }
    }
    let status = child.wait()?;
    let stderr = stderr_reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let tail = stderr
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or(&last_line);
    Err(anyhow!("Skyscraper exited with {:?}: {tail}", status.code()))
}

/// Scrape `roms` (or the whole system if empty) and regenerate the system's
/// gamelist.xml. Blocking — call from a background task. `progress` gets
/// `(games done, games total)` as Skyscraper works through the list.
pub fn scrape(
    system: &SystemDef,
    roms: &[PathBuf],
    progress: &dyn Fn(usize, usize),
) -> Result<ScrapeReport> {
    let bin = skyscraper_binary().ok_or_else(|| {
        anyhow!("Skyscraper isn't installed")
    })?;
    let settings = load_settings();

    run_skyscraper(
        &bin,
        &skyscraper_args(system, &settings, Some(&settings.scrape_source), roms),
        progress,
    )?;

    let mut report = ScrapeReport { requested: roms.len(), ..Default::default() };
    if emulationstation_running() {
        report.gamelist_deferred = true;
        return Ok(report);
    }
    run_skyscraper(&bin, &skyscraper_args(system, &settings, None, &[]), &|_, _| {})?;

    let meta = read_gamelist(system);
    report.matched = roms
        .iter()
        .filter(|r| meta.get(*r).is_some_and(GameMeta::has_metadata))
        .count();
    Ok(report)
}

// ---------------------------------------------------------------------------
// Reading gamelist.xml back, so the app can show art + descriptions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GameMeta {
    pub name: Option<String>,
    pub desc: Option<String>,
    /// Box art (`<thumbnail>`; Skyscraper writes covers there).
    pub cover: Option<PathBuf>,
    /// In-game screenshot (`<image>`).
    pub screenshot: Option<PathBuf>,
    pub marquee: Option<PathBuf>,
    pub video: Option<PathBuf>,
    /// 0.0–1.0, as EmulationStation stores it.
    pub rating: Option<f32>,
    /// First four digits of `releasedate` (`19951116T000000`).
    pub year: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub players: Option<String>,
    /// Whether `cover` and `screenshot` are on disk, checked once when the
    /// gamelist is read (see `check_art`) rather than on every frame.
    pub cover_on_disk: bool,
    pub screenshot_on_disk: bool,
    /// The same game's files from a second game list, which aren't shown but
    /// go when the game is deleted.
    other_media: Vec<PathBuf>,
}

impl GameMeta {
    pub fn has_metadata(&self) -> bool {
        self.cover.is_some() || self.screenshot.is_some() || self.desc.is_some()
    }

    /// Add what a less preferred game list says about the same game. That's
    /// shown instead if this one has nothing to show.
    fn add_copy(&mut self, mut other: GameMeta) {
        if !self.has_metadata() && other.has_metadata() {
            std::mem::swap(self, &mut other);
        }
        let shown: Vec<PathBuf> = self.media_files().cloned().collect();
        self.other_media.extend(other.media_files().filter(|f| !shown.contains(f)).cloned());
    }

    fn check_art(&mut self) {
        self.cover_on_disk = self.cover.as_deref().is_some_and(Path::is_file);
        self.screenshot_on_disk = self.screenshot.as_deref().is_some_and(Path::is_file);
    }

    /// The cover, if it's on disk.
    pub fn cover_art(&self) -> Option<&Path> {
        self.cover.as_deref().filter(|_| self.cover_on_disk)
    }

    /// The screenshot, if it's on disk.
    pub fn screenshot_art(&self) -> Option<&Path> {
        self.screenshot.as_deref().filter(|_| self.screenshot_on_disk)
    }

    /// What to show for the game: its cover, else its screenshot.
    pub fn art(&self) -> Option<&Path> {
        self.cover_art().or_else(|| self.screenshot_art())
    }

    fn media_files(&self) -> impl Iterator<Item = &PathBuf> {
        [&self.cover, &self.screenshot, &self.marquee, &self.video]
            .into_iter()
            .flatten()
            .chain(&self.other_media)
    }
}

/// Whether a game ended up with metadata, as far as gamelist.xml says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrapeStatus<'a> {
    Scraped(&'a GameMeta),
    /// In gamelist.xml but without art or a description: Skyscraper (run with
    /// `skipped`) listed it but found no match.
    NoMatch,
    NotScraped,
}

impl<'a> ScrapeStatus<'a> {
    /// The game's art (cover, else screenshot) if it was scraped and is on disk.
    pub fn art(self) -> Option<&'a Path> {
        match self {
            ScrapeStatus::Scraped(m) => m.art(),
            _ => None,
        }
    }

    /// The game's cover alone, if it was scraped and is on disk.
    pub fn cover_art(self) -> Option<&'a Path> {
        match self {
            ScrapeStatus::Scraped(m) => m.cover_art(),
            _ => None,
        }
    }
}

pub fn status_for<'a>(entry: &GameEntry, gamelist: &'a HashMap<PathBuf, GameMeta>) -> ScrapeStatus<'a> {
    match meta_for(entry, gamelist) {
        Some(m) if m.has_metadata() => ScrapeStatus::Scraped(m),
        Some(_) => ScrapeStatus::NoMatch,
        None => ScrapeStatus::NotScraped,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaState {
    Saved(PathBuf),
    /// Switched off in RetroPie's Skyscraper settings.
    Disabled,
    NotFound,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaSlot {
    pub label: &'static str,
    pub state: MediaState,
}

/// One entry per media type ES can show, so the details view can say what
/// was saved and, for the rest, whether it's turned off or just wasn't found.
pub fn media_slots(meta: &GameMeta, settings: &ScraperSettings) -> Vec<MediaSlot> {
    let slot = |label, path: &Option<PathBuf>, enabled: bool| MediaSlot {
        label,
        state: match path {
            Some(p) if p.is_file() => MediaState::Saved(p.clone()),
            _ if !enabled => MediaState::Disabled,
            _ => MediaState::NotFound,
        },
    };
    vec![
        slot("Box art", &meta.cover, settings.cache_covers),
        slot("Screenshot", &meta.screenshot, settings.cache_screenshots),
        slot("Marquee", &meta.marquee, settings.cache_marquees || settings.cache_wheels),
        slot("Video", &meta.video, settings.download_videos),
    ]
}

/// Metadata keyed by absolute ROM path. Empty if there's no gamelist yet or
/// it can't be parsed — callers just show the game without art.
pub fn read_gamelist(system: &SystemDef) -> HashMap<PathBuf, GameMeta> {
    Places::of_user().read(system)
}

fn resolve_path(raw: &str, rom_dir: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("./") {
        rom_dir.join(rest)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        rom_dir.join(raw)
    }
}

pub fn parse_gamelist(xml: &str, rom_dir: &Path, home: &Path) -> HashMap<PathBuf, GameMeta> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return HashMap::new() };
    let mut out = HashMap::new();
    for game in doc.descendants().filter(|n| n.has_tag_name("game")) {
        let text = |tag: &str| {
            game.children()
                .find(|c| c.has_tag_name(tag))
                .and_then(|c| c.text())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        let path_of = |tag: &str| text(tag).map(|p| resolve_path(&p, rom_dir, home));
        let Some(rom) = path_of("path") else { continue };
        out.insert(
            rom,
            GameMeta {
                name: text("name"),
                desc: text("desc"),
                cover: path_of("thumbnail"),
                screenshot: path_of("image"),
                marquee: path_of("marquee"),
                video: path_of("video"),
                rating: text("rating").and_then(|r| r.parse().ok()),
                year: text("releasedate").filter(|d| d.len() >= 4).map(|d| d[..4].to_string()),
                developer: text("developer"),
                publisher: text("publisher"),
                genre: text("genre"),
                players: text("players"),
                ..Default::default()
            },
        );
    }
    out
}

/// Metadata for a library entry: whichever of its files gamelist.xml
/// describes (the anchor for multi-file games, the ROM itself otherwise).
pub fn meta_for<'a>(entry: &GameEntry, gamelist: &'a HashMap<PathBuf, GameMeta>) -> Option<&'a GameMeta> {
    entry.files.iter().find_map(|f| gamelist.get(f))
}

/// Delete the scraped media for a game that's being uninstalled, from
/// whichever folders have it. Only touches files inside the system's media
/// folders (Skyscraper's, the ES built-in scraper's and ROM Manager's), so a hand-edited gamelist pointing somewhere
/// else can't make uninstall delete unrelated files. The stale gamelist
/// entry itself is harmless — ES skips entries whose ROM is gone, and the
/// next scrape drops it.
pub fn remove_media(system: &SystemDef, meta: &GameMeta) -> usize {
    Places::of_user().remove_media(system, meta, &load_settings())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systems;

    fn psx() -> SystemDef {
        *systems::by_id("psx").unwrap()
    }

    #[test]
    fn missing_config_uses_retropie_defaults() {
        let s = parse_settings("");
        assert_eq!(s, ScraperSettings::default());
        assert_eq!(s.scrape_source, "screenscraper");
    }

    #[test]
    fn parses_retropie_skyscraper_cfg() {
        let s = parse_settings(
            "scrape_source = \"thegamesdb\"\nuse_rom_folder = \"1\"\ncache_wheels = \"0\"\n# comment\ngarbage line\n",
        );
        assert_eq!(s.scrape_source, "thegamesdb");
        assert!(s.use_rom_folder);
        assert!(!s.cache_wheels);
        assert!(s.cache_covers);
    }

    #[test]
    fn gather_args_match_retropie_menu() {
        let s = ScraperSettings { cache_wheels: false, ..Default::default() };
        let rom = PathBuf::from("/home/pi/RetroPie/roms/psx/Doom (USA).cue");
        let args: Vec<String> = skyscraper_args(&psx(), &s, Some("screenscraper"), &[rom])
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..4], ["-p", "psx", "-s", "screenscraper"]);
        let flags = &args[args.iter().position(|a| a == "--flags").unwrap() + 1];
        assert_eq!(flags, "unattend,skipped,nohints,nowheels");
        assert!(args.last().unwrap().ends_with("Doom (USA).cue"));
    }

    #[test]
    fn generate_args_have_no_source_and_no_roms() {
        let args = skyscraper_args(&psx(), &ScraperSettings::default(), None, &[]);
        assert!(!args.iter().any(|a| a == "-s"));
        assert!(args.iter().any(|a| a == "-g"));
    }

    #[test]
    fn bypass_all_flags_drops_flags_and_folders() {
        let s = ScraperSettings { bypass_all_flags: true, ..Default::default() };
        let args = skyscraper_args(&psx(), &s, None, &[]);
        assert_eq!(args, vec![OsString::from("-p"), OsString::from("psx")]);
    }

    #[test]
    fn output_dirs_follow_use_rom_folder() {
        let places = Places { roms: "/r".into(), es: "/es".into(), own: "/own".into(), use_es: true };
        let (g, m) = places.output(&psx(), &ScraperSettings::default());
        assert_eq!(g, PathBuf::from("/es/gamelists/psx"));
        assert_eq!(m, PathBuf::from("/es/downloaded_media/psx"));

        let s = ScraperSettings { use_rom_folder: true, ..Default::default() };
        let (g, m) = places.output(&psx(), &s);
        assert_eq!(g, PathBuf::from("/r/psx"));
        assert_eq!(m, PathBuf::from("/r/psx/media"));

        let places = Places { use_es: false, ..places };
        assert_eq!(places.output(&psx(), &s).0, PathBuf::from("/r/psx"));
        let (g, m) = places.output(&psx(), &ScraperSettings::default());
        assert_eq!(g, PathBuf::from("/own/psx"));
        assert_eq!(m, PathBuf::from("/own/psx/media"));
    }

    /// Writes a game list and its covers where `places` puts new artwork.
    /// `games` is names, and whether the game was found.
    fn scraped(places: &Places, games: &[(&str, bool)]) {
        let (lists, media) = places.output(&psx(), &ScraperSettings::default());
        fs::create_dir_all(&lists).unwrap();
        fs::create_dir_all(&media).unwrap();
        let mut xml = String::from("<gameList>");
        for (name, found) in games {
            let cover = media.join(format!("{name}.png"));
            if *found {
                fs::write(&cover, "png").unwrap();
            }
            let cover = if *found { cover.display().to_string() } else { String::new() };
            xml += &format!("<game><path>./{name}.cue</path><thumbnail>{cover}</thumbnail></game>");
        }
        fs::write(lists.join("gamelist.xml"), xml + "</gameList>").unwrap();
    }

    #[test]
    fn artwork_shows_from_both_folders_and_is_deleted_from_both() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |dir: &str| tmp.path().join(dir);
        let places = |use_es| Places { roms: at("roms"), es: at("es"), own: at("own"), use_es };
        assert!(places(false).read(&psx()).is_empty());
        scraped(&places(false), &[("both", true), ("own", true), ("found once", true), ("none", false)]);
        scraped(&places(true), &[("both", true), ("es", true), ("found once", false), ("none", false)]);

        for use_es in [true, false] {
            let places = places(use_es);
            let games = places.read(&psx());
            let art = |name: &str| games[&at("roms/psx").join(format!("{name}.cue"))].art().map(Path::to_path_buf);
            let (es, own) = (at("es/downloaded_media/psx"), at("own/psx/media"));
            assert_eq!(games.len(), 5);
            assert_eq!(art("both"), Some(if use_es { &es } else { &own }.join("both.png")));
            assert_eq!(art("own"), Some(own.join("own.png")));
            assert_eq!(art("es"), Some(es.join("es.png")));
            assert_eq!(art("found once"), Some(own.join("found once.png")), "one with artwork goes first");
            assert_eq!(art("none"), None);
        }

        let (places, settings) = (places(true), ScraperSettings::default());
        let games = places.read(&psx());
        let remove = |name: &str| places.remove_media(&psx(), &games[&at("roms/psx").join(format!("{name}.cue"))], &settings);
        assert_eq!((remove("both"), remove("own"), remove("es"), remove("none")), (2, 1, 1, 0));
        assert!(at("own/psx/media/found once.png").exists());
    }

    #[test]
    fn artwork_alone_does_not_mean_emulationstation() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("gamelists/psx")).unwrap();
        assert!(!used_by_es(tmp.path()));
        fs::write(tmp.path().join("es_settings.cfg"), "").unwrap();
        assert!(used_by_es(tmp.path()));
    }

    #[test]
    fn scrape_targets_prefer_anchors_over_track_files() {
        let files: Vec<PathBuf> = ["Doom.cue", "Doom (Track 1).bin", "Doom (Track 2).bin"]
            .iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(scrape_targets(&psx(), &files), vec![PathBuf::from("Doom.cue")]);

        let gba = *systems::by_id("gba").unwrap();
        let files = vec![PathBuf::from("Metroid.gba"), PathBuf::from("readme.txt")];
        assert_eq!(scrape_targets(&gba, &files), vec![PathBuf::from("Metroid.gba")]);
    }

    #[test]
    fn parses_skyscraper_gamelist_with_relative_and_absolute_paths() {
        let xml = r#"<?xml version="1.0"?>
<gameList>
    <game>
        <path>./Doom (USA) (Rev 1).cue</path>
        <name>Doom</name>
        <thumbnail>/home/pi/.emulationstation/downloaded_media/psx/covers/Doom (USA) (Rev 1).png</thumbnail>
        <image>./media/screenshots/Doom (USA) (Rev 1).png</image>
        <marquee/>
        <rating>0.8</rating>
        <releasedate>19951116T000000</releasedate>
        <developer>id Software</developer>
        <desc>Rip &amp; tear.</desc>
    </game>
    <game><name>No path, ignored</name></game>
</gameList>"#;
        let rom_dir = Path::new("/home/pi/RetroPie/roms/psx");
        let meta = parse_gamelist(xml, rom_dir, Path::new("/home/pi"));
        assert_eq!(meta.len(), 1);
        let m = &meta[&rom_dir.join("Doom (USA) (Rev 1).cue")];
        assert_eq!(m.name.as_deref(), Some("Doom"));
        assert_eq!(m.desc.as_deref(), Some("Rip & tear."));
        assert_eq!(m.year.as_deref(), Some("1995"));
        assert_eq!(m.rating, Some(0.8));
        assert_eq!(m.marquee, None);
        assert_eq!(m.screenshot, Some(rom_dir.join("media/screenshots/Doom (USA) (Rev 1).png")));
        assert!(m.cover.as_ref().unwrap().is_absolute());
    }

    #[test]
    fn reads_skyscraper_progress_lines() {
        assert_eq!(parse_progress("\u{1b}[0;32m#3/8\u{1b}[0m \u{1b}[1;33m---- Game 'Doom' found! :) ----"), Some((3, 8)));
        assert_eq!(parse_progress("#12/120 Tekken 3"), Some((12, 120)));
        assert_eq!(parse_progress("Total number of games: 8"), None);
        assert_eq!(parse_progress("#not/progress"), None);
    }

    #[test]
    fn media_slots_explain_what_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let cover = tmp.path().join("cover.png");
        fs::write(&cover, "png").unwrap();
        let meta = GameMeta {
            cover: Some(cover.clone()),
            screenshot: Some(tmp.path().join("gone.png")),
            ..Default::default()
        };
        let slots = media_slots(&meta, &ScraperSettings::default());
        assert_eq!(slots[0].state, MediaState::Saved(cover));
        assert_eq!(slots[1].state, MediaState::NotFound);
        assert_eq!(slots[3].state, MediaState::Disabled); // videos are off by default
    }

    #[test]
    fn art_is_the_cover_else_the_screenshot_that_is_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let (cover, shot) = (tmp.path().join("cover.png"), tmp.path().join("shot.png"));
        fs::write(&shot, "png").unwrap();
        let mut meta = GameMeta { cover: Some(cover.clone()), screenshot: Some(shot.clone()), ..Default::default() };
        meta.check_art();
        assert_eq!(meta.cover_art(), None);
        assert_eq!(meta.art(), Some(shot.as_path()));

        fs::write(&cover, "png").unwrap();
        assert_eq!(meta.art(), Some(shot.as_path()), "only checked when the gamelist is read");
        meta.check_art();
        assert_eq!(meta.art(), Some(cover.as_path()));
        assert_eq!(ScrapeStatus::Scraped(&meta).cover_art(), Some(cover.as_path()));
        assert_eq!(ScrapeStatus::NoMatch.art(), None);
    }

    #[test]
    fn broken_gamelist_yields_nothing() {
        assert!(parse_gamelist("<gameList><game>", Path::new("/r"), Path::new("/h")).is_empty());
    }

    #[test]
    fn remove_media_never_leaves_the_media_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("precious.cue");
        fs::write(&outside, "x").unwrap();
        let meta = GameMeta { cover: Some(outside.clone()), ..Default::default() };
        assert_eq!(remove_media(&psx(), &meta), 0);
        assert!(outside.exists());
    }
}
