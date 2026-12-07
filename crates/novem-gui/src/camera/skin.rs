// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The photo skin: Panasonic's product photos from `private/photos`,
//! prepared on a worker thread. They can't be committed, so without them
//! the GUI draws a plain body instead.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui::{Context, Rect, TextureFilter, TextureHandle, TextureOptions, pos2};

use super::geom::{self, Reg};
use super::photo::{self, Photo};

/// GPU copies of the prepared photos.
#[derive(Clone)]
pub struct Textures {
    /// Rear view with the recess under the monitor filled in.
    pub rear: TextureHandle,
    /// Rear view from the swung-out photo, monitor removed, for when the
    /// monitor is out.
    pub rear_open: TextureHandle,
    /// Top view with the monitor's top edge and the power lever removed.
    pub top: TextureHandle,
    /// Monitor front, closed.
    pub display: TextureHandle,
    /// Monitor front, swung out flat.
    pub display_open: TextureHandle,
    /// Monitor top edge seen from above.
    pub band: TextureHandle,
    /// Monitor back: the body's paint finish.
    pub back: TextureHandle,
    pub lever: TextureHandle,
    /// Hinge arm: the face the closed photo shows, and the other face from
    /// the swung-out photo.
    pub arm_closed: TextureHandle,
    pub arm: TextureHandle,
    /// Untouched photo around the closed monitor and around the lever at
    /// OFF, for the poses the photos show.
    pub rest_monitor: TextureHandle,
    pub rest_lever: TextureHandle,
    /// The swung-out photo's monitor, arm and shadow, for that pose.
    pub rest_side: TextureHandle,
}

impl std::fmt::Debug for Textures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Textures")
    }
}

struct Prepared {
    rear: Photo,
    rear_open: Photo,
    top: Photo,
    display: Photo,
    display_open: Photo,
    band: Photo,
    back: Photo,
    lever: Photo,
    arm_closed: Photo,
    arm: Photo,
    rest_monitor: Photo,
    rest_lever: Photo,
    rest_side: Photo,
}

#[derive(Debug)]
pub enum Status {
    Loading,
    Ready(Box<Textures>),
    /// Why the photos aren't used.
    Missing(String),
}

#[derive(Debug)]
pub struct Skin {
    job: Option<Receiver<Result<Prepared, String>>>,
    pub status: Status,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Prepared")
    }
}

impl Skin {
    /// Starts preparing the photos found in `dir`, if any.
    pub fn load(dir: Option<PathBuf>) -> Self {
        let Some(dir) = dir else {
            return Self::missing("no private/ folder found");
        };
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("novem-skin".into())
            .spawn(move || {
                let _ = tx.send(prepare(&dir));
            });
        match spawned {
            Ok(_) => Self {
                job: Some(rx),
                status: Status::Loading,
            },
            Err(e) => Self::missing(&e.to_string()),
        }
    }

    pub fn missing(reason: &str) -> Self {
        Self {
            job: None,
            status: Status::Missing(reason.to_owned()),
        }
    }

    /// Uploads the photos once the worker is done.
    pub fn poll(&mut self, ctx: &Context) -> Option<&Textures> {
        if let Some(job) = &self.job {
            match job.try_recv() {
                Ok(Ok(prepared)) => {
                    self.status = Status::Ready(Box::new(upload(ctx, prepared)));
                    self.job = None;
                }
                Ok(Err(reason)) => {
                    self.status = Status::Missing(reason);
                    self.job = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.status = Status::Missing("photo worker stopped".into());
                    self.job = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint(),
            }
        }
        match &self.status {
            Status::Ready(t) => Some(t),
            _ => None,
        }
    }
}

fn upload(ctx: &Context, p: Prepared) -> Textures {
    let options = TextureOptions {
        mipmap_mode: Some(TextureFilter::Linear),
        ..TextureOptions::LINEAR
    };
    let load = |name: &str, photo: &Photo| ctx.load_texture(name, photo.to_image(), options);
    Textures {
        rear: load("novem-rear", &p.rear),
        rear_open: load("novem-rear-open", &p.rear_open),
        top: load("novem-top", &p.top),
        display: load("novem-display", &p.display),
        display_open: load("novem-display-open", &p.display_open),
        band: load("novem-band", &p.band),
        back: load("novem-back", &p.back),
        lever: load("novem-lever", &p.lever),
        arm_closed: load("novem-arm-closed", &p.arm_closed),
        arm: load("novem-arm", &p.arm),
        rest_monitor: load("novem-rest-monitor", &p.rest_monitor),
        rest_lever: load("novem-rest-lever", &p.rest_lever),
        rest_side: load("novem-rest-side", &p.rest_side),
    }
}

/// Covers the lever tab with the empty slot it slides in, rotated from
/// further along the travel.
fn fill_slot(top: &mut Photo) {
    let l = &geom::LEVER;
    let source = top.clone();
    let shift = (l.off - l.on + 4.0).to_radians();
    let pivot = l.pivot;
    let area = l.bounds().expand(2.0);
    top.paste(&source, area, 0.0, |p| {
        let rel = p - pivot;
        pivot + eframe::egui::Vec2::angled(rel.angle() - shift) * rel.length()
    });
}

fn open(dir: &Path, reg: &Reg) -> Result<Photo, String> {
    let path = dir.join(reg.file);
    if !path.is_file() {
        return Err(format!("{} is missing", path.display()));
    }
    let photo = Photo::load(&path)?;
    if photo.size() != reg.size {
        return Err(format!(
            "{} is {}x{}, expected {}x{}",
            path.display(),
            photo.width,
            photo.height,
            reg.size[0],
            reg.size[1]
        ));
    }
    Ok(photo)
}

fn prepare(dir: &Path) -> Result<Prepared, String> {
    let dir = dir.join("photos");
    let mut rear = open(&dir, &geom::REAR)?;
    let mut top = open(&dir, &geom::TOP)?;
    let mut side = open(&dir, &geom::OPEN)?;

    for (photo, reg) in [
        (&mut rear, &geom::REAR),
        (&mut top, &geom::TOP),
        (&mut side, &geom::OPEN),
    ] {
        photo.cut_out(reg.holes);
        for patch in reg.logos {
            photo.clone_patch(patch.rect, patch.offset, 3.0);
        }
    }

    let panel = geom::panel_px();
    let mut display = rear.crop(panel);
    display.mask(photo::rounded(
        Rect::from_min_size(pos2(0.0, 0.0), panel.size()),
        geom::PANEL_RADIUS * geom::REAR.k,
    ));
    let panel_open = geom::panel_open_px();
    let mut display_open = side.crop(panel_open);
    display_open.mask(photo::rounded(
        Rect::from_min_size(pos2(0.0, 0.0), panel_open.size()),
        geom::PANEL_RADIUS * geom::OPEN.k,
    ));

    let arm = side.crop(geom::arm_open_px());
    let mut rear_open = side.clone();
    rear_open.erase(geom::open_monitor_px());
    let rest_side = side.crop(geom::open_monitor_px());
    let back_size = panel_open.size();
    let mut back = side.mirror_tile(
        geom::PAINT_OPEN_PX,
        back_size.x.round() as usize,
        back_size.y.round() as usize,
    );
    back.mask(photo::rounded(
        Rect::from_min_size(pos2(0.0, 0.0), back_size),
        geom::PANEL_RADIUS * geom::OPEN.k,
    ));
    let recess = geom::recess_px();
    let rest_monitor = rear.crop(geom::rest_monitor_px());
    let arm_closed = rear.crop(geom::arm_closed_px());
    rear.paste(&side, recess, 2.0, geom::open_from_rear);

    let band_rect = geom::band_px();
    let mut band = top.crop(band_rect);
    let keep = geom::BAND_KEEP;
    band.mask(|p| {
        let at = p + band_rect.min.to_vec2();
        f32::from(u8::from(!keep.iter().any(|k| k.contains(at))))
    });
    let before = top.clone();
    top.erase(band_rect);
    for k in keep {
        top.paste(&before, k, 0.0, |p| p);
    }

    let rest_lever = top.crop(geom::LEVER.rest());
    let lever_box = geom::LEVER.bounds();
    let mut lever = top.crop(lever_box);
    let outline = photo::polygon(geom::LEVER.tab);
    lever.mask(|p| outline(p + lever_box.min.to_vec2()));
    fill_slot(&mut top);

    Ok(Prepared {
        rear,
        rear_open,
        top,
        display,
        display_open,
        band,
        back,
        lever,
        arm_closed,
        arm,
        rest_monitor,
        rest_lever,
        rest_side,
    })
}
