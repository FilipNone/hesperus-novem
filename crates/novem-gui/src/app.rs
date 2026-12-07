// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;

use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Ui, pos2, vec2,
};
use novem_core::Framebuffer;
use novem_s9::{Button, InputEvent, Machine, Monitor, ShutterStage, private};

use crate::camera::{Camera, Pointer, Scene};
use crate::keymap::{self, Action, Keys};
use crate::panel::{self, LogEntry};

const LOG_LEN: usize = 30;
const BACKDROP: Color32 = Color32::from_rgb(0x10, 0x11, 0x12);
const ICON: Color32 = Color32::from_rgb(0x6c, 0x6e, 0x73);
const ICON_HOVER: Color32 = Color32::from_rgb(0xd2, 0xd3, 0xd6);
/// Margin around the camera drawing, in points.
const MARGIN: f32 = 16.0;
/// How fast the monitor moves to a preset, degrees per second.
const MONITOR_SPEED: f32 = 300.0;
/// Presets the M key steps through.
const PRESETS: [Monitor; 4] = [Monitor::OUT, Monitor::SIDE, Monitor::FRONT, Monitor::STOWED];

pub struct NovemApp {
    machine: Machine,
    screen: TextureHandle,
    camera: Camera,
    log: VecDeque<LogEntry>,
    /// Unwrapped mode dial position, so the dial keeps turning the same way
    /// past C3 instead of jumping back to iA.
    mode_steps: i64,
    shutter_pulse: VecDeque<ShutterStage>,
    panel_open: bool,
    /// Preset the monitor is moving to.
    monitor_goal: Option<Monitor>,
    last_time: Option<f64>,
}

impl fmt::Debug for NovemApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NovemApp")
            .field("machine", &self.machine)
            .field("camera", &self.camera)
            .field("log", &self.log.len())
            .field("mode_steps", &self.mode_steps)
            .field("monitor_goal", &self.monitor_goal)
            .finish_non_exhaustive()
    }
}

impl NovemApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::with_camera(&cc.egui_ctx, Camera::new(private_dir()))
    }

    fn with_camera(ctx: &egui::Context, camera: Camera) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        let machine = Machine::default();
        let screen = ctx.load_texture(
            "novem-lcd",
            lcd_image(machine.lcd()),
            TextureOptions::LINEAR,
        );
        let mode_steps = machine.input().mode_dial.index() as i64;
        Self {
            machine,
            screen,
            camera,
            log: VecDeque::with_capacity(LOG_LEN),
            mode_steps,
            shutter_pulse: VecDeque::new(),
            panel_open: true,
            monitor_goal: None,
            last_time: None,
        }
    }

    fn send(&mut self, event: InputEvent, now: f64) {
        self.machine.send(event);
        let entry = LogEntry {
            frame: self.machine.status().frames,
            time: now,
            event,
        };
        if let Some(last) = self.log.front_mut()
            && matches!(
                (last.event, event),
                (InputEvent::Touch { .. }, InputEvent::Touch { .. })
                    | (InputEvent::Monitor(_), InputEvent::Monitor(_))
            )
        {
            *last = entry;
            return;
        }
        self.log.push_front(entry);
        self.log.truncate(LOG_LEN);
    }

    fn tap(&mut self, action: Action, now: f64) {
        let input = self.machine.input();
        let event = match action {
            Action::Rotate(dial, detents) => InputEvent::Rotate { dial, detents },
            Action::Mode(steps) => {
                self.mode_steps += i64::from(steps);
                InputEvent::ModeDial(input.mode_dial.turned(steps))
            }
            Action::Power => InputEvent::Power(!input.power),
            Action::Monitor => {
                self.monitor_goal = Some(next_preset(input.monitor));
                return;
            }
            Action::Hold(_) | Action::Shutter(_) => return,
        };
        self.send(event, now);
    }

    /// Merges mouse and keyboard into one wanted state and sends the machine
    /// only what differs, so both inputs animate the same controls.
    fn sync(&mut self, keys: &Keys, pointer: &Pointer, now: f64) {
        for &action in keys.taps.iter().chain(&pointer.taps) {
            self.tap(action, now);
        }
        for button in Button::ALL {
            let want = pointer.held.contains(&button) || keys.holds(button);
            if want != self.machine.input().is_pressed(button) {
                let event = if want {
                    InputEvent::Press(button)
                } else {
                    InputEvent::Release(button)
                };
                self.send(event, now);
            }
        }

        // A quick click is over within one GUI frame, so play it back as
        // half, full, release on consecutive frames.
        if pointer.shutter_click {
            if self.machine.input().shutter < ShutterStage::Half {
                self.shutter_pulse.push_back(ShutterStage::Half);
            }
            self.shutter_pulse.push_back(ShutterStage::Full);
        }
        let forced = self.shutter_pulse.pop_front().unwrap_or_default();
        let stage = pointer.shutter.max(keys.shutter()).max(forced);
        if stage != self.machine.input().shutter {
            self.send(InputEvent::Shutter(stage), now);
        }

        if pointer.touch != self.machine.input().touch {
            let event = match pointer.touch {
                Some((x, y)) => InputEvent::Touch { x, y },
                None => InputEvent::TouchRelease,
            };
            self.send(event, now);
        }

        if pointer.flip {
            let m = self.machine.input().monitor;
            self.monitor_goal = Some(if m.swing() < Monitor::CLEARANCE {
                Monitor::SIDE
            } else {
                Monitor::OUT
            });
        }
        if let Some(pose) = pointer.monitor {
            self.monitor_goal = None;
            if pose != self.machine.input().monitor {
                self.send(InputEvent::Monitor(pose), now);
            }
        }
    }

    /// Moves the monitor a step toward its preset along a path the hinges
    /// allow: out past 90° first whenever the turn has to change.
    fn advance_monitor(&mut self, dt: f32, now: f64) {
        let Some(goal) = self.monitor_goal else {
            return;
        };
        let m = self.machine.input().monitor;
        let turned = (m.turn() - goal.turn()).abs() < 0.5;
        let swing_to = if turned {
            goal.swing()
        } else {
            goal.swing().max(Monitor::CLEARANCE + 2.0)
        };
        let max = MONITOR_SPEED * dt;
        let toward = |from: f32, to: f32| from + (to - from).clamp(-max, max);
        let mut next = m.moved_toward(toward(m.swing(), swing_to), toward(m.turn(), goal.turn()));
        let arrived =
            (next.swing() - goal.swing()).abs() < 0.5 && (next.turn() - goal.turn()).abs() < 0.5;
        if arrived {
            next = goal;
            self.monitor_goal = None;
        } else if next == m {
            self.monitor_goal = None;
        }
        if next != m {
            self.send(InputEvent::Monitor(next), now);
        }
    }

    fn camera(&mut self, ui: &mut Ui, keys: &Keys, now: f64) {
        let area = ui.max_rect();
        let dt = self.last_time.map_or(0.0, |t| (now - t) as f32).min(0.1);
        self.last_time = Some(now);
        let screen = self.screen.id();
        let input = self.machine.input().clone();
        let run_state = self.machine.run_state();
        let pointer = self.camera.ui(
            ui,
            area.shrink(MARGIN),
            &Scene {
                input: &input,
                run_state: &run_state,
                lcd: screen,
                mode_steps: self.mode_steps,
            },
        );
        // After the camera, so it sits on top of the camera's drag area.
        self.panel_toggle(ui, area);
        self.sync(keys, &pointer, now);
        self.advance_monitor(dt, now);
        let _ = self.machine.run_frame();
        self.screen
            .set(lcd_image(self.machine.lcd()), TextureOptions::LINEAR);
    }

    fn panel_toggle(&mut self, ui: &Ui, area: Rect) {
        let rect = Rect::from_min_size(
            pos2(area.right() - 36.0, area.top() + 10.0),
            vec2(26.0, 20.0),
        );
        let id = Id::unique("novem-panel-toggle");
        let tip = if self.panel_open {
            "Hide machine panel"
        } else {
            "Show machine panel"
        };
        let response = ui
            .interact(rect, id, Sense::CLICK)
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip);
        if response.clicked() {
            self.panel_open = !self.panel_open;
        }
        let open = ui.animate_bool_with_time(id, self.panel_open, 0.15);
        let color = if response.hovered() { ICON_HOVER } else { ICON };
        let painter = ui.painter();
        painter.rect_stroke(rect, 4.0, Stroke::new(1.5, color), StrokeKind::Inside);
        let side = Rect::from_min_max(pos2(rect.right() - 10.0, rect.top()), rect.max);
        painter.line_segment(
            [side.left_top(), side.left_bottom()],
            Stroke::new(1.5, color),
        );
        painter.rect_filled(side.shrink(3.0), 1.0, color.gamma_multiply(open));
    }
}

impl eframe::App for NovemApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }
}

impl NovemApp {
    fn frame(&mut self, ui: &mut Ui) {
        let keys = ui.input(keymap::read);
        let now = ui.input(|i| i.time);
        let status = self.machine.status();
        let mut open = self.panel_open;
        let note = self.camera.skin_note().map(str::to_owned);
        egui::Panel::right("novem-machine-panel")
            .resizable(true)
            .default_size(260.0)
            .size_range(220.0..=420.0)
            .show_collapsible(ui, &mut open, |ui| {
                panel::show(
                    ui,
                    &status,
                    self.machine.input(),
                    &self.log,
                    now,
                    note.as_deref(),
                );
            });
        self.panel_open = open;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BACKDROP))
            .show(ui, |ui| self.camera(ui, &keys, now));
        ui.request_repaint();
    }
}

/// `NOVEM_PRIVATE`, or the `private/` folder of the checkout we run in.
fn private_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NOVEM_PRIVATE") {
        return Some(PathBuf::from(dir));
    }
    let cwd = std::env::current_dir().ok()?;
    private::find_root(&cwd)
}

/// The preset after the one the monitor is closest to.
fn next_preset(m: Monitor) -> Monitor {
    let distance = |p: &Monitor| (p.swing() - m.swing()).abs() + (p.turn() - m.turn()).abs();
    let nearest = (0..PRESETS.len())
        .min_by(|a, b| distance(&PRESETS[*a]).total_cmp(&distance(&PRESETS[*b])))
        .unwrap_or(0);
    PRESETS[(nearest + 1) % PRESETS.len()]
}

fn lcd_image(lcd: &Framebuffer) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([lcd.width(), lcd.height()], lcd.as_bytes())
}

#[cfg(test)]
mod tests {
    use eframe::egui::{
        Context, Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2,
        RawInput, TouchPhase, Vec2,
    };
    use novem_s9::{Dial, ModeDial};

    use super::*;
    use crate::camera::Control;

    const SCREEN: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 860.0));

    struct Rig {
        ctx: Context,
        app: NovemApp,
        frame: u32,
    }

    impl Rig {
        fn new() -> Self {
            let ctx = Context::default();
            let mut app = NovemApp::with_camera(&ctx, Camera::plain());
            app.panel_open = false;
            let mut rig = Self { ctx, app, frame: 0 };
            rig.step(vec![]);
            rig
        }

        fn step(&mut self, events: Vec<Event>) {
            self.frame += 1;
            let input = RawInput {
                screen_rect: Some(SCREEN),
                time: Some(f64::from(self.frame) / 60.0),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            let mut output = self.ctx.run_ui(input, |ui| app.frame(ui));
            output.textures_delta.clear();
        }

        fn layout(&self) -> crate::camera::space::Layout {
            Camera::layout(SCREEN.shrink(MARGIN))
        }

        fn at(&self, control: Control) -> Pos2 {
            Camera::locate(&self.layout(), control, self.input().monitor)
        }

        fn key(&mut self, key: Key, pressed: bool) {
            self.step(vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }

        fn mouse(&mut self, pos: Pos2, pressed: bool) {
            self.step(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }

        fn drag(&mut self, from: Pos2, to: Pos2, steps: u32) {
            self.step(vec![Event::PointerMoved(from)]);
            self.mouse(from, true);
            for k in 1..=steps {
                let p = from + (to - from) * (k as f32 / steps as f32);
                self.step(vec![Event::PointerMoved(p)]);
            }
            self.mouse(to, false);
        }

        fn input(&self) -> &novem_s9::InputState {
            self.app.machine.input()
        }

        fn shutter_log(&self) -> Vec<ShutterStage> {
            let mut stages: Vec<_> = (self.app.log.iter())
                .filter_map(|e| match e.event {
                    InputEvent::Shutter(stage) => Some(stage),
                    _ => None,
                })
                .collect();
            stages.reverse();
            stages
        }
    }

    #[test]
    fn keyboard_drives_the_controls() {
        let mut rig = Rig::new();
        rig.key(Key::O, true);
        rig.key(Key::O, false);
        assert!(rig.input().power);
        rig.key(Key::L, true);
        assert!(rig.input().is_pressed(Button::Lut));
        rig.key(Key::L, false);
        assert!(!rig.input().is_pressed(Button::Lut));
        rig.key(Key::F, true);
        assert_eq!(rig.input().shutter, ShutterStage::Half);
        rig.key(Key::Space, true);
        assert_eq!(rig.input().shutter, ShutterStage::Full);
        rig.key(Key::Space, false);
        rig.key(Key::F, false);
        assert_eq!(rig.input().shutter, ShutterStage::Released);
        rig.key(Key::CloseBracket, true);
        rig.key(Key::CloseBracket, false);
        rig.key(Key::Comma, true);
        assert_eq!((rig.input().control_dial, rig.input().front_dial), (1, -1));
        rig.key(Key::PageUp, true);
        assert_eq!(rig.input().mode_dial, ModeDial::Custom3);
        assert_eq!(rig.app.mode_steps, -1);
    }

    #[test]
    fn mouse_presses_and_releases_buttons() {
        let mut rig = Rig::new();
        let q = rig.at(Control::Button(Button::QuickMenu));
        rig.step(vec![Event::PointerMoved(q)]);
        rig.mouse(q, true);
        assert!(rig.input().is_pressed(Button::QuickMenu));
        rig.step(vec![Event::PointerMoved(q + vec2(0.0, 200.0))]);
        assert!(
            !rig.input().is_pressed(Button::QuickMenu),
            "leaving releases"
        );
        rig.mouse(q, false);
        rig.step(vec![]);
        assert_eq!(rig.input().pressed().count(), 0);
    }

    #[test]
    fn every_button_on_the_body_can_be_pressed() {
        for button in Button::ALL {
            let mut rig = Rig::new();
            let at = rig.at(Control::Button(button));
            rig.step(vec![Event::PointerMoved(at)]);
            rig.mouse(at, true);
            assert!(rig.input().is_pressed(button), "{button:?} at {at:?}");
        }
    }

    #[test]
    fn quick_shutter_click_is_a_full_press() {
        let mut rig = Rig::new();
        let shutter = rig.at(Control::Shutter);
        rig.step(vec![Event::PointerMoved(shutter)]);
        rig.mouse(shutter, true);
        rig.mouse(shutter, false);
        rig.step(vec![]);
        rig.step(vec![]);
        assert_eq!(
            rig.shutter_log(),
            [
                ShutterStage::Half,
                ShutterStage::Full,
                ShutterStage::Released
            ]
        );
    }

    #[test]
    fn dragging_the_shutter_down_is_a_full_press() {
        let mut rig = Rig::new();
        let shutter = rig.at(Control::Shutter);
        rig.step(vec![Event::PointerMoved(shutter)]);
        rig.mouse(shutter, true);
        assert_eq!(rig.input().shutter, ShutterStage::Half);
        rig.step(vec![Event::PointerMoved(shutter + vec2(0.0, 12.0))]);
        assert_eq!(rig.input().shutter, ShutterStage::Full);
        rig.mouse(shutter + vec2(0.0, 12.0), false);
        rig.step(vec![]);
        assert_eq!(rig.input().shutter, ShutterStage::Released);
    }

    #[test]
    fn touch_maps_to_lcd_pixels() {
        let mut rig = Rig::new();
        let lcd = rig.at(Control::Lcd);
        rig.step(vec![Event::PointerMoved(lcd)]);
        rig.mouse(lcd, true);
        let (x, y) = rig.input().touch.expect("touching");
        assert!(x.abs_diff(480) <= 2 && y.abs_diff(320) <= 2, "{x},{y}");
        rig.mouse(lcd, false);
        assert_eq!(rig.input().touch, None);
    }

    #[test]
    fn wheel_turns_the_dial_under_the_pointer() {
        let mut rig = Rig::new();
        let dial = rig.at(Control::Dial(Dial::Control));
        let notch = |y: f32| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, y),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        };
        rig.step(vec![Event::PointerMoved(dial), notch(1.0)]);
        rig.step(vec![notch(1.0)]);
        rig.step(vec![notch(-1.0)]);
        assert_eq!((rig.input().control_dial, rig.input().front_dial), (1, 0));
    }

    #[test]
    fn dragging_around_the_ring_counts_detents() {
        let mut rig = Rig::new();
        let layout = rig.layout();
        let spot = crate::camera::locate_ring(&layout, Dial::Control);
        let on_ring = |deg: f32| spot.0 + Vec2::angled((deg - 90.0).to_radians()) * spot.1;
        rig.step(vec![Event::PointerMoved(on_ring(0.0))]);
        rig.mouse(on_ring(0.0), true);
        for deg in (5..=95).step_by(5) {
            rig.step(vec![Event::PointerMoved(on_ring(deg as f32))]);
        }
        rig.mouse(on_ring(95.0), false);
        assert_eq!(rig.input().control_dial, 6);
    }

    #[test]
    fn clicking_a_dial_does_not_turn_it() {
        let mut rig = Rig::new();
        let layout = rig.layout();
        let spot = crate::camera::locate_ring(&layout, Dial::Control);
        let on_ring = |deg: f32| spot.0 + Vec2::angled((deg - 90.0).to_radians()) * spot.1;
        rig.drag(on_ring(0.0), on_ring(60.0), 12);
        let turned = rig.input().control_dial;
        // A press far round the ring must not count the gap since the
        // last drag.
        for deg in [200.0, 300.0] {
            rig.step(vec![Event::PointerMoved(on_ring(deg))]);
            rig.mouse(on_ring(deg), true);
            rig.mouse(on_ring(deg), false);
        }
        assert_eq!(rig.input().control_dial, turned);
        let mode = rig.input().mode_dial;
        let (disc, r) = crate::camera::locate_mode_disc(&layout);
        let label = disc + vec2(r * 0.6, 0.0);
        rig.step(vec![Event::PointerMoved(label)]);
        rig.mouse(label, true);
        rig.mouse(label, false);
        assert_eq!(rig.input().mode_dial, mode);
    }

    #[test]
    fn the_mode_dial_turns_the_way_it_is_dragged() {
        let mut rig = Rig::new();
        let (disc, r) = crate::camera::locate_mode_disc(&rig.layout());
        let at = |deg: f32| disc + Vec2::angled(deg.to_radians()) * r * 0.7;
        let before = rig.app.mode_steps;
        rig.step(vec![Event::PointerMoved(at(180.0))]);
        rig.mouse(at(180.0), true);
        for deg in (185..=260).step_by(5) {
            rig.step(vec![Event::PointerMoved(at(deg as f32))]);
        }
        rig.mouse(at(260.0), false);
        // 80° clockwise is two detents, and the drawn dial follows.
        let turned = crate::camera::mode_dial_angle(rig.app.mode_steps)
            - crate::camera::mode_dial_angle(before);
        assert_eq!(turned, 72.0, "{} -> {}", before, rig.app.mode_steps);
    }

    #[test]
    fn the_panel_toggle_wins_over_the_camera() {
        let mut rig = Rig::new();
        assert!(!rig.app.panel_open);
        let corner = pos2(SCREEN.right() - 20.0, SCREEN.top() + 24.0);
        rig.step(vec![Event::PointerMoved(corner)]);
        rig.mouse(corner, true);
        rig.mouse(corner, false);
        rig.step(vec![]);
        assert!(rig.app.panel_open);
    }

    #[test]
    fn clicking_the_power_lever_toggles_power() {
        let mut rig = Rig::new();
        let lever = rig.at(Control::Power);
        rig.step(vec![Event::PointerMoved(lever)]);
        rig.mouse(lever, true);
        rig.mouse(lever, false);
        assert!(rig.input().power);
        assert!(matches!(rig.app.log.front(), Some(e) if e.event == InputEvent::Power(true)));
    }

    #[test]
    fn dragging_the_monitor_edge_swings_it_out() {
        let mut rig = Rig::new();
        let layout = rig.layout();
        let edge = crate::camera::monitor_edge(&layout);
        let far = edge - vec2(layout.rear.len(172.0), 0.0);
        // A little off level: the stroke still only swings.
        rig.drag(edge, far + vec2(0.0, 25.0), 40);
        let m = rig.input().monitor;
        assert_eq!(m.swing(), Monitor::SWING_CLICK, "{m:?}");
        assert_eq!(m.turn(), 180.0, "a plain swing doesn't turn the screen");
    }

    #[test]
    fn turning_a_closed_monitor_shows_the_hinge_hint() {
        let mut rig = Rig::new();
        let layout = rig.layout();
        let edge = crate::camera::monitor_edge(&layout);
        let top = edge - vec2(layout.rear.len(30.0), layout.rear.len(24.0));
        rig.step(vec![Event::PointerMoved(top)]);
        rig.mouse(top, true);
        for k in 1..=10 {
            let p = top + vec2(0.0, layout.rear.len(3.0) * k as f32);
            rig.step(vec![Event::PointerMoved(p)]);
        }
        assert!(rig.app.camera.hinting());
        assert_eq!(rig.input().monitor, Monitor::OUT, "the hinge holds");
        rig.mouse(top, false);
        rig.step(vec![]);
        assert!(!rig.app.camera.hinting());
    }

    #[test]
    fn m_key_walks_the_presets_along_valid_paths() {
        let mut rig = Rig::new();
        rig.key(Key::M, true);
        rig.key(Key::M, false);
        for _ in 0..120 {
            rig.step(vec![]);
            let m = rig.input().monitor;
            if m.swing() < Monitor::CLEARANCE {
                assert!(m.turn() == 0.0 || m.turn() == 180.0, "{m:?}");
            }
        }
        assert_eq!(rig.input().monitor, Monitor::SIDE);
        rig.key(Key::M, true);
        rig.key(Key::M, false);
        for _ in 0..120 {
            rig.step(vec![]);
        }
        assert_eq!(rig.input().monitor, Monitor::FRONT);
    }

    #[test]
    fn double_click_flips_the_monitor_out_and_back() {
        let mut rig = Rig::new();
        let layout = rig.layout();
        let edge = crate::camera::monitor_edge(&layout);
        rig.step(vec![Event::PointerMoved(edge)]);
        rig.mouse(edge, true);
        rig.mouse(edge, false);
        rig.mouse(edge, true);
        rig.mouse(edge, false);
        for _ in 0..120 {
            rig.step(vec![]);
        }
        assert_eq!(rig.input().monitor, Monitor::SIDE);
    }

    /// Renders the GUI with the photo skin in a few monitor poses and
    /// writes PNGs to target/snapshots for checking by eye or diffing.
    #[test]
    #[ignore = "needs private/photos; writes target/snapshots"]
    fn snapshots() {
        use crate::snapshot::Canvas;
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = private::find_root(manifest).expect("private/ folder");
        let out = manifest.join("../../target/snapshots");
        std::fs::create_dir_all(&out).unwrap();
        let ctx = Context::default();
        let mut app = NovemApp::with_camera(&ctx, Camera::new(Some(dir)));
        app.panel_open = false;
        let sizes = [
            ("", vec2(1600.0, 1000.0)),
            ("native-", vec2(1660.0, 1460.0)),
        ];
        let mut canvas = Canvas::new(1, 1, BACKDROP);
        for (prefix, size) in sizes {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            canvas.resize(size.x as usize, size.y as usize);
            let mut frame = 0u32;
            let mut run = |app: &mut NovemApp, frames: u32, canvas: &mut Canvas| {
                let mut last = None;
                for _ in 0..frames {
                    frame += 1;
                    let input = RawInput {
                        screen_rect: Some(screen),
                        time: Some(f64::from(frame) / 60.0),
                        ..Default::default()
                    };
                    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
                    canvas.update(&output.textures_delta);
                    output.textures_delta.clear();
                    last = Some(ctx.tessellate(output.shapes, output.pixels_per_point));
                }
                canvas.clear(BACKDROP);
                canvas.paint(&last.unwrap(), 1.0);
            };
            app.machine.send(InputEvent::Power(false));
            for _ in 0..600 {
                run(&mut app, 1, &mut canvas);
                if app.camera.skin_note().is_some() || app.camera.ready() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(app.camera.ready(), "{:?}", app.camera.skin_note());
            // Same mode and power as the photos.
            app.machine.send(InputEvent::ModeDial(ModeDial::Program));
            app.mode_steps = 1;
            let poses = [
                ("closed", Monitor::OUT),
                ("side", Monitor::SIDE),
                ("front", Monitor::FRONT),
                ("stowed", Monitor::STOWED),
                ("tilted", Monitor::SIDE.moved_toward(150.0, 60.0)),
                ("quarter", Monitor::OUT.moved_toward(50.0, 180.0)),
                ("ajar", Monitor::OUT.moved_toward(10.0, 180.0)),
                ("open30", Monitor::OUT.moved_toward(30.0, 180.0)),
            ];
            let powered = [
                ("on-closed", Monitor::OUT),
                ("on-side", Monitor::SIDE),
                ("on-tilted", Monitor::SIDE.moved_toward(150.0, 60.0)),
            ];
            for (k, (name, pose)) in poses.into_iter().chain(powered).enumerate() {
                if k == poses.len() {
                    app.machine.send(InputEvent::Power(true));
                }
                app.machine.send(InputEvent::Monitor(pose));
                run(&mut app, 40, &mut canvas);
                let path = out.join(format!("{prefix}{name}.png"));
                image::save_buffer(
                    &path,
                    &canvas.rgba(),
                    canvas.width as u32,
                    canvas.height as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            if prefix.is_empty() {
                let mut plain = NovemApp::with_camera(&ctx, Camera::plain());
                plain.panel_open = false;
                plain.machine.send(InputEvent::Power(true));
                plain
                    .machine
                    .send(InputEvent::Monitor(Monitor::OUT.moved_toward(120.0, 180.0)));
                run(&mut plain, 40, &mut canvas);
                let path = out.join("plain.png");
                image::save_buffer(
                    &path,
                    &canvas.rgba(),
                    canvas.width as u32,
                    canvas.height as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            let layout = Camera::layout(screen.shrink(MARGIN));
            std::fs::write(
                out.join(format!("{prefix}layout.txt")),
                format!(
                    "{} {} {}\n{} {} {}\n",
                    layout.rear.origin.x,
                    layout.rear.origin.y,
                    layout.rear.scale,
                    layout.top.origin.x,
                    layout.top.origin.y,
                    layout.top.scale
                ),
            )
            .unwrap();
        }
    }

    /// Renders the README images into docs/images. Uses the plain drawing
    /// only, so the output is safe to commit.
    #[test]
    #[ignore = "writes docs/images"]
    fn showcase() {
        use crate::snapshot::Canvas;
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let out = manifest.join("../../docs/images");
        std::fs::create_dir_all(&out).unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1000.0));
        let shots = [
            ("showcase-rear", true, Monitor::OUT),
            (
                "showcase-tilted",
                false,
                Monitor::SIDE.moved_toward(150.0, 60.0),
            ),
        ];
        for (name, panel, pose) in shots {
            let ctx = Context::default();
            let mut app = NovemApp::with_camera(&ctx, Camera::plain());
            app.panel_open = panel;
            let mut canvas = Canvas::new(1600, 1000, BACKDROP);
            let mut frame = 0u32;
            let mut run = |app: &mut NovemApp, frames: u32, canvas: &mut Canvas| {
                let mut last = None;
                for _ in 0..frames {
                    frame += 1;
                    let input = RawInput {
                        screen_rect: Some(screen),
                        time: Some(f64::from(frame) / 60.0),
                        ..Default::default()
                    };
                    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
                    canvas.update(&output.textures_delta);
                    output.textures_delta.clear();
                    last = Some(ctx.tessellate(output.shapes, output.pixels_per_point));
                }
                canvas.clear(BACKDROP);
                canvas.paint(&last.unwrap(), 1.0);
            };
            run(&mut app, 2, &mut canvas);
            let events = [
                InputEvent::Power(true),
                InputEvent::ModeDial(ModeDial::Program),
                InputEvent::Rotate {
                    dial: Dial::Front,
                    detents: 2,
                },
                InputEvent::Rotate {
                    dial: Dial::Control,
                    detents: -1,
                },
                InputEvent::Monitor(pose),
            ];
            for (k, event) in (0u32..).zip(events) {
                app.send(event, f64::from(2 + 6 * k) / 60.0);
                run(&mut app, 6, &mut canvas);
            }
            // The dial drawing follows mode_steps, which send() doesn't touch.
            app.mode_steps = 1;
            run(&mut app, 60, &mut canvas);
            image::save_buffer(
                out.join(format!("{name}.png")),
                &canvas.rgba(),
                canvas.width as u32,
                canvas.height as u32,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }
}
