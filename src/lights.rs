//! All lights of the PC: our own effects, and the worker that sends them through a hidden OpenRGB.

use crate::openrgb::{Client, Controller, Event, PORT, Rgb};
use crate::workers::{Context, Shared, lock_state, toast, update};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- settings

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Effect {
    Off,
    #[default]
    Solid,
    Gradient,
    Breathing,
    Fade,
    Rainbow,
    Wave,
    Comet,
    Twinkle,
    Fire,
    Temperature,
}

/// What an effect looks like in the list, and which settings it has.
pub struct About {
    pub effect: Effect,
    pub name: &'static str,
    pub hint: &'static str,
    /// the most colors it takes; 0 = it brings its own
    pub colors: usize,
    pub moves: bool,
    /// it runs along the lights, so it can run backwards
    pub direction: bool,
}

const fn about(effect: Effect, name: &'static str, hint: &'static str, colors: usize, moves: bool, direction: bool) -> About {
    About { effect, name, hint, colors, moves, direction }
}

pub const MAX_COLORS: usize = 6;
pub const EFFECTS: &[About] = &[
    about(Effect::Solid, "One color", "Every light the same", 1, false, false),
    about(Effect::Gradient, "Gradient", "Your colors blended along the lights", MAX_COLORS, false, true),
    about(Effect::Breathing, "Breathing", "Slowly on and off, one color after the other", MAX_COLORS, true, false),
    about(Effect::Fade, "Color fade", "All lights change from one of your colors to the next", MAX_COLORS, true, false),
    about(Effect::Rainbow, "Rainbow", "A rainbow that runs along the lights", 0, true, true),
    about(Effect::Wave, "Wave", "Your colors run along the lights", MAX_COLORS, true, true),
    about(Effect::Comet, "Comet", "A bright dot with a tail", MAX_COLORS, true, true),
    about(Effect::Twinkle, "Stars", "Lights twinkle at random", MAX_COLORS, true, false),
    about(Effect::Fire, "Fire", "Flickers like a fireplace", 0, true, false),
    about(Effect::Temperature, "Processor heat", "Blue when cool, red when hot", 0, false, false),
    about(Effect::Off, "Off", "Lights out", 0, false, false),
];

impl Effect {
    pub fn about(self) -> &'static About {
        EFFECTS.iter().find(|a| a.effect == self).unwrap_or(&EFFECTS[0])
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub effect: Effect,
    pub colors: Vec<Rgb>,
    /// 0 to 100
    pub speed: u8,
    /// 0 to 100
    pub brightness: u8,
    pub backwards: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self { effect: Effect::Solid, colors: vec![[0, 80, 255], [160, 0, 255]], speed: 40, brightness: 100, backwards: false }
    }
}

/// What a device, or one part of it, does instead of what all lights do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Own {
    /// Rig Hub sends it nothing. Only for a whole device.
    LeaveAlone,
    Look(Look),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lights {
    pub on: bool,
    /// for everything without an entry in `own`
    pub look: Look,
    /// by `Light::key`, or `part_key` for one part of a device
    pub own: BTreeMap<String, Own>,
    pub saved: Vec<Saved>,
}

/// A look for all lights, kept under a name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    pub look: Look,
    #[serde(default)]
    pub own: BTreeMap<String, Own>,
}

pub fn part_key(key: &str, part: usize) -> String {
    format!("{key}/{part}")
}

impl Lights {
    /// What this part of a device shows; None = the device is left alone.
    pub fn look_of(&self, key: &str, part: usize) -> Option<&Look> {
        let device = match self.own.get(key) {
            Some(Own::LeaveAlone) => return None,
            Some(Own::Look(l)) => l,
            None => &self.look,
        };
        match self.own.get(&part_key(key, part)) {
            Some(Own::Look(l)) => Some(l),
            _ => Some(device),
        }
    }
}

// ----------------------------------------------------------------- effects

fn hue(h: f32) -> Rgb {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = |n: f32| {
        let k = (n + h) % 6.0;
        ((1.0 - k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0) as u8
    };
    [c(5.0), c(3.0), c(1.0)]
}

fn dim(c: Rgb, by: f32) -> Rgb {
    c.map(|v| (f32::from(v) * by.clamp(0.0, 1.0)).round() as u8)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t.clamp(0.0, 1.0)).round() as u8)
}

/// The colors as a closed loop, at `at` rounds of it.
fn round_trip(colors: &[Rgb], at: f32) -> Rgb {
    let at = at.rem_euclid(1.0) * colors.len() as f32;
    let i = at as usize % colors.len();
    mix(colors[i], colors[(i + 1) % colors.len()], at.fract())
}

/// 0 to 1, always the same for the same numbers.
fn noise(a: u64, b: u64) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (x >> 40) as f32 / (1u64 << 24) as f32
}

/// Noise that moves smoothly with `t`.
fn smooth(t: f64, seed: u64) -> f32 {
    let (i, f) = (t.floor(), (t - t.floor()) as f32);
    let f = f * f * (3.0 - 2.0 * f);
    noise(i as u64, seed) * (1.0 - f) + noise(i as u64 + 1, seed) * f
}

/// One clock for all lights and the preview on the page, in seconds.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

/// The color of light `i`, which sits at `x` (0 to 1) on its part. `t` is `now()`.
pub fn color(look: &Look, t: f64, x: f32, i: usize, cpu: Option<f32>) -> Rgb {
    const WHITE: &[Rgb] = &[[255; 3]];
    let colors = if look.colors.is_empty() { WHITE } else { &look.colors };
    let first = colors[0];
    let n = colors.len();
    // one round takes 20 s at the slowest and 1 s at the fastest
    let rounds = t / (20.0 * 0.05f64.powf(f64::from(look.speed.min(100)) / 100.0));
    let phase = rounds.fract() as f32;
    let x = if look.backwards { 1.0 - x } else { x };
    let c = match look.effect {
        Effect::Off => [0; 3],
        Effect::Solid => first,
        Effect::Gradient => {
            let at = x.clamp(0.0, 1.0) * (n - 1) as f32;
            let i = (at as usize).min(n - 1);
            mix(colors[i], colors[(i + 1).min(n - 1)], at.fract())
        }
        Effect::Breathing => dim(colors[rounds as usize % n], (1.0 - (phase * std::f32::consts::TAU).cos()) / 2.0),
        // each color gets a whole round, so more colors aren't a faster change
        Effect::Fade => round_trip(colors, (rounds / n as f64).fract() as f32),
        Effect::Rainbow => hue(x - phase),
        Effect::Wave => round_trip(colors, x - phase),
        Effect::Comet => {
            let behind = (phase - x).rem_euclid(1.0);
            // the tail still belongs to the round before
            let round = if x > phase { rounds as usize + n - 1 } else { rounds as usize };
            dim(colors[round % n], (1.0 - behind * 2.0).max(0.0).powi(2))
        }
        Effect::Twinkle => {
            let t = rounds * 4.0 + f64::from(noise(i as u64, 7)) * 8.0;
            let (slot, f) = (t as u64, t.fract() as f32);
            let star = noise(slot, i as u64) < 0.45;
            let c = colors[(noise(slot, i as u64 + 5000) * n as f32) as usize % n];
            dim(c, if star { (f * std::f32::consts::PI).sin() } else { 0.0 })
        }
        Effect::Fire => {
            let heat = smooth(rounds * 20.0, i as u64) * 0.6 + smooth(rounds * 45.0, i as u64 + 999) * 0.4;
            dim(mix([255, 30, 0], [255, 140, 10], heat), 0.3 + heat * 0.7)
        }
        Effect::Temperature => match cpu {
            // blue at 40° and below, red at 85° and above
            Some(c) => hue(0.62 * (1.0 - ((c - 40.0) / 45.0).clamp(0.0, 1.0))),
            // unknown isn't cold
            None => [60; 3],
        },
    };
    dim(c, f32::from(look.brightness.min(100)) / 100.0)
}

// ----------------------------------------------------------------- devices

/// A device with lights, as the page shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    /// stays the same after a restart, unlike OpenRGB's own numbers
    pub key: String,
    pub name: String,
    /// what the maker calls it, if `name` doesn't say that already
    pub model: String,
    pub icon: &'static str,
    pub parts: Vec<Part>,
    /// why Rig Hub never sends it anything
    pub untouched: Option<&'static str>,
    /// it can't show moving effects
    pub still: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub leds: usize,
    pub connected: usize,
    /// the user has to say how many lights are connected: (fewest, most)
    pub count: Option<(u32, u32)>,
    x: Option<Vec<f32>>,
}

impl About {
    /// For a device that stores every color: processor heat changes by itself too.
    pub fn for_still(&self) -> bool {
        !self.moves && self.effect != Effect::Temperature
    }
}

impl Light {
    /// What becomes of a look on this device.
    pub fn shows(&self, look: &Look) -> Look {
        let mut look = look.clone();
        if self.still && !look.effect.about().for_still() {
            look.effect = Effect::Solid;
        }
        look
    }
}

impl Part {
    pub fn x(&self, i: usize) -> f32 {
        match &self.x {
            Some(x) => x.get(i).copied().unwrap_or(0.0),
            None => i as f32 / self.leds.max(1) as f32,
        }
    }
}

const DRAM: i32 = 1;
const MOUSE: i32 = 6;
const LIGHTS: &str = "Lights";

/// OpenRGB's list as ours. The same order; None = a second entry for a device that is already there.
fn lights(all: &[Controller]) -> Vec<Option<Light>> {
    // a mouse can be found by two of OpenRGB's drivers, over the same connection
    let port = |c: &Controller| c.location.split_whitespace().find(|w| w.starts_with("/dev/hidraw")).map(str::to_string);
    let ports: Vec<_> = all.iter().map(port).collect();
    let double: Vec<bool> = (0..all.len()).map(|i| ports[i].is_some() && (0..i).any(|j| ports[j] == ports[i] && all[j].name == all[i].name)).collect();
    let twice = |i: usize| double[i];
    let nth = |i: usize| all[..i].iter().enumerate().filter(|(j, c)| c.name == all[i].name && !twice(*j)).count() + 1;
    // the names, still without their numbers
    let mut kinds: Vec<Option<String>> = vec![None; all.len()];
    let mut out: Vec<Option<Light>> = (0..all.len())
        .map(|i| {
            let c = &all[i];
            if twice(i) {
                return None;
            }
            let (kind, icon) = match c.kind {
                0 => ("Motherboard", "🖴"),
                DRAM => ("Memory", "📏"),
                2 => ("Graphics card", "🖥"),
                3 => ("Cooler", "❄"),
                5 => ("Keyboard", "⌨"),
                MOUSE => ("Mouse", "🖱"),
                8 | 9 => ("Headset", "🎧"),
                _ if c.name.contains("Kraken") => ("Cooler", "❄"),
                _ => (LIGHTS, "💡"),
            };
            kinds[i] = Some(if kind == LIGHTS { c.name.clone() } else { kind.to_string() });
            Some(Light {
                key: if c.serial.is_empty() { format!("{}#{}", c.name, nth(i)) } else { format!("{}:{}", c.name, c.serial) },
                name: String::new(),
                model: if kind == LIGHTS { String::new() } else { c.name.clone() },
                icon,
                parts: c.zones.iter().map(|z| Part {
                    name: z.name.trim_start_matches("Hue 2 ").to_string(),
                    leds: z.leds,
                    connected: z.connected,
                    count: (z.min < z.max).then_some((z.min as u32, z.max.min(1000) as u32)),
                    x: z.x.clone(),
                }).collect(),
                untouched: if c.name.contains("Keychron") {
                    Some("Its lights are on the Keyboard page. Sending it colors from here would mix up what you save there.")
                } else if c.name.contains("K70 C") {
                    Some("Left alone: its lights and volume wheel can stop working until you plug it in again.")
                } else if c.direct.is_none() {
                    Some("It can't take a color from a program.")
                } else {
                    None
                },
                still: c.direct.as_ref().is_some_and(|d| d.saves),
            })
        })
        .collect();
    for (i, light) in out.iter_mut().enumerate() {
        if let (Some(l), Some(kind)) = (light, &kinds[i]) {
            let same = |k: &&Option<String>| k.as_ref() == Some(kind);
            let alone = kinds.iter().filter(same).count() == 1;
            l.name = if alone { kind.clone() } else { format!("{kind} {}", kinds[..=i].iter().filter(same).count()) };
        }
    }
    out
}

/// Every light of a device, or None when it is left alone.
fn frame(settings: &Lights, light: &Light, leds: usize, t: f64, cpu: Option<f32>) -> Option<Vec<Rgb>> {
    // here too: a device without parts never gets to the loop
    if light.untouched.is_some() || settings.own.get(&light.key) == Some(&Own::LeaveAlone) {
        return None;
    }
    let mut out = Vec::with_capacity(leds);
    for (p, part) in light.parts.iter().enumerate() {
        let look = light.shows(settings.look_of(&light.key, p)?);
        out.extend((0..part.leds).map(|i| color(&look, t, part.x(i), i, cpu)));
    }
    out.resize(leds, [0; 3]);
    Some(out)
}

// ------------------------------------------------------------------ worker

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Engine {
    /// switched off in Rig Hub
    #[default]
    Off,
    Starting,
    NotInstalled,
    /// OpenRGB's own window is open and has the lights
    OpenElsewhere,
    Failed(String),
    On(Vec<Light>),
}

pub enum Cmd {
    /// the switch moved, or try again
    Wake,
    CloseOpenRgb,
    /// look for lights again
    Rescan,
    /// blink this device (`Light::key`), so the user sees which one it is
    Find(String),
    /// (`Light::key`, part, lights connected there)
    Count(String, usize, u32),
}

/// The OpenRGB we started, if any.
static CHILD: Mutex<Option<Child>> = Mutex::new(None);

fn terminate(pid: u32) {
    let _ = Command::new("kill").arg("-TERM").arg(pid.to_string()).stderr(Stdio::null()).status();
}

/// Stop our OpenRGB, also one from before Rig Hub's last restart. Only for "off": without it a
/// mouse or a cooler goes back to its own rainbow, so quitting Rig Hub leaves it running.
/// It gets time to end by itself: some devices only go back to normal when it says goodbye.
pub fn stop() {
    end_child();
    let old = ours();
    old.iter().copied().for_each(terminate);
    let end = Instant::now() + Duration::from_secs(5);
    while !old.is_empty() && !ours().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Only the one this run started.
pub fn end_child() {
    let Some(mut child) = CHILD.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    terminate(child.id());
    for _ in 0..50 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Running OpenRGBs of this user.
fn running() -> Vec<u32> {
    use std::os::unix::fs::MetadataExt;
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter(|e| e.metadata().is_ok_and(|m| m.uid() == crate::current_uid()))
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|pid: &u32| std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "openrgb"))
        .collect()
}

/// Before 1.0 it listens to the whole network without the address.
const ARGS: [&str; 4] = ["--server", "--server-host", "127.0.0.1", "--noautoconnect"];

/// Marks an OpenRGB as ours, for after Rig Hub's next restart too.
const MARK: (&str, &str) = ("RIG_HUB_LIGHTS", "1");

fn is_ours(environ: &[u8]) -> bool {
    environ.split(|b| *b == 0).any(|v| v == format!("{}={}", MARK.0, MARK.1).as_bytes())
}

fn ours() -> Vec<u32> {
    running().into_iter().filter(|pid| std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|e| is_ours(&e))).collect()
}

fn start() -> std::io::Result<Child> {
    let run = |c: &mut Command| c.args(ARGS).env(MARK.0, MARK.1).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let installed = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("openrgb").is_file()));
    if !installed {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    // it stays when we quit (see `stop`), so it can't live in our systemd unit, which ends with us
    let systemd = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| std::path::Path::new(&d).join("systemd/private").exists());
    if systemd && let Ok(child) = run(Command::new("systemd-run").args(["--user", "--scope", "--quiet", "--collect", "openrgb"])) {
        return Ok(child);
    }
    run(&mut Command::new("openrgb"))
}

enum Connected {
    Yes(Box<Client>),
    No(Engine),
}

fn connect(st: &Shared, ctx: &Context) -> Result<Connected> {
    if let Some(c) = Client::connect(PORT)? {
        return Ok(Connected::Yes(Box::new(c)));
    }
    stop(); // one of ours that no longer answers
    if !running().is_empty() {
        return Ok(Connected::No(Engine::OpenElsewhere));
    }
    update(st, ctx, |s| s.lights = Engine::Starting);
    match start() {
        Ok(child) => *CHILD.lock().unwrap_or_else(|e| e.into_inner()) = Some(child),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Connected::No(Engine::NotInstalled)),
        Err(e) => bail!("OpenRGB didn't start: {e}"),
    }
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(c) = Client::connect(PORT)? {
            return Ok(Connected::Yes(Box::new(c)));
        }
        if let Some(child) = &mut *CHILD.lock().unwrap_or_else(|e| e.into_inner())
            && let Ok(Some(status)) = child.try_wait()
        {
            bail!("OpenRGB stopped right away ({status}).");
        }
    }
    bail!("OpenRGB started but doesn't answer.")
}

pub fn worker(st: Shared, ctx: Context, rx: &Receiver<Cmd>) {
    loop {
        while !lock_state(&st).settings.lights.on {
            stop();
            update(&st, &ctx, |s| s.lights = Engine::Off);
            if rx.recv().is_err() {
                return;
            }
        }
        let began = Instant::now();
        let state = match connect(&st, &ctx) {
            Ok(Connected::No(why)) => why,
            Ok(Connected::Yes(mut c)) => match drive(&st, &ctx, rx, &mut c) {
                Ok(()) => continue, // switched off
                // it ran fine and then went away: start it again
                Err(_) if began.elapsed() > Duration::from_secs(60) => continue,
                Err(e) => Engine::Failed(format!("{e:#}")),
            },
            Err(e) => Engine::Failed(format!("{e:#}")),
        };
        update(&st, &ctx, |s| s.lights = state);
        match rx.recv() {
            Ok(Cmd::CloseOpenRgb) => {
                running().into_iter().for_each(terminate);
                let end = Instant::now() + Duration::from_secs(5);
                while !running().is_empty() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

#[derive(Clone)]
struct Device {
    from: Controller,
    light: Light,
    /// what it shows now; None = it has to be switched to our colors first
    shown: Option<Vec<Rgb>>,
    sent: Instant,
    /// the colors it should get, and since when
    wanted: (Vec<Rgb>, Instant),
    /// how often OpenRGB refused our colors, and when to try again
    refused: (u32, Instant),
}

/// A device that stores every color gets one only once it stayed the same this long: dragging in
/// the color picker would be 30 writes a second.
const SETTLED: Duration = Duration::from_millis(500);

impl Device {
    fn new(from: Controller, light: Light) -> Self {
        let now = Instant::now();
        Self { from, light, shown: None, sent: now, wanted: (Vec::new(), now), refused: (0, now) }
    }

    /// true when it is time to tell the user: after the third try, once.
    fn refuse(&mut self, now: Instant) -> bool {
        // the rest of what was already on its way
        if now < self.refused.1 {
            return false;
        }
        self.shown = None;
        self.refused.0 += 1;
        self.refused.1 = now + Duration::from_secs(if self.refused.0 < 3 { 2 } else { 60 });
        self.refused.0 == 3
    }

    fn settled(&mut self, colors: &[Rgb], now: Instant) -> bool {
        if self.wanted.0 != colors {
            self.wanted = (colors.to_vec(), now);
        }
        !self.light.still || now.duration_since(self.wanted.1) >= SETTLED
    }
}

/// Send the effects until the lights are switched off (Ok) or OpenRGB is gone (Err).
fn drive(st: &Shared, ctx: &Context, rx: &Receiver<Cmd>, c: &mut Client) -> Result<()> {
    const TICK: Duration = Duration::from_millis(33);
    const FIND: Duration = Duration::from_secs(4);
    let mut devices: Vec<Device> = Vec::new();
    // ask for the list once it was quiet this long: OpenRGB reports every device it finds
    let mut list_at = Some(Instant::now());
    let mut find: Option<(String, Instant)> = None;
    let mut counted: Option<u32> = None;
    // the devices were searched again, which can reset their lights
    let mut searched = false;
    let (mut clock, mut awake) = (SystemTime::now(), Instant::now());
    loop {
        match rx.try_recv() {
            Ok(Cmd::Wake | Cmd::CloseOpenRgb) => {}
            Ok(Cmd::Rescan) => {
                update(st, ctx, |s| s.lights = Engine::Starting);
                c.rescan()?;
                // finding nothing new may be reported or not
                list_at = Some(Instant::now() + Duration::from_secs(10));
            }
            Ok(Cmd::Find(key)) => find = Some((key, Instant::now())),
            Ok(Cmd::Count(key, part, n)) => match devices.iter().find(|d| d.light.key == key) {
                Some(d) => {
                    c.resize(d.from.id, part as u32, n)?;
                    counted = Some(d.from.id);
                    list_at = Some(Instant::now() + Duration::from_millis(300));
                }
                None => toast(st, ctx, "That device is gone; the number was not changed.", true),
            },
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Ok(()),
        }
        let (settings, cpu, uploading, mouse_busy) = {
            let s = lock_state(st);
            (s.settings.lights.clone(), s.cpu_c, s.lcd_pending, s.mouse_saving)
        };
        if !settings.on {
            return Ok(());
        }

        if list_at.is_some_and(|t| Instant::now() >= t) {
            list_at = None;
            let all = c.list()?;
            let found = lights(&all);
            devices = all.into_iter().zip(found)
                .filter_map(|(from, light)| {
                    let new = Device::new(from, light?);
                    // the same as before keeps its colors: some devices store each write
                    let old = devices.iter().position(|d| !searched && d.from == new.from);
                    Some(old.map_or(new.clone(), |i| Device { light: new.light, ..devices[i].clone() }))
                })
                .collect();
            searched = false;
            // still searching: an empty list would read as "no lights"
            if !devices.is_empty() || awake.elapsed() > Duration::from_secs(20) {
                let all = devices.iter().map(|d| d.light.clone()).collect();
                update(st, ctx, |s| s.lights = Engine::On(all));
            } else {
                list_at = Some(Instant::now() + Duration::from_secs(1));
            }
        }

        // the PC slept: the devices lost their colors. The wall clock went on, ours did not.
        let slept = clock.elapsed().unwrap_or_default().saturating_sub(awake.elapsed()) > Duration::from_secs(5);
        if slept {
            devices.iter_mut().for_each(|d| d.shown = None);
        }
        if slept || awake.elapsed() > Duration::from_secs(30) {
            (clock, awake) = (SystemTime::now(), Instant::now());
        }

        if find.as_ref().is_some_and(|(_, t)| t.elapsed() > FIND) {
            find = None;
        }
        let t = now();
        for d in &mut devices {
            // the same cable carries the picture for the screen, or the mouse's settings
            if Instant::now() < d.refused.1 {
                continue;
            }
            if (uploading && d.from.name.contains("Kraken")) || (mouse_busy && d.from.kind == MOUSE) {
                d.shown = None; // and it may have reset the lights
                continue;
            }
            let Some(mut colors) = frame(&settings, &d.light, d.from.leds, t, cpu) else {
                d.shown = None;
                continue;
            };
            if let Some((_, since)) = find.as_ref().filter(|(key, _)| *key == d.light.key && !d.light.still) {
                let lit = since.elapsed().as_millis() / 400 % 2 == 0;
                colors.fill(if lit { [255; 3] } else { [0; 3] });
            }
            if !d.settled(&colors, Instant::now()) || colors.is_empty() || d.shown.as_ref() == Some(&colors) {
                continue;
            }
            // the memory shares a slow line with its temperature sensors
            let pause = match d.from.kind {
                DRAM => 80,
                MOUSE => 60,
                _ => 0,
            };
            if d.shown.is_some() && d.sent.elapsed() < Duration::from_millis(pause) {
                continue;
            }
            if d.shown.is_none() && let Some(direct) = &d.from.direct {
                c.take_over(d.from.id, direct)?;
            }
            c.colors(d.from.id, &colors)?;
            (d.shown, d.sent) = (Some(colors), Instant::now());
        }

        let end = Instant::now() + TICK;
        while let Some(e) = c.event(end.saturating_duration_since(Instant::now()))? {
            match e {
                Event::List | Event::Found => {
                    searched |= e == Event::Found;
                    list_at = Some(Instant::now() + Duration::from_millis(300));
                }
                Event::Refused(id) if counted == Some(id) => {
                    counted = None;
                    toast(st, ctx, "OpenRGB refused that number of lights.", true);
                }
                Event::Refused(id) => {
                    if let Some(d) = devices.iter_mut().find(|d| d.from.id == id)
                        && d.refuse(Instant::now())
                    {
                        toast(st, ctx, format!("{} doesn't take the colors.", d.light.name), true);
                    }
                }
            }
            if Instant::now() >= end {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_our_own_openrgb_is_stopped() {
        assert!(super::is_ours(b"HOME=/home/a\0RIG_HUB_LIGHTS=1\0LANG=C\0"));
        assert!(!super::is_ours(b"HOME=/home/a\0MY_RIG_HUB_LIGHTS=1\0"));
        assert!(!super::is_ours(b""));
    }

    use super::*;

    fn look(effect: Effect) -> Look {
        Look { effect, ..Default::default() }
    }

    fn device(name: &str, serial: &str, location: &str) -> Controller {
        let zone = |leds, max| crate::openrgb::Zone { name: "Hue 2 Channel 1".into(), leds, connected: leds, min: 0, max, x: None };
        Controller { id: 0, kind: 4, name: name.into(), serial: serial.into(), location: location.into(), zones: vec![zone(3, 40), zone(2, 0)], leds: 5, direct: None }
    }

    #[test]
    fn every_effect_is_in_the_list_once() {
        use Effect::*;
        for e in [Off, Solid, Gradient, Breathing, Fade, Rainbow, Wave, Comet, Twinkle, Fire, Temperature] {
            assert_eq!(EFFECTS.iter().filter(|a| a.effect == e).count(), 1, "{e:?}");
        }
    }

    #[test]
    fn still_effects_stand_still_and_the_others_move() {
        for a in EFFECTS {
            let at = |t: f64| (0..20).map(|i| color(&look(a.effect), t, i as f32 / 20.0, i, Some(50.0))).collect::<Vec<_>>();
            assert_eq!((0..40).any(|s| at(1e9) != at(1e9 + f64::from(s) * 0.25)), a.moves, "{}", a.name);
        }
    }

    fn a_device(still: bool) -> Device {
        let part = Part { name: String::new(), leds: 2, connected: 2, count: None, x: None };
        let light = Light { key: "k".into(), name: String::new(), model: String::new(), icon: "", parts: vec![part], untouched: None, still };
        let from = Controller { id: 0, kind: 0, name: String::new(), serial: String::new(), location: String::new(), zones: vec![], leds: 2, direct: None };
        Device::new(from, light)
    }

    #[test]
    fn a_device_that_refuses_is_reported_once() {
        let mut d = a_device(false);
        let t = Instant::now();
        // 30 times a second for 3 minutes
        let told = (0..5400).filter(|i| d.refuse(t + Duration::from_millis(33) * *i)).count();
        assert_eq!((told, d.shown), (1, None));
        assert!(d.refused.0 < 8);
    }

    #[test]
    fn a_device_without_parts_can_be_left_alone() {
        let mut light = a_device(false).light;
        light.parts.clear();
        let own = [(light.key.clone(), Own::LeaveAlone)].into();
        assert_eq!(frame(&Lights { own, ..Default::default() }, &light, 3, 0.0, None), None);
    }

    #[test]
    fn processor_heat_writes_nothing_to_a_device_that_stores_its_colors() {
        let set = Lights { look: look(Effect::Temperature), ..Default::default() };
        let at = |still, cpu| frame(&set, &a_device(still).light, 2, 0.0, Some(cpu));
        assert_eq!(at(true, 50.0), at(true, 60.0));
        assert_ne!(at(false, 50.0), at(false, 60.0));
    }

    #[test]
    fn a_device_that_stores_its_colors_gets_only_the_last_one_of_a_drag() {
        let t = Instant::now();
        let sent = |still| {
            let mut d = a_device(still);
            (0..40u32).filter(|i| d.settled(&[[(*i).min(20) as u8; 3]], t + Duration::from_millis(33) * *i)).count()
        };
        assert_eq!(sent(false), 40);
        // the drag ends at step 20, half a second later it may go out
        assert_eq!(sent(true), 4);
    }

    #[test]
    fn colors_are_what_they_say() {
        assert_eq!([hue(0.0), hue(1.0 / 3.0), hue(2.0 / 3.0), hue(1.0)], [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 0, 0]]);
        let l = Look { colors: vec![[200, 100, 0], [0, 0, 100]], brightness: 50, ..look(Effect::Solid) };
        assert_eq!(color(&l, 0.0, 0.0, 0, None), [100, 50, 0]);
        let l = Look { effect: Effect::Gradient, brightness: 100, ..l };
        assert_eq!([0.0, 0.5, 1.0].map(|x| color(&l, 0.0, x, 0, None)), [[200, 100, 0], [100, 50, 50], [0, 0, 100]]);
        let heat = |c| color(&look(Effect::Temperature), 0.0, 0.0, 0, c);
        assert_eq!(heat(Some(90.0)), [255, 0, 0]);
        assert!(heat(Some(30.0))[2] == 255 && heat(Some(30.0))[0] == 0);
        assert_eq!(heat(None), [60; 3], "unknown must not look cold");
    }

    #[test]
    fn a_part_goes_before_its_device_and_that_before_the_rest() {
        let mut l = Lights::default();
        assert_eq!(l.look_of("a", 1).unwrap().effect, Effect::Solid);
        l.own.insert("a".into(), Own::Look(look(Effect::Fire)));
        l.own.insert(part_key("a", 1), Own::Look(look(Effect::Comet)));
        assert_eq!([0, 1].map(|p| l.look_of("a", p).unwrap().effect), [Effect::Fire, Effect::Comet]);
        assert_eq!(l.look_of("b", 1).unwrap().effect, Effect::Solid);
        l.own.insert("a".into(), Own::LeaveAlone);
        assert_eq!(l.look_of("a", 1), None, "nothing goes to a device that is left alone");
    }

    #[test]
    fn devices_keep_their_key_and_come_once() {
        let all = [
            device("RAM", "", "I2C: /dev/i2c-1, address 0x18"),
            device("RAM", "", "I2C: /dev/i2c-1, address 0x19"),
            device("Mouse", "S", "HID: /dev/hidraw1"),
            device("Mouse", "", "HID: /dev/hidraw1 (Receiver) \r\nWireless Index: 255"),
        ];
        let l = lights(&all);
        let keys: Vec<_> = l.iter().map(|l| l.as_ref().map(|l| l.key.as_str())).collect();
        assert_eq!(keys, [Some("RAM#1"), Some("RAM#2"), Some("Mouse:S"), None]);
        let names: Vec<_> = l.iter().flatten().map(|l| (l.name.as_str(), l.model.as_str())).collect();
        assert_eq!(names, [("RAM 1", ""), ("RAM 2", ""), ("Mouse", "")]);
        let parts = &l[0].as_ref().unwrap().parts;
        assert_eq!((parts[0].name.as_str(), parts[0].count, parts[1].count), ("Channel 1", Some((0, 40)), None));
    }

    #[test]
    fn devices_we_must_not_touch_get_nothing() {
        let mut all = [device("Keychron V6 Max", "", ""), device("Corsair K70 Core RGB", "", ""), device("No colors", "", "")];
        for l in lights(&all).into_iter().flatten() {
            assert_eq!(frame(&Lights::default(), &l, 5, 0.0, None), None, "{}", l.name);
        }
        all[2].name = "Fans".into();
        let mut l = lights(&all).pop().flatten().unwrap();
        l.untouched = None;
        assert_eq!(frame(&Lights::default(), &l, 6, 0.0, None).unwrap(), [vec![[0, 80, 255]; 5], vec![[0; 3]]].concat());
    }

    /// Plays OpenRGB with one device and hands on what it is told: (device, packet, data).
    fn fake_server() -> (u16, Receiver<(u32, u32, Vec<u8>)>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut head = [0; 16];
            while sock.read_exact(&mut head).is_ok() {
                let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
                let (device, id) = (word(4), word(8));
                let mut data = vec![0; word(12) as usize];
                sock.read_exact(&mut data).unwrap();
                let answer = match id {
                    0 => [1u32.to_le_bytes(), 7u32.to_le_bytes()].concat(),
                    1 => crate::openrgb::tests::a_controller(6),
                    40 => 6u32.to_le_bytes().to_vec(),
                    _ => {
                        let _ = tx.send((device, id, data));
                        continue;
                    }
                };
                let mut out = b"ORGB".to_vec();
                for v in [device, id, answer.len() as u32] {
                    out.extend(v.to_le_bytes());
                }
                // something nobody asked for comes in between
                sock.write_all(&[b"ORGB".as_slice(), &[0, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0]].concat()).unwrap();
                sock.write_all(&[out, answer].concat()).unwrap();
            }
        });
        (port, rx)
    }

    #[test]
    fn the_worker_takes_over_once_and_sends_only_changes() {
        let (port, told) = fake_server();
        let mut c = Client::connect(port).unwrap().unwrap();
        let st = Shared::default();
        lock_state(&st).settings.lights = Lights { on: true, look: Look { colors: vec![[1, 2, 3]], ..look(Effect::Solid) }, ..Default::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        let run = std::thread::spawn({
            let st = st.clone();
            move || drive(&st, &Context::default(), &rx, &mut c).map_err(|e| e.to_string())
        });
        let next = || told.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next().1, 50, "says who it is");
        assert_eq!((next().0, next().1), (7, 1050), "the device's own mode first, then the colors");
        // the same color again is not sent again; a new one is, without taking over again
        std::thread::sleep(Duration::from_millis(900));
        assert!(told.try_recv().is_err());
        lock_state(&st).settings.lights.look.colors = vec![[9, 9, 9]];
        let (device, id, data) = next();
        assert_eq!((device, id, &data[6..10]), (7, 1050, [9, 9, 9, 0].as_slice()));
        let Engine::On(all) = lock_state(&st).lights.clone() else { panic!("no lights") };
        tx.send(Cmd::Count(all[0].key.clone(), 1, 12)).unwrap();
        assert_eq!(next(), (7, 1000, vec![1, 0, 0, 0, 12, 0, 0, 0]));
        // left alone: not one more packet
        std::thread::sleep(Duration::from_millis(600));
        lock_state(&st).settings.lights.own.insert(all[0].key.clone(), Own::LeaveAlone);
        std::thread::sleep(Duration::from_millis(150));
        while told.try_recv().is_ok() {}
        lock_state(&st).settings.lights.look.colors = vec![[5, 5, 5]];
        assert!(told.recv_timeout(Duration::from_millis(300)).is_err());
        lock_state(&st).settings.lights.on = false;
        assert_eq!(run.join().unwrap(), Ok(()));
    }

    /// On the real lights, with a running server: a rainbow for 6 s, then the color from before.
    #[test]
    #[ignore]
    fn the_real_lights() {
        let mut c = Client::connect(PORT).unwrap().expect("no server");
        let all = c.list().unwrap();
        let mine: Vec<_> = all.iter().zip(lights(&all)).filter_map(|(c, l)| Some((c, l?))).filter(|(_, l)| l.untouched.is_none() && !l.still).collect();
        for (d, _) in &mine {
            c.take_over(d.id, d.direct.as_ref().unwrap()).unwrap();
        }
        let (mut frames, mut refused, start) = (0, 0, Instant::now());
        let mut set = Lights { look: look(Effect::Rainbow), ..Default::default() };
        while start.elapsed() < Duration::from_secs(6) {
            if start.elapsed() > Duration::from_millis(5800) {
                set.look = Look { colors: vec![[0, 230, 207]], ..look(Effect::Solid) };
            }
            for (d, l) in &mine {
                c.colors(d.id, &frame(&set, l, d.leds, now(), None).unwrap()).unwrap();
            }
            frames += 1;
            while let Some(e) = c.event(Duration::from_millis(33)).unwrap() {
                refused += usize::from(matches!(e, Event::Refused(_)));
            }
        }
        println!("{} devices, {frames} frames, {refused} refused", mine.len());
        assert_eq!(refused, 0);
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// A look from a damaged settings file, at any time and place.
            #[test]
            fn no_look_panics(e in 0..EFFECTS.len(), colors: Vec<Rgb>, speed: u8, brightness: u8, backwards: bool, t in 0.0..1e11, x: f32, i in 0usize..70000, cpu: Option<f32>) {
                let l = Look { effect: EFFECTS[e].effect, colors, speed, brightness, backwards };
                let c = color(&l, t, x, i, cpu);
                prop_assert!(brightness > 0 || c == [0; 3]);
            }
        }
    }
}
