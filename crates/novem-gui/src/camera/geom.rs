// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Where everything is on the body. Positions were measured in pixels on
//! Panasonic's product photos of the black S9 (rear 1000x1000, top
//! 2000x2000, rear with the monitor out 1500x540) and turn into millimetres
//! through each photo's registration below. The photos stay in
//! `private/photos`; only these numbers are committed.

use std::f32::consts::TAU;

use eframe::egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};
use novem_s9::{Button, Dial, ModeDial};

use super::Control;
use super::monitor::Geometry;
use super::space::{Extent, Side, View};

/// Body width from Panasonic's spec sheet, excluding protrusions.
pub const BODY_WIDTH: f32 = 126.0;

/// How one photo lines up with body millimetres.
#[derive(Debug)]
pub struct Reg {
    pub file: &'static str,
    pub size: [usize; 2],
    pub side: Side,
    /// Pixel position of the body origin.
    pub origin: Pos2,
    /// Pixels per millimetre.
    pub k: f32,
    /// Enclosed background, like the strap lug openings.
    pub holes: &'static [Pos2],
    /// Logos covered with nearby texture.
    pub logos: &'static [Patch],
}

/// Covers `rect` with the pixels at `offset` from each point.
#[derive(Debug, Clone, Copy)]
pub struct Patch {
    pub rect: Rect,
    pub offset: Vec2,
}

const fn patch(x0: f32, y0: f32, x1: f32, y1: f32, dx: f32) -> Patch {
    Patch {
        rect: Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)),
        offset: vec2(dx, 0.0),
    }
}

impl Reg {
    /// Pixel of a plane position: (x, y) on the rear, (x, z) on the top.
    pub fn px(&self, a: f32, b: f32) -> Pos2 {
        match self.side {
            Side::Rear => pos2(self.origin.x + a * self.k, self.origin.y - b * self.k),
            Side::Top => pos2(self.origin.x + a * self.k, self.origin.y + b * self.k),
        }
    }

    pub fn mm(&self, p: Pos2) -> (f32, f32) {
        let a = (p.x - self.origin.x) / self.k;
        let b = (p.y - self.origin.y) / self.k;
        match self.side {
            Side::Rear => (a, -b),
            Side::Top => (a, b),
        }
    }
}

// Rear photo: body edges at x 41.5 and 957.5, bottom at y 773.
const REAR_ORIGIN: (f32, f32) = (41.5, 773.0);
const REAR_K: f32 = (957.5 - 41.5) / BODY_WIDTH;
// Top photo: widest at x 72.2 and 1926.9; the rear face of the body at
// y 1297.5 is z = 0.
const TOP_ORIGIN: (f32, f32) = (72.2, 1297.5);
const TOP_K: f32 = (1926.9 - 72.2) / BODY_WIDTH;
// The swung-out photo is the rear photo scaled by 1/1.04123 and shifted;
// eight button centres fit with 0.07 px rms.
const OPEN_SCALE: f32 = 1.04123;
const OPEN_SHIFT: (f32, f32) = (-568.732, 222.984);
const OPEN_ORIGIN: (f32, f32) = (
    (REAR_ORIGIN.0 - OPEN_SHIFT.0) / OPEN_SCALE,
    (REAR_ORIGIN.1 - OPEN_SHIFT.1) / OPEN_SCALE,
);

/// Rear photo pixel to millimetres.
const fn rear(x: f32, y: f32) -> (f32, f32) {
    ((x - REAR_ORIGIN.0) / REAR_K, (REAR_ORIGIN.1 - y) / REAR_K)
}

const fn top(x: f32, y: f32) -> (f32, f32) {
    ((x - TOP_ORIGIN.0) / TOP_K, (y - TOP_ORIGIN.1) / TOP_K)
}

const fn rear_len(px: f32) -> f32 {
    px / REAR_K
}

const fn top_len(px: f32) -> f32 {
    px / TOP_K
}

pub const REAR: Reg = Reg {
    file: "rear.png",
    size: [1000, 1000],
    side: Side::Rear,
    origin: pos2(REAR_ORIGIN.0, REAR_ORIGIN.1),
    k: REAR_K,
    holes: &[],
    logos: &[patch(98.0, 309.0, 151.0, 342.0, 56.0)],
};

pub const TOP: Reg = Reg {
    file: "top.png",
    size: [2000, 2000],
    side: Side::Top,
    origin: pos2(TOP_ORIGIN.0, TOP_ORIGIN.1),
    k: TOP_K,
    holes: &[pos2(68.5, 941.0), pos2(1930.5, 940.5)],
    logos: &[patch(164.0, 1236.0, 361.0, 1277.0, 200.0)],
};

pub const OPEN: Reg = Reg {
    file: "rear-open.png",
    size: [1500, 540],
    side: Side::Rear,
    origin: pos2(OPEN_ORIGIN.0, OPEN_ORIGIN.1),
    k: REAR_K / OPEN_SCALE,
    holes: &[],
    logos: &[patch(640.0, 82.0, 692.0, 115.0, 56.0)],
};

/// Monitor corner radius, millimetres.
pub const PANEL_RADIUS: f32 = rear_len(19.3);

/// Monitor in the rear photo: outline x 115.0-717.9, y 377.3-771.3; glass
/// x 176.5-651.8, y 416.3-734.9. Mirroring it onto the swung-out photo puts
/// the vertical hinge at x 75.0 and the turn axis at y 574.6. From above it
/// shows as a 2.7 mm band behind the body.
pub const MONITOR: Geometry = {
    let (x0, y0) = rear(115.0, 771.3);
    let (x1, y1) = rear(717.9, 377.3);
    let (lx0, ly0) = rear(176.5, 734.9);
    let (lx1, ly1) = rear(651.8, 416.3);
    let (hinge, axis) = rear(75.05, 574.64);
    let depth = top_len(1337.2 - 1297.5);
    Geometry {
        x: (x0, x1),
        y: (y0, y1),
        z: (0.0, depth),
        lcd_x: (lx0, lx1),
        lcd_y: (ly0, ly1),
        hinge: (hinge, depth / 2.0),
        axis: (axis, depth / 2.0),
    }
};

/// The same monitor as the top photo shows it: x 250-1418, back to
/// y 1350.3 where the thick frame end sticks out. The photos' perspective
/// differs by about 1.5 mm, so the top view gets its own copy with the same
/// hinge arm length.
pub const MONITOR_TOP: Geometry = {
    let g = MONITOR;
    let (x0, _) = top(250.0, 0.0);
    let (x1, depth) = top(1418.0, 1350.3);
    let k = (x1 - x0) / (g.x.1 - g.x.0);
    Geometry {
        x: (x0, x1),
        z: (0.0, depth),
        lcd_x: (x0 + (g.lcd_x.0 - g.x.0) * k, x0 + (g.lcd_x.1 - g.x.0) * k),
        hinge: (x0 - (g.x.0 - g.hinge.0), depth / 2.0),
        axis: (g.axis.0, depth / 2.0),
        ..g
    }
};

/// The hinge arm in the closed pose, body mm: x from the knuckle at rear
/// px 45 to the panel, y over the bracket (rear px 506-630). Swung out it
/// covers the bracket the open photo shows at rear px 34-105.
pub const ARM: ((f32, f32), (f32, f32)) = {
    let (x0, y0) = rear(45.0, 630.5);
    let (_, y1) = rear(0.0, 506.5);
    ((x0, MONITOR.x.0), (y0, y1))
};

/// Rear photo pixels the swung-out photo replaces: what the monitor and its
/// arm cover when closed.
pub fn recess_px() -> Rect {
    let p = panel_px().expand(2.0);
    Rect::from_min_max(pos2(105.0, p.min.y), p.max)
}

/// What the closed-monitor rest overlay covers: everything the recess and
/// the arm change, plus a pixel.
pub fn rest_monitor_px() -> Rect {
    let r = recess_px().union(arm_closed_px());
    Rect::from_min_max(
        r.min.floor() - vec2(1.0, 1.0),
        r.max.ceil() + vec2(1.0, 1.0),
    )
}

/// The arm's rear face in the closed photo.
pub fn arm_closed_px() -> Rect {
    let ((x0, x1), (y0, y1)) = ARM;
    Rect::from_two_pos(REAR.px(x0, y1), REAR.px(x1, y0))
}

/// The arm in the swung-out photo.
pub fn arm_open_px() -> Rect {
    let g = &MONITOR;
    let ((x0, x1), (y0, y1)) = ARM;
    Rect::from_two_pos(
        OPEN.px(2.0 * g.hinge.0 - x1, y1),
        OPEN.px(2.0 * g.hinge.0 - x0, y0),
    )
}

pub fn monitor(side: Side) -> Geometry {
    match side {
        Side::Rear => MONITOR,
        Side::Top => MONITOR_TOP,
    }
}

/// Monitor outline in rear photo pixels.
pub fn panel_px() -> Rect {
    let g = &MONITOR;
    Rect::from_two_pos(REAR.px(g.x.0, g.y.1), REAR.px(g.x.1, g.y.0))
}

/// Monitor outline in the swung-out photo: mirrored across the hinge and
/// the turn axis.
pub fn panel_open_px() -> Rect {
    let g = &MONITOR;
    let x0 = 2.0 * g.hinge.0 - g.x.1;
    let x1 = 2.0 * g.hinge.0 - g.x.0;
    let y0 = 2.0 * g.axis.0 - g.y.1;
    let y1 = 2.0 * g.axis.0 - g.y.0;
    Rect::from_two_pos(OPEN.px(x0, y1), OPEN.px(x1, y0))
}

/// Everything left of the body edge (x 586) in the swung-out photo that
/// belongs to the monitor: the panel, its arm and its shadow on the floor.
pub fn open_monitor_px() -> Rect {
    let p = panel_open_px().expand(3.0);
    Rect::from_min_max(pos2(0.0, p.min.y), pos2(586.0, OPEN.size[1] as f32))
}

/// Plain painted surface in the recess of the swung-out photo, right of the
/// arc groove and clear of the bumps. The monitor's back has the same
/// finish.
pub const PAINT_OPEN_PX: Rect = Rect::from_min_max(pos2(810.0, 185.0), pos2(1195.0, 490.0));

/// Rear button tips that stick out over the monitor band in the top photo:
/// LUT and AF ON.
pub const BAND_KEEP: [Rect; 2] = [
    Rect::from_min_max(pos2(1112.0, 1316.0), pos2(1206.0, 1340.0)),
    Rect::from_min_max(pos2(1302.0, 1316.0), pos2(1396.0, 1340.0)),
];

/// Where a rear-photo pixel sits in the swung-out photo.
pub fn open_from_rear(p: Pos2) -> Pos2 {
    let (a, b) = REAR.mm(p);
    OPEN.px(a, b)
}

/// The monitor's top edge in top photo pixels.
pub fn band_px() -> Rect {
    let g = &MONITOR_TOP;
    Rect::from_two_pos(TOP.px(g.x.0, g.z.0), TOP.px(g.x.1, g.z.1))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Circle {
        c: (f32, f32),
        r: f32,
    },
    Ring {
        c: (f32, f32),
        r0: f32,
        r1: f32,
    },
    /// Part of a ring between two angles, clockwise from +x on screen.
    Sector {
        c: (f32, f32),
        r0: f32,
        r1: f32,
        from: f32,
        to: f32,
    },
    Rect {
        a: (f32, f32),
        b: (f32, f32),
    },
}

impl Shape {
    pub fn centre(&self, view: &View) -> Pos2 {
        match *self {
            Self::Circle { c, .. } | Self::Ring { c, .. } => view.at(c.0, c.1),
            Self::Sector {
                c,
                r0,
                r1,
                from,
                to,
            } => {
                let mid = (from + (to - from).rem_euclid(360.0) / 2.0).to_radians();
                view.at(c.0, c.1) + Vec2::angled(mid) * view.len((r0 + r1) / 2.0)
            }
            Self::Rect { a, b } => view.rect(a.0, a.1, b.0, b.1).center(),
        }
    }

    /// Inner radius on screen, zero for solid shapes.
    pub fn inner(&self, view: &View) -> f32 {
        match *self {
            Self::Ring { r0, .. } | Self::Sector { r0, .. } => view.len(r0),
            _ => 0.0,
        }
    }

    pub fn contains(&self, view: &View, p: Pos2) -> bool {
        match *self {
            Self::Circle { c, r } => view.at(c.0, c.1).distance(p) <= view.len(r),
            Self::Ring { c, r0, r1 } => {
                let d = view.at(c.0, c.1).distance(p);
                d >= view.len(r0) && d <= view.len(r1)
            }
            Self::Sector {
                c,
                r0,
                r1,
                from,
                to,
            } => {
                let v = p - view.at(c.0, c.1);
                let d = v.length();
                let a = v.angle().to_degrees();
                let span = (to - from).rem_euclid(360.0);
                let rel = (a - from).rem_euclid(360.0);
                d >= view.len(r0) && d <= view.len(r1) && rel <= span
            }
            Self::Rect { a, b } => view.rect(a.0, a.1, b.0, b.1).contains(p),
        }
    }

    /// Like [`Self::contains`], but rings count as solid discs.
    pub fn covers(&self, view: &View, p: Pos2) -> bool {
        match *self {
            Self::Ring { c, r1, .. } => Self::Circle { c, r: r1 }.contains(view, p),
            _ => self.contains(view, p),
        }
    }

    pub fn outline(&self, view: &View) -> Vec<Pos2> {
        match *self {
            Self::Sector {
                c,
                r0,
                r1,
                from,
                to,
            } => {
                let centre = view.at(c.0, c.1);
                let span = (to - from).rem_euclid(360.0);
                let n = 16;
                let arc = |r: f32| {
                    (0..=n).map(move |k| {
                        let a = (from + span * k as f32 / n as f32).to_radians();
                        centre + Vec2::angled(a) * view.len(r)
                    })
                };
                let mut pts: Vec<Pos2> = arc(r1).collect();
                pts.extend(arc(r0).collect::<Vec<_>>().into_iter().rev());
                pts
            }
            Self::Circle { c, r } => (0..48)
                .map(|k| view.at(c.0, c.1) + Vec2::angled(k as f32 / 48.0 * TAU) * view.len(r))
                .collect(),
            Self::Ring { c, r1, .. } => Self::Circle { c, r: r1 }.outline(view),
            Self::Rect { a, b } => {
                let r = view.rect(a.0, a.1, b.0, b.1);
                vec![
                    r.left_top(),
                    r.right_top(),
                    r.right_bottom(),
                    r.left_bottom(),
                ]
            }
        }
    }
}

/// A dial seen edge-on: a cylinder about a vertical axis at plane x `axis`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drum {
    pub axis: f32,
    pub radius: f32,
}

/// How a spot reacts to the mouse and how it moves on screen. Angles are
/// degrees: `knurl` is the ridge pitch and `detent` one click.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Press(Button),
    Shutter,
    /// Dial seen face-on.
    Ring {
        dial: Dial,
        knurl: f32,
        detent: f32,
    },
    /// Dial seen edge-on, turned by dragging sideways.
    Edge {
        dial: Dial,
        knurl: f32,
        detent: f32,
        drum: Drum,
    },
    ModeDisc,
    ModeEdge {
        knurl: f32,
        drum: Drum,
    },
    Lever,
}

impl Kind {
    /// Whether the mouse wheel turns it.
    pub fn turns(self) -> bool {
        matches!(
            self,
            Self::Ring { .. } | Self::Edge { .. } | Self::ModeDisc | Self::ModeEdge { .. }
        )
    }

    pub fn control(self) -> Control {
        match self {
            Self::Press(b) => Control::Button(b),
            Self::Shutter => Control::Shutter,
            Self::Ring { dial, .. } | Self::Edge { dial, .. } => Control::Dial(dial),
            Self::ModeDisc | Self::ModeEdge { .. } => Control::ModeDial,
            Self::Lever => Control::Power,
        }
    }

    /// Millimetres of sideways drag per detent for edge-on dials: the arc
    /// one click moves the surface.
    pub fn pitch(self) -> Option<f32> {
        match self {
            Self::Edge { detent, drum, .. } => Some(drum.radius * detent.to_radians()),
            Self::ModeEdge { drum, .. } => Some(drum.radius * MODE_DIAL.step.to_radians()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub side: Side,
    pub kind: Kind,
    pub shape: Shape,
    /// Printed label, for the plain drawing.
    pub label: Option<&'static str>,
}

const fn rear_key(b: Button, x: f32, y: f32, r: f32, label: &'static str) -> Spot {
    Spot {
        side: Side::Rear,
        kind: Kind::Press(b),
        shape: Shape::Circle {
            c: rear(x, y),
            r: rear_len(r),
        },
        label: Some(label),
    }
}

const fn top_key(kind: Kind, x: f32, y: f32, r: f32, label: Option<&'static str>) -> Spot {
    Spot {
        side: Side::Top,
        kind,
        shape: Shape::Circle {
            c: top(x, y),
            r: top_len(r),
        },
        label,
    }
}

/// Control dial: centre, ring outer and inner radius, pad edge (rear px).
const CONTROL_DIAL: (f32, f32, f32, f32, f32) = (824.76, 573.79, 64.5, 47.2, 46.5);
/// MENU/SET: centre and the gap around it.
const MENU_SET: (f32, f32, f32) = (825.8, 572.5, 22.7);
/// Front dial: centre, scalloped outer radius, inner radius (top px).
const FRONT_DIAL: (f32, f32, f32, f32) = (1628.45, 906.7, 126.0, 81.9);
/// Mode dial: centre and knurl tip radius (top px).
const MODE: (f32, f32, f32) = (1302.0, 1064.0, 143.0);

const fn pad(b: Button, from: f32, to: f32, label: &'static str) -> Spot {
    Spot {
        side: Side::Rear,
        kind: Kind::Press(b),
        shape: Shape::Sector {
            c: rear(CONTROL_DIAL.0, CONTROL_DIAL.1),
            r0: rear_len(MENU_SET.2),
            r1: rear_len(CONTROL_DIAL.4),
            from,
            to,
        },
        label: Some(label),
    }
}

const fn rear_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Shape {
    Shape::Rect {
        a: rear(x0, y1),
        b: rear(x1, y0),
    }
}

const fn drum(axis_px: f32, radius_px: f32) -> Drum {
    Drum {
        axis: rear(axis_px, 0.0).0,
        radius: rear_len(radius_px),
    }
}

/// Every interactive spot, most specific first: hit tests take the first
/// match.
pub const SPOTS: &[Spot] = &[
    rear_key(Button::Lut, 584.05, 324.32, 25.1, "LUT"),
    rear_key(Button::AfOn, 680.59, 324.28, 25.1, "AFON"),
    rear_key(Button::QuickMenu, 784.9, 465.13, 25.1, "Q"),
    rear_key(Button::Playback, 865.13, 465.18, 25.1, "PLAY"),
    rear_key(Button::CancelDelete, 784.86, 682.25, 25.1, "BACK"),
    rear_key(Button::Disp, 865.2, 682.18, 25.1, "DISP."),
    rear_key(
        Button::MenuSet,
        MENU_SET.0,
        MENU_SET.1,
        MENU_SET.2,
        "MENU\nSET",
    ),
    pad(Button::Up, 225.0, 315.0, "ISO"),
    pad(Button::Right, 315.0, 45.0, "WB"),
    pad(Button::Down, 45.0, 135.0, "DRIVE"),
    pad(Button::Left, 135.0, 225.0, "AF"),
    Spot {
        side: Side::Rear,
        kind: Kind::Ring {
            dial: Dial::Control,
            knurl: 15.0,
            detent: 15.0,
        },
        shape: Shape::Ring {
            c: rear(CONTROL_DIAL.0, CONTROL_DIAL.1),
            r0: rear_len(CONTROL_DIAL.3),
            r1: rear_len(CONTROL_DIAL.2),
        },
        label: None,
    },
    // Seen edge-on above the top plate: the mode dial on the left (its 50
    // teeth from the top photo), the front dial's 40 scallops on the right.
    Spot {
        side: Side::Rear,
        kind: Kind::ModeEdge {
            knurl: 7.2,
            drum: drum(648.75, 69.75),
        },
        shape: rear_rect(579.0, 224.0, 703.0, 252.5),
        label: None,
    },
    Spot {
        side: Side::Rear,
        kind: Kind::Edge {
            dial: Dial::Front,
            knurl: 9.0,
            detent: 9.0,
            drum: drum(806.0, 61.5),
        },
        shape: rear_rect(744.5, 224.5, 867.5, 250.0),
        label: None,
    },
    top_key(Kind::Shutter, FRONT_DIAL.0, FRONT_DIAL.1, 66.0, None),
    Spot {
        side: Side::Top,
        kind: Kind::Ring {
            dial: Dial::Front,
            knurl: 9.0,
            detent: 9.0,
        },
        shape: Shape::Ring {
            c: top(FRONT_DIAL.0, FRONT_DIAL.1),
            r0: top_len(FRONT_DIAL.3),
            r1: top_len(FRONT_DIAL.2),
        },
        label: None,
    },
    top_key(
        Kind::Press(Button::ExposureComp),
        1626.0,
        1134.2,
        44.1,
        Some("±"),
    ),
    top_key(
        Kind::Press(Button::VideoRec),
        1776.4,
        1095.5,
        51.3,
        Some("REC"),
    ),
    Spot {
        side: Side::Top,
        kind: Kind::Lever,
        shape: Shape::Rect {
            a: top(1405.0, 1080.0),
            b: top(1505.0, 1195.0),
        },
        label: None,
    },
    top_key(Kind::ModeDisc, MODE.0, MODE.1, MODE.2, None),
    Spot {
        side: Side::Top,
        kind: Kind::Press(Button::LensRelease),
        shape: Shape::Rect {
            a: top(1307.0, 702.5),
            b: top(1356.0, 766.3),
        },
        label: None,
    },
];

/// The mode dial on the top plate.
#[derive(Debug)]
pub struct ModeDialGeom {
    /// Which mode the photo shows selected.
    pub photo_mode: usize,
    /// Screen angle of each label in the photo, clockwise from +x, unwrapped
    /// so they increase in dial order.
    pub label_angle: [f32; 10],
    pub label_radius: f32,
    pub index_angle: f32,
    /// Angle between positions.
    pub step: f32,
}

/// The labels sit 36° apart (measured to within 3°), with P at the index
/// mark on the left in the photo.
pub const MODE_DIAL: ModeDialGeom = ModeDialGeom {
    photo_mode: 1,
    label_angle: [
        144.0, 180.0, 216.0, 252.0, 288.0, 324.0, 360.0, 396.0, 432.0, 468.0,
    ],
    label_radius: top_len(99.0),
    index_angle: 180.0,
    step: 36.0,
};

impl ModeDialGeom {
    /// Clockwise turn of the dial from the photo, degrees, for an unwrapped
    /// position.
    pub fn turn(&self, steps: i64) -> f32 {
        self.unwrapped(self.photo_mode as i64) - self.unwrapped(steps)
    }

    fn unwrapped(&self, steps: i64) -> f32 {
        let n = ModeDial::ALL.len() as i64;
        let k = steps.rem_euclid(n) as usize;
        self.label_angle[k] + 360.0 * steps.div_euclid(n) as f32
    }
}

/// The on/off lever: a tab that slides around the mode dial's base in a
/// slot. Top photo pixels; the photo shows it at OFF.
#[derive(Debug)]
pub struct LeverGeom {
    pub tab: &'static [Pos2],
    pub pivot: Pos2,
    /// Screen angles of the tab, degrees clockwise from +x. The ON and OFF
    /// labels sit 16° apart.
    pub off: f32,
    pub on: f32,
    /// Inner and outer reach from the pivot in mm, for the plain drawing.
    pub reach: (f32, f32),
}

pub const LEVER: LeverGeom = LeverGeom {
    tab: &[
        pos2(1410.0, 1182.5),
        pos2(1446.0, 1129.0),
        pos2(1452.0, 1129.0),
        pos2(1477.0, 1155.0),
        pos2(1476.0, 1161.0),
        pos2(1461.0, 1186.0),
        pos2(1455.0, 1189.0),
        pos2(1413.0, 1185.0),
    ],
    pivot: pos2(MODE.0, MODE.1),
    off: 34.5,
    on: 18.5,
    reach: (top_len(150.0), top_len(196.0)),
};

impl LeverGeom {
    pub fn bounds(&self) -> Rect {
        let mut r = Rect::NOTHING;
        for p in self.tab {
            r.extend_with(*p);
        }
        r.expand(3.0)
    }

    /// Pixels the slot fill changes, plus a margin, on whole pixels.
    pub fn rest(&self) -> Rect {
        let r = self.bounds().expand(4.0);
        Rect::from_min_max(r.min.floor(), r.max.ceil())
    }

    /// Whether a pointer sits on the ON side of the lever's travel.
    pub fn on_side(&self, view: &View, p: Pos2) -> bool {
        let (a, b) = TOP.mm(self.pivot);
        let angle = (p - view.at(a, b)).angle().to_degrees();
        let mid = (self.on + self.off) / 2.0;
        let rel = (angle - mid + 180.0).rem_euclid(360.0) - 180.0;
        (rel < 0.0) == (self.on < self.off)
    }
}

/// Plane extents each view needs, with room for the monitor swung out.
pub fn rear_extent() -> Extent {
    let g = &MONITOR;
    let open_left = 2.0 * g.hinge.0 - g.x.1;
    Extent {
        a: (open_left - 1.5, rear(990.0, 0.0).0 + 1.0),
        b: (-1.0, rear(0.0, 222.0).1 + 0.5),
    }
}

/// The top view only shows the monitor closed or flat out, so it needs no
/// room behind the body beyond the thick end of the frame.
pub fn top_extent() -> Extent {
    let g = &MONITOR;
    let open_left = 2.0 * g.hinge.0 - g.x.1;
    Extent {
        a: (open_left - 1.5, rear(990.0, 0.0).0 + 1.0),
        b: (top(0.0, 644.0).1, top(0.0, 1352.0).1 + 1.0),
    }
}

/// A rounded box of the plain body: min, max, corner radius, colour.
pub type PlainBox = ((f32, f32), (f32, f32), f32, Color32);

const BODY: Color32 = Color32::from_rgb(0x21, 0x21, 0x22);
const MOUNT: Color32 = Color32::from_rgb(0x2e, 0x2e, 0x2f);
const SHOE: Color32 = Color32::from_rgb(0x37, 0x37, 0x39);

const REAR_PLAIN: [PlainBox; 2] = [
    (rear(313.5, 261.5), rear(467.0, 224.7), 0.5, SHOE),
    (rear(41.5, 773.0), rear(957.5, 228.4), 3.0, BODY),
];

const TOP_PLAIN: [PlainBox; 3] = [
    (top(283.5, 766.3), top(1268.0, 661.9), 1.5, MOUNT),
    (top(72.2, 1297.5), top(1926.9, 766.3), 6.7, BODY),
    (top(632.5, 1216.5), top(931.5, 966.5), 0.5, SHOE),
];

/// Plain body boxes in plane mm, back to front.
pub fn outline(side: Side) -> &'static [PlainBox] {
    match side {
        Side::Rear => &REAR_PLAIN,
        Side::Top => &TOP_PLAIN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrations_agree_between_views() {
        // The mode dial's edge in the rear photo and its centre on top.
        let (rear_axis, _) = rear(648.75, 0.0);
        let (top_axis, _) = top(MODE.0, 0.0);
        assert!(
            (rear_axis - top_axis).abs() < 0.2,
            "{rear_axis} vs {top_axis}"
        );
        // A button centre through the swung-out photo's registration.
        let lut = OPEN.px(rear(584.05, 324.32).0, rear(584.05, 324.32).1);
        assert!(lut.distance(pos2(1107.11, 97.33)) < 0.6, "{lut:?}");
    }

    #[test]
    fn mirrored_monitor_lands_on_the_swung_out_photo() {
        let r = panel_open_px();
        let measured = Rect::from_min_max(pos2(1.1, 149.9), pos2(579.7, 526.2));
        for (a, b) in [(r.min, measured.min), (r.max, measured.max)] {
            assert!(a.distance(b) < 1.5, "{r:?} vs {measured:?}");
        }
    }

    #[test]
    fn mode_turn_puts_each_label_on_the_index() {
        for k in -12_i64..12 {
            let at = MODE_DIAL.label_angle[k.rem_euclid(10) as usize] + MODE_DIAL.turn(k);
            let off = (at - MODE_DIAL.index_angle).rem_euclid(360.0);
            assert!(off < 1e-3 || off > 360.0 - 1e-3, "{k}: {at}");
        }
    }
}
