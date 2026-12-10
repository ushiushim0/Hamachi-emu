//! ARM PrimeCell PL061 GPIO controller, ported from Henge's `devices/pl061.c`.
//!
//! Inputs are pulled low unless driven by the host via [`Pl061::set_input`]. On vmapple/QEMU,
//! macOS arms pin 6 for the power button ([`POWER_BUTTON_PIN`]; QEMU wires its button to pin 3,
//! which macOS leaves masked).

use std::sync::{Arc, Mutex};

use crate::{Irq, Mmio};

/// MMIO window size (4 KB).
pub const PL061_SIZE: u64 = 0x1000;

/// Pin macOS arms for the virtual Mac's power button (rising edge: IEV and IM 0x40).
pub const POWER_BUTTON_PIN: u8 = 6;

const PL061_ID: [u8; 12] = [
    0x00, 0x00, 0x00, 0x00, 0x61, 0x10, 0x04, 0x00, 0x0d, 0xf0, 0x05, 0xb1,
];

#[derive(Default)]
struct Pl061State {
    data: u8,
    dir: u8,
    isense: u8,
    ibe: u8,
    iev: u8,
    im: u8,
    istate: u8,
    afsel: u8,
    input: u8,
    old_in: u8,
}

/// PL061 8-pin GPIO controller.
pub struct Pl061 {
    irq: Arc<dyn Irq>,
    state: Mutex<Pl061State>,
}

impl Pl061 {
    /// Creates a PL061 wired to `irq` (SPI 5 / INTID 37 on vmapple).
    pub fn new(irq: Arc<dyn Irq>) -> Arc<Self> {
        Arc::new(Self {
            irq,
            state: Mutex::new(Pl061State::default()),
        })
    }

    fn update(&self, s: &mut Pl061State) {
        // Input pins follow host-driven levels (pulled low when not driven).
        s.data = (s.data & s.dir) | (s.input & !s.dir);
        let changed = (s.old_in ^ s.data) & !s.dir;
        s.old_in = s.data;
        for i in 0..8 {
            let mask = 1u8 << i;
            if (changed & mask) == 0 || (s.isense & mask) != 0 {
                continue;
            }
            if (s.ibe & mask) != 0 {
                s.istate |= mask; // both edges
            } else {
                s.istate |= !(s.data ^ s.iev) & mask; // edge selected by IEV
            }
        }
        s.istate |= !(s.data ^ s.iev) & s.isense; // level-triggered pins
        self.irq.set((s.istate & s.im) != 0);
    }

    /// Drives an external input pin (`0..8`) high or low.
    pub fn set_input(&self, pin: u8, level: bool) {
        if pin >= 8 {
            return;
        }
        let mut s = self.state.lock().unwrap();
        if level {
            s.input |= 1u8 << pin;
        } else {
            s.input &= !(1u8 << pin);
        }
        self.update(&mut s);
    }

    /// Drives the power button pin ([`POWER_BUTTON_PIN`], pin 6).
    pub fn set_power_button(&self, pressed: bool) {
        self.set_input(POWER_BUTTON_PIN, pressed);
    }

    /// Pulses the power button pin high then low (triggers rising/falling edge interrupts).
    pub fn pulse_power_button(&self) {
        self.set_input(POWER_BUTTON_PIN, true);
        self.set_input(POWER_BUTTON_PIN, false);
    }
}

impl Mmio for Pl061 {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        if off < 0x400 {
            // Address bits 9..2 mask the data bits.
            return (s.data & ((off >> 2) as u8)) as u64;
        }
        match off {
            0x400 => s.dir as u64,
            0x404 => s.isense as u64,
            0x408 => s.ibe as u64,
            0x40c => s.iev as u64,
            0x410 => s.im as u64,
            0x414 => s.istate as u64,
            0x418 => (s.istate & s.im) as u64,
            0x420 => s.afsel as u64,
            0xfd0..0x1000 => PL061_ID[((off - 0xfd0) >> 2) as usize] as u64,
            _ => 0,
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        let mut s = self.state.lock().unwrap();
        if off < 0x400 {
            let mask = ((off >> 2) as u8) & s.dir;
            s.data = (s.data & !mask) | ((value as u8) & mask);
            self.update(&mut s);
            return;
        }
        match off {
            0x400 => s.dir = value as u8,
            0x404 => s.isense = value as u8,
            0x408 => s.ibe = value as u8,
            0x40c => s.iev = value as u8,
            0x410 => s.im = value as u8,
            0x41c => s.istate &= !(value as u8),
            0x420 => s.afsel = value as u8,
            _ => return,
        }
        self.update(&mut s);
    }

    fn name(&self) -> &str {
        "pl061"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::Gic;

    #[test]
    fn power_button_rising_edge_and_ids() {
        let gic = Gic::new(1);
        let gpio = Pl061::new(gic.line(37));

        assert_eq!(gpio.read(0xfe0, 4), 0x61);
        for (i, &want) in PL061_ID.iter().enumerate() {
            assert_eq!(gpio.read(0xfd0 + (i as u64) * 4, 4), want as u64);
        }

        // Configure pin 3 (power button): rising edge (IEV bit 3), unmasked (IM bit 3).
        let bit = 1u64 << POWER_BUTTON_PIN;
        gpio.write(0x40c, bit, 4);
        gpio.write(0x410, bit, 4);
        assert!(!gic.spi_level(37));

        // Press power button -> pin 3 reads high through masked data offset, SPI 5 raised.
        gpio.set_power_button(true);
        assert_eq!(gpio.read(bit << 2, 4), bit);
        assert!(gic.spi_level(37));
        assert_eq!(gpio.read(0x414, 4), bit);
        assert_eq!(gpio.read(0x418, 4), bit);

        // Clear via GPIOIC -> interrupt drops.
        gpio.write(0x41c, bit, 4);
        assert!(!gic.spi_level(37));

        // Releasing button (falling edge) does not re-trigger rising-edge-only interrupt.
        gpio.set_power_button(false);
        assert_eq!(gpio.read(bit << 2, 4), 0);
        assert!(!gic.spi_level(37));
    }

    #[test]
    fn output_pins_and_masked_data_access() {
        let gic = Gic::new(1);
        let gpio = Pl061::new(gic.line(37));

        // Pins 0 and 1 as outputs, rest as inputs.
        gpio.write(0x400, 0x03, 4);
        // Write 0xff with mask 0x05 (pins 0 and 2): only pin 0 is output, so only bit 0 latches.
        gpio.write(0x05 << 2, 0xff, 4);
        assert_eq!(gpio.read(0xff << 2, 4), 0x01);
        // Write pin 1 high using mask 0x02.
        gpio.write(0x02 << 2, 0x02, 4);
        assert_eq!(gpio.read(0xff << 2, 4), 0x03);
        assert_eq!(gpio.read(0x02 << 2, 4), 0x02);
    }
}
