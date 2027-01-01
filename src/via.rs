//! Keychron keyboards, spoken to over VIA: 32-byte questions on a raw HID channel next to the
//! typing one. Nothing here touches the keys themselves, so a hang can't stop the keyboard from
//! typing. Commands and limits come from Keychron's own firmware source (GPL-2.0-or-later,
//! github.com/Keychron/qmk_firmware). See docs/keychron.md.

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

pub const VID: u16 = 0x3434;
const USAGE_PAGE: u16 = 0xFF60;
const USAGE: u16 = 0x61;
/// Long, because the keyboard now and then tidies its flash before it answers a write.
const WAIT: Duration = Duration::from_secs(3);
/// The factory reset rewrites the whole keymap before it answers.
const WAIT_RESET: Duration = Duration::from_secs(8);
/// Most payload bytes in one buffer command.
const CHUNK: usize = 28;
const RGB: u8 = 3; // VIA's channel for the key lights
/// The effects for painted keys and for zones. The launcher offers them only on boards whose
/// firmware has Keychron's own lighting commands.
pub const PAINTED: u8 = 23;
pub const ZONES: u8 = 24;

// ------------------------------------------------------------------ boards

/// A key's place on the picture, in units of one normal key.
#[derive(Debug, PartialEq)]
pub struct Key {
    /// index into a layer: row * cols + col
    pub at: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub knob: bool,
}

#[derive(Debug)]
pub struct Board {
    pub name: String,
    pub pid: u16,
    pub rows: usize,
    pub cols: usize,
    pub keys: Vec<Key>,
}

impl Board {
    pub fn size(&self) -> (f32, f32) {
        self.keys.iter().fold((0.0, 0.0), |(w, h), k| (f32::max(w, k.x + k.w), f32::max(h, k.y + k.h)))
    }
}

/// Keychron's definition files. Only boards somebody tried on a real one go in here.
static BOARDS: LazyLock<Vec<Board>> = LazyLock::new(|| {
    [include_str!("../assets/keyboards/v6_max_ansi_encoder.json")]
        .iter()
        .map(|j| parse_board(j).expect("a shipped keyboard file is broken"))
        .collect()
});

pub fn board(pid: u16) -> Option<&'static Board> {
    BOARDS.iter().find(|b| b.pid == pid)
}

/// A VIA definition. The keys are in KLE form: rows of "row, col" labels, with objects in
/// between that move the pen or size the next key.
fn parse_board(json: &str) -> Option<Board> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let (rows, cols) = (v["matrix"]["rows"].as_u64()? as usize, v["matrix"]["cols"].as_u64()? as usize);
    let mut keys = Vec::new();
    let mut y = 0.0;
    for row in v["layouts"]["keymap"].as_array()? {
        let (mut x, mut w, mut h) = (0.0, 1.0, 1.0);
        for item in row.as_array()? {
            if let Some(label) = item.as_str() {
                let mut lines = label.split('\n');
                let (r, c) = lines.next()?.split_once(',')?;
                let (r, c) = (r.trim().parse::<usize>().ok()?, c.trim().parse::<usize>().ok()?);
                if r >= rows || c >= cols {
                    return None;
                }
                keys.push(Key { at: r * cols + c, x, y, w, h, knob: lines.any(|l| l.starts_with('e')) });
                x += w;
                (w, h) = (1.0, 1.0);
            } else {
                let n = |k: &str| item[k].as_f64().map(|n| n as f32);
                x += n("x").unwrap_or(0.0);
                y += n("y").unwrap_or(0.0);
                w = n("w").unwrap_or(w);
                h = n("h").unwrap_or(h);
            }
        }
        y += 1.0;
    }
    let pid = u16::from_str_radix(v["productId"].as_str()?.trim_start_matches("0x"), 16).ok()?;
    Some(Board { name: v["name"].as_str()?.into(), pid, rows, cols, keys })
}

// ---------------------------------------------------------------- settings

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Light {
    pub brightness: u8,
    /// 0 = off
    pub effect: u8,
    pub speed: u8,
    pub hue: u8,
    pub sat: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    /// 0 = empty slot
    pub effect: u8,
    pub hue: u8,
    pub sat: u8,
    pub speed: u8,
    pub ms: u32,
}

/// Keychron's own lighting: a color per key, and two zones with their own effects.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Paint {
    /// how painted keys behave, an index into `PAINT_KINDS`
    pub kind: u8,
    /// hue, saturation, brightness per light
    pub colors: Vec<[u8; 3]>,
    /// the zone of each light
    pub zones: Vec<u8>,
    /// the effects each zone goes through
    pub effects: Vec<Vec<Effect>>,
}

/// The Num Lock and Caps Lock lights.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Locks {
    /// bit 0 Num Lock, bit 1 Caps Lock: 1 = the light stays off
    pub off: u8,
    pub color: [u8; 3],
}

/// Everything Rig Hub can change on the keyboard. Also the format of exported files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub product: u16,
    /// key codes, [layer][row * cols + col]
    pub layers: Vec<Vec<u16>>,
    /// what turning the knob does, [layer][left, right]
    pub knobs: Vec<[u16; 2]>,
    /// the keyboard's own bytes for each macro, without the closing zero
    pub macros: Vec<Vec<u8>>,
    pub light: Light,
    // None = this firmware doesn't have it
    pub paint: Option<Paint>,
    pub locks: Option<Locks>,
    /// (mode, key, key); mode 0 = empty
    pub snap: Option<Vec<[u8; 3]>>,
    /// (method, ms)
    pub debounce: Option<[u8; 2]>,
    /// seconds without a cable: lights off, keyboard asleep
    pub sleep: Option<[u16; 2]>,
}

pub const SNAP_MODES: u8 = 6;
pub const DEBOUNCE_KINDS: u8 = 7;
pub const PAINT_KINDS: u8 = 5;

/// A connected keyboard.
#[derive(Clone, Debug)]
pub struct Live {
    pub board: &'static Board,
    pub firmware: String,
    /// the layer the Mac/Windows switch picked
    pub base: Option<u8>,
    /// bytes for all macros together
    pub macro_space: usize,
    /// a macro write broke off: the keyboard plays none until the next Save writes them again
    pub macros_off: bool,
    /// which light sits under which key, [row * cols + col]
    pub leds: Vec<Option<u8>>,
    /// what the keyboard keeps when it is unplugged
    pub saved: Config,
    /// in `State`: with the edits that wait for Save. In the worker: what the keyboard does now
    pub cfg: Config,
}

impl Live {
    pub fn unsaved(&self) -> bool {
        self.cfg != self.saved || self.macros_off
    }
}

impl Config {
    /// Takes out the keys that `fits` refuses, for the backup: they were there before Rig Hub,
    /// and the rest must still come back. True when there were any.
    pub fn without_dangerous(&mut self, now: &Config) -> bool {
        let mut any = false;
        let new = self.layers.iter_mut().flatten().chain(self.knobs.iter_mut().flatten());
        let old = now.layers.iter().flatten().chain(now.knobs.iter().flatten());
        for (new, old) in new.zip(old) {
            if new != old && crate::keycodes::dangerous(*new) {
                *new = *old;
                any = true;
            }
        }
        any
    }

    /// These settings with the lights of `other`.
    pub fn with_lights(&self, other: &Config) -> Config {
        Config { light: other.light, paint: other.paint.clone(), locks: other.locks, ..self.clone() }
    }

    pub fn same_lights(&self, other: &Config) -> bool {
        (self.light, &self.paint, self.locks) == (other.light, &other.paint, other.locks)
    }

    /// Can `self` be written over `now`? An imported file is somebody's text, so check it all.
    pub fn fits(&self, now: &Config, macro_space: usize) -> Result<()> {
        if self.product != now.product {
            bail!("This file is for another keyboard.");
        }
        let shape = |c: &Config| {
            (
                c.layers.iter().map(Vec::len).collect::<Vec<_>>(),
                c.knobs.len(),
                c.macros.len(),
                c.paint.as_ref().map(|p| (p.colors.len(), p.zones.len(), p.effects.iter().map(Vec::len).collect::<Vec<_>>())),
                c.snap.as_ref().map(Vec::len),
                (c.locks.is_some(), c.debounce.is_some(), c.sleep.is_some()),
            )
        };
        if shape(self) != shape(now) {
            bail!("This file doesn't fit this keyboard's firmware.");
        }
        fn codes(c: &Config) -> impl Iterator<Item = &u16> {
            c.layers.iter().flatten().chain(c.knobs.iter().flatten())
        }
        // one that is already there (set in the launcher) may stay
        if codes(self).zip(codes(now)).any(|(new, old)| new != old && crate::keycodes::dangerous(*new)) {
            bail!("This file has a key that erases the keyboard or puts it in update mode.");
        }
        if self.macros.iter().any(|m| m.contains(&0)) || macro_bytes(&self.macros) > macro_space {
            bail!("The macros don't fit on the keyboard.");
        }
        let paint_ok = self.paint.as_ref().is_none_or(|p| {
            p.kind < PAINT_KINDS
                && p.zones.iter().all(|z| usize::from(*z) < p.effects.len())
                && p.effects.iter().flatten().all(|e| e.effect < ZONES)
        });
        let snap_ok = self.snap.iter().flatten().all(|[mode, a, b]| *mode < SNAP_MODES && (*mode == 0 || (*a != 0 && *b != 0)));
        if !paint_ok
            || !snap_ok
            || self.light.effect > ZONES
            || self.debounce.is_some_and(|[kind, _]| kind >= DEBOUNCE_KINDS)
            || self.sleep.is_some_and(|[light, all]| light < 5 || all < 60)
        {
            bail!("This file has a setting the keyboard doesn't know.");
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ macros

/// One step of a macro. Keys are plain USB key codes.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Tap(u8),
    Down(u8),
    Up(u8),
    /// milliseconds, at most `MAX_WAIT`
    Wait(u16),
    /// typed as on a US keyboard
    Text(String),
}

pub const MAX_WAIT: u16 = 9999;

/// Text the firmware can type.
pub fn typable(c: char) -> bool {
    matches!(c, ' '..='~' | '\n' | '\t')
}

/// None = bytes another program wrote in a way we don't know.
pub fn parse_macro(bytes: &[u8]) -> Option<Vec<Step>> {
    let mut steps: Vec<Step> = Vec::new();
    let mut it = bytes.iter().copied();
    while let Some(b) = it.next() {
        if b != 1 {
            let c = char::from(b);
            if !typable(c) {
                return None;
            }
            match steps.last_mut() {
                Some(Step::Text(t)) => t.push(c),
                _ => steps.push(Step::Text(c.into())),
            }
            continue;
        }
        steps.push(match it.next()? {
            1 => Step::Tap(it.next()?),
            2 => Step::Down(it.next()?),
            3 => Step::Up(it.next()?),
            4 => {
                let digits: Vec<u8> = it.by_ref().take_while(|b| *b != b'|').collect();
                if digits.len() > 4 || !digits.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                Step::Wait(std::str::from_utf8(&digits).ok()?.parse().ok()?)
            }
            _ => return None,
        });
    }
    Some(steps)
}

pub fn encode_macro(steps: &[Step]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in steps {
        match s {
            Step::Tap(k) => out.extend([1, 1, *k]),
            Step::Down(k) => out.extend([1, 2, *k]),
            Step::Up(k) => out.extend([1, 3, *k]),
            Step::Wait(ms) => {
                out.extend([1, 4]);
                out.extend((*ms).min(MAX_WAIT).to_string().bytes());
                out.push(b'|');
            }
            Step::Text(t) => out.extend(t.chars().filter(|c| typable(*c)).map(|c| c as u8)),
        }
    }
    out
}

/// What the macros take up on the keyboard, closing zeros included.
pub fn macro_bytes(macros: &[Vec<u8>]) -> usize {
    macros.iter().map(|m| m.len() + 1).sum()
}

fn macro_buffer(macros: &[Vec<u8>], space: usize) -> Result<Vec<u8>> {
    if macro_bytes(macros) > space || space == 0 {
        bail!("The macros don't fit on the keyboard.");
    }
    let mut buf: Vec<u8> = macros.iter().flat_map(|m| m.iter().copied().chain([0])).collect();
    buf.resize(space, 0);
    Ok(buf)
}

// ---------------------------------------------------------------- protocol

/// The two operations the calls need, so tests can run them against a fake keyboard.
pub trait Port {
    fn send(&self, req: &[u8]) -> Result<()>;
    /// One input report, or an empty one when `ms` passed without any.
    fn recv(&self, ms: i32) -> Result<Vec<u8>>;
}

impl Port for hidapi::HidDevice {
    fn send(&self, req: &[u8]) -> Result<()> {
        self.write(req)?;
        Ok(())
    }

    fn recv(&self, ms: i32) -> Result<Vec<u8>> {
        let mut buf = [0u8; 64];
        let n = self.read_timeout(&mut buf, ms)?;
        Ok(buf[..n].to_vec())
    }
}

/// Ask, and wait for the answer that repeats the first `echo` bytes. Every program that has the
/// keyboard open sees every answer, so one that doesn't match belongs to somebody else
/// (an open launcher tab). None = the firmware doesn't know the command.
fn ask(dev: &impl Port, req: &[u8], echo: usize, wait: Duration) -> Result<Option<[u8; 32]>> {
    // an answer that came too late for an earlier question must not answer this one
    for _ in 0..64 {
        if dev.recv(0)?.is_empty() {
            break;
        }
    }
    let mut out = [0u8; 33]; // starts with the report ID, 0
    out[1..=req.len()].copy_from_slice(req);
    dev.send(&out)?;
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = dev.recv(left.as_millis() as i32)?;
        if let Some(r) = r.first_chunk::<32>() {
            if r[..echo] == req[..echo] {
                return Ok(Some(*r));
            }
            if r[0] == 0xFF {
                return Ok(None);
            }
        }
        if left.is_zero() {
            bail!("The keyboard didn't answer.");
        }
    }
}

fn via(dev: &impl Port, req: &[u8], echo: usize) -> Result<[u8; 32]> {
    ask(dev, req, echo, WAIT)?.ok_or_else(|| anyhow!("The keyboard's firmware doesn't know command {:#04x}.", req[0]))
}

/// A Keychron command: byte 2 of the answer is 0 when it worked. None = not in this firmware.
fn extra(dev: &impl Port, req: &[u8]) -> Result<Option<[u8; 32]>> {
    match ask(dev, req, 2, WAIT)? {
        Some(r) if r[2] != 0 => bail!("The keyboard refused the setting ({:02x} {:02x}).", req[0], req[1]),
        r => Ok(r),
    }
}

fn set_extra(dev: &impl Port, req: &[u8]) -> Result<()> {
    extra(dev, req)?.map(|_| ()).ok_or_else(|| anyhow!("The keyboard's firmware doesn't have that setting."))
}

fn get_buffer(dev: &impl Port, cmd: u8, len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let n = (len - out.len()).min(CHUNK);
        let [hi, lo] = (out.len() as u16).to_be_bytes();
        let r = via(dev, &[cmd, hi, lo, n as u8], 4)?;
        out.extend(&r[4..4 + n]);
    }
    Ok(out)
}

/// The layer the Mac/Windows switch is on.
pub fn base(dev: &impl Port) -> Result<Option<u8>> {
    Ok(ask(dev, &[0xA3], 1, WAIT)?.map(|r| r[1]))
}

pub fn read(dev: &impl Port, board: &'static Board) -> Result<Live> {
    let version = via(dev, &[0x01], 1)?;
    if u16::from_be_bytes([version[1], version[2]]) < 0x000C {
        bail!("This keyboard's firmware is too old for Rig Hub. Update it on launcher.keychron.com.");
    }
    let firmware = ask(dev, &[0xA1], 1, WAIT)?.map_or_else(String::new, |r| {
        let text: Vec<u8> = r[1..].iter().copied().take_while(|b| b.is_ascii_graphic()).collect();
        String::from_utf8_lossy(&text).into_owned()
    });
    let base = base(dev)?;
    let layers = usize::from(via(dev, &[0x11], 1)?[1]);
    let per_layer = board.rows * board.cols;
    if !(1..=32).contains(&layers) {
        bail!("The keyboard says it has {layers} layers.");
    }
    let codes = get_buffer(dev, 0x12, layers * per_layer * 2)?;
    let codes: Vec<u16> = codes.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
    let mut knobs = Vec::new();
    if board.keys.iter().any(|k| k.knob) {
        for l in 0..layers as u8 {
            knobs.push([get_knob(dev, l, 0)?, get_knob(dev, l, 1)?]);
        }
    }

    let count = usize::from(via(dev, &[0x0C], 1)?[1]);
    let r = via(dev, &[0x0D], 1)?;
    let macro_space = usize::from(u16::from_be_bytes([r[1], r[2]]));
    let buf = get_buffer(dev, 0x0E, macro_space)?;
    let macros_off = buf.last().is_some_and(|b| *b != 0);
    let mut macros: Vec<Vec<u8>> = buf.split(|b| *b == 0).take(count).map(<[u8]>::to_vec).collect();
    macros.resize(count, Vec::new());

    let value = |id: u8| via(dev, &[0x08, RGB, id], 3);
    let color = value(4)?;
    let light = Light { brightness: value(1)?[3], effect: value(2)?[3], speed: value(3)?[3], hue: color[3], sat: color[4] };

    let (mut paint, mut locks, mut leds) = (None, None, vec![None; per_layer]);
    if extra(dev, &[0xA8, 0x01])?.is_some() {
        let n = usize::from(set_get(dev, &[0xA8, 0x05])?[3]);
        for row in 0..board.rows {
            let r = set_get(dev, &[0xA8, 0x06, row as u8, 0xFF, 0xFF, 0xFF])?;
            for (col, led) in r[3..].iter().take(board.cols).enumerate() {
                leds[row * board.cols + col] = (usize::from(*led) < n).then_some(*led);
            }
        }
        let mut p = Paint { kind: set_get(dev, &[0xA8, 0x07])?[3], ..Default::default() };
        for start in (0..n).step_by(9) {
            let k = (n - start).min(9);
            let r = set_get(dev, &[0xA8, 0x09, start as u8, k as u8])?;
            p.colors.extend(r[3..3 + k * 3].as_chunks().0);
        }
        for start in (0..n).step_by(CHUNK) {
            let k = (n - start).min(CHUNK);
            let r = set_get(dev, &[0xA8, 0x0C, start as u8, k as u8])?;
            p.zones.extend(&r[3..3 + k]);
        }
        let info = set_get(dev, &[0xA8, 0x0B])?;
        let (zones, slots) = (info[3], info[4]);
        for zone in 0..zones {
            let mut list = Vec::new();
            for start in (0..slots).step_by(3) {
                let k = (slots - start).min(3);
                let r = set_get(dev, &[0xA8, 0x0E, zone, start, k])?;
                list.extend(r[3..3 + usize::from(k) * 8].as_chunks::<8>().0.iter().map(|e| Effect {
                    effect: e[0],
                    hue: e[1],
                    sat: e[2],
                    speed: e[3],
                    ms: u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
                }));
            }
            p.effects.push(list);
        }
        paint = Some(p);
        let r = set_get(dev, &[0xA8, 0x03])?;
        locks = Some(Locks { off: r[4], color: [r[5], r[6], r[7]] });
    }

    let have = extra(dev, &[0xA7, 0x01])?.map_or(0, |r| r[5]);
    let debounce = match have & 4 {
        0 => None,
        _ => Some(set_get(dev, &[0xA7, 0x05])?).map(|r| [r[4], r[5]]),
    };
    let snap = if have & 8 == 0 {
        None
    } else {
        let n = set_get(dev, &[0xA7, 0x07])?[3];
        let mut all = Vec::new();
        for start in (0..n).step_by(9) {
            let k = (n - start).min(9);
            let r = set_get(dev, &[0xA7, 0x08, start, k])?;
            all.extend(r[3..3 + usize::from(k) * 3].as_chunks().0);
        }
        Some(all)
    };
    let sleep = match have & 16 {
        0 => None,
        _ => Some(set_get(dev, &[0xA7, 0x0B])?).map(|r| [u16::from_le_bytes([r[3], r[4]]), u16::from_le_bytes([r[5], r[6]])]),
    };

    let cfg = Config {
        product: board.pid,
        layers: codes.chunks(per_layer).map(<[u16]>::to_vec).collect(),
        knobs,
        macros,
        light,
        paint,
        locks,
        snap,
        debounce,
        sleep,
    };
    Ok(Live { board, firmware, base, macro_space, macros_off, leds, saved: cfg.clone(), cfg })
}

/// A Keychron question this firmware said it knows.
fn set_get(dev: &impl Port, req: &[u8]) -> Result<[u8; 32]> {
    extra(dev, req)?.ok_or_else(|| anyhow!("The keyboard's firmware doesn't know {:02x} {:02x}.", req[0], req[1]))
}

fn get_knob(dev: &impl Port, layer: u8, right: u8) -> Result<u16> {
    let r = via(dev, &[0x14, layer, 0, right], 4)?;
    Ok(u16::from_be_bytes([r[4], r[5]]))
}

/// Light values that are on the keyboard but would be gone after unplugging it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Unsaved {
    /// bit n = VIA's light value n
    light: u8,
    paint: bool,
}

impl Unsaved {
    #[cfg(test)]
    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// Write what differs between `has` and `want`. Lights show at once, but go to the flash only
/// with `save`, so dragging through a color picker doesn't wear it out. An error can leave
/// the keyboard halfway: read it again.
pub fn write(dev: &impl Port, has: &Config, want: &Config, macro_space: usize, unsaved: &mut Unsaved) -> Result<()> {
    want.fits(has, macro_space)?;
    let cols = board(has.product).map_or(0, |b| b.cols);
    for (l, (old, new)) in has.layers.iter().zip(&want.layers).enumerate() {
        for (i, (_, code)) in old.iter().zip(new).enumerate().filter(|(_, (a, b))| a != b) {
            let [hi, lo] = code.to_be_bytes();
            let place = [l as u8, (i / cols) as u8, (i % cols) as u8];
            via(dev, &[0x05, place[0], place[1], place[2], hi, lo], 6)?;
            let r = via(dev, &[0x04, place[0], place[1], place[2]], 4)?;
            if r[4..6] != [hi, lo] {
                bail!("The keyboard didn't keep the new key.");
            }
        }
    }
    for (l, (old, new)) in has.knobs.iter().zip(&want.knobs).enumerate() {
        for side in 0..2 {
            if old[side] != new[side] {
                let [hi, lo] = new[side].to_be_bytes();
                via(dev, &[0x15, l as u8, 0, side as u8, hi, lo], 6)?;
                if get_knob(dev, l as u8, side as u8)? != new[side] {
                    bail!("The keyboard didn't keep what the knob does.");
                }
            }
        }
    }
    if has.macros != want.macros {
        write_macros(dev, Some(&has.macros), &want.macros, macro_space)?;
    }

    // while the zones run, the firmware puts their speed and color over the normal ones
    let after_zones = has.light.effect == ZONES && want.light.effect != ZONES;
    // while the lights are off it ignores the other values, and still says OK
    let wakes = has.light.effect == 0 && want.light.effect != 0;
    let order = if want.light.effect == 0 { [1, 3, 4, 2] } else { [2, 1, 3, 4] };
    for id in order {
        if light_value(&has.light, id) != light_value(&want.light, id) || (after_zones && id > 2) || (wakes && id != 2) {
            unsaved.light |= 1 << id;
            set_light(dev, &want.light, id)?;
        }
    }

    if let (Some(old), Some(new)) = (&has.paint, &want.paint)
        && old != new
    {
        unsaved.paint = true;
        if old.kind != new.kind {
            set_extra(dev, &[0xA8, 0x08, new.kind])?;
        }
        for (start, n) in runs(&old.colors, &new.colors, 9) {
            let mut req = vec![0xA8, 0x0A, start as u8, n as u8];
            req.extend(new.colors[start..start + n].iter().flatten());
            set_extra(dev, &req)?;
        }
        for (start, n) in runs(&old.zones, &new.zones, CHUNK) {
            let mut req = vec![0xA8, 0x0D, start as u8, n as u8];
            req.extend(&new.zones[start..start + n]);
            set_extra(dev, &req)?;
        }
        for (zone, (old, new)) in old.effects.iter().zip(&new.effects).enumerate() {
            for (start, n) in runs(old, new, 3) {
                let mut req = vec![0xA8, 0x0F, zone as u8, start as u8, n as u8];
                for e in &new[start..start + n] {
                    req.extend([e.effect, e.hue, e.sat, e.speed]);
                    req.extend(e.ms.to_le_bytes());
                }
                set_extra(dev, &req)?;
            }
        }
    }
    if let Some(l) = want.locks.filter(|_| has.locks != want.locks) {
        unsaved.paint = true;
        set_extra(dev, &[0xA8, 0x04, l.off, l.color[0], l.color[1], l.color[2]])?;
    }

    if let (Some(old), Some(new)) = (&has.snap, &want.snap)
        && old != new
    {
        for (start, n) in runs(old, new, 9) {
            let mut req = vec![0xA7, 0x09, start as u8, n as u8];
            req.extend(new[start..start + n].iter().flatten());
            set_extra(dev, &req)?;
        }
        set_extra(dev, &[0xA7, 0x0A])?;
    }
    if let Some([kind, ms]) = want.debounce.filter(|_| has.debounce != want.debounce) {
        set_extra(dev, &[0xA7, 0x06, kind, ms])?;
    }
    if let Some([light, all]) = want.sleep.filter(|_| has.sleep != want.sleep) {
        let (a, b) = (light.to_le_bytes(), all.to_le_bytes());
        set_extra(dev, &[0xA7, 0x0C, a[0], a[1], b[0], b[1]])?;
    }
    Ok(())
}

/// VIA's numbers: 1 brightness, 2 effect, 3 speed, 4 color.
fn light_value(l: &Light, id: u8) -> [u8; 2] {
    match id {
        1 => [l.brightness, 0],
        2 => [l.effect, 0],
        3 => [l.speed, 0],
        _ => [l.hue, l.sat],
    }
}

fn set_light(dev: &impl Port, l: &Light, id: u8) -> Result<()> {
    let [a, b] = light_value(l, id);
    via(dev, &[0x07, RGB, id, a, b], 3).map(|_| ())
}

/// Keep the lights after unplugging, and repair macros that a broken-off write switched off.
pub fn save(dev: &impl Port, cfg: &Config, macro_space: usize, unsaved: &mut Unsaved) -> Result<()> {
    if macro_space > 0 {
        let [hi, lo] = ((macro_space - 1) as u16).to_be_bytes();
        if via(dev, &[0x0E, hi, lo, 1], 4)?[4] != 0 {
            write_macros(dev, None, &cfg.macros, macro_space)?;
        }
    }
    if unsaved.light != 0 {
        // Keychron's firmware saves only when exactly one value was set since the last save,
        // and otherwise silently nothing. The first save clears its notes.
        via(dev, &[0x09, RGB], 2)?;
        for id in (1..=4).filter(|id| unsaved.light & 1 << id != 0) {
            set_light(dev, &cfg.light, id)?;
            via(dev, &[0x09, RGB], 2)?;
        }
        unsaved.light = 0;
    }
    if unsaved.paint {
        set_extra(dev, &[0xA8, 0x02])?;
        unsaved.paint = false;
    }
    Ok(())
}

/// The stretches where two lists differ, as (start, length), at most `max` long.
fn runs<T: PartialEq>(old: &[T], new: &[T], max: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for i in (0..old.len().min(new.len())).filter(|i| old[*i] != new[*i]) {
        match out.last_mut() {
            Some((start, n)) if *start + *n == i && *n < max => *n += 1,
            _ => out.push((i, 1)),
        }
    }
    out
}

/// While the last byte isn't zero the firmware plays no macro, so a half-written one never runs.
/// `old`: what is there for sure, None = write everything.
fn write_macros(dev: &impl Port, old: Option<&[Vec<u8>]>, new: &[Vec<u8>], space: usize) -> Result<()> {
    let new = macro_buffer(new, space)?;
    let old = old.and_then(|o| macro_buffer(o, space).ok()).unwrap_or_default();
    let put = |at: usize, bytes: &[u8]| {
        let [hi, lo] = (at as u16).to_be_bytes();
        let req = [&[0x0F, hi, lo, bytes.len() as u8], bytes].concat();
        via(dev, &req, 4).map(|_| ())
    };
    put(space - 1, &[0xFF])?;
    for (i, chunk) in new[..space - 1].chunks(CHUNK).enumerate() {
        let at = i * CHUNK;
        if old.get(at..at + chunk.len()) != Some(chunk) {
            put(at, chunk)?;
        }
    }
    put(space - 1, &[0])?;
    if get_buffer(dev, 0x0E, space)? != new {
        bail!("The keyboard didn't keep the macro.");
    }
    Ok(())
}

/// Every key and the knob as Keychron ships them. Macros and lights stay.
pub fn reset_keys(dev: &impl Port) -> Result<()> {
    ask(dev, &[0x06], 1, WAIT_RESET)?.map(|_| ()).ok_or_else(|| anyhow!("The keyboard's firmware can't reset its keys."))
}

/// Which keys are held down right now, [row * cols + col].
pub fn held(dev: &impl Port, board: &Board) -> Result<Vec<bool>> {
    let bytes = board.cols.div_ceil(8);
    let per_answer = CHUNK / bytes;
    let mut out = Vec::with_capacity(board.rows * board.cols);
    for start in (0..board.rows).step_by(per_answer) {
        let r = via(dev, &[0x02, 0x03, start as u8], 3)?;
        for row in r[3..].chunks_exact(bytes).take(per_answer.min(board.rows - start)) {
            let bits = row.iter().fold(0u32, |n, b| n << 8 | u32::from(*b));
            out.extend((0..board.cols).map(|c| bits >> c & 1 == 1));
        }
    }
    Ok(out)
}

// -------------------------------------------------------------- connection

pub struct Conn {
    pub dev: hidapi::HidDevice,
    pub board: &'static Board,
    path: std::path::PathBuf,
    /// a replugged keyboard gets the same path, but a new file
    file: Option<u64>,
}

fn inode(p: &std::path::Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(p.metadata().ok()?.ino())
}

impl Conn {
    /// Without asking the keyboard: an idle Rig Hub shouldn't talk over an open launcher tab.
    pub fn gone(&self) -> bool {
        self.file.is_none() || inode(&self.path) != self.file
    }
}

/// None = no keyboard we know is plugged in with its cable.
pub fn open() -> Result<Option<Conn>> {
    let api = hidapi::HidApi::new()?;
    let found = api
        .device_list()
        .filter(|d| d.vendor_id() == VID && d.usage_page() == USAGE_PAGE && d.usage() == USAGE)
        .find_map(|d| Some((d, board(d.product_id())?)));
    let Some((info, board)) = found else { return Ok(None) };
    let path = std::path::PathBuf::from(info.path().to_string_lossy().into_owned());
    let dev = info.open_device(&api).map_err(|e| {
        anyhow!("The {} is plugged in, but Rig Hub may not open it ({e}). Run Rig Hub's installer again to add the permission, then plug the keyboard in again.", board.name)
    })?;
    Ok(Some(Conn { dev, board, file: inode(&path), path }))
}

// --------------------------------------------------------------- firmware

/// "1.1.2" or "v1.1.2". Anything else is unknown, not old.
pub fn version(text: &str) -> Option<[u16; 3]> {
    let text = text.trim();
    let mut parts = text.strip_prefix(['v', 'V']).unwrap_or(text).split('.').map(|n| n.parse().ok().filter(|_| !n.starts_with('+')));
    let all = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(all)
}

/// The keyboard on the cable and its firmware version. USB names that (0x0112 is 1.1.2), so the
/// keyboard isn't asked anything.
pub fn plugged() -> Option<(&'static Board, [u16; 3])> {
    let api = hidapi::HidApi::new().ok()?;
    api.device_list()
        .filter(|d| d.vendor_id() == VID && d.usage_page() == USAGE_PAGE && d.usage() == USAGE)
        .find_map(|d| Some((board(d.product_id())?, usb_version(d.release_number())?)))
}

/// Four decimal digits. None when one of them isn't.
fn usb_version(bcd: u16) -> Option<[u16; 3]> {
    let digits = (0..4).all(|i| bcd >> (4 * i) & 15 <= 9);
    digits.then_some([(bcd >> 12) * 10 + (bcd >> 8 & 15), bcd >> 4 & 15, bcd & 15])
}

impl Board {
    /// How Keychron's site calls it.
    fn site_id(&self) -> u32 {
        u32::from(VID) << 16 | u32::from(self.pid)
    }

    /// Where Keychron's launcher looks up the newest firmware.
    pub fn firmware_url(&self) -> String {
        format!("https://launcher.keychron.com/vapi/v2/product/{}", self.site_id())
    }

    /// The newest firmware in what `firmware_url` answers. None = it says something else.
    pub fn newest_firmware(&self, json: &[u8]) -> Option<[u16; 3]> {
        let data = serde_json::from_slice::<serde_json::Value>(json).ok()?.get("data")?.clone();
        let id = data.pointer("/product/vendor_product_id")?.as_str()?;
        // "lasted" is how they spell it
        (id == self.site_id().to_string()).then(|| version(data.pointer("/firmware/lasted/version")?.as_str()?))?
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A keyboard for the tests of the page.
    pub fn a_live_v6() -> Live {
        Fake::new().live()
    }
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    const V6: u16 = 0x0960;
    const SPACE: usize = 200;

    /// Answers like the real V6 Max did (firmware 1.1.2), quirks included.
    struct Fake {
        keys: RefCell<Vec<u8>>,
        knobs: RefCell<[[u16; 2]; 4]>,
        macros: RefCell<Vec<u8>>,
        /// VIA's light values 1-4, now and in the flash
        light: RefCell<[[u8; 2]; 5]>,
        flash: RefCell<[[u8; 2]; 5]>,
        set_since_save: Cell<u8>,
        colors: RefCell<Vec<[u8; 3]>>,
        zones: RefCell<Vec<u8>>,
        effects: RefCell<Vec<[u8; 8]>>,
        snap: RefCell<Vec<u8>>,
        small: RefCell<[u8; 16]>,
        saved_paint: Cell<bool>,
        /// writes until the cable is pulled
        left: Cell<usize>,
        /// every command that changed something
        log: RefCell<Vec<u8>>,
        queue: RefCell<VecDeque<Vec<u8>>>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                keys: RefCell::new((0..4 * 126).flat_map(|i: u16| (i % 90 + 4).to_be_bytes()).collect()),
                knobs: RefCell::new([[0xAA, 0xA9]; 4]),
                macros: RefCell::new(vec![0; SPACE]),
                light: RefCell::new([[0, 0], [255, 0], [23, 0], [127, 0], [0x87, 255]]),
                flash: Default::default(),
                set_since_save: Cell::new(0),
                colors: RefCell::new(vec![[43, 255, 255]; 108]),
                zones: RefCell::new(vec![0; 108]),
                effects: RefCell::new(vec![[5, 0, 255, 127, 0x88, 0x13, 0, 0]; 10]),
                snap: RefCell::new(vec![0; 60]),
                // painted kind, debounce kind and ms, sleep (2x2), lock lights (4)
                small: RefCell::new([0, 4, 10, 0x58, 2, 0x20, 0x1C, 0, 1, 2, 3, 0, 0, 0, 0, 0]),
                saved_paint: Cell::new(false),
                left: Cell::new(usize::MAX),
                log: Default::default(),
                queue: Default::default(),
            }
        }

        fn live(&self) -> Live {
            read(self, board(V6).unwrap()).unwrap()
        }

        /// Write and check that the keyboard now has exactly that.
        fn apply(&self, want: &Config) -> Unsaved {
            let mut unsaved = Unsaved::default();
            let live = self.live();
            write(self, &live.cfg, want, live.macro_space, &mut unsaved).unwrap();
            assert_eq!(&self.live().cfg, want);
            unsaved
        }
    }

    impl Port for Fake {
        fn send(&self, req: &[u8]) -> Result<()> {
            assert_eq!((req.len(), req[0]), (33, 0));
            let q = &req[1..];
            let mut a = q.to_vec();
            let at = usize::from(u16::from_be_bytes([q[1], q[2]]));
            let n = usize::from(q[3]);
            let small = &self.small;
            let changes = matches!(q[0], 5 | 6 | 7 | 9 | 0x0F | 0x15)
                || q[0] == 0xA8 && matches!(q[1], 2 | 4 | 8 | 0x0A | 0x0D | 0x0F)
                || q[0] == 0xA7 && matches!(q[1], 6 | 9 | 0x0A | 0x0C);
            if changes {
                if self.left.get() == 0 {
                    bail!("unplugged");
                }
                self.left.set(self.left.get() - 1);
                self.log.borrow_mut().push(q[0]);
            }
            let key = (usize::from(q[1]) * 126 + usize::from(q[2]) * 21 + usize::from(q[3])) * 2;
            match (q[0], q[1]) {
                (1, _) => a[1..3].copy_from_slice(&[0, 0x0C]),
                (2, 3) => a[3..9].copy_from_slice(&[0x10, 0, 1, 0, 0x80, 0]),
                (4, _) => a[4..6].copy_from_slice(&self.keys.borrow()[key..key + 2]),
                (5, _) => self.keys.borrow_mut()[key..key + 2].copy_from_slice(&q[4..6]),
                (6, _) => self.keys.borrow_mut().fill(0),
                (7, 3) if q[2] != 2 && self.light.borrow()[2][0] == 0 => {} // off: ignored, but OK
                (7, 3) => {
                    self.light.borrow_mut()[usize::from(q[2])] = [q[3], if q[2] == 4 { q[4] } else { 0 }];
                    self.set_since_save.set(self.set_since_save.get() | 1 << q[2]);
                }
                (8, 3) => a[3..5].copy_from_slice(&self.light.borrow()[usize::from(q[2])]),
                (9, 3) => {
                    let set = self.set_since_save.replace(0);
                    if set.count_ones() == 1 {
                        let id = set.trailing_zeros() as usize;
                        self.flash.borrow_mut()[id] = self.light.borrow()[id];
                    }
                }
                (0x0C, _) => a[1] = 16,
                (0x0D, _) => a[1..3].copy_from_slice(&(SPACE as u16).to_be_bytes()),
                (0x0E, _) => a[4..4 + n].copy_from_slice(&self.macros.borrow()[at..at + n]),
                (0x0F, _) => self.macros.borrow_mut()[at..at + n].copy_from_slice(&q[4..4 + n]),
                (0x11, _) => a[1] = 4,
                (0x12, _) => a[4..4 + n].copy_from_slice(&self.keys.borrow()[at..at + n]),
                (0x14, l) => a[4..6].copy_from_slice(&self.knobs.borrow()[usize::from(l)][usize::from(q[3])].to_be_bytes()),
                (0x15, l) => self.knobs.borrow_mut()[usize::from(l)][usize::from(q[3])] = u16::from_be_bytes([q[4], q[5]]),
                (0xA1, _) => a[1..17].copy_from_slice(b"v1.1.2 2025-05-1"),
                (0xA3, _) => a[1] = 2,
                (0xA7 | 0xA8, sub) => {
                    a[2] = 0;
                    let (start, n) = (usize::from(q[2]), usize::from(q[3]));
                    match (q[0], sub) {
                        (0xA7, 1) => a[3..6].copy_from_slice(&[2, 0, 0x1F]),
                        (0xA7, 5) => a[3..6].copy_from_slice(&[0, small.borrow()[1], small.borrow()[2]]),
                        (0xA7, 6) => small.borrow_mut()[1..3].copy_from_slice(&q[2..4]),
                        (0xA7, 7) => a[3] = 20,
                        (0xA7, 8) => a[3..3 + n * 3].copy_from_slice(&self.snap.borrow()[start * 3..(start + n) * 3]),
                        (0xA7, 9) => self.snap.borrow_mut()[start * 3..(start + n) * 3].copy_from_slice(&q[4..4 + n * 3]),
                        (0xA7, 0x0B) => a[3..7].copy_from_slice(&small.borrow()[3..7]),
                        (0xA7, 0x0C) => small.borrow_mut()[3..7].copy_from_slice(&q[2..6]),
                        (0xA8, 2) => self.saved_paint.set(true),
                        (0xA8, 3) => a[4..8].copy_from_slice(&small.borrow()[7..11]),
                        (0xA8, 4) => small.borrow_mut()[7..11].copy_from_slice(&q[2..6]),
                        (0xA8, 5) => a[3] = 108,
                        (0xA8, 6) => (0..21).for_each(|c| a[3 + c] = if c < 18 { q[2] * 18 + c as u8 } else { 0xFF }),
                        (0xA8, 7) => a[3] = small.borrow()[0],
                        (0xA8, 8) => small.borrow_mut()[0] = q[2],
                        (0xA8, 9) => (0..n).for_each(|i| a[3 + i * 3..6 + i * 3].copy_from_slice(&self.colors.borrow()[start + i])),
                        (0xA8, 0x0A) => (0..n).for_each(|i| self.colors.borrow_mut()[start + i].copy_from_slice(&q[4 + i * 3..7 + i * 3])),
                        (0xA8, 0x0B) => a[3..5].copy_from_slice(&[2, 5]),
                        (0xA8, 0x0C) => a[3..3 + n].copy_from_slice(&self.zones.borrow()[start..start + n]),
                        (0xA8, 0x0D) => self.zones.borrow_mut()[start..start + n].copy_from_slice(&q[4..4 + n]),
                        (0xA8, 0x0E) => {
                            (0..usize::from(q[4])).for_each(|i| a[3 + i * 8..11 + i * 8].copy_from_slice(&self.effects.borrow()[start * 5 + n + i]))
                        }
                        (0xA8, 0x0F) => {
                            (0..usize::from(q[4])).for_each(|i| self.effects.borrow_mut()[start * 5 + n + i].copy_from_slice(&q[5 + i * 8..13 + i * 8]))
                        }
                        _ => {}
                    }
                }
                _ => panic!("the keyboard must never see {q:02x?}"),
            }
            let mut queue = self.queue.borrow_mut();
            // the answer to a launcher tab's question comes in between
            queue.push_back([&[0x04, 9, 9, 9][..], &[0; 28]].concat());
            queue.push_back(a);
            Ok(())
        }

        fn recv(&self, _: i32) -> Result<Vec<u8>> {
            Ok(self.queue.borrow_mut().pop_front().unwrap_or_default())
        }
    }

    #[test]
    fn the_shipped_board_is_whole() {
        let b = board(V6).unwrap();
        assert_eq!((b.rows, b.cols, b.keys.len()), (6, 21, 109));
        let knob: Vec<usize> = b.keys.iter().filter(|k| k.knob).map(|k| k.at).collect();
        assert_eq!(knob, [13]);
        assert_eq!(b.size(), (22.5, 6.25));
        // the tall number pad keys
        assert_eq!(b.keys.iter().filter(|k| k.h == 2.0).count(), 2);
        let mut at: Vec<usize> = b.keys.iter().map(|k| k.at).collect();
        at.sort_unstable();
        at.dedup();
        assert_eq!(at.len(), 109, "two keys on one switch");
        // Keychron's own file says 4,13 (right Shift) and 5,18 (number pad 0), but the
        // firmware and the real keyboard have them one to the left
        assert!(at.contains(&(4 * 21 + 12)) && at.contains(&(5 * 21 + 17)));
        assert!(!at.contains(&(4 * 21 + 13)) && !at.contains(&(5 * 21 + 18)));
        assert!(board(1).is_none());
    }

    #[test]
    fn reads_everything() {
        let live = Fake::new().live();
        assert_eq!((live.firmware.as_str(), live.base, live.macro_space), ("v1.1.2", Some(2), SPACE));
        assert_eq!((live.cfg.layers.len(), live.cfg.layers[1][0]), (4, 126 % 90 + 4));
        assert_eq!(live.cfg.knobs[3], [0xAA, 0xA9]);
        assert_eq!(live.cfg.light, Light { brightness: 255, effect: 23, speed: 127, hue: 0x87, sat: 255 });
        let paint = live.cfg.paint.unwrap();
        assert_eq!((paint.colors.len(), paint.zones.len(), paint.effects[1].len(), paint.effects[1][4].ms), (108, 108, 5, 5000));
        assert_eq!((live.leds[0], live.leds[21], live.leds[20]), (Some(0), Some(18), None));
        assert_eq!((live.cfg.debounce, live.cfg.sleep), (Some([4, 10]), Some([600, 7200])));
        assert_eq!(live.cfg.snap.unwrap().len(), 20);
    }

    #[test]
    fn writes_only_what_changed() {
        let dev = Fake::new();
        let mut want = dev.live().cfg;
        assert!(!dev.apply(&want).any());
        assert!(dev.log.borrow().is_empty());
        want.layers[2][63] = 0x29;
        dev.apply(&want);
        assert_eq!(*dev.log.borrow(), [5]);
    }

    #[test]
    fn every_setting_reaches_the_keyboard() {
        let dev = Fake::new();
        let mut want = dev.live().cfg;
        want.layers[3][125] = 0x7700;
        want.knobs[1] = [0x7828, 0x52];
        want.macros[0] = encode_macro(&[Step::Text("hi".into())]);
        want.macros[15] = encode_macro(&[Step::Down(0xE0), Step::Tap(6), Step::Up(0xE0), Step::Wait(20)]);
        want.light = Light { brightness: 10, effect: 24, speed: 11, hue: 12, sat: 13 };
        let paint = want.paint.as_mut().unwrap();
        paint.kind = 2;
        paint.colors[3..40].fill([1, 2, 3]);
        paint.colors[107] = [4, 5, 6];
        paint.zones.fill(1);
        paint.effects[1][4] = Effect { effect: 3, hue: 1, sat: 2, speed: 3, ms: 70_000 };
        want.locks = Some(Locks { off: 2, color: [9, 8, 200] });
        want.snap.as_mut().unwrap()[19] = [2, 4, 7];
        want.debounce = Some([0, 5]);
        want.sleep = Some([60, 300]);
        let mut unsaved = dev.apply(&want);
        assert!(unsaved.any() && !dev.saved_paint.get());

        // the firmware saves one light value at a time
        save(&dev, &want, SPACE, &mut unsaved).unwrap();
        assert_eq!(*dev.flash.borrow(), *dev.light.borrow());
        assert!(dev.saved_paint.get() && !unsaved.any());
    }

    #[test]
    fn leaving_the_zones_sends_speed_and_color_again() {
        let dev = Fake::new();
        let mut zones = dev.live().cfg;
        zones.light.effect = ZONES;
        dev.apply(&zones);
        // the running zone's speed and color, behind our back
        dev.light.borrow_mut()[3] = [1, 0];
        dev.light.borrow_mut()[4] = [2, 3];
        let mut want = zones.clone();
        want.light.effect = 1;
        write(&dev, &zones, &want, SPACE, &mut Default::default()).unwrap();
        assert_eq!(dev.live().cfg.light, want.light);
    }

    #[test]
    fn what_changed_while_the_lights_were_off_arrives_with_the_lights() {
        let dev = Fake::new();
        let on = dev.live().cfg;
        let mut off = on.clone();
        off.light.effect = 0;
        dev.apply(&off);
        let mut dim = off.clone();
        dim.light.brightness = 60;
        write(&dev, &off, &dim, SPACE, &mut Default::default()).unwrap();
        assert_eq!(dev.live().cfg.light.brightness, 255);
        let want = Config { light: Light { effect: 1, ..dim.light }, ..dim.clone() };
        let mut unsaved = Unsaved::default();
        write(&dev, &dim, &want, SPACE, &mut unsaved).unwrap();
        assert_eq!(dev.live().cfg.light, want.light);
        save(&dev, &want, SPACE, &mut unsaved).unwrap();
        assert_eq!(*dev.flash.borrow(), *dev.light.borrow());
    }

    #[test]
    fn a_save_repairs_macros_that_were_switched_off() {
        let dev = Fake::new();
        let mut want = dev.live().cfg;
        want.macros[0] = b"abc".to_vec();
        dev.apply(&want);
        assert!(!dev.live().unsaved());
        dev.macros.borrow_mut()[SPACE - 1] = 0xFF;
        let live = dev.live();
        assert!(live.macros_off && live.unsaved() && live.cfg == live.saved);
        save(&dev, &live.cfg, SPACE, &mut Default::default()).unwrap();
        assert!(!dev.live().macros_off);
        assert_eq!(dev.live().cfg, want);
    }

    #[test]
    fn the_backup_comes_back_without_its_dangerous_keys() {
        let now = Fake::new().live().cfg;
        let mut old = now.clone();
        (old.layers[0][0], old.layers[0][1], old.knobs[1][0]) = (0x7C00, 9, 0x7C03);
        assert!(old.fits(&now, SPACE).is_err());
        assert!(old.without_dangerous(&now));
        old.fits(&now, SPACE).unwrap();
        assert_eq!((old.layers[0][0], old.layers[0][1], old.knobs[1][0]), (now.layers[0][0], 9, now.knobs[1][0]));
        assert!(!old.without_dangerous(&now));
    }

    #[test]
    fn a_macro_write_that_breaks_off_leaves_no_macro_that_runs() {
        let dev = Fake::new();
        let live = dev.live();
        let mut want = live.cfg.clone();
        want.macros[2] = vec![b'x'; 100];
        dev.left.set(3);
        assert!(write(&dev, &live.cfg, &want, SPACE, &mut Default::default()).is_err());
        assert_ne!(*dev.macros.borrow().last().unwrap(), 0);
        // and trying again repairs it
        dev.left.set(usize::MAX);
        dev.apply(&want);
        assert_eq!(*dev.macros.borrow().last().unwrap(), 0);
    }

    #[test]
    fn bad_settings_never_reach_the_keyboard() {
        let dev = Fake::new();
        let live = dev.live();
        let bad: [fn(&mut Config); 12] = [
            |c| c.product = 1,
            |c| drop(c.layers.pop()),
            |c| c.layers[0].push(4),
            |c| c.layers[0][0] = 0x7C00,
            |c| c.knobs[0][0] = 0x7C03,
            |c| c.macros[0] = vec![b'a'; SPACE],
            |c| c.macros[0] = vec![b'a', 0, b'b'],
            |c| c.light.effect = 25,
            |c| c.paint.as_mut().unwrap().zones[0] = 2,
            |c| c.snap.as_mut().unwrap()[0] = [1, 4, 0],
            |c| c.debounce = Some([7, 5]),
            |c| c.sleep = Some([1, 60]),
        ];
        for (i, f) in bad.iter().enumerate() {
            let mut want = live.cfg.clone();
            f(&mut want);
            assert!(write(&dev, &live.cfg, &want, SPACE, &mut Default::default()).is_err(), "{i}");
        }
        assert!(dev.log.borrow().is_empty());
        // a dangerous key that somebody else put there doesn't block other edits
        dev.keys.borrow_mut()[..2].copy_from_slice(&[0x7C, 0]);
        let mut want = dev.live().cfg;
        want.layers[0][1] = 9;
        dev.apply(&want);
    }

    #[test]
    fn held_keys_are_found() {
        let dev = Fake::new();
        let held = held(&dev, board(V6).unwrap()).unwrap();
        let down: Vec<usize> = (0..held.len()).filter(|i| held[*i]).collect();
        // row 0 column 20, row 0 column 0, row 1 column 15
        assert_eq!((held.len(), down), (126, vec![0, 20, 21 + 15]));
    }

    #[test]
    fn silence_is_an_error_not_a_hang() {
        struct Mute;
        impl Port for Mute {
            fn send(&self, _: &[u8]) -> Result<()> {
                Ok(())
            }
            fn recv(&self, ms: i32) -> Result<Vec<u8>> {
                std::thread::sleep(Duration::from_millis(ms as u64));
                Ok(vec![])
            }
        }
        assert!(ask(&Mute, &[1], 1, Duration::from_millis(20)).unwrap_err().to_string().contains("didn't answer"));
    }

    #[test]
    fn macros_round_trip() {
        let steps = vec![Step::Text("Hi |1".into()), Step::Down(0xE1), Step::Tap(4), Step::Up(0xE1), Step::Wait(250), Step::Text("\n".into())];
        assert_eq!(parse_macro(&encode_macro(&steps)), Some(steps));
        assert_eq!(parse_macro(&[]), Some(vec![]));
        // what the firmware would stop at
        for bad in [&[1][..], &[1, 9, 9], &[1, 1], &[200], &[1, 4, b'x', b'|'], &[1, 4, b'|'], &[1, 4, b'1', b'2', b'3', b'4', b'5', b'|']] {
            assert_eq!(parse_macro(bad), None, "{bad:?}");
        }
        // letters the keyboard can't type are left out, not garbled
        assert_eq!(encode_macro(&[Step::Text("aż".into())]), b"a");
    }

    /// Needs the real keyboard: `cargo test on_a_real_v6_max -- --ignored`. Puts everything back.
    #[test]
    #[ignore]
    fn on_a_real_v6_max() {
        let c = open().unwrap().expect("plug the V6 Max in");
        let before = read(&c.dev, c.board).unwrap();
        // no assert before everything is back: a panic would leave the test's values on the keyboard
        let try_it = |want: &Config| -> Result<Config> {
            let now = read(&c.dev, c.board)?;
            let mut unsaved = Unsaved::default();
            write(&c.dev, &now.cfg, want, now.macro_space, &mut unsaved)?;
            save(&c.dev, want, now.macro_space, &mut unsaved)?;
            Ok(read(&c.dev, c.board)?.cfg)
        };
        // the firmware rounds the brightness, and reports the running zone's speed and color
        let same = |mut a: Config, b: &Config| {
            assert!(a.light.brightness.abs_diff(b.light.brightness) <= 1);
            a.light = Light { brightness: b.light.brightness, effect: a.light.effect, ..if b.light.effect == ZONES { b.light } else { a.light } };
            assert_eq!(&a, b);
        };
        let mut want = before.cfg.clone();
        // rarely used keys on the layer that isn't in use
        let other = if before.base == Some(2) { 1 } else { 3 };
        want.layers[other][20] = 0x7700;
        want.knobs[other] = [0x50, 0x4F];
        want.macros[15] = encode_macro(&[Step::Text("Rig Hub".into()), Step::Wait(50), Step::Tap(0x28)]);
        want.light = Light { brightness: 120, effect: 24, speed: 90, hue: 10, sat: 200 };
        if let Some(p) = &mut want.paint {
            p.kind = 1;
            p.colors[0] = [7, 8, 9];
            p.zones[107] ^= 1;
            p.effects[1][1] = Effect { effect: 6, hue: 1, sat: 2, speed: 3, ms: 4000 };
        }
        if let Some(s) = &mut want.snap {
            s[19] = [2, 0x72, 0x73];
        }
        want.debounce = want.debounce.map(|[k, ms]| [k, ms ^ 1]);
        want.sleep = want.sleep.map(|[a, b]| [a + 60, b + 60]);
        let after = try_it(&want);
        let back = try_it(&before.cfg);
        same(back.unwrap(), &before.cfg);
        same(after.unwrap(), &want);
        assert_eq!(held(&c.dev, c.board).unwrap().len(), c.board.rows * c.board.cols);
    }

    #[test]
    fn the_newest_firmware_is_read_from_keychrons_answer() {
        let b = board(V6).unwrap();
        assert_eq!(b.firmware_url(), "https://launcher.keychron.com/vapi/v2/product/875825504");
        let answer = |id: &str, v: &str| format!(r#"{{"code":200,"data":{{"product":{{"name":"V6 Max Knob","vendor_product_id":"{id}"}},"firmware":{{"lasted":{{"version":"{v}","type":0}}}}}}}}"#);
        assert_eq!(b.newest_firmware(answer("875825504", "1.1.2").as_bytes()), Some([1, 1, 2]));
        // another keyboard, no number, no firmware, no answer
        assert_eq!(b.newest_firmware(answer("875825505", "1.1.2").as_bytes()), None);
        assert_eq!(b.newest_firmware(answer("875825504", "D.1.2").as_bytes()), None);
        assert_eq!(b.newest_firmware(br#"{"code":200,"data":null}"#), None);
        assert_eq!(b.newest_firmware(b"<html>"), None);
        assert_eq!(["v1.1.2", " 1.10.0 ", "1.1", "1.1.2.3", "1.+1.2", ""].map(version), [Some([1, 1, 2]), Some([1, 10, 0]), None, None, None, None]);
        assert_eq!([0x0112, 0x1203, 0x01A2, 0xFFFF].map(usb_version), [Some([1, 1, 2]), Some([12, 0, 3]), None, None]);
    }

    #[test]
    #[ignore = "needs a V6 Max on the cable and the internet"]
    fn the_real_firmware_check() {
        let (b, have) = plugged().unwrap();
        let conn = open().unwrap().unwrap();
        assert_eq!(version(&read(&conn.dev, b).unwrap().firmware), Some(have));
        let out = std::process::Command::new("curl").args(["-sSf", "--max-time", "10"]).arg(b.firmware_url()).output().unwrap();
        println!("has {have:?}, newest {:?}", b.newest_firmware(&out.stdout).unwrap());
    }

    proptest::proptest! {
        #[test]
        fn no_answer_breaks_the_firmware_check(raw in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..80), v in ".{0,12}", id in ".{0,10}") {
            let b = board(V6).unwrap();
            let _ = b.newest_firmware(&raw);
            let json = serde_json::json!({"data": {"product": {"vendor_product_id": id}, "firmware": {"lasted": {"version": v}}}});
            proptest::prop_assert_eq!(b.newest_firmware(json.to_string().as_bytes()), None);
            let _ = version(&v);
        }
    }

    proptest::proptest! {
        #[test]
        fn any_macro_bytes_are_safe(bytes in proptest::collection::vec(1u8..=255, 0..60)) {
            // what we can show we can also write back without changing what it does
            if let Some(steps) = parse_macro(&bytes) {
                proptest::prop_assert_eq!(parse_macro(&encode_macro(&steps)), Some(steps));
            }
        }

        #[test]
        fn any_file_is_safe(text in "\\PC{0,200}") {
            let _ = parse_board(&text);
            let _ = serde_json::from_str::<Config>(&text);
        }

        #[test]
        fn runs_cover_every_difference(a in proptest::collection::vec(0u8..3, 30), b in proptest::collection::vec(0u8..3, 30), max in 1usize..9) {
            let mut c = a.clone();
            for (start, n) in runs(&a, &b, max) {
                proptest::prop_assert!(n <= max);
                c[start..start + n].copy_from_slice(&b[start..start + n]);
            }
            proptest::prop_assert_eq!(c, b);
        }
    }
}
