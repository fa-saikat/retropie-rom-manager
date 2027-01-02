//! Add BIOS and the BIOS list (#75): the actions, the dialog that asks
//! about files that aren't BIOS files or would replace one, and the list
//! of files the selected system's emulator uses.
//!
//! GPUI Kit re-runs a dialog's builder on every frame, so each dialog works
//! out its text once, before it opens, and shares it with the builder.

use std::fmt::Write;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::AlertDialog;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, Sizable, StyledExt, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::browser::Purpose;
use super::details::{and_list, destination_list, dialog_footer, list_row, Confirm, DIALOG_PADDING, DIALOG_WIDTH};
use super::library::plural;
use super::nav::{self, focus_button};
use super::root::RootView;
use super::scale::px;
use super::shape;
use crate::add_bios::{self, Existing, Fit, Item};
use crate::bios::{self, Need};
use crate::library::file_name;
use crate::launch;

impl RootView {
    /// Add BIOS: the file browser, for BIOS files.
    pub(super) fn pick_bios(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_browser(Purpose::Bios, window, cx);
    }

    /// Work out what each picked file is, then add them, asking first about
    /// any that aren't BIOS files or would replace a different file.
    pub(super) fn add_bios(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let system = self.selected;
        let roms = self.system_folder();
        cx.spawn_in(window, async move |this, cx| {
            let items = cx
                .background_spawn(async move {
                    let core = launch::cores_for(system).map(|(core, _)| core);
                    let bios_dir = launch::bios_dir(system);
                    add_bios::plan(&paths, system.id, core.as_deref(), &bios::Folders { bios: &bios_dir, roms: &roms })
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if items.iter().any(|i| i.found.is_none() || i.existing == Existing::Different) {
                    confirm_add_bios(this, items, window, cx);
                } else if !items.is_empty() {
                    this.install_bios(items, false, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Copy the recognised files into place. With `everything`, also files
    /// that aren't BIOS files (under their own names) and ones replacing a
    /// different file.
    pub(super) fn install_bios(&mut self, items: Vec<Item>, everything: bool, window: &mut Window, cx: &mut Context<Self>) {
        let system = self.selected;
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    items
                        .into_iter()
                        .filter(|i| everything || (i.found.is_some() && i.existing != Existing::Different))
                        .map(|item| {
                            let result = if item.existing == Existing::Same {
                                Ok(())
                            } else {
                                add_bios::install(&item, item.existing == Existing::Different)
                            };
                            (item, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.check_bios();
                let mut added = Vec::new();
                for (item, result) in &results {
                    match result {
                        Err(err) => window.push_notification(
                            Notification::error(err.to_string()).title(format!("Couldn't add {}", item.name)),
                            cx,
                        ),
                        Ok(()) if item.existing == Existing::Same => window.push_notification(
                            Notification::info(format!("{} is already there.", item.dest_name())),
                            cx,
                        ),
                        Ok(()) => added.push(item),
                    }
                }
                for item in added.iter().filter(|i| i.found.is_some_and(|f| f.fit == Fit::OtherRevision)) {
                    window.push_notification(
                        Notification::warning(format!(
                            "{} isn't a version known to work, so some games may not start.",
                            item.dest_name()
                        ))
                        .title("Different BIOS version"),
                        cx,
                    );
                }
                if !added.is_empty() {
                    let names: Vec<String> = added.iter().map(|i| i.dest_name()).collect();
                    let mut message = if names.len() > 3 {
                        format!("{} added.", plural(names.len(), "file"))
                    } else {
                        format!("{} added.", and_list(&names))
                    };
                    match this.bios.as_ref().filter(|_| this.selected.id == system.id) {
                        Some(report) if report.blocks() => {
                            let still: Vec<&str> =
                                report.missing.iter().filter(|r| r.need == Need::Required).map(|r| r.what).collect();
                            let _ = write!(message, " {} still needs {}.", system.display_name, and_list(&still));
                        }
                        Some(_) => {
                            let _ = write!(message, " {} is ready to play.", system.display_name);
                        }
                        None => {}
                    }
                    window.push_notification(Notification::success(message).title("BIOS added"), cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Delete a BIOS file the user chose to remove from the list.
    fn remove_bios(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = file_name(&path);
        match bios::remove(&path) {
            Ok(()) => window.push_notification(Notification::success(format!("{name} removed.")), cx),
            Err(err) => window.push_notification(Notification::error(err.to_string()).title(format!("Couldn't remove {name}")), cx),
        }
        self.check_bios();
        cx.notify();
    }

    /// The BIOS list: each file the selected system's emulator uses and
    /// whether it's there. The files are read and hashed in the background,
    /// then the list opens.
    pub(super) fn open_bios_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(emulator) = self.bios.as_ref().map(|r| r.emulator) else { return };
        let system = self.selected;
        let roms = self.system_folder();
        cx.spawn_in(window, async move |this, cx| {
            let (groups, bios_dir) = cx
                .background_spawn(async move {
                    let bios_dir = launch::bios_dir(system);
                    let groups = add_bios::statuses(system.id, emulator.core, &bios::Folders { bios: &bios_dir, roms: &roms });
                    (groups, bios_dir)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                // Still on the same system, and it still has files to list.
                if this.selected.id == system.id && !groups.is_empty() {
                    show_bios_list(system.display_name, emulator.name, groups, &bios_dir, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

/// One picked file, what it'll be called, and anything to know about it.
fn item_row(item: &Item, cx: &App) -> Div {
    let t = cx.theme();
    let tag = match (item.found, item.existing) {
        (None, _) => Some(Tag::warning().child("not a BIOS")),
        (Some(_), Existing::Same) => Some(Tag::secondary().child("already there")),
        (Some(_), Existing::Different) => Some(Tag::warning().child("replaces a file")),
        (Some(f), Existing::Nothing) if f.fit == Fit::OtherRevision => Some(Tag::warning().child("other version")),
        _ => None,
    };
    list_row(item.name.clone(), cx)
        .when(item.found.is_some(), |row| {
            row.child(Icon::new(IconName::ArrowRight).xsmall().text_color(t.muted_foreground)).child(
                div()
                    .flex_shrink_0()
                    .font_family(t.mono_font_family.clone())
                    .text_color(t.muted_foreground)
                    .child(item.dest_name()),
            )
        })
        .children(tag.map(shape::small_tag))
}

/// Some picked files aren't BIOS files, or would replace a different file
/// already there. List them all, and let the user add just the rest, or
/// everything.
fn confirm_add_bios(view: &mut RootView, items: Vec<Item>, window: &mut Window, cx: &mut Context<RootView>) {
    let system = view.selected;
    let unknown: Vec<&Item> = items.iter().filter(|i| i.found.is_none()).collect();
    let replaces = items.iter().filter(|i| i.found.is_some() && i.existing == Existing::Different).count();
    let new = items.iter().filter(|i| i.found.is_some() && i.existing == Existing::Nothing).count();
    let mut note = Vec::new();
    if !unknown.is_empty() {
        let one = unknown.len() == 1;
        let what = match unknown.as_slice() {
            [item] => format!("{} isn't a BIOS file", item.name),
            _ => format!("{} files aren't BIOS files", unknown.len()),
        };
        note.push(format!(
            "{what} that {}'s emulators use. Copy anyway puts {} in {} under {} own name.",
            system.display_name,
            if one { "it" } else { "them" },
            bios::tilde(&launch::bios_dir(system)),
            if one { "its" } else { "their" },
        ));
    }
    if replaces > 0 {
        let count = if replaces == 1 { "One".to_string() } else { replaces.to_string() };
        note.push(format!("{count} would replace a different file that's already there."));
    }
    let everything_label = match (!unknown.is_empty(), replaces > 0) {
        (true, false) => "Copy anyway",
        (false, true) => "Replace",
        _ => "Copy and replace",
    };
    let note = SharedString::from(note.join(" "));
    let title = SharedString::from(format!("Add BIOS for {}", system.display_name));
    let rest_label = SharedString::from(format!("Add {}", plural(new, "BIOS file")));
    let items = Rc::new(items);
    let this = cx.entity().downgrade();
    let (cancel, everything, rest) = (cx.focus_handle(), cx.focus_handle(), cx.focus_handle());
    // Adding the recognised files loses nothing, so start there if there are any.
    nav::focus_when_open(if new > 0 { rest.clone() } else { cancel.clone() }, window);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        // A button that installs the items, with or without the extras.
        let install = |id: &'static str, handle: &FocusHandle, button: Button, everything: bool| {
            let (this, items) = (this.clone(), items.clone());
            (
                handle.clone(),
                focus_button(
                    id,
                    handle,
                    button,
                    true,
                    move |window, cx| {
                        window.close_dialog(cx);
                        this.update(cx, |view, cx| view.install_bios(items.to_vec(), everything, window, cx)).ok();
                    },
                    window,
                    cx,
                )
                .into_any_element(),
            )
        };
        let mut buttons = vec![
            (
                cancel.clone(),
                focus_button("bios-cancel", &cancel, Button::new("bios-cancel-button").label("Cancel"), true, |window, cx| window.close_dialog(cx), window, cx)
                    .into_any_element(),
            ),
            install("bios-everything", &everything, Button::new("bios-everything-button").outline().label(everything_label), true),
        ];
        if new > 0 {
            buttons.push(install("bios-rest", &rest, Button::new("bios-rest-button").primary().label(rest_label.clone()), false));
        }
        alert
            .width(px(DIALOG_WIDTH + 64.))
            .p(px(DIALOG_PADDING))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_3()
                    .child(div().text_sm().text_color(t.muted_foreground).child(note.clone()))
                    .child(destination_list(items.iter().map(|i| item_row(i, cx)), cx)),
            )
            .footer(dialog_footer(buttons, None))
    });
}

/// A label and the tag style to show it in.
type Label = (&'static str, fn() -> Tag);

/// One file in the BIOS list, worked out before the list opens.
struct ListFile {
    path: &'static str,
    region: Option<&'static str>,
    status: Label,
    /// Where it is, and its Remove button's focus, if it's there.
    remove: Option<(PathBuf, FocusHandle)>,
}

/// One requirement in the BIOS list: what it is, how much it's needed,
/// where it goes, and its files.
struct ListGroup {
    what: &'static str,
    need: Label,
    any: bool,
    goes_in: SharedString,
    files: Vec<ListFile>,
}

fn show_bios_list(
    system: &'static str,
    emulator: &'static str,
    statuses: Vec<(&'static bios::Requirement, Vec<add_bios::FileStatus>)>,
    bios_dir: &std::path::Path,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let missing_needed =
        statuses.iter().any(|(r, files)| r.need != Need::Optional && files.iter().all(|f| f.found.is_none()));
    let groups: Vec<ListGroup> = statuses
        .into_iter()
        .map(|(requirement, files)| ListGroup {
            what: requirement.what,
            need: match requirement.need {
                Need::Required => ("Required", Tag::warning),
                Need::Recommended => ("Recommended", Tag::info),
                Need::Optional => ("Optional", Tag::secondary),
            },
            any: files.len() > 1,
            goes_in: format!("Goes in {}", requirement.places[0].describe(bios_dir)).into(),
            files: files
                .into_iter()
                .map(|f| ListFile {
                    path: f.file.path,
                    region: f.file.region,
                    status: match &f.found {
                        None => ("Missing", Tag::secondary),
                        Some((_, Fit::OtherRevision)) => ("Other version", Tag::warning),
                        Some((_, Fit::Good)) => ("Found", Tag::success),
                    },
                    remove: f.found.map(|(at, _)| (at, cx.focus_handle())),
                })
                .collect(),
        })
        .collect();
    let removes: Vec<FocusHandle> =
        groups.iter().flat_map(|g| &g.files).filter_map(|f| f.remove.as_ref().map(|(_, h)| h.clone())).collect();
    let (close, add) = (cx.focus_handle(), cx.focus_handle());
    // The body's rows, then the footer, so Down from the last Remove reaches it.
    let mut order: Vec<Vec<FocusHandle>> = removes.iter().map(|h| vec![h.clone()]).collect();
    order.push(vec![close.clone(), add.clone()]);
    let last_remove = removes.last().cloned();
    let groups = Rc::new(groups);
    let title = SharedString::from(format!("BIOS files for {system}"));
    let description = SharedString::from(format!("What {emulator} uses, and whether it's there."));
    nav::focus_when_open(if missing_needed { add.clone() } else { close.clone() }, window);
    let this = cx.entity().downgrade();
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        let sections = groups.iter().map(|group| {
            let rows = group.files.iter().map(|file| {
                let remove = file.remove.as_ref().map(|(path, handle)| {
                    let (this, path, name) = (this.clone(), path.clone(), file.path);
                    focus_button(
                        SharedString::from(format!("bios-remove-{name}")),
                        handle,
                        Button::new(SharedString::from(format!("bios-remove-button-{name}")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Delete))
                            .label("Remove"),
                        true,
                        move |window, cx| {
                            window.close_dialog(cx);
                            let path = path.clone();
                            this.update(cx, |_, cx| confirm_remove_bios(name, path, window, cx)).ok();
                        },
                        window,
                        cx,
                    )
                });
                list_row(file.path, cx)
                    .when_some(file.region, |row, region| row.child(div().text_color(t.muted_foreground).child(region)))
                    .child(shape::small_tag((file.status.1)().child(file.status.0)))
                    .children(remove)
            });
            v_flex()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(div().font_semibold().child(group.what))
                        .child(shape::small_tag((group.need.1)().child(group.need.0)))
                        .when(group.any, |row| {
                            row.child(div().text_xs().text_color(t.muted_foreground).child("Any one is enough"))
                        }),
                )
                .child(div().min_w_0().truncate().text_xs().text_color(t.muted_foreground).child(group.goes_in.clone()))
                .child(destination_list(rows, cx))
        });
        let add_this = this.clone();
        alert
            .width(px(DIALOG_WIDTH + 96.))
            .p(px(DIALOG_PADDING))
            .title(title.clone())
            .description(description.clone())
            .child(nav::group(v_flex().gap_4(), order.clone(), None).children(sections))
            .footer(dialog_footer(
                vec![
                    (
                        close.clone(),
                        focus_button("bios-close", &close, Button::new("bios-close-button").label("Close"), true, |window, cx| window.close_dialog(cx), window, cx)
                            .into_any_element(),
                    ),
                    (
                        add.clone(),
                        focus_button(
                            "bios-add",
                            &add,
                            Button::new("bios-add-button").primary().icon(Icon::new(IconName::Plus)).label("Add BIOS"),
                            true,
                            move |window, cx| {
                                window.close_dialog(cx);
                                add_this.update(cx, |view, cx| view.pick_bios(window, cx)).ok();
                            },
                            window,
                            cx,
                        )
                        .into_any_element(),
                    ),
                ],
                last_remove.clone(),
            ))
    });
}

/// Removing a BIOS file asks first, with Cancel focused, then goes back to
/// the list.
fn confirm_remove_bios(name: &'static str, path: PathBuf, window: &mut Window, cx: &mut Context<RootView>) {
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    // For a link, the file in RetroPie's folder that it leads to.
    let file = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let description = SharedString::from(format!("{} will be deleted. You can add it again with Add BIOS.", bios::tilde(&file)));
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let (this, path) = (this.clone(), path.clone());
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(format!("Remove {name}?"))
            .description(description.clone())
            .footer(keys.footer(
                "Cancel",
                Button::new("bios-remove-confirm").danger().label("Remove"),
                move |window, cx| {
                    this.update(cx, |view, cx| {
                        view.remove_bios(path.clone(), window, cx);
                        view.open_bios_list(window, cx);
                    })
                    .ok();
                },
                window,
                cx,
            ))
    });
}
