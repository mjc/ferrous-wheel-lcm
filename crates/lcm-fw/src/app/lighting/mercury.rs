//! Ride bar driven by valid IMU replies. One pixel is 16 position units
//! (four degrees). Positive roll moves toward higher LED indices.

use lcm_core::{
    Display, Percent,
    anim::{BAR_PIXELS, scale_u8},
    imu::ImuSample,
};

const _: () = assert!(super::super::HEADLIGHT_PERIOD_MS == 20);
const RIDE_TICKS: u16 = 120 * 50;
const LEVEL_TICKS: u8 = 2 * 50;
const DISPLAY_TICKS: u8 = 3 * 50;
const DEAD_BAND: u8 = 8; // 2° in quarter-degrees

#[derive(Default)]
pub(in crate::app) struct Mercury {
    pool: Option<Pool>,
    ride_ticks: u16,
    reminder: Reminder,
    visible: bool,
}

#[derive(Default)]
enum Reminder {
    #[default]
    Waiting,
    Level(u8),
    Showing(u8),
}

struct Pool {
    position: i8,
    target: i8,
    age: u8,
}

impl Pool {
    fn advance(&mut self) {
        // Approach by one quarter of the remaining distance, rounding away
        // from zero so even the last fraction of a pixel settles exactly.
        let delta = i16::from(self.target) - i16::from(self.position);
        let step = ((delta.unsigned_abs() + 3) >> 2).to_le_bytes()[0].cast_signed();
        self.position += if delta < 0 { -step } else { step };
    }

    fn paint(&self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        let mut center = -72_i8;
        for pixel in pixels {
            // A two-pixel silver core with a one-pixel feather on dim blue.
            let distance = self.position.abs_diff(center);
            let gain = 255_u8.saturating_sub(distance.saturating_sub(8).saturating_mul(16));
            let silver = scale_u8(intensity, gain);
            *pixel = [silver, silver, silver.max(intensity >> 3)];
            center += 16;
        }
    }
}

impl Mercury {
    pub(in crate::app) fn clear(&mut self) {
        self.pool = None;
        self.reminder = Reminder::Waiting;
    }

    /// A regular IMU slot replaces a due probe. Only the guarded fast stream
    /// can start tracking, so a disarmed probe cannot flash a periodic angle.
    pub(in crate::app) fn regular_sample(&mut self, sample: Option<ImuSample>) {
        if self.pool.is_some() {
            match sample {
                Some(reading) => self.observe(reading),
                None => self.clear(),
            }
        }
    }

    pub(in crate::app) fn observe(&mut self, sample: ImuSample) {
        let roll = sample.ride_roll();
        let offset = roll.unsigned_abs().saturating_sub(DEAD_BAND).cast_signed();
        let target = if roll < 0 { -offset } else { offset };
        if let Some(pool) = &mut self.pool {
            pool.target = target;
            pool.age = 0;
        } else {
            self.pool = Some(Pool {
                position: target,
                target,
                age: 0,
            });
        }
        // A real carve interrupts the gauge immediately, even between ticks.
        let tolerance = match self.reminder {
            Reminder::Showing(_) => 8,
            _ => 0,
        };
        if offset > tolerance {
            self.reminder = Reminder::Waiting;
        }
    }

    pub(in crate::app) fn tick(&mut self, riding: bool, battery_known: bool) {
        if !riding {
            self.clear();
            return;
        }
        self.ride_ticks = (self.ride_ticks + 1).min(RIDE_TICKS);
        let Some(pool) = &mut self.pool else { return };
        pool.age += 1;
        if pool.age >= 4 {
            self.clear();
            return;
        }
        pool.advance();
        if !self.visible || !battery_known {
            self.reminder = Reminder::Waiting;
            return;
        }
        self.reminder = match self.reminder {
            Reminder::Showing(1) => {
                self.ride_ticks = 0;
                Reminder::Waiting
            }
            Reminder::Showing(left) => Reminder::Showing(left - 1),
            _ if pool.target != 0 => Reminder::Waiting,
            Reminder::Level(n) if n >= LEVEL_TICKS - 1 && self.ride_ticks == RIDE_TICKS => {
                Reminder::Showing(DISPLAY_TICKS)
            }
            Reminder::Level(n) => Reminder::Level(n.saturating_add(1)),
            Reminder::Waiting => Reminder::Level(1),
        };
    }

    pub(super) fn begin_frame(&mut self) {
        self.visible = false;
    }

    pub(super) fn end_frame(&mut self) {
        if !self.visible {
            self.reminder = Reminder::Waiting;
        }
    }

    pub(super) fn paint(
        &mut self,
        intensity: u8,
        charge: Option<Percent>,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.visible = intensity != 0;
        if let Reminder::Showing(_) = self.reminder
            && let Some(soc) = charge
        {
            Display::paint_charge(soc, true, intensity, pixels);
        } else if let Some(pool) = &self.pool {
            pool.paint(intensity, pixels);
        } else {
            // Uniform blue means no roll. Never draw an invented level sample.
            pixels.fill([0, 0, intensity >> 3]);
        }
    }
}

#[cfg(test)]
mod tests;
