//! Root view: app state plus every action the UI can trigger. Rendering is
//! split across `sidebar`, `library` and `details`; they all read from this
//! one struct, which keeps a screen this size simple to reason about.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::browser::Purpose;
use crate::{cli, config};
use crate::bios;
use crate::detect;
use crate::launch;
use crate::manage;
use crate::library::{self, GameEntry, Libraries};
use crate::scraper::{self, GameMeta, ScrapeStatus, ScraperSettings};
use crate::skyscraper_setup;
use crate::systems::{self, SystemDef};
use crate::theme;

pub const KEY_CONTEXT: &str = "RomManager";

gpui_kit::actions!(rom_manager, [FocusSearch, Quit]);

/// The view Ctrl+Q asks to quit, so the shortcut works from anywhere,
/// including while a dialog has focus.
struct QuitTarget(WeakEntity<RootView>);

impl Global for QuitTarget {}

/// Ask to quit, as if the Quit button had been pressed.
pub fn request_quit(cx: &mut App) {
    let Some(view) = cx.try_global::<QuitTarget>().map(|t| t.0.clone()) else { return };
    let Some(window) = cx.active_window() else { return };
    // The window is busy dispatching the key, so open the dialog once it's done.
    cx.defer(move |cx| {
        window.update(cx, |_, window, cx| view.update(cx, |view, cx| view.request_quit(window, cx))).ok();
    });
}

/// What the main column shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The selected system's library.
    System,
    /// The emulator library: every system, to add from.
    Emulators,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Grid,
    List,
}

/// A Skyscraper run in flight, with the latest `#done/total` it reported.
pub struct ScrapeJob {
    pub system: &'static SystemDef,
    pub done: usize,
    pub total: usize,
}

/// Skyscraper being installed through RetroPie-Setup.
pub struct SetupJob {
    pub started: Instant,
    /// Latest line of installer output.
    pub line: String,
}

/// One Add ROM batch, as far as it has got. Shared with the background
/// install, which writes it, and read by the library's progress row.
#[derive(Clone, Default)]
pub struct AddProgress {
    /// Files already added.
    pub finished: usize,
    /// Files in the batch.
    pub files: usize,
    /// The name of the file being added.
    pub name: String,
    /// What's happening to it; None before it starts.
    pub stage: Option<library::Stage>,
    /// Bytes done and in all for the stage. A total of 0 means unknown.
    pub done: u64,
    pub total: u64,
}

/// A game in one system's folder whose contents say it's for another.
#[derive(Clone)]
pub struct Misplaced {
    pub from: &'static SystemDef,
    pub entry: GameEntry,
    pub to: &'static SystemDef,
}

/// A game started with Play, until its emulator quits.
pub struct RunningGame {
    pub title: String,
    pub emulator: String,
}

/// What the window opens on, read from disk before it's opened, so it
/// doesn't sit mapped and empty while the ROM folders are listed (#71).
pub struct Startup {
    libraries: Libraries,
    /// The user's own picks, as saved by `config`.
    saved: Vec<&'static str>,
    /// The system the window opens on.
    pub selected: &'static SystemDef,
}

impl Startup {
    /// Plain file reads, no GPUI, so it can run on any thread.
    pub fn read() -> Self {
        let started = Instant::now();
        config::create_folders();
        let libraries = library::list_all_installed();
        let saved = config::load_enabled();
        // Debug builds can pick the opening system with
        // ROM_MANAGER_SYSTEM=<id>, for screenshots.
        let requested = cfg!(debug_assertions)
            .then(|| std::env::var("ROM_MANAGER_SYSTEM").ok())
            .flatten()
            .and_then(|id| systems::by_id(&id));
        let selected = opening_system(&libraries, &saved, requested);
        log::info!("read the library in {:?}", started.elapsed());
        Self { libraries, saved, selected }
    }
}

/// The system to open on: the one asked for if it's listed, otherwise the
/// first with something in it, then the first listed at all.
fn opening_system(libraries: &Libraries, saved: &[&str], requested: Option<&'static SystemDef>) -> &'static SystemDef {
    let has_games = |id: &str| libraries.iter().any(|(s, games)| s.id == id && !games.is_empty());
    let listed = |s: &SystemDef| saved.contains(&s.id) || has_games(s.id);
    requested
        .filter(|s| listed(s))
        .or_else(|| systems::SYSTEMS.iter().find(|s| has_games(s.id)))
        .or_else(|| systems::SYSTEMS.iter().find(|s| listed(s)))
        .unwrap_or(&systems::SYSTEMS[0])
}

pub struct RootView {
    /// The TV mode from `--big-picture`, when it's on.
    pub(super) big_picture: Option<super::bigpicture::BigPicture>,
    pub(super) page: Page,
    pub(super) selected: &'static SystemDef,
    /// Systems in the sidebar: the ones the user added, plus any with games.
    pub(super) enabled: Vec<&'static SystemDef>,
    /// The user's own picks, as saved by `config`.
    saved: Vec<&'static str>,
    /// Systems whose games something installed can run.
    pub(super) runnable: HashSet<&'static str>,
    /// What the selected system needs before its games can run.
    pub(super) missing: Option<launch::Missing>,
    /// An emulator being downloaded (#97).
    pub(super) download_job: Option<super::install::DownloadJob>,
    pub(super) running: Option<RunningGame>,
    pub(super) games: Vec<GameEntry>,
    /// Scraped metadata for `selected`, keyed by ROM path (from gamelist.xml).
    pub(super) gamelist: HashMap<PathBuf, GameMeta>,
    /// Installed-game count per system id, for the sidebar.
    pub(super) counts: HashMap<&'static str, usize>,
    pub(super) settings: ScraperSettings,
    pub(super) skyscraper_installed: bool,
    /// RetroPie-Setup is present, so Skyscraper is installed with that.
    pub(super) retropie_setup: bool,
    pub(super) setup: Option<SetupJob>,
    pub(super) es_running: bool,
    /// New artwork also shows in EmulationStation.
    pub(super) shares_art: bool,
    /// The chosen games folder, if it wasn't there when the library was read.
    pub(super) missing_root: Option<PathBuf>,
    /// What ROM Manager downloaded (#91), read when the emulator library
    /// opens.
    pub(super) downloads: Vec<manage::Download>,
    pub(super) downloads_task: Task<()>,
    pub(super) view_mode: ViewMode,
    pub(super) search: Entity<InputState>,
    pub(super) query: String,
    /// The emulator library's own search field and maker filter.
    pub(super) emu_search: Entity<InputState>,
    pub(super) emu_query: String,
    pub(super) maker_filter: Option<&'static str>,
    pub(super) scrape: Option<ScrapeJob>,
    /// Batches of ROMs still being copied or extracted.
    pub(super) adding: Vec<Arc<Mutex<AddProgress>>>,
    /// The redraw loop for `adding` is running.
    adding_polled: bool,
    /// The quit confirmation is showing, so another request doesn't stack a second one.
    pub(super) quit_open: bool,
    /// Add ROM's file browser, while it's open.
    pub(super) browser: Option<super::browser::Browser>,
    pub(super) browser_focus: FocusHandle,
    pub(super) nav: super::nav::Nav,
    /// BIOS files the selected system's emulator is missing (#74).
    pub(super) bios: Option<bios::Report>,
    /// Whether any of the selected system's games is a CD image, which
    /// some emulators need a BIOS for. Worked out when the games are read.
    cd_games: bool,
    /// Games across every listed system that belong somewhere else.
    /// Filled in the background.
    pub(super) misplaced: Vec<Misplaced>,
    detect_cache: Arc<Mutex<detect::Cache>>,
    /// Bumped per audit, so a slow older one can't overwrite a newer one.
    audit_generation: u64,
    pub(super) focus_handle: FocusHandle,
    /// The on-screen keyboard, while it's open, and its focus.
    pub(super) osk: Option<super::osk::Osk>,
    pub(super) osk_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl RootView {
    pub fn new(startup: Startup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search games"));
        let subscription = cx.subscribe_in(&search, window, |this, state, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.query = state.read(cx).value().to_string();
                cx.notify();
            }
        });
        let emu_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search systems"));
        let emu_subscription = cx.subscribe_in(&emu_search, window, |this, state, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.emu_query = state.read(cx).value().to_string();
                cx.notify();
            }
        });
        // Coming back to the window after copying a BIOS file in, say, the
        // file manager, or installing RetroArch, clears the notice without
        // a restart.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                return;
            }
            // The drive with the games was connected or removed.
            if library::missing_root() != this.missing_root {
                this.refresh(cx);
            } else if this.check_emulators() {
                cx.notify();
            }
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let mut view = Self {
            big_picture: None,
            page: Page::System,
            selected: startup.selected,
            missing_root: None,
            downloads: Vec::new(),
            downloads_task: Task::ready(()),
            enabled: Vec::new(),
            saved: startup.saved,
            runnable: HashSet::new(),
            missing: None,
            download_job: None,
            running: None,
            games: Vec::new(),
            gamelist: HashMap::new(),
            counts: HashMap::new(),
            settings: ScraperSettings::default(),
            skyscraper_installed: false,
            retropie_setup: false,
            setup: None,
            es_running: false,
            shares_art: false,
            view_mode: ViewMode::Grid,
            search,
            query: String::new(),
            emu_search,
            emu_query: String::new(),
            maker_filter: None,
            scrape: None,
            adding: Vec::new(),
            adding_polled: false,
            quit_open: false,
            browser: None,
            browser_focus: cx.focus_handle(),
            nav: super::nav::Nav::new(),
            bios: None,
            cd_games: false,
            misplaced: Vec::new(),
            detect_cache: Arc::default(),
            audit_generation: 0,
            focus_handle,
            osk: None,
            osk_focus: cx.focus_handle(),
            _subscriptions: vec![subscription, emu_subscription, activation],
        };
        cx.set_global(QuitTarget(cx.entity().downgrade()));
        // Closing the window (its close button, Alt+F4) asks first too.
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |view, cx| view.request_quit(window, cx)).is_err()
        });
        view.load(startup.libraries, cx);
        theme::apply_accent(view.selected.accent, cx);
        #[cfg(debug_assertions)]
        cx.defer_in(window, Self::debug_startup);
        view
    }

    /// Switch to Big Picture, the TV mode (`--big-picture`).
    pub fn big_picture(&mut self) {
        self.enter_big_picture();
    }

    /// Show the keyboard focus from the start, for running fullscreen
    /// without a mouse.
    pub fn show_focus(&mut self) {
        self.nav.visible = true;
    }

    /// Debug builds only: put the window in a given state at launch so
    /// screenshots don't need clicking around.
    /// `ROM_MANAGER_VIEW=list`,
    /// `ROM_MANAGER_OPEN=<card index>` (details sheet),
    /// `ROM_MANAGER_DIALOG=delete|about|quit|add-rom|add-rom-full|add-bios|bios-list|get-emulator|install-skyscraper|add-system|remove-system|move`,
    /// `ROM_MANAGER_RUN=install-skyscraper|scrape` (start it right away),
    /// `ROM_MANAGER_INSTALL=<file>` (as if it were dropped on the window),
    /// `ROM_MANAGER_ADD_BIOS=<file>[:<file>…]` (as if picked in Add BIOS).
    #[cfg(debug_assertions)]
    fn debug_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let var = |name| std::env::var(name).ok();
        if var("ROM_MANAGER_VIEW").as_deref() == Some("list") {
            self.view_mode = ViewMode::List;
        }
        let pick = var("ROM_MANAGER_OPEN").and_then(|i| i.parse::<usize>().ok());
        if let Some(entry) = pick.and_then(|i| self.games.get(i)).cloned() {
            match var("ROM_MANAGER_DIALOG").as_deref() {
                Some("delete") => super::details::confirm_delete_dialog(entry, window, cx),
                _ => super::details::open_details(self, &entry, window, cx),
            }
        }
        match var("ROM_MANAGER_DIALOG").as_deref() {
            Some("about") => super::details::open_about(self, window, cx),
            Some("quit") => self.request_quit(window, cx),
            Some("add-rom") => self.open_browser(Purpose::Roms, window, cx),
            Some("add-rom-full") => self.open_browser_in(Purpose::Roms, super::browser::Layout::Full, window, cx),
            Some("add-bios") => self.open_browser(Purpose::Bios, window, cx),
            Some("bios-list") => self.open_bios_list(window, cx),
            Some("get-emulator") => self.offer_emulator(None, window, cx),
            Some("install-skyscraper") => super::details::confirm_install_skyscraper(self, window, cx),
            Some("add-system") => self.open_emulators(window, cx),
            Some("remove-system") => super::details::confirm_remove_system(self.selected, window, cx),
            Some("move") => super::details::confirm_move_misplaced(self, window, cx),
            _ => {}
        }
        match var("ROM_MANAGER_RUN").as_deref() {
            Some("install-skyscraper") => self.install_skyscraper(window, cx),
            Some("scrape") => self.start_scrape(Vec::new(), window, cx),
            _ => {}
        }
        if let Some(path) = var("ROM_MANAGER_INSTALL") {
            self.install_paths(vec![PathBuf::from(path)], window, cx);
        }
        if let Some(paths) = var("ROM_MANAGER_ADD_BIOS") {
            self.add_bios(std::env::split_paths(&paths).collect(), window, cx);
        }
        cx.notify();
    }

    /// Re-read everything from disk: which systems are listed, the selected
    /// system's games and gamelist, per-system counts, and the scraper and
    /// emulator environment.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(library::list_all_installed(), cx);
    }

    /// `refresh`, with every system's games already read.
    fn load(&mut self, libraries: Libraries, cx: &mut Context<Self>) {
        self.counts = libraries.iter().map(|(s, games)| (s.id, games.len())).collect();
        self.enabled = systems::SYSTEMS
            .iter()
            .filter(|s| self.saved.contains(&s.id) || self.counts.get(s.id).is_some_and(|n| *n > 0))
            .collect();
        if !self.is_enabled(self.selected) {
            if let Some(first) = self.enabled.first() {
                self.selected = first;
                theme::apply_accent(first.accent, cx);
            }
        }
        self.games = libraries
            .iter()
            .find(|(s, _)| s.id == self.selected.id)
            .map(|(_, games)| games.clone())
            .unwrap_or_default();
        self.cd_games = self.games.iter().any(|g| g.files.iter().any(|f| bios::is_cd_game(f)));
        self.gamelist = scraper::read_gamelist(self.selected);
        self.settings = scraper::load_settings();
        self.skyscraper_installed = scraper::skyscraper_binary().is_some();
        self.retropie_setup = skyscraper_setup::retropie_setup_script().is_some();
        self.es_running = scraper::emulationstation_running();
        self.missing_root = library::missing_root();
        self.shares_art = scraper::shares_with_emulationstation(&self.games);
        self.check_emulators();
        let listed = libraries.into_iter().filter(|(s, _)| self.is_enabled(s)).collect();
        self.audit(listed, cx);
        cx.notify();
    }

    /// Look inside every listed system's games, off the UI thread, for any
    /// that belong to a different system.
    fn audit(&mut self, libraries: Libraries, cx: &mut Context<Self>) {
        self.audit_generation += 1;
        let generation = self.audit_generation;
        let cache = self.detect_cache.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let mut cache = cache.lock().unwrap();
                    libraries
                        .into_iter()
                        .flat_map(|(from, games)| games.into_iter().map(move |entry| (from, entry)))
                        .filter_map(|(from, entry)| {
                            let to = cache.misplaced(from, &entry)?;
                            Some(Misplaced { from, entry, to })
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                if this.audit_generation == generation {
                    this.misplaced = found;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Look again for what can run each system, and for the BIOS files that
    /// takes. True when what's shown changed.
    pub(super) fn check_emulators(&mut self) -> bool {
        bios::link_retropies();
        let runnable = systems::SYSTEMS.iter().filter(|s| launch::missing(s).is_none()).map(|s| s.id).collect();
        let missing = launch::missing(self.selected);
        let changed = runnable != self.runnable || missing != self.missing;
        (self.runnable, self.missing) = (runnable, missing);
        // Always both: a new emulator can need other BIOS files.
        self.check_bios() || changed
    }

    /// Look again for the BIOS files the selected system's emulator needs.
    /// True when what the notice says changed.
    pub(super) fn check_bios(&mut self) -> bool {
        let report = self.bios_report(self.cd_games);
        let shown = |r: &Option<bios::Report>| r.as_ref().map(|r| (r.worst(), r.advice.clone()));
        let changed = shown(&report) != shown(&self.bios);
        self.bios = report;
        changed
    }

    /// The selected system's BIOS check, for games that are (or include)
    /// CD images or not.
    fn bios_report(&self, cd_games: bool) -> Option<bios::Report> {
        let (core, cores) = launch::cores_for(self.selected)?;
        let bios_dir = launch::bios_dir(self.selected);
        let folders = bios::Folders { bios: &bios_dir, roms: &self.system_folder() };
        bios::check(self.selected, &core, &cores, &folders, cd_games)
    }

    pub(super) fn is_enabled(&self, system: &SystemDef) -> bool {
        self.enabled.iter().any(|s| s.id == system.id)
    }

    /// The system `entry` (in the selected system) really belongs to.
    pub(super) fn misplaced_as(&self, entry: &GameEntry) -> Option<&'static SystemDef> {
        self.misplaced
            .iter()
            .find(|m| m.from.id == self.selected.id && m.entry.files.first() == entry.files.first())
            .map(|m| m.to)
    }

    /// Flagged games in the selected system.
    pub(super) fn misplaced_games(&self) -> Vec<&Misplaced> {
        self.misplaced.iter().filter(|m| m.from.id == self.selected.id).collect()
    }

    /// How many games in `system` are flagged, for the sidebar.
    pub(super) fn flagged_in(&self, system: &SystemDef) -> usize {
        self.misplaced.iter().filter(|m| m.from.id == system.id).count()
    }

    /// Flagged games, anywhere, that belong to `system`.
    pub(super) fn waiting_for(&self, system: &SystemDef) -> Vec<&Misplaced> {
        self.misplaced.iter().filter(|m| m.to.id == system.id).collect()
    }

    pub(super) fn select_system(
        &mut self,
        system: &'static SystemDef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page = Page::System;
        self.selected = system;
        self.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        theme::apply_accent(system.accent, cx);
        self.refresh(cx);
    }

    /// Show the emulator library in the main column.
    pub(super) fn open_emulators(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Emulators;
        self.maker_filter = None;
        self.emu_query.clear();
        self.emu_search.update(cx, |s, cx| s.set_value("", window, cx));
        self.nav.focus = super::nav::Focus::Library(0);
        self.nav.scroll.set_offset(point(px(0.), px(0.)));
        self.load_downloads(true, cx);
        cx.notify();
    }

    /// The search field for the page showing.
    pub(super) fn active_search(&self) -> &Entity<InputState> {
        match self.page {
            Page::System => &self.search,
            Page::Emulators => &self.emu_search,
        }
    }

    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.page {
            Page::System => self.query.clear(),
            Page::Emulators => self.emu_query.clear(),
        }
        self.active_search().update(cx, |s, cx| s.set_value("", window, cx));
    }

    /// Games in the selected system matching the search box.
    pub(super) fn visible_games(&self) -> Vec<&GameEntry> {
        let q = self.query.trim().to_lowercase();
        self.games
            .iter()
            .filter(|g| q.is_empty() || g.name.to_lowercase().contains(&q))
            .collect()
    }

    pub(super) fn status_of<'a>(&'a self, entry: &GameEntry) -> ScrapeStatus<'a> {
        scraper::status_for(entry, &self.gamelist)
    }

    /// Games Skyscraper hasn't looked at yet (a "no match" won't change by
    /// asking again, so those aren't counted).
    pub(super) fn unscraped_games(&self) -> Vec<&GameEntry> {
        self.games
            .iter()
            .filter(|g| matches!(self.status_of(g), ScrapeStatus::NotScraped))
            .collect()
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.active_search().update(cx, |s, cx| s.focus(window, cx));
        let items = self.header_items(window.is_fullscreen());
        if let Some(ix) = items.iter().position(|i| *i == super::nav::HeaderItem::Search) {
            self.nav.focus = super::nav::Focus::Header(ix);
        }
    }

    /// Quitting always asks first, saying what's still in progress.
    pub(super) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit_open {
            return;
        }
        self.quit_open = true;
        super::details::confirm_quit(self, window, cx);
    }

    pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = mode;
        cx.notify();
    }

    pub(super) fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        theme::toggle_mode(self.selected.accent, window, cx);
        let picked = if cx.theme().is_dark() { cli::Theme::Dark } else { cli::Theme::Light };
        if let Err(err) = config::save_theme(picked) {
            log::warn!("couldn't save the theme: {err}");
        }
        cx.notify();
    }

    /// Folder buttons open the desktop's file manager. In fullscreen it
    /// would open behind the app, so they're hidden there (#41).
    pub(super) fn open_folder(folder: PathBuf, cx: &mut App) {
        // A missing drive's folder would be made on this one.
        if library::missing_root().is_none() {
            let _ = std::fs::create_dir_all(&folder);
        }
        cx.open_with_system(&folder);
    }

    /// The selected system's folder for new games, or RetroPie's if all its
    /// games are there.
    pub(super) fn system_folder(&self) -> PathBuf {
        let new = library::roms_root().join(self.selected.folder);
        let in_new = self.games.iter().any(|g| g.folder() == Some(new.as_path()));
        self.games.first().and_then(|g| g.folder()).filter(|_| !in_new).map_or(new, PathBuf::from)
    }

    // -----------------------------------------------------------------------
    // Install
    // -----------------------------------------------------------------------

    /// Add ROM: the built-in file browser.
    pub(super) fn pick_and_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_browser(Purpose::Roms, window, cx);
    }

    /// The desktop's own file chooser, offered from the browser.
    pub(super) fn pick_native(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        let system = self.selected;
        let extensions: Vec<String> =
            purpose.extensions(system).iter().map(|e| e.trim_start_matches('.').to_string()).collect();

        cx.spawn_in(window, async move |this, cx| {
            let picked: Option<Vec<PathBuf>> = cx
                .background_spawn(async move {
                    let ext_refs: Vec<&str> = extensions.iter().map(String::as_str).collect();
                    let noun = purpose.noun(system);
                    rfd::FileDialog::new()
                        .set_title(format!("Select {noun} files"))
                        .add_filter(noun, &ext_refs)
                        .add_filter("All files", &["*"])
                        .pick_files()
                })
                .await;
            let Some(paths) = picked.filter(|p| !p.is_empty()) else { return };
            this.update_in(cx, |this, window, cx| this.add_picked(purpose, paths, window, cx)).ok();
        })
        .detach();
    }

    /// Install dropped/picked files into the selected system. Files whose
    /// contents say they're for a different system are held back and the
    /// user is asked where they should go.
    pub(super) fn install_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let system = self.selected;
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|p| {
                            let found = detect::detect(&p).filter(|found| found.id != system.id);
                            (p, found)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let mut here = Vec::new();
            let mut elsewhere = Vec::new();
            for (path, found) in checked {
                match found {
                    Some(other) => elsewhere.push((path, other)),
                    None => here.push((path, system)),
                }
            }
            this.update_in(cx, |this, window, cx| {
                if !here.is_empty() {
                    this.install_into(here, window, cx);
                }
                if !elsewhere.is_empty() {
                    super::details::confirm_wrong_system(this, system, elsewhere, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Install files into the systems they were identified as, adding any of
    /// those systems that aren't listed yet.
    pub(super) fn install_elsewhere(
        &mut self,
        jobs: Vec<(PathBuf, &'static SystemDef)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (_, system) in &jobs {
            self.enable(system, window, cx);
        }
        self.install_into(jobs, window, cx);
    }

    /// Install each file into the system paired with it, report the outcome,
    /// then scrape whatever landed in the selected system.
    pub(super) fn install_into(
        &mut self,
        jobs: Vec<(PathBuf, &'static SystemDef)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let progress = Arc::new(Mutex::new(AddProgress { files: jobs.len(), ..Default::default() }));
        self.adding.push(progress.clone());
        self.poll_adding(cx);
        cx.notify();

        let batch = progress.clone();
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    jobs.into_iter()
                        .enumerate()
                        .map(|(i, (p, system))| {
                            {
                                let mut now = batch.lock().unwrap();
                                now.finished = i;
                                now.name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                                (now.stage, now.done, now.total) = (None, 0, 0);
                            }
                            let r = library::install_file(&p, system, &|stage, done, total| {
                                let mut now = batch.lock().unwrap();
                                (now.stage, now.done, now.total) = (Some(stage), done, total);
                            });
                            (p, system, r)
                        })
                        .collect::<Vec<_>>()
                })
                .await;

            this.update_in(cx, |this, window, cx| {
                this.adding.retain(|p| !Arc::ptr_eq(p, &progress));
                let selected = this.selected;
                let mut installed = Vec::new();
                for (path, system, result) in results {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    match result {
                        Ok(done) => {
                            let title = if system.id == selected.id {
                                format!("Installed {name}")
                            } else {
                                format!("Installed {name} to {}", system.display_name)
                            };
                            window.push_notification(Notification::success(done.summary).title(title), cx);
                            if system.id == selected.id {
                                installed.extend(done.files);
                            }
                        }
                        Err(err) => window.push_notification(
                            Notification::error(err.to_string()).title(format!("Couldn't install {name}")),
                            cx,
                        ),
                    }
                }
                this.refresh(cx);
                let targets = scraper::scrape_targets(selected, &installed);
                if this.skyscraper_installed && !targets.is_empty() {
                    this.start_scrape(targets, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Redraw while ROMs are being added, when the progress row would
    /// change. Stops once the last batch is done.
    fn poll_adding(&mut self, cx: &mut Context<Self>) {
        if self.adding_polled {
            return;
        }
        self.adding_polled = true;
        cx.spawn(async move |this, cx| {
            let mut last = None;
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let running = this
                    .update(cx, |this, cx| {
                        if this.adding.is_empty() {
                            this.adding_polled = false;
                            return false;
                        }
                        let now: Vec<_> = this
                            .adding
                            .iter()
                            .map(|p| {
                                let b = p.lock().unwrap();
                                (b.finished, b.stage, b.done, b.total)
                            })
                            .collect();
                        if last.as_ref() != Some(&now) {
                            last = Some(now);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Scrape
    // -----------------------------------------------------------------------

    /// Fetch art + metadata for `roms` (empty = the whole system) with
    /// Skyscraper on a background thread, polling its progress into the UI.
    pub(super) fn start_scrape(&mut self, roms: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.scrape.is_some() {
            return;
        }
        if !self.skyscraper_installed {
            return super::details::confirm_install_skyscraper(self, window, cx);
        }
        let system = self.selected;
        let total = if roms.is_empty() { self.games.len() } else { roms.len() };
        self.scrape = Some(ScrapeJob { system, done: 0, total: total.max(1) });
        cx.notify();

        let progress = Arc::new(Mutex::new((0usize, total)));

        // Poll the shared counter while the run is going.
        let poll = progress.clone();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let (done, total) = *poll.lock().unwrap();
            let running = this
                .update(cx, |this, cx| match this.scrape.as_mut() {
                    Some(job) => {
                        job.done = done;
                        job.total = total.max(1);
                        cx.notify();
                        true
                    }
                    None => false,
                })
                .unwrap_or(false);
            if !running {
                break;
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    scraper::scrape(system, &roms, &|done, total| *progress.lock().unwrap() = (done, total))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.scrape = None;
                let note = match result {
                    Ok(report) if report.gamelist_deferred => Notification::warning(report.summary())
                        .title("EmulationStation is running"),
                    Ok(report) => Notification::success(report.summary())
                        .title(format!("Scraped {}", system.display_name)),
                    Err(err) => Notification::error(err.to_string()).title("Scrape failed"),
                };
                window.push_notification(note, cx);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Scrape every game in the selected system that has no metadata yet.
    pub(super) fn scrape_unscraped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets: Vec<PathBuf> = self
            .unscraped_games()
            .iter()
            .flat_map(|g| scraper::scrape_targets(self.selected, &g.files))
            .collect();
        if !targets.is_empty() {
            self.start_scrape(targets, window, cx);
        }
    }

    pub(super) fn scrape_one(&mut self, entry: &GameEntry, window: &mut Window, cx: &mut Context<Self>) {
        let targets = scraper::scrape_targets(self.selected, &entry.files);
        if !targets.is_empty() {
            self.start_scrape(targets, window, cx);
        }
    }

    // -----------------------------------------------------------------------
    // Installing Skyscraper
    // -----------------------------------------------------------------------

    /// Skyscraper was just installed: scrape whatever still lacks art.
    pub(super) fn skyscraper_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
        window.push_notification(
            Notification::success("Fetching artwork for games that don't have any yet.").title("Skyscraper installed"),
            cx,
        );
        self.scrape_unscraped(window, cx);
    }

    /// Download Skyscraper, or with RetroPie-Setup, run its install in the
    /// background, streaming its output into the notice.
    pub(super) fn install_skyscraper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.retropie_setup {
            return self.download_skyscraper(window, cx);
        }
        if self.setup.is_some() {
            return;
        }
        let line = Arc::new(Mutex::new(String::from("Starting RetroPie-Setup…")));
        self.setup = Some(SetupJob { started: Instant::now(), line: line.lock().unwrap().clone() });
        cx.notify();

        // Refresh the output line and elapsed time while it runs.
        let poll = line.clone();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let latest = poll.lock().unwrap().clone();
            let running = this
                .update(cx, |this, cx| match this.setup.as_mut() {
                    Some(job) => {
                        job.line = latest;
                        cx.notify();
                        true
                    }
                    None => false,
                })
                .unwrap_or(false);
            if !running {
                break;
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    skyscraper_setup::install(&|l| *line.lock().unwrap() = l.to_string())
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.setup = None;
                this.refresh(cx);
                match result {
                    Ok(()) => this.skyscraper_ready(window, cx),
                    Err(err) => window.push_notification(
                        Notification::error(err.to_string())
                            .title("Couldn't install Skyscraper")
                            .autohide(false),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Moving games where they belong
    // -----------------------------------------------------------------------

    /// Move a game in the selected system to the system its contents say
    /// it's for, adding that system to the list if needed.
    pub(super) fn move_game(
        &mut self,
        entry: GameEntry,
        to: &'static SystemDef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, _) = entry.title_and_tags();
        let added = !self.is_enabled(to);
        if self.relocate(vec![Misplaced { from: self.selected, entry, to }], window, cx) == 1 {
            let detail = if added {
                format!("{} is in your list now, with the game in it.", to.display_name)
            } else {
                format!("It's in {} now.", library::shown_dir(to))
            };
            window.push_notification(
                Notification::success(detail).title(format!("Moved {title} to {}", to.display_name)),
                cx,
            );
        }
        window.close_sheet(cx);
        self.refresh(cx);
    }

    /// Move every flagged game in the selected system to where it belongs.
    pub(super) fn move_all_misplaced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let jobs: Vec<Misplaced> = self.misplaced_games().into_iter().cloned().collect();
        let moved = self.relocate(jobs, window, cx);
        if moved > 0 {
            window.push_notification(
                Notification::success("Each one is in the folder for the system it was made for.")
                    .title(format!("Moved {moved} {}", if moved == 1 { "game" } else { "games" })),
                cx,
            );
        }
        self.refresh(cx);
    }

    /// Move each game to its target system, adding systems that aren't
    /// listed yet. Scraped art stays behind (it was looked up as the wrong
    /// system), so it's removed. Returns how many moved; failures are
    /// reported as they happen.
    fn relocate(&mut self, jobs: Vec<Misplaced>, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let mut gamelists: HashMap<&'static str, HashMap<PathBuf, GameMeta>> = HashMap::new();
        let mut moved = 0;
        for job in jobs {
            self.enable(job.to, window, cx);
            let gamelist = gamelists.entry(job.from.id).or_insert_with(|| scraper::read_gamelist(job.from));
            match library::move_game(&job.entry, job.from, job.to) {
                Ok(_) => {
                    if let Some(meta) = scraper::meta_for(&job.entry, gamelist) {
                        scraper::remove_media(job.from, meta);
                    }
                    moved += 1;
                }
                Err(err) => window.push_notification(
                    Notification::error(err.to_string())
                        .title(format!("Couldn't move {}", job.entry.title_and_tags().0)),
                    cx,
                ),
            }
        }
        moved
    }

    // -----------------------------------------------------------------------
    // Adding / removing systems
    // -----------------------------------------------------------------------

    /// Put `system` in the sidebar for good. Its folder is created so
    /// games can be copied there by hand.
    fn enable(&mut self, system: &'static SystemDef, window: &mut Window, cx: &mut Context<Self>) {
        if self.saved.contains(&system.id) {
            return;
        }
        self.saved.push(system.id);
        if !self.is_enabled(system) {
            self.enabled.push(system);
        }
        let _ = library::ensure_system_dir(system);
        self.save_enabled(window, cx);
    }

    fn save_enabled(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = config::save_enabled(&self.saved) {
            window.push_notification(
                Notification::warning(format!("It'll be back to the old list next time: {err}"))
                    .title("Couldn't save your systems"),
                cx,
            );
        }
    }

    /// Add `system` from the emulator library, staying on the page: the
    /// sidebar gains the row, and the card shows it's listed.
    pub(super) fn add_system_here(&mut self, system: &'static SystemDef, window: &mut Window, cx: &mut Context<Self>) {
        self.enable(system, window, cx);
        let waiting: Vec<Misplaced> = self.waiting_for(system).into_iter().cloned().collect();
        let moved = self.relocate(waiting, window, cx);
        let detail = if moved > 0 {
            format!("Moved {moved} {} there that belonged to it.", if moved == 1 { "game" } else { "games" })
        } else {
            "It's in your sidebar now. Open it to add games.".to_string()
        };
        window.push_notification(Notification::success(detail).title(format!("Added {}", system.display_name)), cx);
        self.refresh(cx);
    }

    /// Take `system` out of the sidebar, deleting its games (the user has
    /// confirmed). The folder itself stays.
    pub(super) fn remove_system(&mut self, system: &'static SystemDef, window: &mut Window, cx: &mut Context<Self>) {
        let games = library::list_installed_games(system).unwrap_or_default();
        let gamelist = scraper::read_gamelist(system);
        let mut deleted = 0;
        let mut failed = Vec::new();
        for game in &games {
            match library::uninstall_game(game) {
                Ok(_) => {
                    if let Some(meta) = scraper::meta_for(game, &gamelist) {
                        scraper::remove_media(system, meta);
                    }
                    deleted += 1;
                }
                Err(err) => failed.push(err.to_string()),
            }
        }
        self.saved.retain(|id| *id != system.id);
        self.save_enabled(window, cx);
        if failed.is_empty() {
            let detail = match deleted {
                0 => "You can add it back any time.".to_string(),
                n => format!("Deleted {n} {}.", if n == 1 { "game" } else { "games" }),
            };
            window.push_notification(Notification::success(detail).title(format!("Removed {}", system.display_name)), cx);
        } else {
            window.push_notification(
                Notification::error(failed.join("\n"))
                    .title(format!("Some {} games couldn't be deleted, so it stays listed", system.display_name))
                    .autohide(false),
                cx,
            );
        }
        let was_selected = self.selected.id == system.id;
        self.refresh(cx);
        if was_selected {
            let next = self.selected;
            self.select_system(next, window, cx);
        }
    }

    // -----------------------------------------------------------------------
    // Playing
    // -----------------------------------------------------------------------

    /// Start `entry` with the selected system's emulator, and watch for it
    /// to quit. If nothing can run it, offer the emulator first (#97).
    /// If the emulator is missing a BIOS file this game needs, it says so
    /// instead, with "Play anyway" for those who know better (#74).
    pub(super) fn run_game(&mut self, entry: &GameEntry, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        if self.missing.is_some() {
            self.offer_emulator(Some(entry.clone()), window, cx);
            return;
        }
        // The system's report covers this game unless it's a CD game and
        // the system had none when it was made.
        let cd_game = entry.files.iter().any(|f| bios::is_cd_game(f));
        let report = match &self.bios {
            Some(report) if !cd_game || report.cd_games => Some(report.clone()),
            _ => self.bios_report(cd_game),
        };
        if let Some(report) = report.filter(|r| r.blocks()) {
            super::details::confirm_play_without_bios(self, entry.clone(), report, window, cx);
            return;
        }
        self.start_game(entry, window, cx);
    }

    /// Start `entry` without checking for BIOS files.
    pub(super) fn start_game(&mut self, entry: &GameEntry, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let system = self.selected;
        let (title, _) = entry.title_and_tags();
        let started = detect::representative(system, entry)
            .ok_or_else(|| anyhow::anyhow!("no ROM file to start"))
            .and_then(|rom| launch::start(system, &rom));
        let launch::Running { emulator, mut child, log, own_core } = match started {
            Ok(running) => running,
            Err(err) => {
                window.push_notification(
                    Notification::error(err.to_string()).title(format!("Couldn't start {title}")),
                    cx,
                );
                return;
            }
        };
        window.close_sheet(cx);
        self.running = Some(RunningGame { title: title.clone(), emulator: emulator.clone() });
        cx.notify();

        // Wait on a plain thread (a game can run for hours), and poll it.
        let exit = Arc::new(Mutex::new(None));
        let slot = exit.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            *slot.lock().unwrap() = Some(status);
        });
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let Some(status) = exit.lock().unwrap().take() else { continue };
            this.update_in(cx, |this, window, cx| {
                this.running = None;
                let failure = match status {
                    Ok(status) if status.success() => None,
                    Ok(status) => Some(match launch::log_tail(&log, 6) {
                        tail if tail.is_empty() => format!("{emulator} quit with {status}."),
                        tail => tail,
                    }),
                    Err(err) => Some(err.to_string()),
                };
                if let Some(mut detail) = failure {
                    if own_core.is_some_and(|id| this.can_go_back(id)) {
                        detail += &format!("\n\n{emulator} was updated recently. To use the previous build, open Downloaded in the emulator library.");
                    }
                    window.push_notification(
                        Notification::error(detail).title(format!("{title} stopped with an error")).autohide(false),
                        cx,
                    );
                } else if let Some(id) = own_core {
                    this.core_worked(id, cx);
                }
                cx.notify();
            })
            .ok();
            break;
        })
        .detach();
    }

    pub(super) fn confirm_delete(&mut self, entry: GameEntry, window: &mut Window, cx: &mut Context<Self>) {
        let meta = scraper::meta_for(&entry, &self.gamelist).cloned();
        let (title, _) = entry.title_and_tags();
        match library::uninstall_game(&entry) {
            Ok(n) => {
                let media = meta.map(|m| scraper::remove_media(self.selected, &m)).unwrap_or(0);
                let detail = if media > 0 {
                    format!("{n} file(s) and {media} artwork file(s) deleted")
                } else {
                    format!("{n} file(s) deleted")
                };
                window.push_notification(Notification::success(detail).title(format!("Removed {title}")), cx);
            }
            Err(err) => window.push_notification(
                Notification::error(err.to_string()).title(format!("Couldn't remove {title}")),
                cx,
            ),
        }
        window.close_sheet(cx);
        self.refresh(cx);
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Before any cover is drawn, once the window knows its real scale.
        super::scale::init_art(window, cx);
        // The arrow and letter keys only drive the window while it has focus
        // itself, not while the search field does.
        let context = if self.focus_handle.is_focused(window) {
            format!("{KEY_CONTEXT} {}", super::nav::KEY_CONTEXT)
        } else {
            KEY_CONTEXT.to_string()
        };
        let root = div()
            .key_context(context.as_str())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::focus_search))
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.hide_ring(cx)));
        let osk = self.render_osk(window, cx);
        Self::nav_actions(root, cx)
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .map(|root| {
                if self.big_picture.is_some() {
                    root.child(self.render_big_picture(window, cx))
                } else if self.browser.as_ref().is_some_and(|b| b.layout == super::browser::Layout::Full) {
                    root.child(self.render_full_browser(cx))
                } else {
                    root.child(self.render_sidebar(window.is_fullscreen(), cx)).child(self.render_main(window, cx))
                }
            })
            .children(osk)
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's `test` attribute would shadow the built-in one.
    use super::{opening_system, systems, GameEntry, Libraries, PathBuf};

    fn libraries(with_games: &[&str]) -> Libraries {
        let game = GameEntry { name: "Game".into(), files: vec![PathBuf::from("Game.bin")] };
        systems::SYSTEMS
            .iter()
            .map(|s| (s, if with_games.contains(&s.id) { vec![game.clone()] } else { Vec::new() }))
            .collect()
    }

    #[test]
    fn opens_on_the_first_system_with_games() {
        let libs = libraries(&["snes", "megadrive"]);
        assert_eq!(opening_system(&libs, &["arcade"], None).id, "megadrive");
    }

    #[test]
    fn opens_on_the_first_saved_system_when_none_have_games() {
        assert_eq!(opening_system(&libraries(&[]), &["snes", "gba"], None).id, "gba");
    }

    #[test]
    fn opens_on_the_first_system_when_nothing_is_listed() {
        assert_eq!(opening_system(&libraries(&[]), &[], None).id, systems::SYSTEMS[0].id);
    }

    #[test]
    fn opens_on_the_requested_system_only_if_listed() {
        let libs = libraries(&["snes"]);
        assert_eq!(opening_system(&libs, &["gba"], systems::by_id("gba")).id, "gba");
        assert_eq!(opening_system(&libs, &[], systems::by_id("gba")).id, "snes");
    }
}
