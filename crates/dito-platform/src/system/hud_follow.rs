use std::time::Instant;

const SPRING_OMEGA: f64 = 18.;
const SPRING_ZETA: f64 = 0.9;
const REDUCED_MOTION_RATE: f64 = 24.;
/// A frame gap longer than this (sleep, a stall) snaps to the target instead of integrating the spring.
const MAX_STEP_SECS: f64 = 0.25;
const SETTLE_DISTANCE: f64 = 0.02;
const SETTLE_SPEED: f64 = 0.1;

/// What the HUD draws spans this far above the window's bottom edge. Transparent window space outside it
/// may leave the screen.
pub(super) const FOOTPRINT_BOTTOM: f64 = 15.;
pub(super) const FOOTPRINT_TOP: f64 = 112.;
const CAPSULE_CENTER_Y: f64 = 61.5;
const CAPSULE_HALF_WIDTH: f64 = 52.5;
const CAPSULE_HALF_HEIGHT: f64 = 16.5;
const CURSOR_GAP: f64 = 5.;
const FLIPPED_DROP: f64 = 132.;

const FREEZE_ENTER_DISTANCE: f64 = 64.;
const FREEZE_EXIT_DISTANCE: f64 = 80.;
const FREEZE_APPROACH_SPEED: f64 = 0.1;

type Point = (f64, f64);

/// The window holds still while the pointer works the HUD's controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerContact {
    Away,
    OnControls,
}

/// In AppKit's global coordinates.
#[derive(Debug, Clone, Copy)]
pub(super) struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

#[derive(Default)]
pub struct HudFollowState {
    pub(super) position: Option<Point>,
    velocity: Point,
    cursor: Option<Point>,
    last_tick: Option<Instant>,
    frozen: bool,
    /// The confirmation card the window was placed for.
    card: Option<u64>,
}

pub(super) struct FollowFrame {
    pub cursor: Point,
    pub window_width: f64,
    pub target: Point,
    pub bounds: Bounds,
    pub contact: PointerContact,
    pub reduced_motion: bool,
}

impl HudFollowState {
    /// The user has to reach a card's buttons, so it stays where it came up. Every card finds its own place: the
    /// pointer may still be where the last one was answered. `busy`: the pointer works the controls, or a mouse button
    /// is held.
    pub fn contact(&mut self, card: Option<u64>, busy: bool) -> PointerContact {
        if card.is_some() && card != self.card {
            *self = Self::default();
        }
        self.card = card;
        let holds = if card.is_some() { self.position.is_some() } else { busy };
        if holds { PointerContact::OnControls } else { PointerContact::Away }
    }

    /// `current` is the window origin as last placed. Returns `None` while the window holds still for the pointer.
    pub(super) fn step(&mut self, current: Point, frame: &FollowFrame, now: Instant) -> Option<Point> {
        let capsule = (current.0 + frame.window_width / 2., current.1 + CAPSULE_CENTER_Y);
        self.freeze_for_pointer(frame, capsule);
        self.cursor = Some(frame.cursor);
        let dt = self.last_tick.replace(now).map_or(0., |last| now.duration_since(last).as_secs_f64());
        if self.frozen {
            self.velocity = (0., 0.);
            self.position = Some(current);
            return None;
        }
        let position = *self.position.get_or_insert(frame.target);
        let reduced = frame.reduced_motion;
        let (x, vx) = settle(follow_axis(position.0, self.velocity.0, frame.target.0, dt, reduced), frame.target.0);
        let (y, vy) = settle(follow_axis(position.1, self.velocity.1, frame.target.1, dt, reduced), frame.target.1);
        let next = (x.clamp(frame.bounds.x_min, frame.bounds.x_max), y.clamp(frame.bounds.y_min, frame.bounds.y_max));
        self.position = Some(next);
        self.velocity = (if x == next.0 { vx } else { 0. }, if y == next.1 { vy } else { 0. });
        Some(next)
    }

    fn freeze_for_pointer(&mut self, frame: &FollowFrame, capsule: Point) {
        let dx = ((frame.cursor.0 - capsule.0).abs() - CAPSULE_HALF_WIDTH).max(0.);
        let dy = ((frame.cursor.1 - capsule.1).abs() - CAPSULE_HALF_HEIGHT).max(0.);
        let distance = dx.hypot(dy);
        let approach = self.cursor.map_or(0., |old| {
            (frame.cursor.0 - old.0) * (capsule.0 - frame.cursor.0)
                + (frame.cursor.1 - old.1) * (capsule.1 - frame.cursor.1)
        });
        self.frozen = freeze_for_interaction(self.frozen, frame.contact, distance, approach);
    }
}

fn settle((position, velocity): Point, target: f64) -> Point {
    if (position - target).abs() < SETTLE_DISTANCE && velocity.abs() < SETTLE_SPEED {
        (target, 0.)
    } else {
        (position, velocity)
    }
}

/// Exact underdamped spring step with a target held constant during this frame.
fn follow_axis(position: f64, velocity: f64, target: f64, dt: f64, reduced: bool) -> Point {
    if dt <= 0. {
        return (position, velocity);
    }
    if dt > MAX_STEP_SECS {
        return (target, 0.);
    }
    if reduced {
        let remaining = (-REDUCED_MOTION_RATE * dt).exp();
        return (target + (position - target) * remaining, 0.);
    }
    let decay = SPRING_ZETA * SPRING_OMEGA;
    let wd = SPRING_OMEGA * (1. - SPRING_ZETA * SPRING_ZETA).sqrt();
    let d = position - target;
    let b = (velocity + decay * d) / wd;
    let (sin, cos) = (wd * dt).sin_cos();
    let e = (-decay * dt).exp();
    let wave = d * cos + b * sin;
    (target + e * wave, e * (wd * (b * cos - d * sin) - decay * wave))
}

fn freeze_for_interaction(frozen: bool, contact: PointerContact, distance: f64, approach: f64) -> bool {
    if contact == PointerContact::OnControls
        || (!frozen && distance < FREEZE_ENTER_DISTANCE && approach > FREEZE_APPROACH_SPEED)
    {
        true
    } else {
        frozen && distance <= FREEZE_EXIT_DISTANCE
    }
}

pub(super) fn pointer_target(cursor: Point, window_width: f64, footprint_top: f64, area: Area) -> (Point, Bounds) {
    let bounds = Bounds {
        x_min: area.x,
        x_max: (area.x + area.width - window_width).max(area.x),
        y_min: area.y - FOOTPRINT_BOTTOM,
        y_max: (area.y + area.height - footprint_top).max(area.y - FOOTPRINT_BOTTOM),
    };
    let x = (cursor.0 - window_width / 2.).clamp(bounds.x_min, bounds.x_max);
    let above = cursor.1 + CURSOR_GAP;
    let below = cursor.1 - footprint_top.max(FLIPPED_DROP);
    if footprint_top > FOOTPRINT_TOP && above > bounds.y_max && below < bounds.y_min {
        // Something this tall fits only beside the pointer.
        let right = cursor.0 + CURSOR_GAP;
        let x = if right <= bounds.x_max { right } else { cursor.0 - CURSOR_GAP - window_width };
        return ((x, bounds.y_max), bounds);
    }
    let y = (if above <= bounds.y_max { above } else { below }).clamp(bounds.y_min, bounds.y_max);
    ((x, y), bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmation_card_opens_on_the_screen_and_never_under_the_pointer() {
        const CARD_BOTTOM: f64 = 88.;
        const WINDOW_WIDTH: f64 = 360.;
        let laptop = Area { x: 0., y: 80., width: 1470., height: 843. };
        for height in [200., 320., 450., 580.] {
            for (x, y) in (0..=147).flat_map(|x| (0..843).step_by(7).map(move |y| (f64::from(x) * 10., f64::from(y)))) {
                let cursor = (x, laptop.y + y);
                let (window, _) = pointer_target(cursor, WINDOW_WIDTH, CARD_BOTTOM + height + 12., laptop);
                let bottom = window.1 + CARD_BOTTOM;
                let over = (window.0..=window.0 + WINDOW_WIDTH).contains(&cursor.0)
                    && (bottom..=bottom + height).contains(&cursor.1);
                assert!(!over, "a card of {height} pt covers the pointer at {cursor:?}");
                let on_screen = window.0 >= 0.
                    && window.0 + WINDOW_WIDTH <= laptop.width
                    && window.1 >= laptop.y - FOOTPRINT_BOTTOM
                    && bottom + height <= laptop.y + laptop.height;
                assert!(on_screen, "a card of {height} pt leaves the screen for the pointer at {cursor:?}");
            }
        }
    }

    #[test]
    fn a_card_stays_where_it_came_up_and_the_next_one_finds_its_own_place() {
        const HEIGHT: f64 = 400.;
        let screen = Area { x: 0., y: 80., width: 1470., height: 843. };
        let mut state = HudFollowState::default();
        let mut window = (555., 65.);
        let mut tick = |window: &mut Point, card, busy, cursor| {
            let contact = state.contact(card, busy);
            let (target, bounds) = pointer_target(cursor, 360., HEIGHT, screen);
            let frame = FollowFrame { cursor, window_width: 360., target, bounds, contact, reduced_motion: false };
            *window = state.step(*window, &frame, Instant::now()).unwrap_or(*window);
        };
        tick(&mut window, Some(1), false, (700., 300.));
        let first = window;
        let on_allow = (first.0 + 260., first.1 + 110.);
        for busy in [false, true, false] {
            tick(&mut window, Some(1), busy, on_allow);
            assert_eq!(window, first, "it stays for the click");
        }
        tick(&mut window, Some(2), true, on_allow);
        assert_eq!(window, pointer_target(on_allow, 360., HEIGHT, screen).0, "also while the button is still down");
        let second = window;
        tick(&mut window, Some(2), false, (100., 700.));
        assert_eq!(window, second);
    }

    #[test]
    fn pointer_spring_is_frame_rate_independent_and_handles_sleep() {
        let once = follow_axis(0., 0., 100., 0.1, false);
        let first = follow_axis(0., 0., 100., 0.04, false);
        let split = follow_axis(first.0, first.1, 100., 0.06, false);
        assert!((once.0 - split.0).abs() < 0.0001);
        assert!((once.1 - split.1).abs() < 0.0001);
        assert!(once.0 > 0. && once.0 < 100.);
        assert_eq!(follow_axis(0., 0., 100., 1., false), (100., 0.));
        let reduced = follow_axis(0., 0., 100., 0.1, true);
        assert!(reduced.0 > 0. && reduced.0 < 100.);
    }
}
