// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Painting both views: the photo or plain body, then every moving part on
//! top of it, then the monitor.

use std::f32::consts::{FRAC_PI_2, TAU};

use eframe::egui::{
    Align2, Color32, FontId, Id, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId,
    Ui, Vec2, epaint::Vertex, pos2, vec2,
};
use novem_s9::{Button, Dial, Monitor, RunState, ShutterStage};

use super::geom::{self, Kind, Reg, Spot};
use super::monitor::{self, Look, Skin};
use super::skin::Textures;
use super::space::{Layout, Side, View, v3};
use super::{Camera, Control, Scene, Target, pill};

pub const GLOW: Color32 = Color32::from_rgb(0x6c, 0xb8, 0xff);
const AMBER: Color32 = Color32::from_rgb(0xff, 0xbf, 0x00);
const RED: Color32 = Color32::from_rgb(0xff, 0x30, 0x30);
const BODY: Color32 = Color32::from_rgb(0x1d, 0x1e, 0x20);
const KEY: Color32 = Color32::from_rgb(0x15, 0x16, 0x17);
const RIM: Color32 = Color32::from_rgb(0x30, 0x31, 0x34);
const PRINT: Color32 = Color32::from_rgb(0xd8, 0xd9, 0xdc);
const GLASS: Color32 = Color32::from_rgb(0x1a, 0x20, 0x2b);

#[derive(Debug)]
pub struct Frame<'a> {
    pub layout: &'a Layout,
    pub scene: &'a Scene<'a>,
    pub textures: Option<&'a Textures>,
    /// Photo opacity while it fades in.
    pub photo: f32,
    pub hovered: Option<Target>,
    pub active: Option<Target>,
    pub blocked: Option<f64>,
    /// Dial being dragged and its clockwise detents past the machine's.
    pub live: Option<(Control, f32)>,
}

impl Frame<'_> {
    /// A dial's angle in degrees: right under the pointer while dragged,
    /// eased into place otherwise.
    fn dial_angle(
        &self,
        ui: &Ui,
        id: Id,
        spot: &Spot,
        settled: f32,
        detent: f32,
        ease: f32,
    ) -> f32 {
        match self.live {
            Some((dial, extra)) if dial == spot.kind.control() => {
                ui.animate_value_with_time(id, settled + extra * detent, 0.0)
            }
            _ => ui.animate_value_with_time(id, settled, ease),
        }
    }

    fn photo_tex(&self, side: Side) -> Option<(TextureId, &'static Reg)> {
        let t = self.textures.filter(|_| self.photo > 0.0)?;
        Some(match side {
            Side::Rear => (t.rear.id(), &geom::REAR),
            Side::Top => (t.top.id(), &geom::TOP),
        })
    }
}

pub fn paint(ui: &Ui, f: &Frame<'_>) {
    let painter = ui.painter();
    let input = f.scene.input;
    let lit = ui.animate_bool_with_time(Id::unique("novem-lcd-lit"), input.power, 0.3);
    for side in [Side::Rear, Side::Top] {
        let view = f.layout.view(side);
        if f.photo < 1.0 {
            plain_body(painter, view);
        }
        let full = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        if let Some((tex, reg)) = f.photo_tex(side) {
            painter.image(
                tex,
                photo_rect(view, reg),
                full,
                Color32::WHITE.gamma_multiply(f.photo),
            );
        }
        let open = open_mix(input.monitor.swing());
        if side == Side::Rear
            && open > 0.0
            && let Some(t) = f.textures.filter(|_| f.photo > 0.0)
        {
            let tint = Color32::WHITE.gamma_multiply(f.photo * open);
            painter.image(t.rear_open.id(), photo_rect(view, &geom::OPEN), full, tint);
        }
        for (i, spot) in geom::SPOTS.iter().enumerate() {
            if spot.side == side {
                part(ui, painter, f, i, spot);
            }
        }
        let m = Camera::projected(f.layout, side, input.monitor);
        let mut look = look(f);
        if side == Side::Rear
            && let Some(t) = f.textures.filter(|_| f.photo > 0.5)
        {
            if input.monitor == Monitor::OUT {
                let rect = photo_px_rect(view, &geom::REAR, geom::rest_monitor_px());
                look.rest = Some((t.rest_monitor.id(), rect));
            } else if input.monitor == Monitor::SIDE {
                let rect = photo_px_rect(view, &geom::OPEN, geom::open_monitor_px());
                look.rest = Some((t.rest_side.id(), rect));
            }
        }
        m.paint(painter, &look, f.scene.lcd, lit);
        if side == Side::Rear {
            status(painter, &m, f.scene.run_state, lit);
        }
    }
    highlight(ui, painter, f);
    hint(ui, painter, f);
}

/// How much of the swung-out photo shows through as the body: none until
/// the monitor is well clear, all of it when flat out.
fn open_mix(swing: f32) -> f32 {
    let t = ((swing - 120.0) / 60.0).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Screen rect of a rect of photo pixels.
fn photo_px_rect(view: &View, reg: &Reg, px: Rect) -> Rect {
    let (a0, b0) = reg.mm(px.min);
    let (a1, b1) = reg.mm(px.max);
    view.rect(a0, b0, a1, b1)
}

fn photo_rect(view: &View, reg: &Reg) -> Rect {
    let [w, h] = reg.size;
    let (a0, b0) = reg.mm(Pos2::ZERO);
    let (a1, b1) = reg.mm(pos2(w as f32, h as f32));
    view.rect(a0, b0, a1, b1)
}

fn look(f: &Frame<'_>) -> Look {
    let t = f.textures.filter(|_| f.photo > 0.5);
    let full = [
        pos2(0.0, 0.0),
        pos2(1.0, 0.0),
        pos2(1.0, 1.0),
        pos2(0.0, 1.0),
    ];
    let turned = [
        pos2(1.0, 1.0),
        pos2(0.0, 1.0),
        pos2(0.0, 0.0),
        pos2(1.0, 0.0),
    ];
    Look {
        display: t.map(|t| Skin {
            texture: t.display.id(),
            uv: full,
            lit_normal: v3(0.0, 0.0, 1.0),
        }),
        display_open: t.map(|t| Skin {
            texture: t.display_open.id(),
            uv: turned,
            lit_normal: v3(0.0, 0.0, 1.0),
        }),
        back: t.map(|t| Skin {
            texture: t.back.id(),
            uv: full,
            lit_normal: v3(0.0, 0.0, 1.0),
        }),
        rest: None,
        arm_closed: t.map(|t| Skin {
            texture: t.arm_closed.id(),
            uv: full,
            lit_normal: v3(0.0, 0.0, 1.0),
        }),
        arm: t.map(|t| Skin {
            texture: t.arm.id(),
            uv: [
                pos2(1.0, 0.0),
                pos2(0.0, 0.0),
                pos2(0.0, 1.0),
                pos2(1.0, 1.0),
            ],
            lit_normal: v3(0.0, 0.0, 1.0),
        }),
        top: t.map(|t| Skin {
            texture: t.band.id(),
            uv: full,
            lit_normal: v3(0.0, 1.0, 0.0),
        }),
        panel: BODY,
        edge: Color32::from_rgb(0x12, 0x12, 0x13),
        glass: GLASS,
    }
}

fn part(ui: &Ui, p: &Painter, f: &Frame<'_>, i: usize, spot: &Spot) {
    let view = f.layout.view(spot.side);
    let input = f.scene.input;
    let id = Id::unique(("novem-part", i));
    let tex = f.photo_tex(spot.side);
    match spot.kind {
        Kind::Press(b) => {
            let t = ui.animate_bool_with_time(id, input.is_pressed(b), 0.08);
            press(p, view, spot, tex, t, GLOW, f.photo);
        }
        Kind::Shutter => {
            let half = ui.animate_bool_with_time(
                id.with("half"),
                input.shutter >= ShutterStage::Half,
                0.08,
            );
            let full = ui.animate_bool_with_time(
                id.with("full"),
                input.shutter == ShutterStage::Full,
                0.08,
            );
            let ring = AMBER.lerp_to_gamma(RED, full);
            press(p, view, spot, tex, 0.5 * half + 0.5 * full, ring, f.photo);
        }
        Kind::Ring {
            dial,
            knurl,
            detent,
        } => {
            let settled = dial_count(input, dial) as f32 * detent;
            let angle = f.dial_angle(ui, id, spot, settled, detent, 0.12);
            ring(p, view, spot, tex, angle, knurl, f.photo);
        }
        Kind::Edge {
            dial,
            knurl,
            detent,
            ..
        } => {
            let settled = dial_count(input, dial) as f32 * detent;
            let angle = f.dial_angle(ui, id, spot, settled, detent, 0.12);
            edge(p, view, spot, tex, angle, knurl, f.photo);
        }
        Kind::ModeEdge { knurl, .. } => {
            let settled = mode_angle(f.scene.mode_steps);
            let angle = f.dial_angle(ui, id, spot, settled, geom::MODE_DIAL.step, 0.2);
            edge(p, view, spot, tex, angle, knurl, f.photo);
        }
        Kind::ModeDisc => {
            let settled = mode_angle(f.scene.mode_steps);
            let angle = f.dial_angle(ui, id, spot, settled, geom::MODE_DIAL.step, 0.2);
            mode_disc(p, view, spot, tex, angle, f.photo);
        }
        Kind::Lever => {
            let t = ui.animate_bool_with_time(id, input.power, 0.18);
            lever(p, view, f.textures.filter(|_| f.photo > 0.0), t, f.photo);
        }
    }
}

fn dial_count(input: &novem_s9::InputState, dial: Dial) -> i64 {
    match dial {
        Dial::Front => input.front_dial,
        Dial::Control => input.control_dial,
    }
}

/// Clockwise rotation of the mode dial from its pose in the photo, degrees.
fn mode_angle(steps: i64) -> f32 {
    geom::MODE_DIAL.turn(steps)
}

/// Disc or annulus mesh sampling `tex` rotated by `turn` radians
/// clockwise. Screen radii `r` map to photo radii `src`.
#[allow(clippy::too_many_arguments)]
fn wheel_mesh(
    p: &Painter,
    view: &View,
    tex: TextureId,
    reg: &Reg,
    centre: (f32, f32),
    r: (f32, f32),
    src: (f32, f32),
    turn: f32,
    tint: Color32,
) {
    const N: usize = 96;
    let c = view.at(centre.0, centre.1);
    let cp = reg.px(centre.0, centre.1);
    let size = vec2(reg.size[0] as f32, reg.size[1] as f32);
    let mut mesh = Mesh::with_texture(tex);
    // Screen y and photo y both point down in both views.
    for k in 0..=N {
        let a = k as f32 / N as f32 * TAU;
        let d = Vec2::angled(a);
        let s = Vec2::angled(a - turn);
        for (rs, rp) in [(r.0, src.0), (r.1, src.1)] {
            let uv = (cp + s * rp * reg.k).to_vec2() / size;
            mesh.vertices.push(Vertex {
                pos: c + d * view.len(rs),
                uv: uv.to_pos2(),
                color: tint,
            });
        }
    }
    for k in 0..N as u32 {
        let (a, b, c2, d) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
        mesh.add_triangle(a, b, d);
        mesh.add_triangle(a, d, c2);
    }
    p.add(mesh);
}

fn press(
    p: &Painter,
    view: &View,
    spot: &Spot,
    tex: Option<(TextureId, &Reg)>,
    t: f32,
    glow: Color32,
    photo: f32,
) {
    match spot.shape {
        geom::Shape::Circle { c, r } => {
            let centre = view.at(c.0, c.1);
            if photo < 1.0 {
                plain_key(p, view, spot, t, 1.0 - photo);
            }
            if t <= 0.01 {
                return;
            }
            p.circle_filled(
                centre,
                view.len(r),
                Color32::from_black_alpha((200.0 * t) as u8),
            );
            if let Some((tex, reg)) = tex {
                let k = 1.0 - 0.07 * t;
                let shade = Color32::WHITE
                    .gamma_multiply(1.0 - 0.35 * t)
                    .gamma_multiply(photo);
                wheel_mesh(p, view, tex, reg, c, (0.0, r * k), (0.0, r), 0.0, shade);
            }
            p.circle_stroke(
                centre,
                view.len(r) + view.len(0.5),
                Stroke::new(view.len(0.6), glow.gamma_multiply(0.8 * t)),
            );
        }
        geom::Shape::Sector { .. } => {
            if photo < 1.0 {
                plain_key(p, view, spot, t, 1.0 - photo);
            }
            if t > 0.01 {
                let outline = spot.shape.outline(view);
                p.add(Shape::convex_polygon(
                    outline.clone(),
                    Color32::from_black_alpha((120.0 * t) as u8),
                    Stroke::NONE,
                ));
                p.add(Shape::closed_line(
                    outline,
                    Stroke::new(view.len(0.4), glow.gamma_multiply(0.8 * t)),
                ));
            }
        }
        _ => {}
    }
}

fn ring(
    p: &Painter,
    view: &View,
    spot: &Spot,
    tex: Option<(TextureId, &Reg)>,
    angle: f32,
    knurl: f32,
    photo: f32,
) {
    let geom::Shape::Ring { c, r0, r1 } = spot.shape else {
        return;
    };
    if photo < 1.0 {
        plain_ring(p, view, c, r0, r1, angle, knurl, 1.0 - photo);
    }
    let Some((tex, reg)) = tex else { return };
    let offset = angle.rem_euclid(knurl);
    if offset.abs() < 1e-3 {
        return;
    }
    let tint = Color32::WHITE.gamma_multiply(photo);
    wheel_mesh(
        p,
        view,
        tex,
        reg,
        c,
        (r0, r1),
        (r0, r1),
        offset.to_radians(),
        tint,
    );
}

fn edge(
    p: &Painter,
    view: &View,
    spot: &Spot,
    tex: Option<(TextureId, &Reg)>,
    angle: f32,
    knurl: f32,
    photo: f32,
) {
    let geom::Shape::Rect { a, b } = spot.shape else {
        return;
    };
    let rect = view.rect(a.0, a.1, b.0, b.1);
    if photo < 1.0 {
        plain_edge(p, rect, angle, knurl, 1.0 - photo);
    }
    let Some((tex, reg)) = tex else { return };
    let offset = angle.rem_euclid(knurl).to_radians();
    if offset.abs() < 1e-4 {
        return;
    }
    const N: usize = 48;
    let src = Rect::from_two_pos(reg.px(a.0, a.1), reg.px(b.0, b.1));
    let size = vec2(reg.size[0] as f32, reg.size[1] as f32);
    let mut mesh = Mesh::with_texture(tex);
    let tint = Color32::WHITE.gamma_multiply(photo);
    for k in 0..=N {
        let u = k as f32 / N as f32 * 2.0 - 1.0;
        let phi = u.asin();
        let from = (phi + offset).clamp(-FRAC_PI_2, FRAC_PI_2).sin();
        let x = rect.center().x + u * rect.width() / 2.0;
        let sx = src.center().x + from * src.width() / 2.0;
        for (y, sy) in [(rect.top(), src.top()), (rect.bottom(), src.bottom())] {
            mesh.vertices.push(Vertex {
                pos: pos2(x, y),
                uv: (vec2(sx, sy) / size).to_pos2(),
                color: tint,
            });
        }
    }
    for k in 0..N as u32 {
        let (a, b, c, d) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
        mesh.add_triangle(a, b, d);
        mesh.add_triangle(a, d, c);
    }
    p.add(mesh);
}

fn mode_disc(
    p: &Painter,
    view: &View,
    spot: &Spot,
    tex: Option<(TextureId, &Reg)>,
    angle: f32,
    photo: f32,
) {
    let geom::Shape::Circle { c, r } = spot.shape else {
        return;
    };
    if photo < 1.0 {
        plain_mode(p, view, c, r, angle, 1.0 - photo);
    }
    let Some((tex, reg)) = tex else { return };
    if angle.abs() < 1e-3 {
        return;
    }
    let tint = Color32::WHITE.gamma_multiply(photo);
    wheel_mesh(
        p,
        view,
        tex,
        reg,
        c,
        (0.0, r),
        (0.0, r),
        angle.to_radians(),
        tint,
    );
}

fn lever(p: &Painter, view: &View, textures: Option<&Textures>, on: f32, photo: f32) {
    let l = &geom::LEVER;
    let angle = l.off + (l.on - l.off) * on;
    if photo < 1.0 {
        plain_lever(p, view, angle, 1.0 - photo);
    }
    let Some(t) = textures else { return };
    if on <= 1e-3 {
        let rect = photo_px_rect(view, &geom::TOP, l.rest());
        let full = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        p.image(
            t.rest_lever.id(),
            rect,
            full,
            Color32::WHITE.gamma_multiply(photo),
        );
        return;
    }
    let delta = (angle - l.off).to_radians();
    let bounds = l.bounds();
    let pivot = l.pivot;
    let corners = [
        bounds.left_top(),
        bounds.right_top(),
        bounds.right_bottom(),
        bounds.left_bottom(),
    ];
    let uv = [
        pos2(0.0, 0.0),
        pos2(1.0, 0.0),
        pos2(1.0, 1.0),
        pos2(0.0, 1.0),
    ];
    let mut mesh = Mesh::with_texture(t.lever.id());
    for (corner, uv) in corners.into_iter().zip(uv) {
        let rel = corner - pivot;
        let rotated = pivot + Vec2::angled(rel.angle() + delta) * rel.length();
        let (a, b) = geom::TOP.mm(rotated);
        mesh.vertices.push(Vertex {
            pos: view.at(a, b),
            uv,
            color: Color32::WHITE.gamma_multiply(photo),
        });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(mesh);
}

fn status(p: &Painter, m: &monitor::Projected, state: &RunState, lit: f32) {
    let text = match state {
        RunState::NoFirmware => "No firmware — input test".to_owned(),
        RunState::Halted(reason) => format!("Halted: {}", truncate(reason, 48)),
        RunState::Running => return,
    };
    if lit <= 0.0 || m.touch(m.lcd_centre()).is_none() {
        return;
    }
    let fill = match state {
        RunState::Halted(_) => Color32::from_rgba_unmultiplied(0xb3, 0x26, 0x1e, 230),
        _ => Color32::from_black_alpha(170),
    };
    let at = m.picture_point(0.5, 0.84);
    pill(
        p,
        at,
        &text,
        fill.gamma_multiply(lit),
        m.view.len(2.4).max(9.0),
    );
}

fn highlight(ui: &Ui, p: &Painter, f: &Frame<'_>) {
    let target = f.hovered;
    let strength = ui.animate_bool_with_time(Id::unique("novem-hover"), target.is_some(), 0.12);
    let Some(target) = target else { return };
    let stroke = |view: &View| {
        Stroke::new(
            view.len(0.35).max(1.0),
            Color32::from_white_alpha((70.0 * strength) as u8),
        )
    };
    match target {
        Target::Spot(i) => {
            let spot = &geom::SPOTS[i];
            let view = f.layout.view(spot.side);
            match spot.shape {
                geom::Shape::Circle { c, r } => {
                    p.circle_stroke(view.at(c.0, c.1), view.len(r + 0.4), stroke(view));
                }
                geom::Shape::Ring { c, r0, r1 } => {
                    let centre = view.at(c.0, c.1);
                    p.circle_stroke(centre, view.len(r1 + 0.4), stroke(view));
                    p.circle_stroke(centre, view.len(r0), stroke(view));
                }
                geom::Shape::Rect { a, b } => {
                    let rect = view.rect(a.0, a.1, b.0, b.1).expand(view.len(0.4));
                    p.rect_stroke(rect, view.len(1.0), stroke(view), StrokeKind::Outside);
                }
                geom::Shape::Sector { .. } => {
                    p.add(Shape::closed_line(spot.shape.outline(view), stroke(view)));
                }
            }
        }
        Target::Monitor(side, _) => {
            let view = f.layout.view(side);
            let m = Camera::projected(f.layout, side, f.scene.input.monitor);
            p.add(Shape::closed_line(m.outline(), stroke(view)));
        }
        Target::Lcd(_) => {}
    }
}

fn hint(ui: &Ui, p: &Painter, f: &Frame<'_>) {
    let blocked = matches!(f.active, Some(Target::Monitor(..))) && f.blocked.is_some();
    let t = ui.animate_bool_with_time(Id::unique("novem-hinge-hint"), blocked, 0.2);
    if t <= 0.0 {
        return;
    }
    let view = &f.layout.rear;
    let g = &geom::MONITOR;
    let at = view.project(v3(g.hinge.0, g.y.1 + 4.0, g.hinge.1));
    pill(
        p,
        at,
        "Swing it past 90° before turning",
        Color32::from_rgba_unmultiplied(0x2a, 0x4a, 0x6a, 230).gamma_multiply(t),
        view.len(2.4).max(10.0),
    );
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

// Plain drawing, used until the photos load or when they're missing.

fn plain_body(p: &Painter, view: &View) {
    for (a, b, radius, color) in geom::outline(view.side) {
        let rect = view.rect(a.0, a.1, b.0, b.1);
        p.rect_filled(rect, view.len(*radius), *color);
    }
}

fn plain_key(p: &Painter, view: &View, spot: &Spot, t: f32, alpha: f32) {
    let fill = KEY
        .lerp_to_gamma(Color32::BLACK, 0.4 * t)
        .gamma_multiply(alpha);
    match spot.shape {
        geom::Shape::Circle { c, r } => {
            let centre = view.at(c.0, c.1);
            p.circle_filled(centre, view.len(r), fill);
            p.circle_stroke(
                centre,
                view.len(r),
                Stroke::new(view.len(0.3), RIM.gamma_multiply(alpha)),
            );
            let ink = PRINT.gamma_multiply(alpha);
            let u = view.len(r);
            match spot.kind {
                Kind::Press(Button::Playback) => {
                    let pts = vec![
                        centre + vec2(-0.3, -0.38) * u,
                        centre + vec2(-0.3, 0.38) * u,
                        centre + vec2(0.4, 0.0) * u,
                    ];
                    p.add(Shape::convex_polygon(pts, ink, Stroke::NONE));
                }
                Kind::Press(Button::VideoRec) => {
                    p.circle_filled(
                        centre,
                        u * 0.72,
                        Color32::from_rgb(0xd4, 0x2a, 0x2a).gamma_multiply(alpha),
                    );
                }
                Kind::Press(Button::CancelDelete) => {
                    let stroke = Stroke::new(view.len(0.35), ink);
                    let arc: Vec<Pos2> = (0..=12)
                        .map(|k| {
                            let a = (-150.0 + 240.0 * k as f32 / 12.0_f32).to_radians();
                            centre + Vec2::angled(a) * u * 0.42
                        })
                        .collect();
                    let tip = arc[0];
                    p.add(Shape::line(arc, stroke));
                    p.line_segment([tip, tip + vec2(0.0, 0.3) * u], stroke);
                    p.line_segment([tip, tip + vec2(0.3, 0.05) * u], stroke);
                }
                _ => {
                    if let Some(text) = spot.label {
                        p.text(
                            centre,
                            Align2::CENTER_CENTER,
                            text,
                            FontId::proportional(u * 0.55),
                            ink,
                        );
                    }
                }
            }
        }
        geom::Shape::Sector { .. } => {
            let outline = spot.shape.outline(view);
            p.add(Shape::convex_polygon(
                outline,
                fill,
                Stroke::new(view.len(0.2), RIM.gamma_multiply(alpha)),
            ));
            if let Some(text) = spot.label {
                p.text(
                    spot.shape.centre(view),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(view.len(2.0)),
                    PRINT.gamma_multiply(alpha),
                );
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn plain_ring(
    p: &Painter,
    view: &View,
    c: (f32, f32),
    r0: f32,
    r1: f32,
    angle: f32,
    knurl: f32,
    alpha: f32,
) {
    let centre = view.at(c.0, c.1);
    let mid = view.len((r0 + r1) / 2.0);
    p.circle_stroke(
        centre,
        mid,
        Stroke::new(view.len(r1 - r0), KEY.gamma_multiply(alpha)),
    );
    let n = (360.0 / knurl).round() as usize;
    for k in 0..n {
        let a = (k as f32 * knurl + angle).to_radians();
        let d = Vec2::angled(a);
        p.line_segment(
            [
                centre + d * view.len(r0 + 0.3),
                centre + d * view.len(r1 - 0.3),
            ],
            Stroke::new(view.len(0.25), RIM.gamma_multiply(alpha)),
        );
    }
}

fn plain_edge(p: &Painter, rect: Rect, angle: f32, knurl: f32, alpha: f32) {
    p.rect_filled(rect, rect.height() * 0.2, KEY.gamma_multiply(alpha));
    let n = (180.0 / knurl).round() as usize;
    for k in 0..=n {
        let phi = (k as f32 * knurl - 90.0 + angle.rem_euclid(knurl)).to_radians();
        if phi.abs() >= FRAC_PI_2 {
            continue;
        }
        let x = rect.center().x + phi.sin() * rect.width() / 2.0;
        p.line_segment(
            [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
            Stroke::new(1.0, RIM.gamma_multiply(alpha * phi.cos())),
        );
    }
}

fn plain_mode(p: &Painter, view: &View, c: (f32, f32), r: f32, angle: f32, alpha: f32) {
    let centre = view.at(c.0, c.1);
    p.circle_filled(centre, view.len(r), KEY.gamma_multiply(alpha));
    p.circle_stroke(
        centre,
        view.len(r),
        Stroke::new(view.len(0.4), RIM.gamma_multiply(alpha)),
    );
    let d = &geom::MODE_DIAL;
    for (k, mode) in novem_s9::ModeDial::ALL.iter().enumerate() {
        let a = (d.label_angle[k] + angle).to_radians();
        let at = centre + Vec2::angled(a) * view.len(d.label_radius);
        p.text(
            at,
            Align2::CENTER_CENTER,
            mode.short(),
            FontId::proportional(view.len(2.2)),
            PRINT.gamma_multiply(alpha),
        );
    }
    let mark = Vec2::angled(d.index_angle.to_radians());
    let m0 = centre + mark * view.len(r + 1.2);
    p.line_segment(
        [m0, m0 + mark * view.len(1.6)],
        Stroke::new(view.len(0.6), PRINT.gamma_multiply(alpha)),
    );
}

fn plain_lever(p: &Painter, view: &View, angle: f32, alpha: f32) {
    let l = &geom::LEVER;
    let (a, b) = geom::TOP.mm(l.pivot);
    let centre = view.at(a, b);
    let d = Vec2::angled(angle.to_radians());
    let from = centre + d * view.len(l.reach.0);
    let to = centre + d * view.len(l.reach.1);
    p.line_segment(
        [from, to],
        Stroke::new(view.len(2.6), KEY.gamma_multiply(alpha)),
    );
    for (text, at) in [("ON", l.on), ("OFF", l.off)] {
        let pos = centre + Vec2::angled(at.to_radians()) * view.len(l.reach.1 + 3.0);
        p.text(
            pos,
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(view.len(2.0)),
            PRINT.gamma_multiply(alpha),
        );
    }
}
