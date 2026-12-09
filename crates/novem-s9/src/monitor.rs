// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The free-angle monitor and its two hinges.
//!
//! Body coordinates: x to the right seen from behind, y up, z out of the
//! back toward the user.

/// Pose of the free-angle monitor.
///
/// `swing` opens the monitor on the vertical hinge at the body's left edge:
/// 0° is closed against the body, 180° is flat out to the left.
/// `turn` rotates it about its horizontal axis: 0° faces the body when
/// closed, 180° faces out. It runs from −90° to 180°, and going up from 0°
/// with the monitor swung out tilts the screen to face up.
///
/// Both hinges click into place once: the swing when flat out, the turn at
/// 0° (swung out, that faces the user), with 90° more travel past it.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Monitor {
    swing: f32,
    turn: f32,
}

/// Where the screen points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Facing {
    /// Closed with the screen against the body.
    Body,
    /// Toward the user behind the camera.
    Rear,
    /// Toward the subject.
    Front,
    Up,
    Down,
    Left,
    Right,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::OUT
    }
}

impl Monitor {
    pub const SWING_MAX: f32 = 180.0;
    pub const TURN_MIN: f32 = -90.0;
    pub const TURN_MAX: f32 = 180.0;
    /// Where each hinge clicks into place.
    pub const SWING_CLICK: f32 = 180.0;
    pub const TURN_CLICK: f32 = 0.0;
    /// Below this swing the monitor is still over the body, so it can't turn.
    pub const CLEARANCE: f32 = 90.0;
    /// How close to flat the turn must be for the body to guide it flat
    /// when the monitor swings in past [`Self::CLEARANCE`].
    pub const SNAP: f32 = 15.0;

    /// Closed, screen facing out. The usual shooting position.
    pub const OUT: Self = Self::flat(0.0, 180.0);
    /// Closed with the screen against the body.
    pub const STOWED: Self = Self::flat(0.0, 0.0);
    /// Out to the left, screen facing the user.
    pub const SIDE: Self = Self::flat(180.0, 0.0);
    /// Out to the left, screen facing the subject.
    pub const FRONT: Self = Self::flat(180.0, 180.0);

    const fn flat(swing: f32, turn: f32) -> Self {
        Self { swing, turn }
    }

    pub fn swing(self) -> f32 {
        self.swing
    }

    pub fn turn(self) -> f32 {
        self.turn
    }

    /// Moves toward the wanted angles as far as the hinges let a hand push
    /// it in one go.
    pub fn moved_toward(self, swing: f32, turn: f32) -> Self {
        let swing = clamp(swing, 0.0, Self::SWING_MAX, self.swing);
        let turn = clamp(turn, Self::TURN_MIN, Self::TURN_MAX, self.turn);
        let mut next = self;
        next.try_turn(turn);
        next.try_swing(swing);
        next.try_turn(turn);
        next
    }

    fn try_turn(&mut self, turn: f32) {
        if self.swing >= Self::CLEARANCE {
            self.turn = turn;
        }
    }

    fn try_swing(&mut self, swing: f32) {
        if swing >= Self::CLEARANCE {
            self.swing = swing;
            return;
        }
        let flat = [0.0, 180.0]
            .into_iter()
            .find(|flat| (self.turn - flat).abs() <= Self::SNAP);
        match flat {
            Some(flat) => {
                self.turn = flat;
                self.swing = swing;
            }
            None => self.swing = self.swing.min(Self::CLEARANCE).max(swing),
        }
    }

    /// Unit normal of the screen in body coordinates.
    pub fn normal(self) -> [f32; 3] {
        let (s, t) = (self.swing.to_radians(), self.turn.to_radians());
        [t.cos() * s.sin(), t.sin(), -t.cos() * s.cos()]
    }

    /// Whether the panel's top edge points down, as when it's swung out
    /// and facing the user.
    pub fn is_upside_down(self) -> bool {
        self.turn.to_radians().cos() > 0.0
    }

    pub fn is_closed(self) -> bool {
        self.swing == 0.0
    }

    pub fn facing(self) -> Facing {
        if self.is_closed() && self.turn == 0.0 {
            return Facing::Body;
        }
        let [x, y, z] = self.normal();
        let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
        if az >= ax && az >= ay {
            if z > 0.0 { Facing::Rear } else { Facing::Front }
        } else if ay >= ax {
            if y > 0.0 { Facing::Up } else { Facing::Down }
        } else if x > 0.0 {
            Facing::Right
        } else {
            Facing::Left
        }
    }
}

fn clamp(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(min, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_pose(m: Monitor, swing: f32, turn: f32) {
        assert!(
            (m.swing() - swing).abs() < 1e-4 && (m.turn() - turn).abs() < 1e-4,
            "{m:?}, want ({swing}, {turn})"
        );
    }

    #[test]
    fn starts_closed_facing_out() {
        assert_eq!(Monitor::default(), Monitor::OUT);
        assert_eq!(Monitor::OUT.facing(), Facing::Rear);
        assert_eq!(Monitor::STOWED.facing(), Facing::Body);
        assert_eq!(Monitor::SIDE.facing(), Facing::Rear);
        assert_eq!(Monitor::FRONT.facing(), Facing::Front);
    }

    #[test]
    fn cannot_turn_before_clearing_the_body() {
        let m = Monitor::OUT.moved_toward(60.0, 90.0);
        assert_pose(m, 60.0, 180.0);
        let m = m.moved_toward(90.0, 90.0);
        assert_pose(m, 90.0, 90.0);
        assert_eq!(m.facing(), Facing::Up);
    }

    #[test]
    fn a_turned_screen_stops_at_the_clearance_angle() {
        let m = Monitor::SIDE.moved_toward(180.0, 60.0);
        let m = m.moved_toward(30.0, 60.0);
        assert_pose(m, 90.0, 60.0);
    }

    #[test]
    fn nearly_flat_screens_are_guided_flat() {
        let m = Monitor::SIDE.moved_toward(120.0, 170.0);
        let m = m.moved_toward(40.0, 170.0);
        assert_pose(m, 40.0, 180.0);
        let m = Monitor::SIDE
            .moved_toward(120.0, -10.0)
            .moved_toward(0.0, -10.0);
        assert_eq!(m, Monitor::STOWED);
    }

    #[test]
    fn angles_are_clamped_to_the_hinge_range() {
        let m = Monitor::SIDE.moved_toward(400.0, -300.0);
        assert_pose(m, 180.0, -90.0);
        assert_eq!(m.facing(), Facing::Down);
        let m = m.moved_toward(f32::NAN, 500.0);
        assert_pose(m, 180.0, 180.0);
    }

    #[test]
    fn turn_stays_flat_while_over_the_body() {
        let mut seed = 0x2545_f491_u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        let mut m = Monitor::OUT;
        for _ in 0..20_000 {
            m = m.moved_toward(next() * 200.0 - 10.0, next() * 300.0 - 100.0);
            assert!((0.0..=180.0).contains(&m.swing()), "{m:?}");
            assert!((-90.0..=180.0).contains(&m.turn()), "{m:?}");
            if m.swing() < Monitor::CLEARANCE {
                assert!(m.turn() == 0.0 || m.turn() == 180.0, "{m:?}");
            }
        }
    }

    #[test]
    fn both_clicks_together_face_the_user() {
        let m = Monitor::SIDE;
        assert_eq!(
            (m.swing(), m.turn()),
            (Monitor::SWING_CLICK, Monitor::TURN_CLICK)
        );
        assert_eq!(m.facing(), Facing::Rear);
        // The click sits 180° from one end of the turn, 90° from the other.
        assert_eq!(Monitor::TURN_MAX - Monitor::TURN_CLICK, 180.0);
        assert_eq!(Monitor::TURN_CLICK - Monitor::TURN_MIN, 90.0);
    }

    #[test]
    fn swung_out_facing_the_user_is_upside_down() {
        assert!(!Monitor::OUT.is_upside_down());
        assert!(Monitor::SIDE.is_upside_down());
        assert!(!Monitor::FRONT.is_upside_down());
    }

    #[test]
    fn normal_follows_both_hinges() {
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        assert!(close(Monitor::OUT.normal(), [0.0, 0.0, 1.0]));
        assert!(close(Monitor::STOWED.normal(), [0.0, 0.0, -1.0]));
        let quarter = Monitor::OUT.moved_toward(90.0, 0.0).moved_toward(90.0, 0.0);
        assert!(close(quarter.normal(), [1.0, 0.0, 0.0]), "{quarter:?}");
        assert_eq!(quarter.facing(), Facing::Right);
    }
}
