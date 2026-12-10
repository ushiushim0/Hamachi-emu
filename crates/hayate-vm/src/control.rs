//! HAYATE_INPUT=PATH (command-line runs): the keyboard and pointer driven from a named pipe, one
//! command per line, so an unattended run can click through the Mac's screens without the app:
//!
//! ```text
//! m DX DY        move the pointer (relative, as a trackpad)
//! p X Y          put the pointer at (X, Y) of the Mac's screen (as a touch)
//! home           move it to the top-left corner
//! c [B]          click button B (0 left, 1 right, 2 middle; default 0)
//! d B / u B      press / release button B
//! w N            scroll N steps (negative: the other way)
//! k CODE...      press and release each evdev key code (28 Return, 15 Tab, 57 space, ...)
//! kd CODE / ku CODE   press / release one key
//! t TEXT         type printable ASCII (shift where needed)
//! s MS           wait MS milliseconds
//! ```
//!
//! `mkfifo PATH` first (a plain file is read once). The input goes only to the guest.

use crate::input::Input;
use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

const SHIFT: u16 = 42;

pub fn spawn(path: String, input: Arc<Input>) {
    std::thread::Builder::new()
        .name("hayate-input".into())
        .spawn(move || loop {
            match std::fs::File::open(&path) {
                Ok(f) => {
                    for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
                        run(line.trim(), &input);
                    }
                }
                Err(e) => {
                    eprintln!("hayate-vm: input {path}: {e}");
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        })
        .expect("input thread");
}

fn run(line: &str, input: &Input) {
    let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
    let nums: Vec<i32> = rest.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    let pause = || std::thread::sleep(Duration::from_millis(30));
    let button = |b: i32| b.clamp(0, 2) as u8;
    match cmd {
        "m" if nums.len() == 2 => move_by(input, nums[0], nums[1]),
        "p" if nums.len() == 2 => input.pointer_to(nums[0], nums[1]),
        "home" => input.pointer_to(0, 0),
        "c" => {
            let b = button(nums.first().copied().unwrap_or(0));
            input.button(b, true);
            std::thread::sleep(Duration::from_millis(80));
            input.button(b, false);
        }
        "d" => input.button(button(nums.first().copied().unwrap_or(0)), true),
        "u" => input.button(button(nums.first().copied().unwrap_or(0)), false),
        "w" if !nums.is_empty() => input.wheel(nums[0], 0),
        "k" => {
            for &c in &nums {
                tap(input, c as u16, false);
            }
        }
        "kd" if !nums.is_empty() => input.key(nums[0] as u16, true),
        "ku" if !nums.is_empty() => input.key(nums[0] as u16, false),
        "t" => {
            for ch in rest.chars() {
                if let Some((code, shift)) = evdev_of(ch) {
                    tap(input, code, shift);
                }
            }
        }
        "s" if !nums.is_empty() => std::thread::sleep(Duration::from_millis(nums[0].max(0) as u64)),
        "" => {}
        _ => eprintln!("hayate-vm: input: unknown command {cmd:?}"),
    }
    pause();
}

/// Relative moves in small paced steps (as a trackpad sends them).
fn move_by(input: &Input, dx: i32, dy: i32) {
    let steps = (dx.abs().max(dy.abs()) + 19) / 20;
    let (mut sx, mut sy) = (0, 0);
    for i in 1..=steps.max(1) {
        let (tx, ty) = (dx * i / steps.max(1), dy * i / steps.max(1));
        input.pointer_by(tx - sx, ty - sy);
        (sx, sy) = (tx, ty);
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn tap(input: &Input, code: u16, shift: bool) {
    if shift {
        input.key(SHIFT, true);
    }
    input.key(code, true);
    std::thread::sleep(Duration::from_millis(25));
    input.key(code, false);
    if shift {
        input.key(SHIFT, false);
    }
    std::thread::sleep(Duration::from_millis(25));
}

/// A US layout's evdev code for a printable ASCII character, and whether it needs shift.
fn evdev_of(ch: char) -> Option<(u16, bool)> {
    const ROW1: &str = "1234567890";
    const ROW1S: &str = "!@#$%^&*()";
    if let Some(i) = ROW1.find(ch) {
        return Some((2 + i as u16, false));
    }
    if let Some(i) = ROW1S.find(ch) {
        return Some((2 + i as u16, true));
    }
    let letters = [
        ('q', 16), ('w', 17), ('e', 18), ('r', 19), ('t', 20), ('y', 21), ('u', 22), ('i', 23), ('o', 24), ('p', 25),
        ('a', 30), ('s', 31), ('d', 32), ('f', 33), ('g', 34), ('h', 35), ('j', 36), ('k', 37), ('l', 38),
        ('z', 44), ('x', 45), ('c', 46), ('v', 47), ('b', 48), ('n', 49), ('m', 50),
    ];
    if let Some(&(_, c)) = letters.iter().find(|(l, _)| *l == ch.to_ascii_lowercase()) {
        return Some((c, ch.is_ascii_uppercase()));
    }
    let other = [
        (' ', 57, false), ('-', 12, false), ('_', 12, true), ('=', 13, false), ('+', 13, true), ('[', 26, false), ('{', 26, true),
        (']', 27, false), ('}', 27, true), (';', 39, false), (':', 39, true), ('\'', 40, false), ('"', 40, true), ('`', 41, false),
        ('~', 41, true), ('\\', 43, false), ('|', 43, true), (',', 51, false), ('<', 51, true), ('.', 52, false), ('>', 52, true),
        ('/', 53, false), ('?', 53, true),
    ];
    other.iter().find(|o| o.0 == ch).map(|o| (o.1, o.2))
}
