// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Pointer gestures that turn into control input: dial drags, wheel
//! notches, the two-stage shutter, and monitor drags.

use std::f32::consts::{PI, TAU};

use eframe::egui::{Event, MouseWheelUnit, Pos2, Vec2};
use novem_s9::{Monitor, ShutterStage};

use super::space::V3;

/// Pointer travel that turns a half press into a full press.
pub const FULL_PRESS_DRAG: f32 = 8.0;
/// A click shorter than this fires the shutter.
pub const QUICK_CLICK: f64 = 0.2;
/// Pointer travel before a monitor drag picks a hinge.
pub const PICK: f32 = 6.0;
/// How close a hinge has to come to a stop to snap into it, degrees.
pub const CLICK: f32 = 15.0;

/// Detents collected from drags and the wheel, clockwise counting up.
///
/// A drag clicks over once it's past halfway to the next detent, and the
/// part left over is what the dial shows between detents.
#[derive(Debug, Default, Clone, Copy)]
pub struct Turn {
    last_angle: Option<f32>,
    drag: f32,
    wheel: f32,
}

impl Turn {
    fn take(&mut self) -> i32 {
        let drag = self.drag.round();
        let wheel = self.wheel.trunc();
        self.drag -= drag;
        self.wheel -= wheel;
        (drag + wheel) as i32
    }

    /// Forgets the drag, so the next press starts from rest.
    pub fn release(&mut self) {
        self.last_angle = None;
        self.drag = 0.0;
    }

    /// How far the drag has turned past the last detent, in detents.
    pub fn residual(&self) -> f32 {
        self.drag
    }

    /// Dragging around `centre` with the button held at `held`: one detent
    /// every `detent` radians. The hub within `dead` points of the centre
    /// doesn't turn.
    pub fn around(&mut self, held: Pos2, centre: Pos2, detent: f32, dead: f32) -> i32 {
        if held.distance(centre) > dead {
            let angle = (held - centre).angle();
            if let Some(last) = self.last_angle {
                self.drag += wrap_angle(angle - last) / detent;
            }
            self.last_angle = Some(angle);
        } else {
            self.last_angle = None;
        }
        self.take()
    }

    /// Dragging sideways along a dial seen edge-on, `dx` points this frame:
    /// one detent every `pitch` points, leftward counting up like a thumb
    /// rolling the near side.
    pub fn along(&mut self, dx: f32, pitch: f32) -> i32 {
        self.drag -= dx / pitch;
        self.take()
    }

    pub fn wheel(&mut self, notches: f32) -> i32 {
        self.wheel += notches;
        self.take()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ShutterPress {
    time: f64,
    origin: Pos2,
    travel: f32,
}

/// Mouse state of the shutter button, given where the button is held and
/// whether a click landed on it: the stage, and whether a quick click just
/// ended.
pub fn shutter(
    held: Option<Pos2>,
    clicked: bool,
    now: f64,
    press: &mut Option<ShutterPress>,
) -> (ShutterStage, bool) {
    if let Some(at) = held {
        let p = press.get_or_insert(ShutterPress {
            time: now,
            origin: at,
            travel: 0.0,
        });
        p.travel = p.travel.max(at.distance(p.origin));
        let stage = if at.y - p.origin.y >= FULL_PRESS_DRAG {
            ShutterStage::Full
        } else {
            ShutterStage::Half
        };
        (stage, false)
    } else if let Some(p) = press.take() {
        let click = now - p.time < QUICK_CLICK && p.travel < FULL_PRESS_DRAG;
        (ShutterStage::Released, click)
    } else {
        (ShutterStage::Released, clicked)
    }
}

/// One of the monitor's two hinges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hinge {
    /// The vertical one: moves the panel sideways on screen.
    Swing,
    /// The horizontal one: moves it up and down.
    Turn,
}

impl Hinge {
    /// The part of a screen vector this hinge follows.
    pub fn along(self, d: Vec2) -> f32 {
        match self {
            Self::Swing => d.x,
            Self::Turn => d.y,
        }
    }

    pub fn angle(self, m: Monitor) -> f32 {
        match self {
            Self::Swing => m.swing(),
            Self::Turn => m.turn(),
        }
    }

    pub fn range(self) -> (f32, f32) {
        match self {
            Self::Swing => (0.0, Monitor::SWING_MAX),
            Self::Turn => (Monitor::TURN_MIN, Monitor::TURN_MAX),
        }
    }

    /// Angles the mouse snaps to: the click, and the flat end.
    pub fn stops(self) -> [f32; 2] {
        match self {
            Self::Swing => [0.0, Monitor::SWING_CLICK],
            Self::Turn => [Monitor::TURN_CLICK, Monitor::TURN_MAX],
        }
    }

    pub fn snap(self, angle: f32) -> f32 {
        self.stops()
            .into_iter()
            .find(|s| (angle - s).abs() <= CLICK)
            .unwrap_or(angle)
    }

    /// Whether the hinge sits in a click or against an end.
    pub fn resting(self, m: Monitor) -> bool {
        let a = self.angle(m);
        let (lo, hi) = self.range();
        a == lo || a == hi || self.stops().contains(&a)
    }

    /// The pose with this hinge moved toward `angle`.
    pub fn moved(self, m: Monitor, angle: f32) -> Monitor {
        match self {
            Self::Swing => m.moved_toward(angle, m.turn()),
            Self::Turn => m.moved_toward(m.swing(), angle),
        }
    }
}

/// A monitor drag in progress. It moves one hinge at a time: the first
/// clear sideways or up-and-down move picks it, and the other hinge can
/// only take over while this one rests in a click or against an end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grab {
    /// The panel point under the pointer at the press, in closed-pose
    /// millimetres.
    pub point: V3,
    /// Where the pointer pressed.
    pub start: Pos2,
    pub hinge: Option<Hinge>,
    /// Which way round the hinge goes for this stroke, ±1.
    pub branch: f32,
    /// Pointer minus the grabbed point on screen when the hinge was picked.
    pub offset: Vec2,
    /// Where the pointer was when the hinge came to rest.
    pub rest: Option<Pos2>,
}

impl Grab {
    pub fn new(point: V3, at: Pos2) -> Self {
        Self {
            point,
            start: at,
            hinge: None,
            branch: 1.0,
            offset: Vec2::ZERO,
            rest: None,
        }
    }

    /// The hinge a move of `d` asks for, once it's long enough.
    pub fn pick(d: Vec2) -> Option<Hinge> {
        if d.length() < PICK {
            None
        } else if d.x.abs() >= d.y.abs() {
            Some(Hinge::Swing)
        } else {
            Some(Hinge::Turn)
        }
    }
}

/// Wheel movement in notches. Trackpads report points, so 40 points count as
/// one notch.
pub fn wheel_notches(events: &[Event]) -> Vec2 {
    events.iter().fold(Vec2::ZERO, |sum, event| match event {
        Event::MouseWheel { unit, delta, .. } => {
            sum + match unit {
                MouseWheelUnit::Line => *delta,
                MouseWheelUnit::Point => *delta / 40.0,
                MouseWheelUnit::Page => *delta * 4.0,
            }
        }
        _ => sum,
    })
}

pub fn wrap_angle(a: f32) -> f32 {
    (a + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn a_new_press_starts_from_rest() {
        let c = pos2(0.0, 0.0);
        let mut t = Turn::default();
        let detent = 15f32.to_radians();
        let at = |deg: f32| c + Vec2::angled(deg.to_radians()) * 50.0;
        t.around(at(0.0), c, detent, 5.0);
        assert_eq!(t.around(at(40.0), c, detent, 5.0), 3);
        t.release();
        // Pressing again far round the ring must not count the gap.
        assert_eq!(t.around(at(200.0), c, detent, 5.0), 0);
        assert_eq!(t.residual(), 0.0);
    }

    #[test]
    fn drags_click_over_halfway() {
        let mut t = Turn::default();
        assert_eq!(t.along(-4.0, 10.0), 0);
        assert!((t.residual() - 0.4).abs() < 1e-6);
        assert_eq!(t.along(-2.0, 10.0), 1);
        assert!((t.residual() + 0.4).abs() < 1e-6);
    }

    #[test]
    fn hinges_snap_into_their_clicks() {
        assert_eq!(Hinge::Swing.snap(171.0), Monitor::SWING_CLICK);
        assert_eq!(Hinge::Swing.snap(5.0), 0.0);
        assert_eq!(Hinge::Swing.snap(120.0), 120.0);
        assert_eq!(Hinge::Turn.snap(-9.0), Monitor::TURN_CLICK);
        assert_eq!(Hinge::Turn.snap(-60.0), -60.0);
        assert!(Hinge::Turn.resting(Monitor::SIDE));
        assert!(!Hinge::Swing.resting(Monitor::SIDE.moved_toward(150.0, 0.0)));
    }

    #[test]
    fn the_longer_side_of_a_move_picks_the_hinge() {
        assert_eq!(Grab::pick(vec2(3.0, 2.0)), None);
        assert_eq!(Grab::pick(vec2(-9.0, 4.0)), Some(Hinge::Swing));
        assert_eq!(Grab::pick(vec2(2.0, 7.0)), Some(Hinge::Turn));
    }
}
