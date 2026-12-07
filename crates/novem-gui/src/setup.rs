// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Getting firmware into the camera. While there is none, a card over the
//! camera takes Panasonic's download, asks for the key when it's missing and
//! shows the install as it runs. Once there is firmware, downloads go onto
//! the SD card instead, which is how the real camera gets its updates.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread;

use eframe::egui::epaint::RoundedRect;
use eframe::egui::epaint::tessellator::path;
use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, FontId, Id, Layout, ProgressBar, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2,
};
use novem_firmware::Format;
use novem_firmware::package;
use novem_firmware::upd::{Image, model_name};
use novem_firmware::update::{Progress, Stage as Pass};
use novem_s9::card::Card;
use novem_s9::install::{self, InstallError, Installed, KeyStore, Keys, Update};
use novem_s9::private::CameraFiles;
use novem_s9::spec;

/// Panasonic's page for the DC-S9 body firmware.
pub const DOWNLOAD_PAGE: &str =
    "https://av.jpn.support.panasonic.com/support/global/cs/dsc/download/ff/dl/s9.html";

const CARD_FILL: Color32 = Color32::from_rgb(0x1c, 0x1e, 0x21);
const EDGE: Color32 = Color32::from_rgb(0x4a, 0x4e, 0x55);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe9, 0xeb);
const MUTED: Color32 = Color32::from_rgb(0x9a, 0x9d, 0xa3);
const RED: Color32 = Color32::from_rgb(0xff, 0x6b, 0x63);
const AMBER: Color32 = Color32::from_rgb(0xff, 0xbf, 0x00);
const ROW_FILL: Color32 = Color32::from_rgb(0x25, 0x28, 0x2c);
const GREEN: Color32 = Color32::from_rgb(0x57, 0xc2, 0x6a);
const CARD_WIDTH: f32 = 440.0;
const PADDING: Vec2 = vec2(30.0, 24.0);
const RADIUS: f32 = 14.0;

#[derive(Debug)]
pub enum Stage {
    /// Waiting for a download.
    Ready,
    /// A worker is reading the download or installing it.
    Busy {
        title: String,
        step: String,
        fraction: Option<f32>,
    },
    /// The download is open and checked, but the decryption key isn't known
    /// yet.
    NeedKey {
        update: Arc<Update>,
        /// The keys found so far.
        keys: Keys,
        /// What the last files offered turned out to hold.
        note: Option<Note>,
        /// A worker is reading key files.
        checking: bool,
    },
    Failed(String),
}

/// One line about the files just offered as keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    /// Something useful was in them.
    pub good: bool,
}

#[derive(Debug)]
enum Msg {
    Step {
        title: Option<String>,
        step: String,
        fraction: Option<f32>,
    },
    NeedKey {
        update: Arc<Update>,
        keys: Keys,
        note: Option<Note>,
    },
    Installed(Installed),
    Failed(String),
}

/// What the user asked for on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ChooseFirmware,
    ChooseKey,
    /// Back to waiting for a download.
    StartOver,
    /// Hide the card and use the camera without firmware.
    NotNow,
}

#[derive(Debug)]
pub struct Setup {
    pub stage: Stage,
    /// Hidden with "Not now"; the panel brings it back.
    pub dismissed: bool,
    inbox: Option<Receiver<Msg>>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            stage: Stage::Ready,
            dismissed: false,
            inbox: None,
        }
    }
}

impl Setup {
    pub fn busy(&self) -> bool {
        matches!(
            self.stage,
            Stage::Busy { .. } | Stage::NeedKey { checking: true, .. }
        )
    }

    /// Installs from dropped or chosen files. The first that holds the S9
    /// update is installed, and any others are searched for its key.
    pub fn install(&mut self, paths: Vec<PathBuf>, files: CameraFiles) {
        let name = display_name(&paths);
        self.run(format!("Opening {name}"), move |tx| {
            install_from(paths, &files, &tx);
        });
    }

    /// Looks for the missing key in the files given. The card stays as it is
    /// while they're read, so the key rows can show what changed.
    pub fn give_keys(&mut self, paths: Vec<PathBuf>, files: CameraFiles) {
        let Stage::NeedKey {
            update, checking, ..
        } = &mut self.stage
        else {
            return;
        };
        *checking = true;
        let update = Arc::clone(update);
        self.spawn(move |tx| learn_keys(update, &paths, &files, &tx));
    }

    fn run(&mut self, title: String, work: impl FnOnce(Sender<Msg>) + Send + 'static) {
        self.stage = Stage::Busy {
            title,
            step: String::new(),
            fraction: None,
        };
        self.spawn(work);
    }

    fn spawn(&mut self, work: impl FnOnce(Sender<Msg>) + Send + 'static) {
        let (tx, rx) = channel();
        self.dismissed = false;
        self.inbox = Some(rx);
        thread::Builder::new()
            .name("novem-install".to_owned())
            .spawn(move || work(tx))
            .expect("install thread");
    }

    /// Takes the worker's news. Returns what was installed once it's done.
    pub fn poll(&mut self) -> Option<Installed> {
        let inbox = self.inbox.as_ref()?;
        loop {
            match inbox.try_recv() {
                Ok(Msg::Step {
                    title,
                    step,
                    fraction,
                }) => {
                    match (&mut self.stage, title) {
                        (
                            Stage::Busy {
                                title: shown,
                                step: shown_step,
                                fraction: shown_fraction,
                            },
                            title,
                        ) => {
                            if let Some(title) = title {
                                *shown = title;
                            }
                            *shown_step = step;
                            *shown_fraction = fraction;
                        }
                        // The key just arrived and the install starts.
                        (stage, Some(title)) => {
                            *stage = Stage::Busy {
                                title,
                                step,
                                fraction,
                            };
                        }
                        (_, None) => {}
                    }
                }
                Ok(Msg::NeedKey { update, keys, note }) => {
                    self.stage = Stage::NeedKey {
                        update,
                        keys,
                        note,
                        checking: false,
                    };
                }
                Ok(Msg::Installed(installed)) => {
                    self.stage = Stage::Ready;
                    self.inbox = None;
                    return Some(installed);
                }
                Ok(Msg::Failed(reason)) => self.stage = Stage::Failed(reason),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.inbox = None;
                    if self.busy() {
                        self.stage = Stage::Failed("the install stopped unexpectedly".to_owned());
                    }
                    return None;
                }
            }
        }
    }

    /// Draws the card over the camera in `area`. `hovering` is true while
    /// files are dragged over the window.
    pub fn show(&self, ui: &mut Ui, area: Rect, hovering: bool) -> Option<Action> {
        ui.painter()
            .rect_filled(area, 0.0, Color32::from_black_alpha(170));
        // Keeps the camera underneath from reacting.
        let _ = ui.interact(
            area,
            Id::unique("novem-setup-blocker"),
            Sense::click_and_drag(),
        );

        // The card fits its text, so it is centred on last frame's height.
        let height_id = Id::unique("novem-setup-height");
        let height = ui.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(300.0);
        let rect = Rect::from_center_size(area.center(), vec2(CARD_WIDTH, height));
        let background = ui.painter().add(Shape::Noop);

        let mut action = None;
        let shown = ui.scope_builder(
            UiBuilder::new()
                .max_rect(rect.shrink2(PADDING))
                .layout(Layout::top_down(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                action = match &self.stage {
                    Stage::Ready => ready_view(ui, hovering, None),
                    Stage::Failed(reason) => ready_view(ui, hovering, Some(reason)),
                    Stage::Busy {
                        title,
                        step,
                        fraction,
                    } => {
                        busy_view(ui, title, step, *fraction);
                        None
                    }
                    Stage::NeedKey {
                        update,
                        keys,
                        note,
                        checking,
                    } => key_view(
                        ui,
                        &KeyView {
                            update,
                            keys,
                            note: note.as_ref(),
                            checking: *checking,
                            hovering,
                        },
                    ),
                };
            },
        );
        let fitted = shown.response.rect.height() + 2.0 * PADDING.y;
        if (fitted - height).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(height_id, fitted));
            ui.ctx().request_repaint();
        }

        let accent = ui.visuals().selection.bg_fill;
        let ready = matches!(self.stage, Stage::Ready | Stage::Failed(_));
        let mut shapes = vec![Shape::rect_filled(rect, RADIUS, CARD_FILL)];
        if hovering && !self.busy() {
            shapes.push(Shape::rect_stroke(
                rect,
                RADIUS,
                Stroke::new(2.5, accent),
                StrokeKind::Inside,
            ));
        } else if ready {
            // Dashes say "drop here" before anything is dragged.
            let mut outline = Vec::new();
            path::rounded_rectangle(
                &mut outline,
                RoundedRect::new(rect.shrink(1.0), RADIUS - 1.0),
            );
            outline.push(outline[0]);
            shapes.extend(Shape::dashed_line(
                &outline,
                Stroke::new(1.5, EDGE),
                8.0,
                6.0,
            ));
        } else {
            shapes.push(Shape::rect_stroke(
                rect,
                RADIUS,
                Stroke::new(1.0, EDGE),
                StrokeKind::Inside,
            ));
        }
        ui.painter().set(background, Shape::Vec(shapes));
        action
    }
}

fn ready_view(ui: &mut Ui, hovering: bool, failed: Option<&str>) -> Option<Action> {
    let mut action = None;
    icon(
        ui,
        if failed.is_some() {
            Icon::Problem
        } else {
            Icon::Card
        },
    );
    let title = if hovering {
        "Release to install"
    } else if failed.is_some() {
        "That didn't work"
    } else {
        "Install the camera firmware"
    };
    ui.label(RichText::new(title).size(20.0).strong().color(TEXT));
    match failed {
        Some(reason) => {
            ui.label(RichText::new(capitalised(reason)).color(RED));
        }
        None => {
            ui.label(
                RichText::new(format!(
                    "Drop the {} firmware ZIP from Panasonic here.\nIt unpacks, installs and starts on its own.",
                    spec::MODEL
                ))
                .color(MUTED),
            );
        }
    }
    ui.add_space(8.0);
    let label = if failed.is_some() {
        "Choose another file…"
    } else {
        "Choose file…"
    };
    if primary(ui, label).clicked() {
        action = Some(Action::ChooseFirmware);
    }
    ui.add_space(6.0);
    ui.hyperlink_to("Get it from Panasonic's download page", DOWNLOAD_PAGE)
        .on_hover_text(DOWNLOAD_PAGE);
    if ui
        .link(RichText::new("Not now").color(MUTED))
        .on_hover_text("Use the camera without firmware. Install it later from the panel.")
        .clicked()
    {
        action = Some(Action::NotNow);
    }
    action
}

fn busy_view(ui: &mut Ui, title: &str, step: &str, fraction: Option<f32>) {
    icon(ui, Icon::Card);
    ui.label(RichText::new(title).size(20.0).strong().color(TEXT));
    ui.add_space(10.0);
    let bar = match fraction {
        Some(f) => ProgressBar::new(f).show_percentage(),
        None => ProgressBar::new(0.0).animate(true),
    };
    ui.add(bar.desired_width(ui.available_width()).desired_height(10.0));
    ui.label(RichText::new(step).color(MUTED).monospace());
}

struct KeyView<'a> {
    update: &'a Update,
    keys: &'a Keys,
    note: Option<&'a Note>,
    checking: bool,
    hovering: bool,
}

fn key_view(ui: &mut Ui, view: &KeyView<'_>) -> Option<Action> {
    let mut action = None;
    icon(ui, Icon::Key);
    let title = if view.hovering {
        "Release to add the key"
    } else {
        "Add the decryption key"
    };
    ui.label(RichText::new(title).size(20.0).strong().color(TEXT));
    let version = view
        .update
        .version()
        .map_or_else(String::new, |v| format!(" · {} {v}", spec::MODEL));
    ui.label(RichText::new(format!("{}{version}", view.update.name)).color(MUTED));
    ui.add_space(4.0);
    key_row(
        ui,
        "Decryption key",
        view.keys.aes.is_some(),
        KeyNeed::Required,
    )
    .on_hover_text("16 bytes, written as 32 hex digits. Needed to install.");
    key_row(
        ui,
        "Signature key",
        view.keys.public.is_some(),
        KeyNeed::Optional,
    )
    .on_hover_text("Panasonic's public key, 128 hex digits. Proves the file is untouched.");
    ui.add_space(2.0);
    ui.label(
        RichText::new(
            "Panasonic's download doesn't include the decryption key. It comes from your camera's flash; choose the file you keep it in.",
        )
        .color(MUTED),
    );
    if let Some(note) = view.note {
        let color = if note.good { TEXT } else { AMBER };
        ui.label(RichText::new(&note.text).color(color));
    }
    ui.add_space(4.0);
    if view.checking {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Reading the key files…").color(MUTED));
        });
    } else if primary(ui, "Choose key files…").clicked() {
        action = Some(Action::ChooseKey);
    }
    if ui.link(RichText::new("Start over").color(MUTED)).clicked() {
        action = Some(Action::StartOver);
    }
    action
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyNeed {
    Required,
    Optional,
}

/// One key: a ring while it's missing, a check once it's found. The check
/// fades in so a key that just arrived stands out.
fn key_row(ui: &mut Ui, name: &str, found: bool, need: KeyNeed) -> egui::Response {
    let width = (CARD_WIDTH - 2.0 * PADDING.x - 40.0).min(ui.available_width());
    let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
    let t = ui
        .ctx()
        .animate_bool_with_time(Id::unique(("novem-key-row", name)), found, 0.45);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        6.0,
        ROW_FILL.lerp_to_gamma(GREEN.gamma_multiply(0.18), t),
    );

    let mark = pos2(rect.left() + 18.0, rect.center().y);
    let waiting = match need {
        KeyNeed::Required => AMBER,
        KeyNeed::Optional => MUTED,
    };
    painter.circle_stroke(mark, 7.0, Stroke::new(1.5, waiting.gamma_multiply(1.0 - t)));
    if t > 0.0 {
        painter.circle_filled(mark, 8.0, GREEN.gamma_multiply(t));
        let tick = Stroke::new(2.0, CARD_FILL.gamma_multiply(t));
        painter.line_segment([mark + vec2(-3.5, 0.0), mark + vec2(-1.0, 2.8)], tick);
        painter.line_segment([mark + vec2(-1.0, 2.8), mark + vec2(3.8, -3.0)], tick);
    }
    painter.text(
        pos2(rect.left() + 36.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(15.0),
        TEXT,
    );
    let (state, color) = match (found, need) {
        (true, _) => ("found", GREEN),
        (false, KeyNeed::Required) => ("needed", AMBER),
        (false, KeyNeed::Optional) => ("optional", MUTED),
    };
    painter.text(
        pos2(rect.right() - 12.0, rect.center().y),
        Align2::RIGHT_CENTER,
        state,
        FontId::proportional(14.0),
        color,
    );
    response
}

fn primary(ui: &mut Ui, label: &str) -> egui::Response {
    let accent = ui.visuals().selection.bg_fill;
    ui.add(
        Button::new(RichText::new(label).size(15.0).color(Color32::WHITE))
            .fill(accent)
            .corner_radius(CornerRadius::same(8))
            .min_size(vec2(180.0, 34.0)),
    )
}

#[derive(Debug, Clone, Copy)]
enum Icon {
    /// A memory card with an arrow going in.
    Card,
    Key,
    Problem,
}

fn icon(ui: &mut Ui, kind: Icon) {
    let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    let stroke = Stroke::new(2.0, TEXT);
    match kind {
        Icon::Card => {
            let (w, h, cut) = (30.0, 40.0, 9.0);
            let left = c.x - w / 2.0;
            let top = c.y - h / 2.0;
            let outline = vec![
                pos2(left, top),
                pos2(left + w - cut, top),
                pos2(left + w, top + cut),
                pos2(left + w, top + h),
                pos2(left, top + h),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            let accent = ui.visuals().selection.bg_fill;
            let arrow = Stroke::new(2.5, accent);
            painter.line_segment([pos2(c.x, c.y - 9.0), pos2(c.x, c.y + 9.0)], arrow);
            painter.line_segment([pos2(c.x - 6.0, c.y + 3.0), pos2(c.x, c.y + 9.0)], arrow);
            painter.line_segment([pos2(c.x + 6.0, c.y + 3.0), pos2(c.x, c.y + 9.0)], arrow);
        }
        Icon::Key => {
            let ring = pos2(c.x - 10.0, c.y);
            painter.circle_stroke(ring, 8.0, Stroke::new(2.0, AMBER));
            let shaft = Stroke::new(2.5, AMBER);
            painter.line_segment([pos2(ring.x + 8.0, c.y), pos2(c.x + 18.0, c.y)], shaft);
            painter.line_segment([pos2(c.x + 12.0, c.y), pos2(c.x + 12.0, c.y + 7.0)], shaft);
            painter.line_segment([pos2(c.x + 18.0, c.y), pos2(c.x + 18.0, c.y + 9.0)], shaft);
        }
        Icon::Problem => {
            painter.circle_stroke(c, 18.0, Stroke::new(2.0, RED));
            let mark = Stroke::new(3.0, RED);
            painter.line_segment([pos2(c.x, c.y - 9.0), pos2(c.x, c.y + 3.0)], mark);
            painter.circle_filled(pos2(c.x, c.y + 9.0), 1.8, RED);
        }
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Whether `path` is a download or a firmware file, as opposed to a key.
pub fn is_download(path: &Path) -> bool {
    let mut head = [0u8; 64];
    let len = File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .unwrap_or(0);
    let head = &head[..len];
    package::is_zip(head) || novem_firmware::detect(head) != Format::Unknown
}

fn display_name(paths: &[PathBuf]) -> String {
    paths.first().and_then(|p| p.file_name()).map_or_else(
        || "the file".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn install_from(paths: Vec<PathBuf>, files: &CameraFiles, tx: &Sender<Msg>) {
    let mut update = None;
    let mut first_error = None;
    let mut others = Vec::new();
    for path in paths {
        if update.is_some() {
            others.push(path);
            continue;
        }
        match Update::open(&path) {
            Ok(found) => update = Some(found),
            Err(error) => {
                first_error.get_or_insert(error);
                others.push(path);
            }
        }
    }
    let Some(update) = update else {
        let reason = first_error.map_or_else(|| "nothing to install".to_owned(), |e| e.to_string());
        let _ = tx.send(Msg::Failed(reason));
        return;
    };
    let update = Arc::new(update);
    learn_keys(update, &others, files, tx);
}

fn learn_keys(update: Arc<Update>, paths: &[PathBuf], files: &CameraFiles, tx: &Sender<Msg>) {
    let image = match update.image() {
        Ok(image) => image,
        Err(error) => {
            let _ = tx.send(Msg::Failed(error.to_string()));
            return;
        }
    };
    let store = KeyStore::new(files);
    let mut keys = store.find(&image);
    let mut signature = Vec::new();
    let mut nothing = Vec::new();
    for path in paths {
        let found = store.learn(path, &image).unwrap_or_default();
        keys.absorb(found);
        if found.aes.is_none() && found.public.is_some() {
            signature.push(file_name(path));
        } else if found == Keys::default() {
            nothing.push(file_name(path));
        }
    }
    drop(image);
    if update.needs_key() && keys.aes.is_none() {
        let note = key_note(&signature, &nothing);
        let _ = tx.send(Msg::NeedKey { update, keys, note });
        return;
    }
    let what = update
        .version()
        .map_or_else(|| update.name.clone(), |v| format!("{} {v}", spec::MODEL));
    let _ = tx.send(Msg::Step {
        title: Some(format!("Installing {what}")),
        step: "Checking the signature".to_owned(),
        fraction: Some(0.0),
    });
    let result = install::install(&update, &keys, files, |progress| {
        let _ = tx.send(step(progress));
    });
    let _ = tx.send(match result {
        Ok(installed) => Msg::Installed(installed),
        Err(InstallError::NeedsKey) => Msg::NeedKey {
            update,
            keys,
            note: None,
        },
        Err(error) => Msg::Failed(error.to_string()),
    });
}

/// Says what the files just offered held, when none had the decryption key.
fn key_note(signature: &[String], nothing: &[String]) -> Option<Note> {
    let mut parts = Vec::new();
    if !signature.is_empty() {
        let names = signature.join(", ");
        parts.push(format!(
            "Signature key found in {names}. The decryption key is in a different file."
        ));
    }
    if !nothing.is_empty() {
        let names = nothing.join(", ");
        parts.push(format!("No key for this firmware in {names}."));
    }
    (!parts.is_empty()).then(|| Note {
        text: parts.join(" "),
        good: nothing.is_empty(),
    })
}

fn step(progress: Progress<'_>) -> Msg {
    let step = match (progress.stage, progress.partition) {
        (Pass::Writing, "") => "Saving the camera's flash".to_owned(),
        (Pass::Checking, name) => format!("Checking {name}"),
        (Pass::Writing, name) => format!("Writing {name}"),
    };
    Msg::Step {
        title: None,
        step,
        fraction: Some(progress.fraction()),
    }
}

/// Copies the firmware in a download onto the SD card, off the UI thread.
#[derive(Debug)]
pub struct CardCopy {
    answer: Receiver<Result<Vec<String>, String>>,
}

impl CardCopy {
    pub fn start(paths: Vec<PathBuf>, card: Card) -> Self {
        let (tx, rx) = channel();
        thread::Builder::new()
            .name("novem-card-copy".to_owned())
            .spawn(move || {
                let _ = tx.send(copy_to_card(&paths, &card));
            })
            .expect("card copy thread");
        Self { answer: rx }
    }

    /// The file names written, or why nothing was, once the copy is done.
    pub fn poll(&self) -> Option<Result<Vec<String>, String>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("the copy stopped unexpectedly".to_owned()))
            }
        }
    }
}

/// Body updates for this camera and lens firmware both belong on the card;
/// the camera updates lenses from there too.
fn copy_to_card(paths: &[PathBuf], card: &Card) -> Result<Vec<String>, String> {
    let mut written = Vec::new();
    let mut refused = None;
    for path in paths {
        let name = file_name(path);
        let found = File::open(path)
            .map_err(|error| format!("{name}: {error}"))
            .and_then(|file| {
                package::unpack(&name, BufReader::new(file)).map_err(|e| format!("{name}: {e}"))
            })?;
        let mut any = false;
        for packed in found {
            let wanted = match packed.format {
                Format::Plf => true,
                Format::Upd => {
                    let model = Image::parse(&packed.data)
                        .map(|image| image.header.model_id)
                        .unwrap_or_default();
                    let ours = model == spec::PLATFORM_CODE;
                    if !ours {
                        let model = model_name(&model).map_or(model, str::to_owned);
                        let error = InstallError::OtherModel {
                            name: packed.name.clone(),
                            model,
                        };
                        refused.get_or_insert(error.to_string());
                    }
                    ours
                }
                Format::Unknown => false,
            };
            if wanted {
                card.put(&packed.name, &packed.data)
                    .map_err(|e| e.to_string())?;
                written.push(packed.name);
                any = true;
            }
        }
        if !any && refused.is_none() {
            refused = Some(format!("{name} has no camera firmware in it"));
        }
    }
    if written.is_empty() {
        return Err(refused.unwrap_or_else(|| "nothing to copy".to_owned()));
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use novem_firmware::upd::{Builder, FLAG_PLAIN};

    use super::*;

    fn s9(model: &str) -> Vec<u8> {
        Builder::new(model)
            .partition_at("program", FLAG_PLAIN, 0x80000, vec![0x22; 4096])
            .build()
    }

    fn settle(setup: &mut Setup) -> Option<Installed> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Some(installed) = setup.poll() {
                return Some(installed);
            }
            if !setup.busy() {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the install never finished");
    }

    #[test]
    fn an_unencrypted_update_installs_without_asking_for_keys() {
        let dir = tempfile::tempdir().unwrap();
        let download = dir.path().join("S9___V21.bin");
        std::fs::write(&download, s9(spec::PLATFORM_CODE)).unwrap();
        let files = CameraFiles::new(dir.path());
        let mut setup = Setup::default();
        setup.install(vec![download], files.clone());
        assert!(setup.busy());
        let installed = settle(&mut setup).expect("installed");
        assert_eq!(installed.version.as_deref(), Some("2.1"));
        assert!(files.flash().is_file());
        assert!(matches!(setup.stage, Stage::Ready));
    }

    #[test]
    fn the_wrong_file_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.jpg");
        std::fs::write(&photo, b"\xFF\xD8\xFF").unwrap();
        let mut setup = Setup::default();
        setup.install(vec![photo], CameraFiles::new(dir.path()));
        assert!(settle(&mut setup).is_none());
        let Stage::Failed(reason) = &setup.stage else {
            panic!("{:?}", setup.stage);
        };
        assert!(
            reason.contains("photo.jpg has no camera firmware"),
            "{reason}"
        );
    }

    #[test]
    fn downloads_for_the_card_keep_only_firmware_for_this_camera() {
        let dir = tempfile::tempdir().unwrap();
        let files = CameraFiles::new(dir.path());
        let card = Card::open(&files);
        let ours = dir.path().join("S9___V21.bin");
        let theirs = dir.path().join("S5M2_V30.bin");
        std::fs::write(&ours, s9(spec::PLATFORM_CODE)).unwrap();
        std::fs::write(&theirs, s9("MC8223")).unwrap();

        assert_eq!(
            copy_to_card(std::slice::from_ref(&ours), &card),
            Ok(vec!["S9___V21.bin".to_owned()])
        );
        let refused = copy_to_card(&[theirs], &card).unwrap_err();
        assert!(refused.contains("DC-S5M2"), "{refused}");
        assert_eq!(card.entries().unwrap().len(), 1);
    }

    #[test]
    fn capitals_only_at_the_start() {
        assert_eq!(capitalised("the file is damaged"), "The file is damaged");
        assert_eq!(capitalised(""), "");
    }
}
