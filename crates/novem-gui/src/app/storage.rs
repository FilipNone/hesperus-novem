// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The camera's storage as the window sees it: firmware going into its flash,
//! and the SD card. Slow work runs on workers; this side starts it and shows
//! how it's going.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread;

use eframe::egui::{
    Color32, CornerRadius, FontId, Id, LayerId, Order, Pos2, Rect, Shape, Stroke, Ui, pos2, vec2,
};
use novem_core::sd::SdCard;
use novem_s9::card::{Card, Entry};
use novem_s9::card_image;
use novem_s9::install::{self, Installed};
use novem_s9::private::CameraFiles;
use novem_s9::{InputEvent, Machine};

use super::{CardJob, Core, NovemApp};
use crate::files::{self, Picker, Want};
use crate::firmware::Request;
use crate::panel::{Ask, CardView, Slot};
use crate::setup::{self, Action, CardCopy, Setup, Stage};

/// Seconds between reads of the card's folder, so files added in a file
/// manager show up.
const RESCAN: f64 = 1.5;
const TOAST_SECONDS: f64 = 4.0;
const GOOD: Color32 = Color32::from_rgb(0x2f, 0x6b, 0x3c);
const BAD: Color32 = Color32::from_rgb(0x8a, 0x2c, 0x28);
const PLAIN: Color32 = Color32::from_rgb(0x33, 0x36, 0x3b);

#[derive(Debug)]
struct Toast {
    text: String,
    fill: Color32,
    since: f64,
}

#[derive(Debug, Default)]
pub struct Storage {
    /// The folder the camera's files live in.
    pub root: Option<PathBuf>,
    pub setup: Setup,
    picker: Option<Picker>,
    card: Option<Card>,
    entries: Vec<Entry>,
    card_error: Option<String>,
    scanned: Option<f64>,
    fresh: Option<(String, f64)>,
    copy: Option<CardCopy>,
    /// The folder's top level when the card in the camera was built from
    /// it. A change means the card goes out and back in with the new files.
    pub(super) seated: Option<Vec<Entry>>,
    pub(super) swap: Option<CardSwap>,
    /// Why the card couldn't go into the camera.
    slot_error: Option<String>,
    /// The running firmware is the one an install wrote.
    pub installed: bool,
    pub confirm_remove: bool,
    toast: Option<Toast>,
    /// `--cmdline`, kept for boots after an install.
    pub cmdline: Option<String>,
    /// Clicks waiting to be carried out.
    pub asks: Vec<Ask>,
    actions: Vec<Action>,
}

impl Storage {
    pub fn new(root: Option<PathBuf>) -> Self {
        let card = root.as_deref().map(|r| Card::open(&CameraFiles::new(r)));
        Self {
            root,
            card,
            ..Self::default()
        }
    }

    pub fn files(&self) -> Option<CameraFiles> {
        self.root.as_deref().map(CameraFiles::new)
    }

    pub fn card_view(&self, in_camera: bool) -> Option<CardView<'_>> {
        let card = self.card.as_ref()?;
        let slot = match in_camera {
            _ if self.swap.is_some() => Slot::Swapping,
            true => Slot::In,
            false => Slot::Out,
        };
        Some(CardView {
            root: card.root(),
            entries: &self.entries,
            error: self.card_error.as_deref().or(self.slot_error.as_deref()),
            fresh: self.fresh.as_ref().map(|(name, at)| (name.as_str(), *at)),
            copying: self.copy.is_some(),
            slot,
        })
    }

    /// The card to have in the slot at power-on, built from its folder.
    pub fn card_for_boot(&mut self) -> Option<(SdCard, PathBuf)> {
        let card = self.card.as_ref()?;
        self.seated = Some(card.entries().unwrap_or_default());
        match build_card(card) {
            Ok(built) => {
                self.slot_error = None;
                Some(built)
            }
            Err(error) => {
                self.slot_error = Some(error);
                None
            }
        }
    }

    fn say(&mut self, text: impl Into<String>, fill: Color32, now: f64) {
        self.toast = Some(Toast {
            text: text.into(),
            fill,
            since: now,
        });
    }

    fn rescan(&mut self, now: f64) {
        let Some(card) = &self.card else {
            return;
        };
        match card.entries() {
            Ok(entries) => {
                self.entries = entries;
                self.card_error = None;
            }
            Err(error) => self.card_error = Some(error.to_string()),
        }
        self.scanned = Some(now);
    }
}

impl NovemApp {
    /// The install card covers the camera while there's nothing to run, and
    /// whenever an install is under way.
    pub(super) fn setup_visible(&self) -> bool {
        let empty = matches!(self.core, Core::Idle(_)) && !self.storage.setup.dismissed;
        let working = matches!(
            self.storage.setup.stage,
            Stage::Busy { .. } | Stage::NeedKey { .. }
        );
        empty || working
    }

    /// Files dropped on the window. Without firmware they install; with it
    /// they go onto the SD card, the way the real camera is updated.
    pub(super) fn take_files(&mut self, paths: Vec<PathBuf>, now: f64) {
        let Some(files) = self.storage.files() else {
            self.storage.say(
                "There's no folder to keep the camera's files in. Set NOVEM_PRIVATE to one.",
                BAD,
                now,
            );
            return;
        };
        let setup = &mut self.storage.setup;
        if setup.busy() {
            self.storage
                .say("Still working on the last file", PLAIN, now);
        } else if matches!(setup.stage, Stage::NeedKey { .. })
            && !paths.iter().any(|path| setup::is_download(path))
        {
            setup.give_keys(paths, files);
        } else if matches!(self.core, Core::Idle(_)) {
            setup.install(paths, files);
        } else {
            self.copy_to_card(paths, now);
        }
    }

    fn copy_to_card(&mut self, paths: Vec<PathBuf>, now: f64) {
        if self.storage.copy.is_some() {
            self.storage.say("Still copying the last file", PLAIN, now);
            return;
        }
        if let Some(card) = &self.storage.card {
            self.storage.copy = Some(CardCopy::start(paths, card.clone()));
        }
    }

    /// Once a frame: news from the workers, closed dialogs, clicks.
    pub(super) fn tend_storage(&mut self, parent: Option<&eframe::Frame>, now: f64) {
        if let Some(installed) = self.storage.setup.poll() {
            self.after_install(&installed, now);
        }
        self.finish_copy(now);
        self.finish_picker(now);
        for action in std::mem::take(&mut self.storage.actions) {
            self.act(action, parent);
        }
        for ask in std::mem::take(&mut self.storage.asks) {
            self.answer(ask, parent, now);
        }
        if self.storage.scanned.is_none_or(|at| now - at >= RESCAN) {
            self.storage.rescan(now);
        }
        self.finish_swap(now);
        self.reseat_card();
    }

    /// Files changed in the card's folder reach the camera the way they
    /// would on a real one: the card comes out, and goes back in with them.
    fn reseat_card(&mut self) {
        let storage = &mut self.storage;
        let Core::Running(emu) = &self.core else {
            storage.seated = None;
            return;
        };
        if storage.swap.is_some() || storage.copy.is_some() || storage.scanned.is_none() {
            return;
        }
        let Some(card) = &storage.card else {
            return;
        };
        if storage.seated.as_ref() != Some(&storage.entries) {
            storage.seated = Some(storage.entries.clone());
            storage.swap = Some(CardSwap::start(emu.cards.clone(), card.clone()));
        }
    }

    fn finish_swap(&mut self, now: f64) {
        let Some(result) = self.storage.swap.as_ref().and_then(CardSwap::poll) else {
            return;
        };
        self.storage.swap = None;
        match result {
            Ok(()) => self.storage.slot_error = None,
            Err(reason) => {
                self.storage.say(reason.clone(), BAD, now);
                self.storage.slot_error = Some(reason);
            }
        }
        // Files the camera wrote are in the folder now; they don't count
        // as a change. A folder picked meanwhile still needs its swap.
        self.storage.rescan(now);
        if self.storage.seated.is_some() {
            self.storage.seated = Some(self.storage.entries.clone());
        }
    }

    fn finish_copy(&mut self, now: f64) {
        let Some(result) = self.storage.copy.as_ref().and_then(CardCopy::poll) else {
            return;
        };
        self.storage.copy = None;
        match result {
            Ok(names) => {
                let text = match names.as_slice() {
                    [one] => format!("{one} is on the SD card"),
                    many => format!("{} files are on the SD card", many.len()),
                };
                self.storage.fresh = names.first().map(|name| (name.clone(), now));
                self.storage.say(text, GOOD, now);
                self.panel_open = true;
            }
            Err(reason) => self.storage.say(reason, BAD, now),
        }
        self.storage.rescan(now);
    }

    fn finish_picker(&mut self, now: f64) {
        let Some(answer) = self.storage.picker.as_ref().and_then(Picker::poll) else {
            return;
        };
        let want = self.storage.picker.take().map(|p| p.want);
        if answer.is_empty() {
            return;
        }
        match want {
            // A download picked in the key dialog still installs.
            Some(Want::Install | Want::Keys) => self.take_files(answer, now),
            Some(Want::ToCard) => self.copy_to_card(answer, now),
            Some(Want::CardFolder) => {
                let (Some(files), Some(path)) = (self.storage.files(), answer.first()) else {
                    return;
                };
                match Card::choose(&files, path) {
                    Ok(card) => {
                        self.storage.card = Some(card);
                        // The camera gets the new folder's card.
                        self.storage.seated = None;
                        self.storage
                            .say("That folder is the SD card now", GOOD, now);
                    }
                    Err(error) => self.storage.say(error.to_string(), BAD, now),
                }
                self.storage.rescan(now);
            }
            None => {}
        }
    }

    fn pick(&mut self, want: Want, parent: Option<&eframe::Frame>) {
        if self.storage.picker.is_some() {
            return;
        }
        let start = match want {
            Want::CardFolder => self.storage.card.as_ref().map(|c| c.root().to_owned()),
            _ => None,
        };
        self.storage.picker = Some(Picker::open(want, parent, start.as_deref()));
    }

    fn act(&mut self, action: Action, parent: Option<&eframe::Frame>) {
        let setup = &mut self.storage.setup;
        match action {
            Action::ChooseFirmware => self.pick(Want::Install, parent),
            Action::ChooseKey => self.pick(Want::Keys, parent),
            Action::StartOver => setup.stage = Stage::Ready,
            Action::NotNow => {
                setup.stage = Stage::Ready;
                setup.dismissed = true;
            }
        }
    }

    fn answer(&mut self, ask: Ask, parent: Option<&eframe::Frame>, now: f64) {
        match ask {
            Ask::Install => self.storage.setup.dismissed = false,
            Ask::ConfirmRemove => self.storage.confirm_remove = true,
            Ask::KeepFirmware => self.storage.confirm_remove = false,
            Ask::RemoveFirmware => {
                self.storage.confirm_remove = false;
                self.remove_firmware(now);
            }
            Ask::AddToCard => self.pick(Want::ToCard, parent),
            Ask::ChooseCard => self.pick(Want::CardFolder, parent),
            Ask::OpenCard => {
                if let Some(card) = &self.storage.card {
                    let _ = std::fs::create_dir_all(card.root());
                    files::reveal(card.root());
                }
            }
            Ask::Battery(percent) => self.send(InputEvent::Battery(percent), now),
            Ask::RemoveFromCard(name) => {
                if let Some(card) = &self.storage.card
                    && let Err(error) = card.remove(&name)
                {
                    self.storage.say(error.to_string(), BAD, now);
                }
                self.storage.rescan(now);
            }
        }
    }

    /// Boots what was just installed. The camera turns itself back on after
    /// an update, and so does this.
    fn after_install(&mut self, installed: &Installed, now: f64) {
        let Some(files) = self.storage.files() else {
            return;
        };
        self.firmware_error = None;
        self.boot(&Request {
            flash: Some(files.flash()),
            cmdline: self.storage.cmdline.clone(),
            ..Request::default()
        });
        match &self.firmware_error {
            None => self
                .storage
                .say(format!("{} installed", installed.label()), GOOD, now),
            Some(error) => {
                self.storage.setup.stage = Stage::Failed(format!(
                    "{} installed, but it doesn't start: {error}",
                    installed.label()
                ));
            }
        }
    }

    fn remove_firmware(&mut self, now: f64) {
        let Some(files) = self.storage.files() else {
            return;
        };
        self.shut_down(now);
        match install::remove(&files) {
            Ok(()) => {
                self.storage.setup = Setup::default();
                self.storage
                    .say("Firmware removed. The camera is empty.", PLAIN, now);
            }
            Err(error) => self.storage.say(error.to_string(), BAD, now),
        }
    }

    /// Stops the emulator and puts an empty machine in its place, with the
    /// dials and monitor where they were.
    pub(super) fn shut_down(&mut self, now: f64) {
        if self.input.power {
            self.send(InputEvent::Power(false), now);
        }
        let mut machine = Machine::default();
        machine.send(InputEvent::ModeDial(self.input.mode_dial));
        machine.send(InputEvent::Monitor(self.input.monitor));
        self.input = machine.input().clone();
        // Dropping the emulator puts the card's files back in its folder.
        self.core = Core::Idle(Box::new(machine));
        self.storage.seated = None;
        self.firmware = None;
        self.firmware_error = None;
        self.storage.installed = false;
        self.console.clear();
        self.console_view.clear();
    }

    /// The install card, the drop hint and the last message, over the camera.
    pub(super) fn draw_storage(&mut self, ui: &mut Ui, area: Rect, now: f64) {
        let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
        if self.setup_visible() {
            if let Some(action) = self.storage.setup.show(ui, area, hovering) {
                self.storage.actions.push(action);
            }
        } else if hovering {
            drop_hint(ui, area);
        }
        if let Some(toast) = &self.storage.toast {
            let age = now - toast.since;
            if age > TOAST_SECONDS {
                self.storage.toast = None;
            } else {
                let fade = (TOAST_SECONDS - age).min(0.4) / 0.4;
                show_toast(ui, area, toast, fade as f32);
            }
        }
    }
}

fn build_card(card: &Card) -> Result<(SdCard, PathBuf), String> {
    let root = card.root().to_owned();
    card_image::build(&root)
        .map(|store| (SdCard::new(Box::new(store)), root))
        .map_err(|error| format!("The SD card can't go in: {error}"))
}

/// Takes the card out of the camera, copies what the camera wrote back to
/// its folder, and puts in a card built from the folder, off the UI thread.
#[derive(Debug)]
pub(super) struct CardSwap {
    answer: Receiver<Result<(), String>>,
}

impl CardSwap {
    fn start(jobs: Sender<CardJob>, card: Card) -> Self {
        let (tx, rx) = channel();
        thread::Builder::new()
            .name("novem-card-swap".to_owned())
            .spawn(move || {
                let _ = tx.send(swap(&jobs, &card));
            })
            .expect("card swap thread");
        Self { answer: rx }
    }

    fn poll(&self) -> Option<Result<(), String>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the card swap stopped".to_owned())),
        }
    }
}

fn swap(jobs: &Sender<CardJob>, card: &Card) -> Result<(), String> {
    let (tx, rx) = channel();
    if jobs.send(CardJob::Eject(tx)).is_err() {
        return Ok(());
    }
    if let Ok(Some((mut old, folder))) = rx.recv() {
        card_image::sync_to_folder(old.store_mut(), &folder)
            .map_err(|error| format!("The camera's files can't be copied off the card: {error}"))?;
    }
    let (new, root) = build_card(card)?;
    let _ = jobs.send(CardJob::Insert(new, root));
    Ok(())
}

/// What a drop does once firmware is in.
fn drop_hint(ui: &Ui, area: Rect) {
    let accent = ui.visuals().selection.bg_fill;
    let painter = ui.painter();
    let rect = area.shrink(10.0);
    painter.rect_filled(rect, 16.0, accent.gamma_multiply(0.12));
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    painter.extend(Shape::dashed_line(
        &corners,
        Stroke::new(2.0, accent),
        10.0,
        7.0,
    ));
    pill(
        ui,
        rect.center(),
        "Drop to copy onto the SD card",
        accent.gamma_multiply(0.9),
        1.0,
    );
}

fn show_toast(ui: &Ui, area: Rect, toast: &Toast, fade: f32) {
    let at = pos2(area.center().x, area.bottom() - 36.0);
    pill(ui, at, &toast.text, toast.fill, fade);
}

fn pill(ui: &Ui, at: Pos2, text: &str, fill: Color32, fade: f32) {
    let painter = ui.painter().clone().with_layer_id(LayerId::new(
        Order::Foreground,
        Id::unique("novem-storage-pill"),
    ));
    let galley = painter.layout(
        text.to_owned(),
        FontId::proportional(15.0),
        Color32::WHITE.gamma_multiply(fade),
        (ui.max_rect().width() - 80.0).max(200.0),
    );
    let rect = Rect::from_center_size(at, galley.size() + vec2(32.0, 16.0));
    painter.rect_filled(rect, CornerRadius::same(255), fill.gamma_multiply(fade));
    painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}
