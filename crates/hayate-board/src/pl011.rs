//! ARM PrimeCell PL011 UART, ported from Henge's `devices/pl011.c`.
//!
//! Transmit is immediate via a host callback (TX FIFO always reads empty); receive bytes are
//! queued in a 64-byte FIFO fed by [`Pl011::receive`].

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use crate::{Irq, Mmio};

/// MMIO window size (4 KB).
pub const PL011_SIZE: u64 = 0x1000;

/// RX FIFO capacity (matches Henge's `rx[64]`).
pub const RX_FIFO_CAP: usize = 64;

const FLAG_TXFE: u32 = 0x80;
const FLAG_RXFF: u32 = 0x40;
const FLAG_RXFE: u32 = 0x10;

const INT_RT: u32 = 1 << 6;
const INT_TX: u32 = 1 << 5;
const INT_RX: u32 = 1 << 4;

const PL011_ID: [u8; 8] = [0x11, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

struct Pl011State {
    cr: u32,
    lcr: u32,
    ibrd: u32,
    fbrd: u32,
    ifls: u32,
    imsc: u32,
    ris: u32,
    dmacr: u32,
    rx: VecDeque<u8>,
}

impl Default for Pl011State {
    fn default() -> Self {
        Self {
            cr: 0x300, // TXE, RXE: QEMU/Henge reset value
            lcr: 0,
            ibrd: 0,
            fbrd: 0,
            ifls: 0x12,
            imsc: 0,
            ris: INT_TX,
            dmacr: 0,
            rx: VecDeque::with_capacity(RX_FIFO_CAP),
        }
    }
}

type OutputFn = Arc<dyn Fn(u8) + Send + Sync>;

/// PL011 UART device.
pub struct Pl011 {
    irq: Arc<dyn Irq>,
    state: Mutex<Pl011State>,
    output: Mutex<OutputFn>,
}

impl Pl011 {
    /// Creates a PL011 wired to `irq`, sending transmitted bytes to `output`.
    pub fn new(irq: Arc<dyn Irq>, output: Box<dyn Fn(u8) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            irq,
            state: Mutex::new(Pl011State::default()),
            output: Mutex::new(Arc::from(output)),
        })
    }

    /// Creates a PL011 that writes transmitted bytes to host stdout (flushing on `\n`),
    /// matching Henge's default callback.
    pub fn with_stdout(irq: Arc<dyn Irq>) -> Arc<Self> {
        Self::new(
            irq,
            Box::new(|c| {
                let mut out = io::stdout().lock();
                let _ = out.write_all(&[c]);
                if c == b'\n' {
                    let _ = out.flush();
                }
            }),
        )
    }

    /// Replaces the transmit output callback.
    pub fn set_output(&self, output: Box<dyn Fn(u8) + Send + Sync>) {
        *self.output.lock().unwrap() = Arc::from(output);
    }

    /// Pushes one byte into the RX FIFO from the host. Returns `false` if the 64-byte FIFO is full.
    pub fn receive(&self, c: u8) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.rx.len() >= RX_FIFO_CAP {
            return false;
        }
        s.rx.push_back(c);
        s.ris |= INT_RX | INT_RT;
        self.irq.set((s.ris & s.imsc) != 0);
        true
    }
}

impl Mmio for Pl011 {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let mut s = self.state.lock().unwrap();
        match off {
            0x00 => {
                // DR
                let c = s.rx.pop_front().unwrap_or(0) as u64;
                if s.rx.is_empty() {
                    s.ris &= !(INT_RX | INT_RT);
                }
                self.irq.set((s.ris & s.imsc) != 0);
                c
            }
            0x04 => 0, // RSR
            0x18 => {
                // FR
                let rx_flags = if s.rx.is_empty() {
                    FLAG_RXFE
                } else if s.rx.len() == RX_FIFO_CAP {
                    FLAG_RXFF
                } else {
                    0
                };
                (FLAG_TXFE | rx_flags) as u64
            }
            0x24 => s.ibrd as u64,
            0x28 => s.fbrd as u64,
            0x2c => s.lcr as u64,
            0x30 => s.cr as u64,
            0x34 => s.ifls as u64,
            0x38 => s.imsc as u64,
            0x3c => s.ris as u64,
            0x40 => (s.ris & s.imsc) as u64,
            0x48 => s.dmacr as u64,
            0xfe0..0x1000 => PL011_ID[((off - 0xfe0) >> 2) as usize] as u64,
            _ => 0,
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        if off == 0x00 {
            let cb = self.output.lock().unwrap().clone();
            cb(value as u8);
            let mut s = self.state.lock().unwrap();
            s.ris |= INT_TX;
            self.irq.set((s.ris & s.imsc) != 0);
            return;
        }
        let mut s = self.state.lock().unwrap();
        match off {
            0x04 => {} // ECR
            0x24 => s.ibrd = (value as u32) & 0xffff,
            0x28 => s.fbrd = (value as u32) & 0x3f,
            0x2c => s.lcr = (value as u32) & 0xff,
            0x30 => s.cr = (value as u32) & 0xffff,
            0x34 => s.ifls = (value as u32) & 0x3f,
            0x38 => s.imsc = (value as u32) & 0x7ff,
            0x44 => s.ris &= !(value as u32), // ICR
            0x48 => s.dmacr = (value as u32) & 7,
            _ => {}
        }
        self.irq.set((s.ris & s.imsc) != 0);
    }

    fn name(&self) -> &str {
        "pl011"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::Gic;

    #[test]
    fn reset_values_and_ids() {
        let gic = Gic::new(1);
        let uart = Pl011::new(gic.line(33), Box::new(|_| {}));

        assert_eq!(uart.read(0x18, 4), (FLAG_TXFE | FLAG_RXFE) as u64);
        assert_eq!(uart.read(0x30, 4), 0x300);
        assert_eq!(uart.read(0x34, 4), 0x12);
        assert_eq!(uart.read(0x3c, 4), INT_TX as u64);
        assert_eq!(uart.read(0x40, 4), 0);
        for (i, &want) in PL011_ID.iter().enumerate() {
            assert_eq!(uart.read(0xfe0 + (i as u64) * 4, 4), want as u64);
        }
    }

    #[test]
    fn tx_output_and_rx_queue_and_irq() {
        let gic = Gic::new(1);
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let cap = Arc::clone(&captured);
        let uart = Pl011::new(
            gic.line(33),
            Box::new(move |c| {
                cap.lock().unwrap().push(c);
            }),
        );

        // Transmit string via DR.
        for &b in b"hello from the guest\n" {
            uart.write(0x00, b as u64, 4);
        }
        assert_eq!(*captured.lock().unwrap(), b"hello from the guest\n");
        assert_eq!(uart.read(0x18, 4) & FLAG_TXFE as u64, FLAG_TXFE as u64);

        // Enable RX interrupt (IMSC bit 4).
        uart.write(0x38, INT_RX as u64, 4);
        assert!(!gic.spi_level(33));
        assert_eq!((uart.read(0x18, 4) >> 4) & 1, 1);

        // Receive byte raises SPI 33; reading DR drains and drops IRQ.
        assert!(uart.receive(b'Z'));
        assert!(gic.spi_level(33));
        assert_eq!(uart.read(0x18, 4) & FLAG_RXFE as u64, 0);
        assert_eq!(uart.read(0x00, 4), b'Z' as u64);
        assert!(!gic.spi_level(33));
        assert_eq!(uart.read(0x18, 4) & FLAG_RXFE as u64, FLAG_RXFE as u64);

        // Fill RX FIFO to 64 bytes -> RXFF set, 65th byte rejected.
        for i in 0..RX_FIFO_CAP {
            assert!(uart.receive(i as u8));
        }
        assert!(!uart.receive(0xff));
        assert_eq!(uart.read(0x18, 4) & FLAG_RXFF as u64, FLAG_RXFF as u64);

        // Clear TX interrupt via ICR.
        uart.write(0x44, INT_TX as u64, 4);
        assert_eq!(uart.read(0x3c, 4) & INT_TX as u64, 0);
    }
}
