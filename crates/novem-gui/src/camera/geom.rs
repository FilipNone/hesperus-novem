// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Where everything is on the body. Positions were measured in pixels on
//! Panasonic's product photos of the black S9 (rear 1000x1000, top
//! 2000x2000, rear with the monitor out 1500x540) and turn into millimetres
//! through each photo's registration below. The photos stay in
//! `private/photos`; only these numbers are committed.

use std::f32::consts::TAU;

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};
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

/// The black frame round the glass in the rear photo, and its corner
/// radius in pixels.
pub const BEZEL_PX: Rect = Rect::from_min_max(pos2(148.0, 381.5), pos2(709.0, 765.0));
pub const BEZEL_RADIUS: f32 = 10.0;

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
        "MENU\n/SET",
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

// The plain drawing: outlines traced on the photos, in their pixels, with
// what each surface is made of.

/// Which photo an outline was traced on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Photo {
    Rear,
    Top,
    /// The rear with the monitor swung out, for the recess behind it.
    Open,
}

impl Photo {
    pub fn reg(self) -> &'static Reg {
        match self {
            Self::Rear => &REAR,
            Self::Top => &TOP,
            Self::Open => &OPEN,
        }
    }
}

/// An outline in photo pixels. Polygon points carry their corner radius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outline {
    Poly(&'static [(f32, f32, f32)]),
    Line(&'static [(f32, f32, f32)]),
    Circle((f32, f32), f32),
    /// Part of a circle, degrees clockwise from +x.
    Arc((f32, f32), f32, f32, f32),
}

impl Outline {
    pub fn closed(&self) -> bool {
        !matches!(self, Self::Line(_) | Self::Arc(..))
    }

    /// The outline in photo pixels, corners rounded and arcs split.
    pub fn px(&self) -> Vec<Pos2> {
        let arc = |c: (f32, f32), r: f32, from: f32, to: f32| {
            let n = ((to - from).abs() / 6.0).ceil().max(2.0) as usize;
            (0..=n).map(move |k| {
                let a = (from + (to - from) * k as f32 / n as f32).to_radians();
                pos2(c.0, c.1) + Vec2::angled(a) * r
            })
        };
        match *self {
            Self::Poly(pts) => fillet(pts, true),
            Self::Line(pts) => fillet(pts, false),
            Self::Circle(c, r) => {
                let mut v: Vec<Pos2> = arc(c, r, 0.0, 360.0).collect();
                v.pop();
                v
            }
            Self::Arc(c, r, from, to) => arc(c, r, from, to).collect(),
        }
    }
}

/// Rounds each corner with its radius, cutting it short where the
/// neighbouring edges are too short to hold it.
fn fillet(pts: &[(f32, f32, f32)], closed: bool) -> Vec<Pos2> {
    let n = pts.len();
    let mut out = Vec::with_capacity(n * 4);
    for (i, &(x, y, r)) in pts.iter().enumerate() {
        let p = pos2(x, y);
        let end = !closed && (i == 0 || i == n - 1);
        if r <= 0.0 || end {
            out.push(p);
            continue;
        }
        let (ax, ay, _) = pts[(i + n - 1) % n];
        let (bx, by, _) = pts[(i + 1) % n];
        let (a, b) = (pos2(ax, ay) - p, pos2(bx, by) - p);
        let (u, v) = (a.normalized(), b.normalized());
        let half = u.dot(v).clamp(-1.0, 1.0).acos() / 2.0;
        if !(1e-3..std::f32::consts::FRAC_PI_2 - 1e-3).contains(&half) {
            out.push(p);
            continue;
        }
        let d = (r / half.tan()).min(a.length() / 2.0).min(b.length() / 2.0);
        let r = d * half.tan();
        let centre = p + (u + v).normalized() * (r / half.sin());
        let (t1, t2) = (p + u * d - centre, p + v * d - centre);
        let a0 = t1.angle();
        let sweep = (t2.angle() - a0 + std::f32::consts::PI).rem_euclid(TAU) - std::f32::consts::PI;
        let k = ((sweep.abs().to_degrees() / 10.0).ceil() as usize).max(2);
        out.extend((0..=k).map(|j| centre + Vec2::angled(a0 + sweep * j as f32 / k as f32) * r));
    }
    out
}

/// What a surface is, for how it's painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Surface {
    /// Crinkle paint, its brightness at the top and the bottom of the shape.
    Paint(f32, f32),
    Leather,
    /// Bare metal at a brightness from 0 to 1.
    Metal(f32),
    /// Smooth black plastic.
    Plastic,
    /// An opening into the body.
    Hole,
    /// A status lamp, off.
    Lamp,
    /// White print.
    Ink,
    /// A line where two panels meet.
    Seam,
    /// A rounded-over edge catching the light.
    Crease,
    /// A strap lug's loop: thickness in photo pixels, then brightness as
    /// for `Metal`.
    Loop(f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relief {
    Flat,
    Raised,
    Sunk,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Part {
    pub photo: Photo,
    pub outline: Outline,
    pub surface: Surface,
    pub relief: Relief,
    /// Brightness across the part from left to right, as (fraction,
    /// factor) stops, for round surfaces reflecting the studio lights.
    pub sheen: &'static [(f32, f32)],
}

impl Part {
    const fn sheen(self, sheen: &'static [(f32, f32)]) -> Self {
        Self { sheen, ..self }
    }

    /// The outline in plane millimetres.
    pub fn mm(&self) -> Vec<(f32, f32)> {
        let reg = self.photo.reg();
        self.outline.px().into_iter().map(|p| reg.mm(p)).collect()
    }
}

const fn part(photo: Photo, outline: Outline, surface: Surface, relief: Relief) -> Part {
    Part {
        photo,
        outline,
        surface,
        relief,
        sheen: &[],
    }
}

const fn seam(photo: Photo, pts: &'static [(f32, f32, f32)]) -> Part {
    part(photo, Line(pts), Surface::Seam, Flat)
}

/// A rounded box in photo pixels.
macro_rules! rounded {
    ($x0:expr, $y0:expr, $x1:expr, $y1:expr, $r:expr) => {
        Outline::Poly(&[
            ($x0, $y0, $r),
            ($x1, $y0, $r),
            ($x1, $y1, $r),
            ($x0, $y1, $r),
        ])
    };
}

use Outline::{Arc, Circle, Line, Poly};
use Photo::{Open, Rear, Top};
use Relief::{Flat, Raised, Sunk};
use Surface::{Crease, Hole, Ink, Lamp, Leather, Metal, Paint, Plastic};

/// The rear silhouette. The top steps down 20 px where the mode dial
/// starts.
const REAR_BODY: &[(f32, f32, f32)] = &[
    (41.5, 773.0, 14.0),
    (41.5, 229.0, 6.0),
    (572.0, 229.0, 4.0),
    (592.0, 249.0, 4.0),
    (957.5, 249.0, 7.0),
    (957.5, 773.0, 14.0),
];

/// The top plate seen from behind, down to the seam above the rear face.
const REAR_SHOULDER: &[(f32, f32, f32)] = &[
    (41.5, 263.0, 0.0),
    (41.5, 229.0, 6.0),
    (572.0, 229.0, 4.0),
    (592.0, 249.0, 4.0),
    (957.5, 249.0, 7.0),
    (957.5, 263.0, 0.0),
];

/// The monitor's footprint, the edge of the recess it closes into.
const RECESS: &[(f32, f32, f32)] = &[
    (115.0, 377.3, 19.3),
    (717.9, 377.3, 19.3),
    (717.9, 771.3, 19.3),
    (115.0, 771.3, 19.3),
];

/// Back to front. The thumb rest is a raised block with a leather inlay;
/// the column on the left carries the monitor's hinge.
const REAR_PARTS: &[Part] = &[
    part(
        Rear,
        rounded!(8.0, 293.0, 42.0, 306.0, 6.0),
        Metal(0.28),
        Raised,
    ),
    part(
        Rear,
        rounded!(957.0, 293.0, 990.0, 306.0, 6.0),
        Metal(0.28),
        Raised,
    ),
    part(Rear, Poly(REAR_BODY), Paint(1.0, 0.92), Raised),
    part(Rear, Poly(REAR_SHOULDER), Paint(1.45, 0.95), Flat),
    seam(Rear, &[(42.0, 263.0, 0.0), (957.0, 263.0, 0.0)]),
    part(
        Rear,
        Line(&[(44.0, 250.0, 0.0), (578.0, 250.0, 0.0)]),
        Crease,
        Flat,
    ),
    part(Rear, Poly(RECESS), Surface::Seam, Flat),
    part(
        Open,
        rounded!(660.0, 170.0, 698.0, 500.0, 3.0),
        Paint(0.8, 0.8),
        Sunk,
    ),
    part(
        Open,
        Arc((630.8, 337.5), 177.2, -62.7, 62.7),
        Surface::Seam,
        Flat,
    ),
    part(Open, Circle((1213.0, 165.0), 9.0), Paint(1.3, 1.1), Raised),
    part(Open, Circle((1213.0, 510.0), 9.0), Paint(1.3, 1.1), Raised),
    seam(
        Rear,
        &[
            (726.0, 264.0, 0.0),
            (726.0, 372.0, 9.0),
            (957.0, 372.0, 0.0),
        ],
    ),
    part(
        Rear,
        Line(&[(904.0, 268.0, 0.0), (904.0, 371.0, 0.0)]),
        Crease,
        Flat,
    ),
    part(
        Rear,
        rounded!(742.0, 278.0, 898.0, 368.0, 7.0),
        Leather,
        Sunk,
    ),
    part(
        Rear,
        rounded!(44.0, 288.0, 68.0, 387.0, 7.0),
        Paint(1.2, 1.0),
        Raised,
    ),
    seam(Rear, &[(60.0, 306.0, 0.0), (60.0, 370.0, 0.0)]),
    // The hinge: two round knuckles on the body and the monitor's flat leaf
    // between them.
    part(
        Rear,
        rounded!(44.0, 400.0, 111.0, 506.0, 2.0),
        Paint(1.15, 1.0),
        Raised,
    ),
    part(
        Rear,
        rounded!(46.0, 506.0, 110.0, 631.0, 2.0),
        Paint(0.95, 0.9),
        Raised,
    ),
    part(
        Rear,
        rounded!(44.0, 631.0, 111.0, 756.0, 2.0),
        Paint(1.15, 1.0),
        Raised,
    ),
    part(
        Rear,
        Line(&[(76.0, 404.0, 0.0), (76.0, 502.0, 0.0)]),
        Crease,
        Flat,
    ),
    part(
        Rear,
        Line(&[(76.0, 635.0, 0.0), (76.0, 752.0, 0.0)]),
        Crease,
        Flat,
    ),
    seam(Rear, &[(948.0, 482.0, 0.0), (948.0, 652.0, 0.0)]),
    part(Rear, rounded!(256.0, 316.0, 289.0, 322.0, 3.0), Hole, Sunk),
    part(Rear, rounded!(255.0, 329.0, 288.0, 335.0, 3.0), Hole, Sunk),
    part(Rear, Circle((824.9, 726.5), 4.0), Lamp, Flat),
    part(
        Rear,
        Circle((CONTROL_DIAL.0, CONTROL_DIAL.1), 47.6),
        Hole,
        Flat,
    ),
    part(
        Rear,
        Circle((CONTROL_DIAL.0, CONTROL_DIAL.1), 46.4),
        Plastic,
        Raised,
    ),
    // The hot shoe's rails end-on, and the mode dial's lever behind them.
    part(
        Rear,
        rounded!(313.0, 224.0, 345.0, 262.0, 3.0),
        Metal(0.24),
        Raised,
    ),
    part(
        Rear,
        rounded!(436.0, 224.0, 468.0, 262.0, 3.0),
        Metal(0.24),
        Raised,
    ),
    part(Rear, rounded!(318.0, 229.0, 340.0, 250.0, 2.0), Hole, Sunk),
    part(Rear, rounded!(441.0, 229.0, 463.0, 250.0, 2.0), Hole, Sunk),
    part(
        Rear,
        rounded!(322.0, 250.0, 366.0, 262.0, 1.0),
        Metal(0.42),
        Flat,
    ),
    part(
        Rear,
        rounded!(413.0, 250.0, 458.0, 262.0, 1.0),
        Metal(0.42),
        Flat,
    ),
    part(
        Rear,
        Line(&[(345.0, 248.0, 0.0), (436.0, 248.0, 0.0)]),
        Crease,
        Flat,
    ),
    part(
        Rear,
        Poly(&[
            (703.0, 252.0, 0.0),
            (703.0, 229.0, 3.0),
            (733.0, 226.0, 3.0),
            (740.0, 236.0, 3.0),
            (740.0, 252.0, 0.0),
        ]),
        Plastic,
        Raised,
    ),
];

/// The top view's outline. The ends nearly mirror each other down to the
/// grip; the monitor's hinge column sticks out at the bottom left.
const TOP_BODY: &[(f32, f32, f32)] = &[
    (107.0, 1348.0, 22.0),
    (100.0, 1259.0, 0.0),
    (86.0, 1094.0, 0.0),
    (76.0, 1040.0, 0.0),
    (72.2, 990.0, 0.0),
    (74.0, 930.0, 0.0),
    (84.0, 878.0, 10.0),
    (104.0, 836.0, 20.0),
    (132.0, 803.0, 20.0),
    (170.0, 777.0, 20.0),
    (225.0, 766.0, 0.0),
    (1774.0, 766.0, 0.0),
    (1829.0, 777.0, 20.0),
    (1867.0, 803.0, 20.0),
    (1895.0, 836.0, 20.0),
    (1915.0, 878.0, 10.0),
    (1925.0, 930.0, 0.0),
    (1926.9, 990.0, 0.0),
    (1916.0, 1080.0, 0.0),
    (1908.0, 1164.0, 0.0),
    (1899.0, 1202.0, 0.0),
    (1885.0, 1240.0, 0.0),
    (1866.0, 1280.0, 14.0),
    (1838.0, 1314.0, 10.0),
    (1786.0, 1312.0, 10.0),
    (1748.0, 1275.0, 14.0),
    (1704.0, 1261.0, 10.0),
    (1472.0, 1261.0, 10.0),
    (1430.0, 1297.5, 4.0),
    (250.0, 1297.5, 0.0),
    (247.0, 1348.0, 4.0),
];

/// The raised top plate; the body around it is the lower shoulder.
const TOP_DECK: &[(f32, f32, f32)] = &[
    (84.0, 1100.0, 0.0),
    (74.0, 1040.0, 0.0),
    (72.2, 990.0, 0.0),
    (74.0, 930.0, 0.0),
    (84.0, 878.0, 10.0),
    (104.0, 836.0, 20.0),
    (132.0, 803.0, 20.0),
    (170.0, 777.0, 20.0),
    (225.0, 766.0, 0.0),
    (1774.0, 766.0, 0.0),
    (1829.0, 777.0, 20.0),
    (1867.0, 803.0, 20.0),
    (1895.0, 836.0, 20.0),
    (1915.0, 878.0, 10.0),
    (1925.0, 930.0, 0.0),
    (1926.9, 990.0, 0.0),
    (1916.0, 1080.0, 0.0),
    (1902.0, 1150.0, 30.0),
    (1880.0, 1190.0, 30.0),
    (1830.0, 1212.0, 0.0),
    (1165.0, 1213.0, 0.0),
    (1150.0, 1199.0, 0.0),
    (160.0, 1198.0, 70.0),
];

/// The hot shoe's slot, where the deck shows through the plate.
const SHOE_SLOT: &[(f32, f32, f32)] = &[
    (764.0, 1018.0, 0.0),
    (764.0, 1032.0, 0.0),
    (728.0, 1072.0, 30.0),
    (728.0, 1148.0, 0.0),
    (737.0, 1158.0, 9.0),
    (728.0, 1168.0, 0.0),
    (728.0, 1215.0, 0.0),
    (832.0, 1215.0, 0.0),
    (832.0, 1168.0, 0.0),
    (823.0, 1158.0, 9.0),
    (832.0, 1148.0, 0.0),
    (832.0, 1072.0, 30.0),
    (797.0, 1032.0, 0.0),
    (797.0, 1018.0, 0.0),
];

/// Back to front: lugs and the lens mount behind the body, then the deck
/// and what sits on it.
const TOP_PARTS: &[Part] = &[
    part(
        Top,
        Line(&[
            (110.0, 850.0, 0.0),
            (38.0, 850.0, 20.0),
            (22.0, 1033.0, 22.0),
            (110.0, 1033.0, 0.0),
        ]),
        Surface::Loop(28.0, 0.26),
        Flat,
    ),
    part(
        Top,
        Line(&[
            (1889.1, 850.0, 0.0),
            (1961.1, 850.0, 20.0),
            (1977.1, 1033.0, 22.0),
            (1889.1, 1033.0, 0.0),
        ]),
        Surface::Loop(28.0, 0.26),
        Flat,
    ),
    part(
        Top,
        Poly(&[
            (300.0, 684.0, 0.0),
            (322.0, 662.0, 6.0),
            (1230.0, 662.0, 6.0),
            (1252.0, 684.0, 0.0),
        ]),
        Metal(0.62),
        Flat,
    )
    .sheen(&[
        (0.0, 1.3),
        (0.1, 0.7),
        (0.27, 1.15),
        (0.5, 0.75),
        (0.75, 1.35),
        (0.9, 0.95),
        (1.0, 0.85),
    ]),
    part(
        Top,
        rounded!(1062.0, 645.0, 1094.0, 663.0, 3.0),
        Metal(0.7),
        Raised,
    ),
    part(
        Top,
        Poly(&[
            (285.0, 766.0, 0.0),
            (285.0, 697.0, 10.0),
            (297.0, 684.0, 0.0),
            (1262.0, 684.0, 0.0),
            (1262.0, 766.0, 0.0),
        ]),
        Paint(1.1, 0.9),
        Flat,
    )
    // Column means of the photo: dark ends, highlights at 27 % and 79 %.
    .sheen(&[
        (0.0, 0.5),
        (0.12, 0.6),
        (0.27, 1.8),
        (0.42, 0.85),
        (0.6, 0.6),
        (0.79, 2.3),
        (0.9, 1.1),
        (1.0, 0.6),
    ]),
    part(
        Top,
        Poly(&[
            (1262.0, 766.0, 0.0),
            (1262.0, 701.0, 0.0),
            (1346.0, 701.0, 8.0),
            (1356.0, 711.0, 0.0),
            (1356.0, 766.0, 0.0),
        ]),
        Paint(1.2, 1.0),
        Raised,
    ),
    part(Top, Poly(TOP_BODY), Paint(0.85, 0.8), Raised),
    part(Top, Poly(TOP_DECK), Paint(1.08, 1.0), Raised),
    seam(Top, &[(1152.0, 768.0, 0.0), (1152.0, 1199.0, 0.0)]),
    part(Top, rounded!(636.0, 840.0, 689.0, 850.0, 5.0), Hole, Sunk),
    part(Top, rounded!(869.0, 840.0, 924.0, 851.0, 5.5), Hole, Sunk),
    part(Top, rounded!(626.0, 958.0, 936.0, 1215.0, 2.0), Hole, Sunk),
    part(
        Top,
        rounded!(688.0, 968.0, 872.0, 1215.0, 0.0),
        Metal(0.30),
        Flat,
    ),
    part(Top, Poly(SHOE_SLOT), Paint(1.0, 1.0), Sunk),
    part(
        Top,
        Poly(&[
            (762.0, 1024.0, 0.0),
            (762.0, 982.0, 17.0),
            (797.0, 982.0, 17.0),
            (797.0, 1024.0, 0.0),
        ]),
        Metal(0.36),
        Raised,
    ),
    part(Top, Circle((779.5, 996.0), 9.0), Hole, Sunk),
    part(
        Top,
        rounded!(632.0, 962.0, 688.0, 1198.0, 5.0),
        Metal(0.22),
        Raised,
    ),
    part(
        Top,
        rounded!(872.0, 962.0, 931.0, 1198.0, 5.0),
        Metal(0.22),
        Raised,
    ),
    part(
        Top,
        rounded!(1081.0, 1058.0, 1118.0, 1072.0, 7.0),
        Ink,
        Flat,
    ),
    part(Top, Circle((1302.0, 841.0), 7.0), Lamp, Flat),
    part(
        Top,
        Poly(&[
            (1450.0, 1080.0, 0.0),
            (1490.0, 1085.0, 4.0),
            (1502.0, 1097.0, 4.0),
            (1497.0, 1135.0, 8.0),
            (1478.0, 1172.0, 8.0),
            (1462.0, 1192.0, 4.0),
            (1420.0, 1197.0, 4.0),
            (1400.0, 1186.0, 0.0),
            (1408.6, 1172.0, 0.0),
            (1425.6, 1151.0, 0.0),
            (1438.9, 1127.4, 0.0),
            (1447.9, 1102.8, 0.0),
        ]),
        Paint(0.45, 0.35),
        Sunk,
    ),
];

pub fn parts(side: Side) -> &'static [Part] {
    match side {
        Side::Rear => REAR_PARTS,
        Side::Top => TOP_PARTS,
    }
}

/// Printing that isn't a button's own label.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Print {
    /// Lettering and its cap height in photo pixels.
    Text(&'static str, f32),
    Trash,
    FocalPlane,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub photo: Photo,
    pub at: (f32, f32),
    pub print: Print,
}

const REAR_MARKS: &[Mark] = &[Mark {
    photo: Rear,
    at: (747.0, 708.0),
    print: Print::Trash,
}];

const TOP_MARKS: &[Mark] = &[
    Mark {
        photo: Top,
        at: (1539.0, 1126.5),
        print: Print::Text("ON", 27.0),
    },
    Mark {
        photo: Top,
        at: (1516.5, 1191.5),
        print: Print::Text("OFF", 27.0),
    },
    Mark {
        photo: Top,
        at: (1833.0, 956.0),
        print: Print::FocalPlane,
    },
];

pub fn marks(side: Side) -> &'static [Mark] {
    match side {
        Side::Rear => REAR_MARKS,
        Side::Top => TOP_MARKS,
    }
}

/// Icons on the left and bottom of the pad, rear px: AF area, drive mode
/// and self-timer.
pub const AF_ICON: (f32, f32) = rear(788.8, 574.7);
pub const DRIVE_ICON: (f32, f32) = rear(818.0, 610.75);
pub const TIMER_ICON: (f32, f32) = rear(836.5, 612.0);

/// Millimetres per rear photo pixel and per top photo pixel.
pub const REAR_PX: f32 = rear_len(1.0);
pub const TOP_PX: f32 = top_len(1.0);

/// Rings of the shutter and front dial from above, measured out from the
/// centre: cap, collar, the dial's flat top, its bevel, then teeth.
pub const SHUTTER_CAP: f32 = top_len(61.0);
pub const FRONT_COLLAR: f32 = top_len(81.0);
pub const FRONT_BEVEL: (f32, f32) = (top_len(114.0), top_len(120.0));
/// The mode dial's flat face inside its teeth.
pub const MODE_FACE: f32 = top_len(134.0);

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
