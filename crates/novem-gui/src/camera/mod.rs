// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The camera body on screen: rear view above top view, drawn from the
//! product photos when they're in `private/photos`, plainly otherwise.

mod draw;
mod finish;
mod geom;
mod gesture;
pub mod monitor;
mod photo;
mod plain;
mod print;
mod skin;
pub mod space;

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{Color32, CursorIcon, FontId, Id, Pos2, Rect, Sense, TextureId, Ui, vec2};
use novem_s9::{Button, Dial, InputState, Monitor, RunState, ShutterStage};

use crate::keymap::{self, Action};
use gesture::{Grab, ShutterPress, Turn};
use monitor::Projected;
use space::{Layout, Side, View};

pub use geom::Kind;

/// Gap between the rear and top views, in millimetres.
const VIEW_GAP: f32 = 6.0;
/// `Sense::click()` makes widgets focusable, and then Space or Enter would
/// "click" the focused control. Space is the shutter key, so skip focus.
const SENSE: Sense = Sense::CLICK.union(Sense::DRAG);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    Button(Button),
    Shutter,
    Dial(Dial),
    ModeDial,
    Power,
    /// The touch panel on the monitor.
    Lcd,
    /// The monitor as something to swing and turn.
    Monitor,
}

impl Control {
    fn cursor(self) -> CursorIcon {
        match self {
            Self::Dial(_) | Self::ModeDial | Self::Monitor => CursorIcon::Grab,
            Self::Lcd => CursorIcon::Crosshair,
            _ => CursorIcon::PointingHand,
        }
    }

    fn tooltip(self, input: &InputState) -> String {
        let (name, keys) = match self {
            Self::Button(button) => {
                let name = match button.fn_number() {
                    Some(n) => format!("{}  ·  Fn{n}", button.label()),
                    None => button.label().to_owned(),
                };
                (name, keymap::keys_for(|a| a == Action::Hold(button)))
            }
            Self::Shutter => (
                "Shutter · drag down for a full press".to_owned(),
                format!(
                    "{} half  ·  {} full",
                    keymap::keys_for(|a| a == Action::Shutter(ShutterStage::Half)),
                    keymap::keys_for(|a| a == Action::Shutter(ShutterStage::Full)),
                ),
            ),
            Self::Dial(dial) => (
                match dial {
                    Dial::Front => "Front dial",
                    Dial::Control => "Control dial",
                }
                .to_owned(),
                keymap::keys_for(|a| matches!(a, Action::Rotate(d, _) if d == dial)),
            ),
            Self::ModeDial => (
                format!("Mode dial  ·  {}", input.mode_dial.label()),
                keymap::keys_for(|a| matches!(a, Action::Mode(_))),
            ),
            Self::Power => (
                format!("Power  ·  {}", if input.power { "on" } else { "off" }),
                keymap::keys_for(|a| a == Action::Power),
            ),
            Self::Lcd => ("Touch screen".to_owned(), String::new()),
            Self::Monitor => (
                "Monitor · drag sideways to swing, up or down to turn\nDouble-click to flip"
                    .to_owned(),
                keymap::keys_for(|a| a == Action::Monitor),
            ),
        };
        if keys.is_empty() {
            name
        } else {
            format!("{name}\n{keys}")
        }
    }
}

/// What the mouse asked for this frame.
#[derive(Debug, Default)]
pub struct Pointer {
    pub held: Vec<Button>,
    pub shutter: ShutterStage,
    pub shutter_click: bool,
    pub touch: Option<(u16, u16)>,
    pub taps: Vec<Action>,
    /// New monitor pose while it's being dragged.
    pub monitor: Option<Monitor>,
    /// Double-click on the monitor.
    pub flip: bool,
}

#[derive(Debug)]
pub struct Scene<'a> {
    pub input: &'a InputState,
    pub run_state: &'a RunState,
    pub lcd: TextureId,
    /// Unwrapped mode dial position, so the dial keeps turning one way.
    pub mode_steps: i64,
}

/// What the pointer is over, most specific first.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Spot(usize),
    Lcd(Side),
    Monitor(Side, Grab),
}

impl Target {
    fn control(self) -> Control {
        match self {
            Self::Spot(i) => geom::SPOTS[i].kind.control(),
            Self::Lcd(_) => Control::Lcd,
            Self::Monitor(..) => Control::Monitor,
        }
    }
}

#[derive(Debug)]
pub struct Camera {
    skin: skin::Skin,
    /// Paint and leather for the plain drawing, made on first use.
    finish: Option<finish::Finish>,
    active: Option<Target>,
    turns: HashMap<usize, Turn>,
    shutter: Option<ShutterPress>,
    /// Shown near the monitor when the hinge refuses a turn.
    blocked_since: Option<f64>,
    /// The dial being dragged and how far it shows past the detents the
    /// machine has, clockwise.
    live: Option<(Control, f32)>,
}

impl Camera {
    pub fn new(private: Option<PathBuf>) -> Self {
        Self::with_skin(skin::Skin::load(private))
    }

    /// No photos: always the plain drawing. Used by tests.
    #[cfg(test)]
    pub fn plain() -> Self {
        Self::with_skin(skin::Skin::missing("plain drawing requested"))
    }

    fn with_skin(skin: skin::Skin) -> Self {
        Self {
            skin,
            finish: None,
            active: None,
            turns: HashMap::new(),
            shutter: None,
            blocked_since: None,
            live: None,
        }
    }

    /// Whether the "swing it out first" hint is up.
    #[cfg(test)]
    pub fn hinting(&self) -> bool {
        self.blocked_since.is_some()
    }

    #[cfg(test)]
    pub fn ready(&self) -> bool {
        matches!(self.skin.status, skin::Status::Ready(_))
    }

    /// Why the photos aren't in use, if they aren't.
    pub fn skin_note(&self) -> Option<&str> {
        match &self.skin.status {
            skin::Status::Missing(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn layout(area: Rect) -> Layout {
        Layout::fit(area, geom::rear_extent(), geom::top_extent(), VIEW_GAP)
    }

    fn projected(layout: &Layout, side: Side, pose: Monitor) -> Projected {
        let opacity = match side {
            Side::Rear => 1.0,
            // From above the monitor only shows closed or flat out; its
            // sweep would run off the view.
            Side::Top => {
                let s = pose.swing();
                let edge = s.min(Monitor::SWING_MAX - s);
                (1.0 - edge / 8.0).clamp(0.0, 1.0)
            }
        };
        Projected {
            view: *layout.view(side),
            pose,
            geometry: geom::monitor(side),
            arm: geom::ARM,
            opacity,
        }
    }

    /// Screen centre of a control, for tests.
    #[cfg(test)]
    pub fn locate(layout: &Layout, control: Control, pose: Monitor) -> Pos2 {
        if control == Control::Lcd {
            return Self::projected(layout, Side::Rear, pose).lcd_centre();
        }
        let spot = geom::SPOTS
            .iter()
            .find(|s| s.kind.control() == control)
            .expect("control has a spot");
        spot.shape.centre(layout.view(spot.side))
    }

    fn hit(&self, layout: &Layout, input: &InputState, p: Pos2) -> Option<Target> {
        for side in [Side::Rear, Side::Top] {
            let m = Self::projected(layout, side, input.monitor);
            if m.touch(p).is_some() {
                return Some(Target::Lcd(side));
            }
            if let Some(point) = m.grab(p) {
                return Some(Target::Monitor(side, Grab::new(point, p)));
            }
        }
        geom::SPOTS
            .iter()
            .position(|s| s.shape.contains(layout.view(s.side), p))
            .map(Target::Spot)
    }

    /// Reads the mouse, then draws the camera.
    pub fn ui(&mut self, ui: &mut Ui, area: Rect, scene: &Scene<'_>) -> Pointer {
        let layout = Self::layout(area);
        let pointer = self.interact(ui, &layout, area, scene);
        let textures = self.skin.poll(ui.ctx()).cloned();
        let fade =
            ui.animate_bool_with_time(Id::unique("novem-skin-fade"), textures.is_some(), 0.4);
        if fade < 1.0 && self.finish.is_none() {
            self.finish = Some(finish::Finish::load(ui.ctx()));
        }
        let finish = self.finish.as_ref().filter(|_| fade < 1.0);
        draw::paint(
            ui,
            &draw::Frame {
                layout: &layout,
                scene,
                textures: textures.as_ref(),
                finish,
                photo: fade,
                hovered: self.hover_target(ui, &layout, scene.input),
                active: self.active,
                blocked: self.blocked_since,
                live: self.live,
            },
        );
        pointer
    }

    fn hover_target(&self, ui: &Ui, layout: &Layout, input: &InputState) -> Option<Target> {
        self.active.or_else(|| {
            ui.input(|i| i.pointer.hover_pos())
                .and_then(|p| self.hit(layout, input, p))
        })
    }

    fn interact(&mut self, ui: &mut Ui, layout: &Layout, area: Rect, scene: &Scene<'_>) -> Pointer {
        let input = scene.input;
        let response = ui.interact(area, Id::unique("novem-camera"), SENSE);
        let (pos, wheel, now) = ui.input(|i| {
            (
                i.pointer.latest_pos(),
                gesture::wheel_notches(&i.events),
                i.time,
            )
        });
        let down = response.is_pointer_button_down_on();
        let hovered = pos.and_then(|p| self.hit(layout, input, p));
        let mut out = Pointer::default();

        let before = self.active;
        if down && self.active.is_none() {
            self.active = hovered;
        }
        if !down && !response.clicked() {
            self.active = None;
        }
        // Start each press from rest, so a click can't turn a dial.
        if self.active != before {
            for t in [before, self.active] {
                if let Some(Target::Spot(i)) = t {
                    self.turns.entry(i).or_default().release();
                }
            }
        }
        self.live = None;
        let active = if down { self.active } else { None };
        let clicked = response.clicked().then_some(hovered).flatten();

        if let Some(target) = active.or(hovered) {
            let control = target.control();
            ui.ctx().set_cursor_icon(
                if active.is_some() && control.cursor() == CursorIcon::Grab {
                    CursorIcon::Grabbing
                } else {
                    control.cursor()
                },
            );
            if active.is_none() {
                response.clone().on_hover_ui_at_pointer(|ui| {
                    ui.label(control.tooltip(input));
                });
            }
        }

        // Shutter, held or clicked.
        let shutter_spot = geom::SPOTS.iter().position(|s| s.kind == Kind::Shutter);
        let on_shutter = |t: Option<Target>| matches!((t, shutter_spot), (Some(Target::Spot(i)), Some(s)) if i == s);
        let held = pos.filter(|_| on_shutter(active));
        let (stage, click) = gesture::shutter(held, on_shutter(clicked), now, &mut self.shutter);
        out.shutter = stage;
        out.shutter_click = click;

        match active {
            Some(Target::Spot(i)) => self.drag_spot(i, layout, pos, &response, &mut out, input),
            Some(Target::Lcd(side)) => {
                let m = Self::projected(layout, side, input.monitor);
                out.touch = pos.and_then(|p| m.touch(p));
            }
            Some(Target::Monitor(side, mut grab)) => {
                if let Some(p) = pos {
                    let m = Self::projected(layout, side, input.monitor);
                    let dragged = m.drag(&mut grab, p);
                    self.active = Some(Target::Monitor(side, grab));
                    if dragged.refused {
                        self.blocked_since.get_or_insert(now);
                    } else {
                        self.blocked_since = None;
                    }
                    if dragged.moved {
                        out.monitor = Some(dragged.pose);
                    }
                }
            }
            None => self.blocked_since = None,
        }

        if let Some(Target::Spot(i)) = clicked
            && geom::SPOTS[i].kind == Kind::Lever
        {
            out.taps.push(Action::Power);
        }
        if response.double_clicked() && matches!(hovered, Some(Target::Monitor(..))) {
            out.flip = true;
        }

        let over_monitor = matches!(hovered, Some(Target::Lcd(_) | Target::Monitor(..)));
        let wheel_spot = pos.filter(|_| !over_monitor).and_then(|p| {
            geom::SPOTS
                .iter()
                .position(|s| s.kind.turns() && s.shape.covers(layout.view(s.side), p))
        });
        if wheel != eframe::egui::Vec2::ZERO
            && active.is_none()
            && let Some(i) = wheel_spot
        {
            let kind = geom::SPOTS[i].kind;
            let notches = match kind {
                Kind::Edge { .. } | Kind::ModeEdge { .. } => wheel.y - wheel.x,
                _ => wheel.y + wheel.x,
            };
            let steps = self.turns.entry(i).or_default().wheel(notches);
            push_turn(kind, steps, &mut out);
        }
        out
    }

    fn drag_spot(
        &mut self,
        i: usize,
        layout: &Layout,
        pos: Option<Pos2>,
        response: &eframe::egui::Response,
        out: &mut Pointer,
        input: &InputState,
    ) {
        let spot = &geom::SPOTS[i];
        let view: &View = layout.view(spot.side);
        let inside = pos.filter(|p| spot.shape.contains(view, *p));
        let turn = self.turns.entry(i).or_default();
        let steps = match spot.kind {
            Kind::Press(b) => {
                if inside.is_some() {
                    out.held.push(b);
                }
                0
            }
            Kind::Ring { detent, .. } => match pos {
                Some(p) => {
                    let c = spot.shape.centre(view);
                    let dead = spot.shape.inner(view) * 0.5;
                    turn.around(p, c, detent.to_radians(), dead)
                }
                None => 0,
            },
            Kind::ModeDisc => match pos {
                Some(p) => {
                    let c = spot.shape.centre(view);
                    let step = geom::MODE_DIAL.step.to_radians();
                    turn.around(p, c, step, view.len(2.0))
                }
                None => 0,
            },
            Kind::Edge { .. } | Kind::ModeEdge { .. } => {
                let pitch = spot.kind.pitch().unwrap_or(2.0);
                turn.along(response.drag_delta().x, view.len(pitch))
            }
            Kind::Lever => {
                if let Some(p) = pos {
                    let want = geom::LEVER.on_side(view, p);
                    if want != input.power && response.dragged() {
                        out.taps.push(Action::Power);
                    }
                }
                0
            }
            Kind::Shutter => 0,
        };
        if spot.kind.turns() {
            // The machine gets this frame's detents only after drawing.
            self.live = Some((spot.kind.control(), steps as f32 + turn.residual()));
        }
        push_turn(spot.kind, steps, out);
    }
}

/// Centre and mid radius of a dial ring on screen, for tests.
#[cfg(test)]
pub fn locate_ring(layout: &Layout, dial: Dial) -> (Pos2, f32) {
    let spot = geom::SPOTS
        .iter()
        .find(|s| matches!(s.kind, Kind::Ring { dial: d, .. } if d == dial))
        .expect("ring");
    let view = layout.view(spot.side);
    let geom::Shape::Ring { c, r0, r1 } = spot.shape else {
        unreachable!("ring spots are rings")
    };
    (view.at(c.0, c.1), view.len((r0 + r1) / 2.0))
}

/// Centre and radius of the mode dial's disc on screen, for tests.
#[cfg(test)]
pub fn locate_mode_disc(layout: &Layout) -> (Pos2, f32) {
    let spot = geom::SPOTS
        .iter()
        .find(|s| s.kind == Kind::ModeDisc)
        .expect("mode disc");
    let view = layout.view(spot.side);
    let geom::Shape::Circle { c, r } = spot.shape else {
        unreachable!("the mode disc is a circle")
    };
    (view.at(c.0, c.1), view.len(r))
}

/// Clockwise degrees the mode dial is drawn turned for an unwrapped
/// position, for tests.
#[cfg(test)]
pub fn mode_dial_angle(steps: i64) -> f32 {
    geom::MODE_DIAL.turn(steps)
}

/// A point on the closed monitor's bezel near its free edge, for tests.
#[cfg(test)]
pub fn monitor_edge(layout: &Layout) -> Pos2 {
    let g = &geom::MONITOR;
    let x = (g.lcd_x.1 + g.x.1) / 2.0;
    layout
        .rear
        .project(space::v3(x, (g.y.0 + g.y.1) / 2.0, g.z.1))
}

/// Queues `clockwise` detents of a dial, counted as seen from outside.
fn push_turn(kind: Kind, clockwise: i32, out: &mut Pointer) {
    if clockwise == 0 {
        return;
    }
    match kind {
        Kind::Ring { dial, .. } | Kind::Edge { dial, .. } => {
            out.taps.push(Action::Rotate(dial, clockwise))
        }
        // Turning anticlockwise brings the next mode to the index mark.
        Kind::ModeDisc | Kind::ModeEdge { .. } => out.taps.push(Action::Mode(-clockwise)),
        _ => {}
    }
}

/// Small rounded label for hints drawn over the camera.
fn pill(painter: &eframe::egui::Painter, at: Pos2, text: &str, fill: Color32, size: f32) {
    let galley =
        painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), Color32::WHITE);
    let rect = Rect::from_center_size(at, galley.size() + vec2(size * 2.0, size * 0.8));
    painter.rect_filled(rect, rect.height() / 2.0, fill);
    painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}
