pub const WHEEL_STEP: i32 = 120;
const UNITS_FOR_ONE_PIXEL: f64 = 3.0;
const LARGEST_TURN: f64 = 120.0 * 40.0;
const NEW_GESTURE_MS: u64 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn union(self, other: Rect) -> Rect {
        if self.width <= 0 || self.height <= 0 {
            return other;
        }
        if other.width <= 0 || other.height <= 0 {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect { x, y, width: right - x, height: bottom - y }
    }
}

pub fn pixel(display: Rect, x: f64, y: f64) -> (i32, i32) {
    let along = |fraction: f64, start: i32, length: i32| {
        let fraction = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        start + (fraction * f64::from((length - 1).max(0))).round() as i32
    };
    (along(x, display.x, display.width), along(y, display.y, display.height))
}

pub fn absolute(desk: Rect, pixel: (i32, i32)) -> (i32, i32) {
    let along = |value: i32, start: i32, length: i32| {
        let length = i64::from(length.max(1));
        let offset = i64::from(value - start).clamp(0, length - 1);
        ((offset * 65_536 + 32_768) / length) as i32
    };
    (along(pixel.0, desk.x, desk.width), along(pixel.1, desk.y, desk.height))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    pub fn of(name: &str) -> Option<Self> {
        Some(match name {
            "left" => Self::Left,
            "right" => Self::Right,
            "middle" => Self::Middle,
            "back" => Self::Back,
            "forward" => Self::Forward,
            _ => return None,
        })
    }
}

#[derive(Debug, Default)]
pub struct Buttons {
    down: Vec<Button>,
}

impl Buttons {
    pub fn press(&mut self, button: Button) -> bool {
        if self.down.contains(&button) {
            return false;
        }
        self.down.push(button);
        true
    }

    pub fn release(&mut self, button: Button) -> bool {
        let before = self.down.len();
        self.down.retain(|held| *held != button);
        self.down.len() != before
    }

    pub fn release_all(&mut self) -> Vec<Button> {
        std::mem::take(&mut self.down)
    }

    pub fn any(&self) -> bool {
        !self.down.is_empty()
    }
}

#[derive(Debug)]
pub struct Wheel {
    steps: bool,
    rest: (f64, f64),
    last_ms: Option<u64>,
}

impl Wheel {
    pub fn new(steps: bool) -> Self {
        Self { steps, rest: (0.0, 0.0), last_ms: None }
    }

    pub fn notches(&mut self, step_x: i32, step_y: i32) -> (i32, i32) {
        self.rest = (0.0, 0.0);
        self.last_ms = None;
        (step_x.clamp(-100, 100) * WHEEL_STEP, -step_y.clamp(-100, 100) * WHEEL_STEP)
    }

    pub fn turn(&mut self, delta_x: f64, delta_y: f64, now_ms: u64) -> (i32, i32) {
        let new_gesture = self.last_ms.is_none_or(|last| now_ms.saturating_sub(last) > NEW_GESTURE_MS);
        self.last_ms = Some(now_ms);
        if new_gesture {
            self.rest = (0.0, 0.0);
        }
        let units = |delta: f64| if delta.is_finite() { (delta * UNITS_FOR_ONE_PIXEL).clamp(-LARGEST_TURN, LARGEST_TURN) } else { 0.0 };
        let (steps, first) = (self.steps, new_gesture);
        let take = |rest: &mut f64, add: f64| {
            if add != 0.0 && rest.signum() != add.signum() {
                *rest = 0.0;
            }
            *rest += add;
            let whole = if steps {
                let turned = (*rest / f64::from(WHEEL_STEP)).trunc() * f64::from(WHEEL_STEP);
                if turned == 0.0 && first && add != 0.0 { add.signum() * f64::from(WHEEL_STEP) } else { turned }
            } else {
                rest.trunc()
            };
            *rest = if steps && whole.abs() > rest.abs() { 0.0 } else { *rest - whole };
            whole as i32
        };
        let horizontal = take(&mut self.rest.0, units(delta_x));
        let vertical = take(&mut self.rest.1, -units(delta_y));
        (horizontal, vertical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESK: Rect = Rect { x: -1920, y: 0, width: 1920 + 2560, height: 1440 };
    const LEFT: Rect = Rect { x: -1920, y: 0, width: 1920, height: 1080 };
    const MAIN: Rect = Rect { x: 0, y: 0, width: 2560, height: 1440 };

    fn windows_pixel(absolute: (i32, i32), desk: Rect) -> (i32, i32) {
        let along = |value: i32, start: i32, length: i32| start + ((i64::from(value) * i64::from(length)) / 65_536) as i32;
        (along(absolute.0, desk.x, desk.width), along(absolute.1, desk.y, desk.height))
    }

    #[test]
    fn a_fraction_of_a_display_is_a_pixel_of_that_display() {
        assert_eq!(pixel(MAIN, 0.0, 0.0), (0, 0));
        assert_eq!(pixel(MAIN, 1.0, 1.0), (2559, 1439));
        assert_eq!(pixel(LEFT, 0.0, 0.5), (-1920, 540));
        assert_eq!(pixel(LEFT, 1.0, 1.0), (-1, 1079));
        assert_eq!(pixel(MAIN, f64::NAN, 7.0), (0, 1439));
    }

    #[test]
    fn each_pixel_of_each_monitor_comes_back_from_the_absolute_position() {
        for display in [LEFT, MAIN] {
            for x in (display.x..display.x + display.width).step_by(7).chain([display.x + display.width - 1]) {
                for y in [display.y, display.y + 333, display.y + display.height - 1] {
                    assert_eq!(windows_pixel(absolute(DESK, (x, y)), DESK), (x, y));
                }
            }
        }
    }

    #[test]
    fn the_desk_is_the_union_of_the_monitors() {
        assert_eq!(Rect::default().union(LEFT).union(MAIN), DESK);
    }

    #[test]
    fn a_button_goes_down_and_up_one_time() {
        let mut buttons = Buttons::default();
        assert!(buttons.press(Button::Left));
        assert!(!buttons.press(Button::Left));
        assert!(buttons.press(Button::Middle));
        assert!(buttons.release(Button::Left));
        assert!(!buttons.release(Button::Left));
        assert_eq!(buttons.release_all(), vec![Button::Middle]);
        assert!(!buttons.any());
        assert_eq!(Button::of("back"), Some(Button::Back));
        assert_eq!(Button::of("fourth"), None);
    }

    #[test]
    fn the_smooth_wheel_sends_each_small_turn_and_loses_nothing() {
        let mut wheel = Wheel::new(false);
        assert_eq!(wheel.turn(0.0, 4.0, 0), (0, -12));
        assert_eq!(wheel.turn(0.0, 0.5, 10), (0, -1));
        assert_eq!(wheel.turn(0.0, 0.5, 20), (0, -2));
        assert_eq!(wheel.turn(10.0, 0.0, 30), (30, 0));
        assert_eq!(wheel.turn(0.0, -40.0, 40), (0, 120));
    }

    #[test]
    fn a_wheel_with_notches_sends_exact_steps() {
        let mut wheel = Wheel::new(false);
        assert_eq!(wheel.turn(0.0, 10.0, 0), (0, -30));
        assert_eq!(wheel.notches(0, 2), (0, -240));
        assert_eq!(wheel.notches(-1, 0), (-120, 0));
        assert_eq!(wheel.notches(0, -1_000), (0, 12_000));
    }

    #[test]
    fn the_step_wheel_sends_whole_steps_of_120() {
        let mut wheel = Wheel::new(true);
        assert_eq!(wheel.turn(0.0, 4.0, 0), (0, -120), "the first small turn of a gesture is one step");
        assert_eq!(wheel.turn(0.0, 4.0, 10), (0, 0));
        let mut sum = 0;
        for index in 0..40 {
            sum += wheel.turn(0.0, 4.0, 20 + index * 10).1;
        }
        assert_eq!(sum, -480);
        assert_eq!(wheel.turn(0.0, -100.0, 1_000), (0, 240));
        assert_eq!(wheel.turn(0.0, -4.0, 2_000), (0, 120));
        assert_eq!(wheel.turn(0.0, 4.0, 2_010).1 % 120, 0);
    }

    #[test]
    fn a_very_large_turn_has_a_limit() {
        let mut wheel = Wheel::new(false);
        assert_eq!(wheel.turn(0.0, -1e9, 0), (0, 4_800));
        assert_eq!(wheel.turn(f64::INFINITY, f64::NAN, 5), (0, 0));
    }
}
