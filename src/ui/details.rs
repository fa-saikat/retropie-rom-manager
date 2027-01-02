//! Game details sheet, the delete / wrong-system confirmations, the
//! remove emulator dialog and the About dialog.
//!
//! GPUI Kit re-runs a sheet/dialog builder on every render, so each one
//! works from a snapshot taken when it opens and talks back to `RootView`
//! through a weak handle.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::dialog::AlertDialog;
use gpui_kit::component::rating::Rating;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, Sizable, WindowExt, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;

use super::nav::{self, focus_button};
use super::root::RootView;
use super::scale::{self, px};
use super::shape;
use super::sidebar::system_glyph;
use crate::bios::tilde;
use crate::covers;
use crate::detect;
use crate::library::{format_size, self, file_name, GameEntry};
use crate::scraper::{self, GameMeta, MediaState, ScrapeStatus};
use crate::skyscraper_setup;
use crate::systems::SystemDef;

// GPUI Kit's dialog width and padding are fixed pixels. Restating them in
// our scaled `px` makes dialogs grow with the rest of the UI.
pub(super) const DIALOG_WIDTH: f32 = 448.;
pub(super) const DIALOG_PADDING: f32 = 16.;

/// Owned copy of everything the sheet shows.
/// The folder `entry` is in, for messages.
fn shown_folder(entry: &GameEntry) -> String {
    entry.folder().map(tilde).unwrap_or_default()
}

#[derive(Clone)]
struct Snapshot {
    entry: GameEntry,
    system: &'static SystemDef,
    meta: Option<GameMeta>,
    no_match: bool,
    sizes: Vec<u64>,
    media: Vec<scraper::MediaSlot>,
    scrape_source: String,
    can_scrape: bool,
    /// The system this game's contents say it's really for.
    misplaced: Option<&'static SystemDef>,
    /// ...and it isn't in the sidebar yet, so moving adds it.
    move_adds: bool,
    /// Name of the emulator Play would download first, if it's missing.
    needs: Option<&'static str>,
    /// Another game is already running.
    running: bool,
}

pub(super) fn open_details(view: &mut RootView, entry: &GameEntry, window: &mut Window, cx: &mut Context<RootView>) {
    let status = view.status_of(entry);
    let meta = match status {
        ScrapeStatus::Scraped(m) => Some(m.clone()),
        _ => None,
    };
    let snapshot = Snapshot {
        entry: entry.clone(),
        system: view.selected,
        media: meta.as_ref().map(|m| scraper::media_slots(m, &view.settings)).unwrap_or_default(),
        meta,
        no_match: status == ScrapeStatus::NoMatch,
        sizes: entry.file_sizes(),
        scrape_source: view.settings.scrape_source.clone(),
        can_scrape: view.skyscraper_installed && view.scrape.is_none(),
        // The background audit may not have reached this game yet; one
        // file is cheap enough to check here.
        misplaced: view.misplaced_as(entry).or_else(|| {
            let file = detect::representative(view.selected, entry)?;
            detect::detect(&file).filter(|found| found.id != view.selected.id)
        }),
        move_adds: false,
        needs: view.needed_core().map(|core| core.name),
        running: view.running.is_some(),
    };
    let snapshot = Snapshot { move_adds: snapshot.misplaced.is_some_and(|to| !view.is_enabled(to)), ..snapshot };
    let this = cx.entity().downgrade();
    let keys = SheetKeys::new(cx);
    // Play (or Move) when it can be pressed, else the first button that can.
    let first = if snapshot.misplaced.is_some() || !snapshot.running {
        &keys.main
    } else if snapshot.misplaced.is_none() && snapshot.can_scrape {
        &keys.scrape
    } else {
        &keys.delete
    };
    nav::focus_when_open(first.clone(), window);
    window.open_sheet(cx, move |sheet, window, cx| {
        sheet
            .size(px(440.))
            .child(render_body(&snapshot, cx))
            .footer(render_footer(&snapshot, &keys, this.clone(), window, cx))
    });
}

/// Focus handles for the sheet's buttons.
#[derive(Clone)]
struct SheetKeys {
    folder: FocusHandle,
    scrape: FocusHandle,
    delete: FocusHandle,
    /// Play, or Move for a game in the wrong system.
    main: FocusHandle,
}

impl SheetKeys {
    fn new(cx: &mut App) -> Self {
        Self { folder: cx.focus_handle(), scrape: cx.focus_handle(), delete: cx.focus_handle(), main: cx.focus_handle() }
    }
}

fn section(label: &'static str, aside: Option<String>, body: impl IntoElement, cx: &App) -> impl IntoElement {
    let t = cx.theme();
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .text_xs()
                .child(div().font_semibold().text_color(t.muted_foreground).child(label))
                .children(aside.map(|a| div().text_color(t.muted_foreground.opacity(0.8)).child(a))),
        )
        .child(body)
}

fn render_body(s: &Snapshot, cx: &App) -> impl IntoElement {
    let t = cx.theme();
    let (title, tags) = s.entry.title_and_tags();
    let meta = s.meta.as_ref();
    let screenshot = meta.and_then(GameMeta::screenshot_art);
    let cover = meta.and_then(GameMeta::cover_art);
    let has_banner = screenshot.is_some();

    let banner = screenshot.map(|path| {
        div()
            .h(px(180.))
            .rounded(t.radius_lg)
            .overflow_hidden()
            .bg(t.muted)
            .child(img(covers::sized(path, scale::large_art())).size_full().object_fit(ObjectFit::Cover))
    });

    let box_art = div()
        .w(px(96.))
        .h(px(128.))
        .flex_shrink_0()
        .rounded(t.radius)
        .overflow_hidden()
        .border_3()
        .border_color(t.background)
        .bg(t.muted)
        .shadow_md()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(30.))
        .font_bold()
        .text_color(t.muted_foreground)
        .map(|b| match cover {
            Some(path) => b.child(img(covers::sized(path, scale::small_art())).size_full().object_fit(ObjectFit::Cover)),
            None => b.child(s.entry.monogram()),
        });

    let byline = match meta {
        Some(m) => [m.developer.clone(), m.year.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · "),
        None if s.no_match => "No match on ScreenScraper".into(),
        None => "Not scraped yet".into(),
    };

    let head = h_flex()
        .gap_4()
        .items_end()
        .when(has_banner, |h| h.mt(px(-56.)).pl_3())
        .child(box_art)
        .child(
            v_flex()
                .min_w_0()
                .pb_1()
                .gap_1()
                .child(div().text_xl().font_semibold().line_height(relative(1.2)).child(title))
                .child(div().text_sm().text_color(t.muted_foreground).child(byline))
                .child(h_flex().gap_1().children(tags.into_iter().map(|tag| shape::small_tag(Tag::secondary()).child(tag)))),
        );

    let misplaced = s.misplaced.map(|other| {
        gpui_kit::component::alert::Alert::warning(
            "misplaced",
            format!(
                "It's in {}, so it starts with the {} emulator and won't run. Move it to {}{}, or delete it.",
                shown_folder(&s.entry),
                s.system.display_name,
                other.display_name,
                if s.move_adds { " (it'll be added to your list)" } else { "" },
            ),
        )
        .title(format!("This looks like a {} game", other.display_name))
    });

    let about = match meta {
        Some(m) => {
            let desc = match &m.desc {
                Some(d) => div().text_sm().line_height(relative(1.6)).text_color(t.muted_foreground).child(d.clone()),
                None => div().text_sm().italic().text_color(t.muted_foreground).child("No description in gamelist.xml."),
            };
            let mut details = DescriptionList::new().columns(1).label_width(px(96.)).bordered(false);
            for (label, value) in [
                ("Released", m.year.clone()),
                ("Developer", m.developer.clone()),
                ("Publisher", m.publisher.clone()),
                ("Genre", m.genre.clone()),
                ("Players", m.players.clone().map(|p| p.replace('-', "–"))),
            ] {
                if let Some(value) = value {
                    details = details.item(label, value, 1);
                }
            }
            if let Some(rating) = m.rating {
                details = details.item(
                    "Rating",
                    h_flex()
                        .gap_2()
                        .child(
                            Rating::new("detail-rating")
                                .value((rating * 5.0).round() as usize)
                                .small()
                                .disabled(true),
                        )
                        .child(div().text_color(t.muted_foreground).child(format!("{:.1} / 5", rating * 5.0)))
                        .into_any_element(),
                    1,
                );
            }
            v_flex()
                .gap_5()
                .child(desc)
                .child(section("Details", Some(pretty_source(&s.scrape_source)), details, cx))
                .child(section(
                    "Media",
                    Some(format!(
                        "{} of {} saved",
                        s.media.iter().filter(|m| matches!(m.state, MediaState::Saved(_))).count(),
                        s.media.len()
                    )),
                    render_media(s, cx),
                    cx,
                ))
                .into_any_element()
        }
        None => {
            let (heading, body) = if s.no_match {
                ("No match on ScreenScraper.", "Renaming the file to its No-Intro/Redump name usually fixes this.")
            } else {
                ("No artwork yet.", "Scrape to fetch box art, screenshots and a description.")
            };
            gpui_kit::component::alert::Alert::info("no-meta", body)
                .title(heading)
                .into_any_element()
        }
    };

    let total: u64 = s.sizes.iter().sum();
    let files = v_flex()
        .rounded(t.radius)
        .border_1()
        .border_color(t.border)
        .overflow_hidden()
        .text_xs()
        .children(s.entry.files.iter().zip(&s.sizes).map(|(file, size)| {
            h_flex()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .border_b_1()
                .border_color(t.border)
                .child(Icon::new(IconName::File).xsmall().text_color(t.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font_family.clone())
                        .child(file.file_name().unwrap_or_default().to_string_lossy().to_string()),
                )
                .child(div().text_color(t.muted_foreground).child(library::format_size(*size)))
        }))
        .child(
            h_flex()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .bg(t.muted.opacity(0.5))
                .text_color(t.muted_foreground)
                .child(Icon::new(IconName::Folder).xsmall())
                .child(
                    div()
                        .font_family(t.mono_font_family.clone())
                        .child(format!("{}/", shown_folder(&s.entry))),
                ),
        );

    v_flex()
        .gap_5()
        .pb_4()
        .children(banner)
        .child(head)
        .children(misplaced)
        .child(about)
        .child(section(
            "Files",
            Some(format!(
                "{} {} · {}",
                s.entry.files.len(),
                if s.entry.files.len() == 1 { "file" } else { "files" },
                library::format_size(total)
            )),
            files,
            cx,
        ))
}

fn pretty_source(source: &str) -> String {
    match source {
        "screenscraper" => "ScreenScraper".into(),
        "thegamesdb" => "TheGamesDB".into(),
        "arcadedb" => "ArcadeDB".into(),
        "mobygames" => "MobyGames".into(),
        other => other.to_string(),
    }
}

/// One tile per media type: the image if Skyscraper saved it, otherwise a
/// dashed box saying whether it's switched off or just wasn't found.
fn render_media(s: &Snapshot, cx: &App) -> impl IntoElement {
    let t = cx.theme();
    h_flex().gap_2().items_start().children(s.media.iter().map(|slot| {
        let (tile, note) = match &slot.state {
            MediaState::Saved(path) => (
                div()
                    .rounded(t.radius)
                    .overflow_hidden()
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted)
                    .child(img(covers::sized(path, scale::small_art())).size_full().object_fit(ObjectFit::Cover)),
                "Saved",
            ),
            other => (
                div()
                    .rounded(t.radius)
                    .border_1()
                    .border_dashed()
                    .border_color(t.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(if slot.label == "Video" { IconName::VideoOff } else { IconName::ImageOff })
                            .small()
                            .text_color(t.muted_foreground),
                    ),
                if *other == MediaState::Disabled { "Off in skyscraper.cfg" } else { "Not found" },
            ),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(tile.h(px(64.)).w_full())
            .child(div().text_xs().child(slot.label))
            .child(div().text_xs().text_color(t.muted_foreground).line_height(relative(1.2)).child(note))
    }))
}

/// No folder button in fullscreen: the file manager would open behind the app.
/// The arrow keys move between the buttons, and P, S and X work here as they
/// do on a card.
fn render_footer(s: &Snapshot, keys: &SheetKeys, this: WeakEntity<RootView>, window: &Window, cx: &App) -> impl IntoElement {
    let fullscreen = window.is_fullscreen();
    let folder = s.entry.folder().map_or_else(|| library::roms_root().join(s.system.folder), |f| f.to_path_buf());
    let play_tooltip = match s.needs {
        _ if s.running => "Another game is running".to_string(),
        Some(emulator) => format!("Asks to download the {emulator} emulator first"),
        None => "Start the game".to_string(),
    };
    let can_play = !s.running;

    let play = {
        let (this, entry) = (this.clone(), s.entry.clone());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            this.update(cx, |view, cx| view.run_game(&entry, window, cx)).ok();
        })
    };
    let scrape = {
        let (this, entry) = (this.clone(), s.entry.clone());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            window.close_sheet(cx);
            this.update(cx, |view, cx| view.scrape_key(&entry, window, cx)).ok();
        })
    };
    let delete = {
        let (this, entry) = (this.clone(), s.entry.clone());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            this.update(cx, |_, cx| confirm_delete_dialog(entry.clone(), window, cx)).ok();
        })
    };

    // The buttons the arrow keys stop at: the ones that can be pressed.
    let mut order = Vec::new();
    if !fullscreen {
        order.push(keys.folder.clone());
    }
    // Scraping as the wrong system would only fetch the wrong game.
    if s.misplaced.is_none() && s.can_scrape {
        order.push(keys.scrape.clone());
    }
    order.push(keys.delete.clone());
    if s.misplaced.is_some() || can_play {
        order.push(keys.main.clone());
    }

    let (p, sc, x) = (play.clone(), scrape.clone(), delete.clone());
    let (play_ok, scrape_ok) = (can_play && s.misplaced.is_none(), s.can_scrape && s.misplaced.is_none());
    let keys_wrap = div()
        .w_full()
        .key_context(nav::SHEET_CONTEXT)
        .on_action(move |_: &nav::Play, window, cx| {
            if play_ok {
                p(window, cx)
            }
        })
        .on_action(move |_: &nav::Scrape, window, cx| {
            if scrape_ok {
                sc(window, cx)
            }
        })
        .on_action(move |_: &nav::Remove, window, cx| x(window, cx));
    let buttons = nav::group(h_flex(), vec![order], None)
        .w_full()
        .gap_2()
        .when(!fullscreen, |footer| {
            footer.child(focus_button(
                "sheet-folder",
                &keys.folder,
                Button::new("sheet-folder-button")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::FolderOpen))
                    .tooltip("Show in folder"),
                true,
                move |_, cx| {
                    let _ = std::fs::create_dir_all(&folder);
                    cx.open_with_system(&folder);
                },
                window,
                cx,
            ))
        })
        .child(div().flex_1())
        .when(s.misplaced.is_none(), |footer| {
            footer.child(focus_button(
                "sheet-scrape",
                &keys.scrape,
                Button::new("sheet-scrape-button")
                    .outline()
                    .small()
                    .icon(Icon::new(if s.meta.is_some() { IconName::RefreshCw } else { IconName::ImageDown }))
                    .label(if s.meta.is_some() { "Re-scrape" } else { "Scrape" }),
                s.can_scrape,
                move |window, cx| scrape(window, cx),
                window,
                cx,
            ))
        })
        .child(focus_button(
            "sheet-delete",
            &keys.delete,
            Button::new("sheet-delete-button").danger().outline().small().icon(Icon::new(IconName::Trash)).label("Delete"),
            true,
            move |window, cx| delete(window, cx),
            window,
            cx,
        ))
        .map(|footer| match s.misplaced {
            // It won't run here, so moving it is the main action.
            Some(to) => {
                let (this, entry) = (this.clone(), s.entry.clone());
                footer.child(focus_button(
                    "sheet-move",
                    &keys.main,
                    Button::new("sheet-move-button")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::FolderInput))
                        .label(if s.move_adds { format!("Add {} & move", to.short_name) } else { format!("Move to {}", to.short_name) }),
                    true,
                    move |window, cx| {
                        this.update(cx, |view, cx| view.move_game(entry.clone(), to, window, cx)).ok();
                    },
                    window,
                    cx,
                ))
            }
            None => footer.child(focus_button(
                "sheet-play",
                &keys.main,
                Button::new("sheet-play-button")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::Play))
                    .label("Play")
                    .tooltip(play_tooltip.clone()),
                can_play,
                move |window, cx| play(window, cx),
                window,
                cx,
            )),
        });
    keys_wrap.child(buttons)
}

/// Our own dialog footer: the buttons in order, each focusable, so the
/// arrow keys move between them and Enter presses the one with focus.
/// `above` is where Up goes, for a dialog with buttons above its footer.
pub(super) fn dialog_footer(buttons: Vec<(FocusHandle, AnyElement)>, above: Option<FocusHandle>) -> Div {
    let order = buttons.iter().map(|(h, _)| h.clone()).collect();
    let above = above.map(|h| Rc::new(move |window: &mut Window, cx: &mut App| window.focus(&h, cx)) as nav::Handler);
    nav::group(h_flex().w_full().gap_2().justify_end(), vec![order], above)
        .children(buttons.into_iter().map(|(_, button)| button))
}

/// Cancel and a confirm button, with Cancel focused when the dialog opens.
pub(super) struct Confirm {
    cancel: FocusHandle,
    ok: FocusHandle,
}

impl Confirm {
    pub(super) fn open(window: &mut Window, cx: &mut App) -> Self {
        let keys = Self { cancel: cx.focus_handle(), ok: cx.focus_handle() };
        nav::focus_when_open(keys.cancel.clone(), window);
        keys
    }

    pub(super) fn footer(
        &self,
        cancel_label: &'static str,
        ok: Button,
        on_ok: impl Fn(&mut Window, &mut App) + 'static,
        window: &Window,
        cx: &App,
    ) -> Div {
        dialog_footer(vec![
            (
                self.cancel.clone(),
                focus_button("dialog-cancel", &self.cancel, Button::new("dialog-cancel-button").label(cancel_label), true, |window, cx| window.close_dialog(cx), window, cx)
                    .into_any_element(),
            ),
            (
                self.ok.clone(),
                focus_button(
                    "dialog-ok",
                    &self.ok,
                    ok,
                    true,
                    move |window, cx| {
                        window.close_dialog(cx);
                        on_ok(window, cx);
                    },
                    window,
                    cx,
                )
                .into_any_element(),
            ),
        ], None)
    }
}

pub(super) fn confirm_delete_dialog(
    entry: GameEntry,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let this = cx.entity().downgrade();
    let folder = shown_folder(&entry);
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        let (title, _) = entry.title_and_tags();
        let n = entry.files.len();
        let files = v_flex()
            .max_h(px(140.))
            .overflow_hidden()
            .rounded(t.radius)
            .border_1()
            .border_color(t.border)
            .px_2p5()
            .py_1p5()
            .gap_0p5()
            .text_xs()
            .font_family(t.mono_font_family.clone())
            .text_color(t.muted_foreground)
            .children(entry.files.iter().take(6).map(|f| {
                div().truncate().child(f.file_name().unwrap_or_default().to_string_lossy().to_string())
            }))
            .when(n > 6, |list| list.child(format!("+ {} more", n - 6)));
        let this = this.clone();
        let entry = entry.clone();
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(format!("Delete {title}?"))
            .description(format!(
                "{n} {} will be permanently removed from {folder}, along with its scraped artwork. This can't be undone.",
                if n == 1 { "file" } else { "files" }
            ))
            .child(files)
            .footer(keys.footer(
                "Cancel",
                Button::new("delete-confirm").danger().label("Delete files"),
                move |window, cx| {
                    this.update(cx, |view, cx| view.confirm_delete(entry.clone(), window, cx)).ok();
                },
                window,
                cx,
            ))
    });
}

/// One "thing → system" line, shared by the wrong-system dialogs. `adds`
/// marks a system that isn't in the sidebar yet.
fn destination_row(label: String, to: &'static SystemDef, adds: bool, cx: &App) -> Div {
    let t = cx.theme();
    list_row(label, cx)
        .child(Icon::new(IconName::ArrowRight).xsmall().text_color(t.muted_foreground))
        .child(
            h_flex()
                .gap_1()
                .flex_shrink_0()
                .font_medium()
                .child(system_glyph(to, px(11.), t.foreground))
                .child(to.short_name),
        )
        .when(adds, |row| row.child(shape::small_tag(Tag::info()).child("new")))
}

/// One row of a `destination_list`: a file name, truncated, for callers to
/// add to on the right.
pub(super) fn list_row(label: impl Into<SharedString>, cx: &App) -> Div {
    let t = cx.theme();
    h_flex()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(t.border)
        .text_xs()
        .child(div().flex_1().min_w_0().truncate().font_family(t.mono_font_family.clone()).child(label.into()))
}

/// "a", "a and b", "a, b and c".
pub(super) fn and_list<S: AsRef<str>>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", rest.join(", "), last.as_ref())
        }
    }
}

/// "Game Boy and SNES will be added to your list." for systems not listed.
fn added_note(new: &[&'static SystemDef]) -> Option<String> {
    let names: Vec<&str> = new.iter().map(|s| s.display_name).collect();
    (!names.is_empty()).then(|| format!(" {} will be added to your list.", and_list(&names)))
}

pub(super) fn destination_list(rows: impl IntoIterator<Item = Div>, cx: &App) -> Div {
    let t = cx.theme();
    v_flex()
        .max_h(px(180.))
        .overflow_hidden()
        .rounded(t.radius)
        .border_1()
        .border_color(t.border)
        .children(rows)
}

/// Some of the files being installed into `here` are, by their contents,
/// games for other systems. Offer to put them where they belong.
pub(super) fn confirm_wrong_system(
    view: &mut RootView,
    here: &'static SystemDef,
    files: Vec<(PathBuf, &'static SystemDef)>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let this = cx.entity().downgrade();
    let n = files.len();
    let title = match files.as_slice() {
        [(path, other)] => format!("{} looks like a {} game", file_name(path), other.display_name),
        _ => format!("{n} files look like games for other systems"),
    };
    let mut targets: Vec<&'static SystemDef> = Vec::new();
    for (_, to) in &files {
        if !targets.iter().any(|t| t.id == to.id) {
            targets.push(to);
        }
    }
    let new: Vec<&'static SystemDef> = targets.iter().copied().filter(|t| !view.is_enabled(t)).collect();
    let go_label = match targets.as_slice() {
        [only] if new.is_empty() => format!("Install to {}", only.display_name),
        [only] => format!("Add {} & install", only.display_name),
        _ => "Install where they belong".to_string(),
    };
    let note = format!(
        "You're adding to {}. That would start {} with the {} emulator, and {} won't run there.{}",
        here.display_name,
        if n == 1 { "it" } else { "them" },
        here.display_name,
        if n == 1 { "it" } else { "they" },
        added_note(&new).unwrap_or_default(),
    );
    // "Anyway" only makes sense if this system takes at least one of them.
    let can_stay = files
        .iter()
        .any(|(p, _)| here.extensions.contains(&library::ext_lower(p).as_str()));
    let (skip_key, stay_key, go_key) = (cx.focus_handle(), cx.focus_handle(), cx.focus_handle());
    // Nothing is lost either way, so start on the suggested choice.
    nav::focus_when_open(go_key.clone(), window);
    window.open_dialog(cx, move |dialog, window, cx| {
        let t = cx.theme();
        let (go, stay) = (this.clone(), this.clone());
        let go_files = files.clone();
        let stay_files: Vec<(PathBuf, &'static SystemDef)> = files.iter().map(|(p, _)| (p.clone(), here)).collect();
        let rows = files.iter().map(|(p, to)| {
            destination_row(file_name(p), to, new.iter().any(|s| s.id == to.id), cx)
        });
        dialog
            .title(title.clone())
            .w(px(480.))
            .p(px(DIALOG_PADDING))
            .child(
                v_flex()
                    .gap_3()
                    .child(div().text_sm().text_color(t.muted_foreground).child(note.clone()))
                    .child(destination_list(rows, cx)),
            )
            .footer({
                let mut order = vec![skip_key.clone()];
                if can_stay {
                    order.push(stay_key.clone());
                }
                order.push(go_key.clone());
                nav::group(h_flex().w_full().gap_2(), vec![order], None)
                    .child(focus_button(
                        "wrong-skip",
                        &skip_key,
                        Button::new("wrong-skip-button").ghost().label("Skip"),
                        true,
                        |window, cx| window.close_dialog(cx),
                        window,
                        cx,
                    ))
                    .child(div().flex_1())
                    .when(can_stay, |footer| {
                        footer.child(focus_button(
                            "wrong-stay",
                            &stay_key,
                            Button::new("wrong-stay-button").outline().label(format!("Add to {} anyway", here.short_name)),
                            true,
                            move |window, cx| {
                                window.close_dialog(cx);
                                stay.update(cx, |view, cx| view.install_into(stay_files.clone(), window, cx)).ok();
                            },
                            window,
                            cx,
                        ))
                    })
                    .child(focus_button(
                        "wrong-go",
                        &go_key,
                        Button::new("wrong-go-button").primary().label(go_label.clone()),
                        true,
                        move |window, cx| {
                            window.close_dialog(cx);
                            go.update(cx, |view, cx| view.install_elsewhere(go_files.clone(), window, cx)).ok();
                        },
                        window,
                        cx,
                    ))
            })
    });
}

/// Confirm moving every flagged game in the selected system.
pub(super) fn confirm_move_misplaced(view: &mut RootView, window: &mut Window, cx: &mut Context<RootView>) {
    let this = cx.entity().downgrade();
    let games: Vec<(String, &'static SystemDef, bool)> = view
        .misplaced_games()
        .into_iter()
        .map(|m| (m.entry.title_and_tags().0, m.to, !view.is_enabled(m.to)))
        .collect();
    let mut new: Vec<&'static SystemDef> = Vec::new();
    for (_, to, adds) in &games {
        if *adds && !new.iter().any(|s| s.id == to.id) {
            new.push(to);
        }
    }
    let description = format!(
        "Each one goes from the {} folder to the folder for the system it was made for. Artwork scraped for the wrong system is removed.{}",
        view.selected.display_name,
        added_note(&new).unwrap_or_default(),
    );
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let n = games.len();
        let this = this.clone();
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(format!("Move {n} {}?", if n == 1 { "game" } else { "games" }))
            .description(description.clone())
            .child(destination_list(
                games.iter().map(|(title, to, adds)| destination_row(title.clone(), to, *adds, cx)),
                cx,
            ))
            .footer(keys.footer(
                "Cancel",
                Button::new("move-confirm").primary().label("Move games"),
                move |window, cx| {
                    this.update(cx, |view, cx| view.move_all_misplaced(window, cx)).ok();
                },
                window,
                cx,
            ))
    });
}

/// Removing a system deletes its games, so say exactly what goes.
pub(super) fn confirm_remove_system(
    system: &'static SystemDef,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let this = cx.entity().downgrade();
    let games = library::list_installed_games(system).unwrap_or_default();
    let n = games.len();
    let folders = library::system_dirs(system).iter().map(|dir| tilde(dir)).collect::<Vec<_>>().join(" and ");
    let files: usize = games.iter().map(|g| g.files.len()).sum();
    let bytes: u64 = games.iter().flat_map(|g| g.file_sizes()).sum();
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let this = this.clone();
        let description = if n == 0 {
            "It has no games, so nothing is deleted. You can add it back from Add emulator any time.".to_string()
        } else {
            format!(
                "This permanently deletes its {n} {} ({files} {}, {}) from {}, along with {} scraped artwork. This can't be undone. The emulator itself stays installed.",
                if n == 1 { "game" } else { "games" },
                if files == 1 { "file" } else { "files" },
                library::format_size(bytes),
                folders,
                if n == 1 { "its" } else { "their" },
            )
        };
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(format!("Remove {}?", system.display_name))
            .description(description)
            .footer(keys.footer(
                "Cancel",
                Button::new("remove-confirm")
                    .label(if n == 0 { "Remove".to_string() } else { format!("Delete {n} {} & remove", if n == 1 { "game" } else { "games" }) })
                    .with_variant(if n == 0 { ButtonVariant::Primary } else { ButtonVariant::Danger }),
                move |window, cx| {
                    this.update(cx, |view, cx| view.remove_system(system, window, cx)).ok();
                },
                window,
                cx,
            ))
    });
}

/// Quitting always asks, and lists anything quitting would interrupt.
/// Cancel has focus when it opens, so a stray Enter (a gamepad's A button,
/// say) just closes it.
pub(super) fn confirm_quit(view: &RootView, window: &mut Window, cx: &mut Context<RootView>) {
    let mut busy = Vec::new();
    if let Some(game) = &view.running {
        busy.push(format!("{} is still running. It keeps running after ROM Manager closes.", game.title));
    }
    if let Some(job) = &view.scrape {
        busy.push(format!(
            "Scraping {} stops, with {} of {} games done. The rest stay without artwork.",
            job.system.display_name, job.done, job.total
        ));
    }
    if view.setup.is_some() {
        busy.push("Skyscraper is still being installed. Stopping RetroPie-Setup now can leave it half-installed.".to_string());
    }
    if let Some(job) = &view.download_job {
        busy.push(format!("{} is still downloading. The next try continues where it stopped.", job.target.name()));
    }
    if !view.adding.is_empty() {
        busy.push(format!("ROMs are still being copied. Quitting now can leave incomplete files in {}.", tilde(&library::roms_root())));
    }
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let t = cx.theme();
        let (closed, cancelled) = (this.clone(), this.clone());
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title("Quit ROM Manager?")
            .when(!busy.is_empty(), |alert| {
                alert.child(
                    v_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(t.muted_foreground)
                        .children(busy.iter().map(|line| div().child(line.clone()))),
                )
            })
            .on_close(move |_, _, cx| {
                closed.update(cx, |view, _| view.quit_open = false).ok();
            })
            .footer(dialog_footer(vec![
                (
                    keys.cancel.clone(),
                    focus_button(
                        "quit-cancel",
                        &keys.cancel,
                        Button::new("quit-cancel-button").label("Cancel"),
                        true,
                        move |window, cx| {
                            // `close_dialog` skips `on_close`, so clear the flag here too.
                            cancelled.update(cx, |view, _| view.quit_open = false).ok();
                            window.close_dialog(cx);
                        },
                        window,
                        cx,
                    )
                    .into_any_element(),
                ),
                (
                    keys.ok.clone(),
                    focus_button(
                        "quit-confirm",
                        &keys.ok,
                        Button::new("quit-confirm-button")
                            .label("Quit")
                            .with_variant(if busy.is_empty() { ButtonVariant::Primary } else { ButtonVariant::Danger }),
                        true,
                        |_, cx| cx.quit(),
                        window,
                        cx,
                    )
                    .into_any_element(),
                ),
            ], None))
    });
}

pub(super) fn confirm_install_skyscraper(view: &RootView, window: &mut Window, cx: &mut Context<RootView>) {
    let (description, label) = if view.retropie_setup {
        (
            "This runs RetroPie-Setup's Skyscraper package, the same as Manage packages → opt → skyscraper. \
             It needs administrator rights, so you may be asked for your password, and it can take \
             10–20 minutes on a Raspberry Pi while it builds. You can keep using the app meanwhile."
                .to_string(),
            "Install",
        )
    } else {
        (
            format!(
                "Skyscraper finds box art, screenshots and descriptions for your games online. It's free software ({}). \
                 Download size: {}, from GitHub. Artwork for the games here is fetched when it's done.",
                skyscraper_setup::LICENCE,
                format_size(skyscraper_setup::SIZE)
            ),
            "Download",
        )
    };
    let description = SharedString::from(description);
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let this = this.clone();
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title("Install Skyscraper?")
            .description(description.clone())
            .footer(keys.footer(
                "Not now",
                Button::new("install-confirm").primary().label(label),
                move |window, cx| {
                    this.update(cx, |view, cx| view.install_skyscraper(window, cx)).ok();
                },
                window,
                cx,
            ))
    });
}

pub(super) fn open_about(view: &mut RootView, window: &mut Window, cx: &mut Context<RootView>) {
    let scraper_line = if view.skyscraper_installed {
        format!("Skyscraper ({})", pretty_source(&view.settings.scrape_source))
    } else {
        "Skyscraper not installed".to_string()
    };
    let system = view.selected;
    let close = cx.focus_handle();
    nav::focus_when_open(close.clone(), window);
    window.open_dialog(cx, move |dialog, window, cx| {
        let t = cx.theme();
        dialog
            .title("RetroPie ROM Manager")
            .w(px(420.))
            .p(px(DIALOG_PADDING))
            .child(
                v_flex()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .size(px(40.))
                                    .flex_shrink_0()
                                    .rounded(shape::md())
                                    .bg(t.foreground)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(system_glyph(system, px(20.), t.background)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(t.muted_foreground)
                                    .child("Install, browse and remove RetroPie ROMs, with box art fetched by RetroPie's own scraper."),
                            ),
                    )
                    .child(
                        DescriptionList::new()
                            .columns(1)
                            .label_width(px(110.))
                            .item("Version", env!("CARGO_PKG_VERSION"), 1)
                            .item("ROMs folder", tilde(&library::roms_root()), 1)
                            .item("Artwork", scraper_line.clone(), 1)
                            .item("Developers", "Fahim A Saikat, Ukay K Marma", 1)
                            .item("Copyright", "© 2026 JaduPc", 1)
                            .item("License", "MIT", 1),
                    ),
            )
            .footer(dialog_footer(vec![(
                close.clone(),
                focus_button("about-close", &close, Button::new("about-close-button").label("Close"), true, |window, cx| window.close_dialog(cx), window, cx)
                    .into_any_element(),
            )], None))
    });
}


/// Play, when the emulator is missing a BIOS file the game needs: say what
/// to add and where instead of starting a game that will fail. Cancel has
/// focus; "Play anyway" is for those who know better (#74).
pub(super) fn confirm_play_without_bios(
    view: &mut RootView,
    entry: GameEntry,
    report: crate::bios::Report,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let (title, _) = entry.title_and_tags();
    let description = format!("{} can't start {title} without it. {}", report.emulator.name, report.advice);
    let heading = format!("{} needs a BIOS file", view.selected.display_name);
    let this = cx.entity().downgrade();
    let keys = Confirm::open(window, cx);
    window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
        let (this, entry) = (this.clone(), entry.clone());
        alert
            .width(px(DIALOG_WIDTH))
            .p(px(DIALOG_PADDING))
            .title(heading.clone())
            .description(description.clone())
            .footer(keys.footer(
                "Cancel",
                Button::new("play-anyway").label("Play anyway"),
                move |window, cx| {
                    this.update(cx, |view, cx| view.start_game(&entry, window, cx)).ok();
                },
                window,
                cx,
            ))
    });
}
