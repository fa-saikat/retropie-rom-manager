//! Getting the emulator a system needs, from inside the app (#97): the
//! offer on the system page and on Play, the download's progress row, and
//! starting the game once it's done. Skyscraper downloads the same way (#95).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::AlertDialog;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::details::{Confirm, DIALOG_PADDING, DIALOG_WIDTH};
use super::nav::{self, HeaderItem};
use super::root::RootView;
use super::scale::px;
use crate::config;
use crate::cores;
use crate::download::Error;
use crate::emulators::Core;
use crate::installs::Folders;
use crate::library::{format_size, GameEntry};
use crate::skyscraper_setup;
use crate::systems::SystemDef;
use crate::theme;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Emulator(&'static Core),
    Skyscraper,
}

impl Target {
    pub(super) fn name(self) -> &'static str {
        match self {
            Target::Emulator(core) => core.name,
            Target::Skyscraper => "Skyscraper",
        }
    }

    fn server(self) -> &'static str {
        match self {
            Target::Emulator(_) => "libretro's server",
            Target::Skyscraper => "GitHub",
        }
    }
}

/// An emulator or Skyscraper being downloaded. There's one at a time.
pub struct DownloadJob {
    pub(super) target: Target,
    /// Bytes so far, and the total if the server said.
    progress: Arc<Mutex<(u64, Option<u64>)>>,
    cancel: Arc<AtomicBool>,
    /// The game to start once it's installed.
    then: Option<(&'static SystemDef, GameEntry)>,
    /// It replaces an older one.
    update: bool,
}

impl DownloadJob {
    /// None until the size is known.
    pub(super) fn percent(&self) -> Option<u32> {
        percent(*self.progress.lock().unwrap())
    }
}

fn percent((done, total): (u64, Option<u64>)) -> Option<u32> {
    let total = total.filter(|total| *total > 0)?;
    Some((done * 100 / total).min(100) as u32)
}

/// What the licence means for the user, in a sentence.
pub(super) fn terms(core: &Core) -> String {
    if core.non_commercial {
        format!("It's free for personal use, but can't be sold ({}).", core.licence)
    } else {
        format!("It's free software ({}).", core.licence)
    }
}

impl RootView {
    /// The emulator the selected system needs, if that's all that's missing.
    /// Without RetroArch it couldn't run a game, so that comes first.
    pub(super) fn needed_core(&self) -> Option<&'static Core> {
        self.missing.as_ref().filter(|m| !m.retroarch)?.core
    }

    /// The emulator the selected system needs is the one being downloaded.
    pub(super) fn downloading_needed(&self) -> Option<&DownloadJob> {
        let needed = self.needed_core()?;
        self.download_job.as_ref().filter(|job| matches!(job.target, Target::Emulator(core) if core.id == needed.id))
    }

    pub(super) fn downloading_skyscraper(&self) -> bool {
        self.download_job.as_ref().is_some_and(|job| matches!(job.target, Target::Skyscraper))
    }

    /// Nothing can run the selected system's games: say what's missing, or
    /// offer to download it. `then` starts once it's installed.
    pub(super) fn offer_emulator(&mut self, then: Option<GameEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(missing) = self.missing.clone() else { return };
        let Some(core) = self.needed_core() else {
            window.push_notification(
                Notification::warning(missing.to_string()).title("RetroArch isn't installed").autohide(false),
                cx,
            );
            return;
        };
        let system = self.selected;
        let same = self.downloading_needed().is_some();
        if let Some(job) = &mut self.download_job {
            let text = match &then {
                Some(entry) if same => format!("{} starts when it's done.", entry.title_and_tags().0),
                _ if same => "You can keep using the app meanwhile.".to_string(),
                _ => format!("{} can be downloaded after that.", core.name),
            };
            if let Some(entry) = then.filter(|_| same) {
                job.then = Some((system, entry));
            }
            let title = format!("{} is still downloading", job.target.name());
            window.push_notification(Notification::info(text).title(title), cx);
            return;
        }
        confirm_download(system, core, then, window, cx);
    }

    /// Download Skyscraper, then scrape whatever still lacks art.
    pub(super) fn download_skyscraper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = &self.download_job {
            let note = match job.target {
                Target::Skyscraper => Notification::info("You can keep using the app meanwhile."),
                Target::Emulator(_) => Notification::info("Skyscraper can be downloaded after that."),
            };
            window.push_notification(note.title(format!("{} is still downloading", job.target.name())), cx);
            return;
        }
        self.start_download(Target::Skyscraper, None, window, cx);
    }

    /// Download and install `target` in the background.
    pub(super) fn start_download(
        &mut self,
        target: Target,
        then: Option<(&'static SystemDef, GameEntry)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.download_job.is_some() {
            return;
        }
        let update = self.downloads.iter().any(|d| d.name == target.name());
        let progress = Arc::new(Mutex::new((0, None)));
        let cancel = Arc::new(AtomicBool::new(false));
        self.download_job = Some(DownloadJob { target, progress: progress.clone(), cancel: cancel.clone(), then, update });
        // A game's details would cover the progress row and its Cancel.
        window.close_sheet(cx);
        self.poll_download(cx);
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let folders = Folders::of_user().map_err(|err| Error::Other(err.to_string()))?;
                    let on_progress = |done, total| *progress.lock().unwrap() = (done, total);
                    match target {
                        Target::Emulator(core) => {
                            cores::install(core, &folders, &config::bios_dir(), &cancel, &on_progress).map(drop)
                        }
                        Target::Skyscraper => skyscraper_setup::download(&folders, &cancel, &on_progress),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| this.download_done(result, window, cx)).ok();
        })
        .detach();
    }

    fn download_done(&mut self, result: Result<(), Error>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.download_job.take() else { return };
        self.check_emulators();
        self.load_downloads(false, cx);
        cx.notify();
        match result {
            Ok(()) if job.update => {
                self.refresh(cx);
                window.push_notification(Notification::success(format!("Updated {}", job.target.name())), cx);
            }
            Ok(()) if matches!(job.target, Target::Skyscraper) => self.skyscraper_ready(window, cx),
            Ok(()) => {
                // Only if the user is still there, waiting for it.
                let game = job.then.filter(|(system, _)| {
                    system.id == self.selected.id && self.missing.is_none() && self.running.is_none() && !self.quit_open
                });
                match game {
                    Some((_, entry)) => self.run_game(&entry, window, cx),
                    // Not that its games can be played: they may need a BIOS file.
                    None => window.push_notification(Notification::success(format!("Installed {}", job.target.name())), cx),
                }
            }
            Err(Error::Cancelled) => {}
            Err(err) => window.push_notification(
                Notification::error(err.to_string()).title(format!("Couldn't {} {}", if job.update { "update" } else { "install" }, job.target.name())).autohide(false),
                cx,
            ),
        }
    }

    pub(super) fn cancel_download(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.download_job {
            job.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// Redraw during a download, when its row would change.
    fn poll_download(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut last = None;
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let running = this.update(cx, |this, cx| {
                    let Some(job) = &this.download_job else { return false };
                    let now = *job.progress.lock().unwrap();
                    if last != Some(now) {
                        last = Some(now);
                        cx.notify();
                    }
                    true
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The download's row: a bar, how far it is, and Cancel.
    pub(super) fn render_download(&self, fullscreen: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.download_job.as_ref()?;
        let tone = theme::accent(self.selected.accent);
        let (done, total) = *job.progress.lock().unwrap();
        let percent = percent((done, total));
        let what = match percent {
            Some(100) => "Installing".to_string(),
            Some(_) => format!("From {}", job.target.server()),
            None => format!("Contacting {}", job.target.server()),
        };
        let amount = match (total, percent) {
            (Some(total), Some(percent)) => format!("{} of {} · {percent}%", format_size(done), format_size(total)),
            _ if done > 0 => format_size(done),
            _ => String::new(),
        };
        let body = v_flex()
            .gap_1p5()
            .pt_1p5()
            .child(
                Progress::new("emulator-progress")
                    .color(tone)
                    .value(percent.unwrap_or(0) as f32)
                    .loading(percent.is_none())
                    .map(|bar| if fullscreen { bar.large() } else { bar.small() }),
            )
            .child(
                h_flex()
                    .gap_4()
                    .justify_between()
                    .child(div().min_w_0().truncate().child(what))
                    .child(div().flex_shrink_0().child(amount)),
            );
        let cancel = Button::new("cancel-download")
            .outline()
            .small()
            .label("Cancel")
            .on_click(cx.listener(|this, _, _, cx| this.cancel_download(cx)));
        let t = cx.theme();
        let focused = self.focused_header(fullscreen) == Some(HeaderItem::CancelDownload);
        let cancel = nav::ringed(cancel, focused, t.radius, t.ring).into_any_element();
        let lead = format!("Downloading {}", job.target.name());
        Some(Self::notice_row_sized(tone, IconName::Download, lead, body, Some(cancel), fullscreen, cx))
    }

    /// Nothing can run the selected system's games. None while the emulator
    /// is downloading, which has a row of its own.
    pub(super) fn render_missing(&self, button: impl FnOnce(Button) -> Option<AnyElement>, cx: &App) -> Option<AnyElement> {
        let missing = self.missing.as_ref().filter(|_| self.downloading_needed().is_none())?;
        let (lead, body, action) = match self.needed_core() {
            Some(core) => (
                format!("{} needs the {} emulator", missing.system, core.name),
                format!("Download it from libretro to play these games. {}", terms(core)),
                button(Self::get_emulator_button()),
            ),
            None => (
                format!("{} needs RetroArch", missing.system),
                "RetroArch runs the emulators and isn't installed. Install the \"retroarch\" package, then come back here.".into(),
                None,
            ),
        };
        Some(Self::notice_row(cx.theme().warning, Icon::new(IconName::Gamepad2), lead, body, action, cx))
    }

    fn get_emulator_button() -> Button {
        Button::new("get-emulator").primary().small().icon(Icon::new(IconName::Download)).label("Download")
    }
}

/// Show what would be downloaded, its licence and its size, before any of it
/// is. Looking up the size takes a moment, so it's filled in after opening.
fn confirm_download(
    system: &'static SystemDef,
    core: &'static Core,
    then: Option<GameEntry>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let size = Arc::new(Mutex::new(SharedString::from("Checking the download size…")));
    let found = size.clone();
    cx.spawn_in(window, async move |_, cx| {
        let result = cx.background_spawn(async move { cores::find(core, &config::bios_dir(), &AtomicBool::new(false)) }).await;
        *found.lock().unwrap() = match result {
            Ok(available) => match available.size {
                Some(size) => format!("Download size: {}, from libretro's server.", format_size(size)).into(),
                None => "From libretro's server.".into(),
            },
            Err(err) => err.to_string().into(),
        };
        cx.update(|window, _| window.refresh()).ok();
    })
    .detach();

    let this = cx.entity().downgrade();
    let title = SharedString::from(format!("Download {}?", core.name));
    let why = SharedString::from(match &then {
        Some(entry) => format!(
            "{} needs the {} emulator, which isn't installed. The game starts when the download is done.",
            entry.title_and_tags().0,
            core.name
        ),
        None => format!("{} games need the {} emulator, which isn't installed.", system.display_name, core.name),
    });
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        let (this, then) = (this.clone(), then.clone());
        // A browser would open behind a fullscreen app, so there the address
        // is only shown.
        let licence = if window.is_fullscreen() {
            div().text_xs().child(core.licence_url).into_any_element()
        } else {
            h_flex()
                .child(
                    Button::new("read-licence")
                        .link()
                        .small()
                        .tab_stop(false)
                        .label("Read the licence")
                        .on_click(|_, _, cx| cx.open_url(core.licence_url)),
                )
                .into_any_element()
        };
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(t.muted_foreground)
                    .child(why.clone())
                    .child(terms(core))
                    .child(licence)
                    .child(size.lock().unwrap().clone()),
            )
            .footer(keys.footer(
                "Not now",
                Button::new("download-confirm").primary().label("Download"),
                move |window, cx| {
                    this.update(cx, |view, cx| {
                        view.start_download(Target::Emulator(core), then.clone().map(|entry| (system, entry)), window, cx)
                    }).ok();
                },
                window,
                cx,
            ))
    });
}

/// Big Picture's way to cancel: pressing its Play button during a download.
pub(super) fn confirm_stop_download(name: &'static str, window: &mut Window, cx: &mut Context<RootView>) {
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let this = this.clone();
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(format!("Stop downloading {name}?"))
            .description("What's already here is kept, so the next try continues from there.")
            .footer(keys.footer(
                "Keep downloading",
                Button::new("stop-confirm").danger().label("Stop"),
                move |_, cx| {
                    this.update(cx, |view, cx| view.cancel_download(cx)).ok();
                },
                window,
                cx,
            ))
    });
}

#[cfg(test)]
mod tests {
    // Not `*`: GPUI has a `test` macro of its own.
    use super::{percent, terms};
    use crate::emulators;

    #[test]
    fn percent_never_passes_100() {
        assert_eq!(percent((0, None)), None);
        assert_eq!(percent((5, Some(0))), None);
        assert_eq!(percent((1, Some(3))), Some(33));
        assert_eq!(percent((9, Some(3))), Some(100));
    }

    #[test]
    fn says_what_a_licence_allows() {
        assert_eq!(
            terms(emulators::core("snes9x").unwrap()),
            "It's free for personal use, but can't be sold (Snes9x licence)."
        );
        assert_eq!(terms(emulators::core("mgba").unwrap()), "It's free software (MPL-2.0).");
    }
}
