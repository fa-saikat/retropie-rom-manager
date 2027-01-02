//! The list of what ROM Manager downloaded (#91), opened from the emulator
//! library: each one's size and systems, its update if there is one, going
//! back to the build before, and removing it.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::AlertDialog;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

use super::details::{and_list, dialog_footer, Confirm, DIALOG_PADDING, DIALOG_WIDTH};
use super::install::Target;
use super::nav::{self, focus_button};
use super::root::RootView;
use super::scale::px;
use super::shape;
use crate::cores;
use crate::installs::{Folders, Kind};
use crate::library::format_size;
use crate::manage::{self, Download};

impl RootView {
    /// Read what's downloaded, and with `look` also ask libretro about
    /// updates, at most once a day.
    pub(super) fn load_downloads(&mut self, look: bool, cx: &mut Context<Self>) {
        // In place of an earlier one that's still going.
        self.downloads_task = cx.spawn(async move |this, cx| {
            for look in [false, true].into_iter().take(1 + look as usize) {
                let found = cx
                    .background_spawn(async move {
                        let folders = Folders::of_user().ok()?;
                        let all = manage::list(&folders, None);
                        if !look || !all.iter().any(|d| d.kind == Kind::Core) {
                            return Some(all);
                        }
                        Some(manage::list(&folders, cores::index(&folders).as_deref()))
                    })
                    .await;
                let shown = this.update(cx, |this, cx| {
                    this.downloads = found.unwrap_or_default();
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        });
    }

    /// The core `id` was updated, and the build before is still there.
    pub(super) fn can_go_back(&self, id: &str) -> bool {
        Folders::of_user().is_ok_and(|folders| manage::has_previous(&folders, id))
    }

    /// A game ran with the core `id`: its previous build can go.
    pub(super) fn core_worked(&mut self, id: &'static str, cx: &mut Context<Self>) {
        cx.background_spawn(async move {
            if let Err(err) = Folders::of_user().and_then(|folders| manage::worked(&folders, id)) {
                log::warn!("couldn't delete the previous {id}: {err:#}");
            }
        })
        .detach();
    }

    /// Skyscraper is at work, or something is being downloaded, so
    /// `download` can't change now. Says so.
    fn is_busy(&self, download: &Download, window: &mut Window, cx: &mut App) -> bool {
        let why = if let Some(job) = &self.download_job {
            format!("{} is still downloading.", job.target.name())
        } else if download.kind == Kind::Program && self.scrape.is_some() {
            "Skyscraper is still getting artwork.".into()
        } else if download.kind == Kind::Core && self.running.is_some() {
            "A game is running.".into()
        } else {
            return false;
        };
        window.push_notification(Notification::info("Try again when that's done.").title(why), cx);
        true
    }

    pub(super) fn open_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.downloads.is_empty() {
            show_downloads(self.downloads.clone(), window, cx);
        }
    }

    fn update_download(&mut self, download: &Download, window: &mut Window, cx: &mut Context<Self>) {
        let target = match download.core() {
            Some(core) => Target::Emulator(core),
            None => Target::Skyscraper,
        };
        if !self.is_busy(download, window, cx) {
            self.start_download(target, None, window, cx);
        }
    }

    /// Remove `download` or go back to its previous build, in the background.
    fn change_download(&mut self, download: Download, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(&download, window, cx) {
            return;
        }
        let name = download.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let folders = Folders::of_user()?;
                    match change {
                        Change::Remove => manage::remove(&folders, &download),
                        Change::GoBack => manage::go_back(&folders, &download.id),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                // Which systems can run, and whether Skyscraper is there.
                this.refresh(cx);
                this.load_downloads(true, cx);
                let note = match (result, change) {
                    (Ok(()), Change::Remove) => Notification::success(format!("Removed {name}")),
                    (Ok(()), Change::GoBack) => Notification::success(format!("{name} is back to its previous build")),
                    (Err(err), Change::Remove) => Notification::error(format!("{err:#}")).title(format!("Couldn't remove {name}")),
                    (Err(err), Change::GoBack) => Notification::error(format!("{err:#}")).title(format!("Couldn't change {name}")),
                };
                window.push_notification(note, cx);
            })
            .ok();
        })
        .detach();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Remove,
    GoBack,
}

/// What a row's buttons do.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Update,
    GoBack,
    Remove,
}

impl Action {
    fn all(download: &Download) -> Vec<Action> {
        let update = download.update.is_some().then_some(Action::Update);
        let go_back = download.previous.is_some().then_some(Action::GoBack);
        update.into_iter().chain(go_back).chain([Action::Remove]).collect()
    }

    fn button(self, id: SharedString) -> Button {
        let button = Button::new(id).xsmall();
        match self {
            Action::Update => button.primary().label("Update"),
            Action::GoBack => button.outline().label("Use previous"),
            Action::Remove => button.ghost().icon(Icon::new(IconName::Delete)).label("Remove"),
        }
    }
}

/// "SNES · from 2026-12-30 · 3.1 MB"
fn details(download: &Download) -> String {
    let version = match download.kind {
        Kind::Core => format!("from {}", download.version),
        Kind::Program => format!("version {}", download.version),
    };
    let systems = match download.systems.len() {
        0 => None,
        1..=3 => Some(download.systems.join(", ")),
        n => Some(format!("{} and {} more", download.systems[..2].join(", "), n - 2)),
    };
    systems.into_iter().chain([version, format_size(download.size)]).collect::<Vec<_>>().join(" · ")
}

/// A download and its buttons.
type Row = (Download, Vec<(Action, FocusHandle)>);

fn show_downloads(downloads: Vec<Download>, window: &mut Window, cx: &mut Context<RootView>) {
    let rows: Rc<Vec<Row>> = Rc::new(
        downloads
            .into_iter()
            .map(|d| {
                let actions = Action::all(&d).into_iter().map(|a| (a, cx.focus_handle())).collect();
                (d, actions)
            })
            .collect(),
    );
    let close = cx.focus_handle();
    let mut order: Vec<Vec<FocusHandle>> =
        rows.iter().map(|(_, actions)| actions.iter().map(|(_, h)| h.clone()).collect()).collect();
    let last = order.last().and_then(|row| row.last()).cloned();
    order.push(vec![close.clone()]);
    nav::focus_when_open(close.clone(), window);
    let this = cx.entity().downgrade();
    // Follows the keyboard, but not on every redraw, so a mouse can scroll.
    let (scroll, shown) = (ScrollHandle::new(), Rc::new(Cell::new(None)));
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        let focused = rows.iter().position(|(_, actions)| actions.iter().any(|(_, h)| h.is_focused(window)));
        if shown.replace(focused) != focused {
            if let Some(ix) = focused {
                scroll.scroll_to_item(ix);
            }
        }
        let list = rows.iter().enumerate().map(|(ix, (download, actions))| {
            let buttons = actions.iter().map(|(action, handle)| {
                let (this, download, action) = (this.clone(), download.clone(), *action);
                let id = SharedString::from(format!("download-{ix}-{}", action as u8));
                focus_button(
                    id.clone(),
                    handle,
                    action.button(format!("{id}-button").into()),
                    true,
                    move |window, cx| {
                        window.close_dialog(cx);
                        this.update(cx, |_, cx| confirm(action, download.clone(), window, cx)).ok();
                    },
                    window,
                    cx,
                )
            });
            h_flex()
                .gap_3()
                .px_3()
                .py_2()
                .when(ix > 0, |row| row.border_t_1().border_color(t.border))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().min_w_0().truncate().text_sm().font_semibold().child(download.name.clone()))
                                .when(download.update.is_some(), |row| {
                                    row.child(shape::small_tag(Tag::info()).child("Update available"))
                                }),
                        )
                        .child(div().truncate().text_xs().text_color(t.muted_foreground).child(details(download))),
                )
                .child(h_flex().flex_shrink_0().gap_1().children(buttons))
        });
        alert
            .width(px(DIALOG_WIDTH + 128.))
            .p(px(DIALOG_PADDING))
            .title("Downloaded")
            .description("What ROM Manager downloaded for you. Emulators from RetroPie or your system aren't listed.")
            .child(
                nav::group(v_flex(), order.clone(), None).child(
                    div()
                        .id("downloads")
                        .max_h(px(330.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .rounded(t.radius)
                        .border_1()
                        .border_color(t.border)
                        .children(list),
                ),
            )
            .footer(dialog_footer(
                vec![(
                    close.clone(),
                    focus_button("downloads-close", &close, Button::new("downloads-close-button").label("Close"), true, |window, cx| window.close_dialog(cx), window, cx)
                        .into_any_element(),
                )],
                last.clone(),
            ))
    });
}

/// What `action` means for the user, to read before it happens.
fn consequences(action: Action, download: &Download) -> String {
    let name = &download.name;
    match (action, download.kind) {
        (Action::Update, Kind::Core) => format!(
            "This replaces the build from {} with the newest one. Save states made with the old build may not load in the new one. Saves made inside a game usually do.{}",
            download.version,
            if download.previous.is_some() { "" } else { " The old build is kept until a game has run with the new one." },
        ),
        (Action::Update, Kind::Program) => format!(
            "This replaces version {} with version {}.",
            download.version,
            download.update.as_deref().unwrap_or_default()
        ),
        (Action::GoBack, _) => format!(
            "This puts back the build from {} in place of the one from {}. Save states made with the newer build may not load.",
            download.previous.as_deref().unwrap_or_default(),
            download.version,
        ),
        (Action::Remove, Kind::Core) => {
            let runs = match download.systems.as_slice() {
                [] => String::new(),
                [one] => format!("It runs {one} games. "),
                many => format!("It runs the games of {} systems: {}. ", many.len(), and_list(many)),
            };
            format!("{runs}Your games, BIOS files, saves and settings stay. You can download {name} again any time.")
        }
        (Action::Remove, Kind::Program) => {
            format!("New games won't get artwork without it. The artwork you have stays. You can download {name} again any time.")
        }
    }
}

fn confirm(action: Action, download: Download, window: &mut Window, cx: &mut Context<RootView>) {
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    let name = &download.name;
    let title = SharedString::from(match action {
        Action::Update => format!("Update {name}?"),
        Action::GoBack => format!("Use the previous {name}?"),
        Action::Remove => format!("Remove {name}?"),
    });
    let text = SharedString::from(consequences(action, &download));
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let (this, download) = (this.clone(), download.clone());
        let ok = Button::new("download-action-confirm");
        let ok = match action {
            Action::Update => ok.primary().label("Update"),
            Action::GoBack => ok.primary().label("Use previous"),
            Action::Remove => ok.danger().label("Remove"),
        };
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(title.clone())
            .description(text.clone())
            .footer(keys.footer(
                "Cancel",
                ok,
                move |window, cx| {
                    let download = download.clone();
                    this.update(cx, |view, cx| match action {
                        Action::Update => view.update_download(&download, window, cx),
                        Action::GoBack => view.change_download(download, Change::GoBack, window, cx),
                        Action::Remove => view.change_download(download, Change::Remove, window, cx),
                    })
                    .ok();
                },
                window,
                cx,
            ))
    });
}

#[cfg(test)]
mod tests {
    // Not `*`: GPUI has a `test` macro of its own.
    use super::{consequences, details, Action};
    use crate::installs::Kind;
    use crate::manage::Download;

    fn core(systems: &[&'static str]) -> Download {
        Download {
            kind: Kind::Core,
            id: "x".into(),
            name: "X".into(),
            version: "2026-12-30".into(),
            size: 2048,
            systems: systems.to_vec(),
            update: None,
            previous: None,
        }
    }

    #[test]
    fn says_which_systems_lose_their_emulator() {
        assert!(consequences(Action::Remove, &core(&["SNES"])).starts_with("It runs SNES games. Your games"));
        let many = core(&["A", "B", "C", "D"]);
        assert!(consequences(Action::Remove, &many).starts_with("It runs the games of 4 systems: A, B, C and D."));
        assert!(details(&many).starts_with("A, B and 2 more · from 2026-12-30"));
    }

    #[test]
    fn only_offers_what_can_be_done() {
        let mut item = core(&["SNES"]);
        assert!(Action::all(&item) == [Action::Remove]);
        (item.update, item.previous) = (Some("2027-01-30".into()), Some("2026-10-01".into()));
        assert!(Action::all(&item) == [Action::Update, Action::GoBack, Action::Remove]);
    }
}
