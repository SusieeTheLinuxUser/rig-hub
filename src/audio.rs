//! Headset via the `headsetcontrol` CLI, USB mic via `amixer`, other batteries via `upower`.

use anyhow::{Context, Result, bail};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Rig Hub has no console on Windows, so a console child would flash a black window
/// (headsetcontrol is polled every 5 s).
pub(crate) fn command(cmd: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(cmd);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// Read both pipes while the helper runs. On timeout, dropping the output future kills
/// the child and arranges to reap it. A late write must not race the next queued edit.
pub(crate) fn output_with_timeout(c: Command, limit: Duration) -> std::io::Result<Output> {
    let mut child = async_process::Command::from(c);
    async_io::block_on(futures_lite::future::or(
        child.kill_on_drop(true).output(),
        async {
            async_io::Timer::after(limit).await;
            Err(std::io::ErrorKind::TimedOut.into())
        },
    ))
}

pub(crate) fn device_output(mut c: Command, args: &[&str]) -> Result<Output> {
    let tool = c.get_program().to_string_lossy().into_owned();
    c.args(args);
    output_with_timeout(c, Duration::from_secs(5)).with_context(|| tool)
}

fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = device_output(command(cmd), args)?;
    if !out.status.success() {
        bail!("{cmd}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---------------------------------------------------------------- headset

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Battery {
    Level(u8),
    Charging(Option<u8>),
    Off,
    /// available but no usable level (headsetcontrol's -1, missing, or out of range)
    #[default]
    Unknown,
    /// the headset has no battery to report (wired, or no battery support in headsetcontrol)
    Absent,
}

/// What a headset says its settings are right now. Only the G535 can be asked.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Live {
    /// 0-100
    pub sidetone: Option<u8>,
    /// minutes, 0 = never
    pub idle: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BudLevel {
    pub percent: u8,
    pub charging: bool,
}

/// The batteries of a pair of earbuds. None = it isn't reported: an earbud that is off or far
/// away, or a case with no earbud in it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Buds {
    pub left: Option<BudLevel>,
    pub right: Option<BudLevel>,
    pub case: Option<BudLevel>,
    /// the case said so earlier, not now
    pub case_before: bool,
}

impl Buds {
    /// One number for the pair: the earbud that runs out first. One that charges is not in use.
    pub fn battery(&self) -> Option<Battery> {
        let both = || [self.left, self.right].into_iter().flatten();
        let lowest = |charging| both().filter(|b| b.charging == charging).map(|b| b.percent).min();
        lowest(false).map(Battery::Level).or_else(|| lowest(true).map(|n| Battery::Charging(Some(n))))
    }

    /// A case without earbuds says nothing, so what it said last stays, marked as old.
    pub fn after(self, before: Option<Buds>) -> Buds {
        match before.and_then(|b| b.case) {
            Some(c) if self.case.is_none() => Buds { case: Some(BudLevel { charging: false, ..c }), case_before: true, ..self },
            _ => self,
        }
    }

    /// "Left 15% ⚡ · Right – · Case 100%", and "Case before 100%" for an old reading
    pub fn text(&self) -> String {
        let one = |name: &str, b: Option<BudLevel>| match b {
            Some(b) => format!("{name} {}%{}", b.percent, if b.charging { " ⚡" } else { "" }),
            None => format!("{name} –"),
        };
        [one("Left", self.left), one("Right", self.right), one(if self.case_before { "Case before" } else { "Case" }, self.case)].join(" · ")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Headset {
    pub name: String,
    pub battery: Battery,
    pub sidetone: bool,
    pub inactive_time: bool,
    /// HS80 MAX boom mute from Bragi property 0xa6. `Some(true)` is boom up.
    /// `None` means this poll did not read 0 or 1 (other headsets, a missed
    /// read, or a reply that is not a mute flag). The card stays quiet then.
    pub mic_muted: Option<bool>,
    /// USB vendor and product id, to find its sound device
    pub usb: Option<(u16, u16)>,
    /// headsetcontrol lists more headsets than this one, so it has to be told which one to set
    pub one_of_many: bool,
    /// Bluetooth headsets are often named after their owner: keep the name out of bug reports
    pub bluetooth: bool,
    /// set = the headset keeps its own settings and can be asked for them
    pub live: Option<Live>,
    /// earbuds that say more than one number for the pair
    pub buds: Option<Buds>,
}

/// With several headsets listed, the first one that is on. A G535 comes last, because
/// `g535` asks that one directly.
pub fn parse_headset(json: &str) -> Result<Option<Headset>> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let all: Vec<Headset> = v["devices"].as_array().map(|a| a.iter().map(parse_device).collect()).unwrap_or_default();
    let one_of_many = all.len() > 1;
    let best = all.into_iter().min_by_key(|h| (h.battery == Battery::Off, h.is_g535()));
    Ok(best.map(|h| Headset { one_of_many, ..h }))
}

fn parse_device(d: &serde_json::Value) -> Headset {
    let level = d["battery"]["level"].as_i64().and_then(|l| u8::try_from(l).ok());
    let caps: Vec<&str> = d["capabilities"]
        .as_array()
        .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
        .unwrap_or_default();
    let battery = match d["battery"]["status"].as_str() {
        // no battery object and no battery capability: a wired headset, not one that is off
        None if d["battery"].is_null() && !caps.contains(&"CAP_BATTERY_STATUS") => Battery::Absent,
        // headsetcontrol uses -1 for "unknown" (and a missing or huge level isn't a
        // percent). Mapping those to 0% fires the low-battery warning for a headset
        // that never reported a charge, and to Off mislabels it as powered off.
        Some("BATTERY_AVAILABLE") => match level {
            Some(n) => Battery::Level(n),
            None => Battery::Unknown,
        },
        Some("BATTERY_CHARGING") => Battery::Charging(level),
        _ => Battery::Off,
    };
    let usb_id = |k: &str| u16::from_str_radix(d[k].as_str()?.strip_prefix("0x")?, 16).ok();
    Headset {
        // "product" is an empty string when the receiver has no USB product name
        name: [&d["product"], &d["device"]]
            .into_iter()
            .filter_map(|v| v.as_str())
            .find(|s| !s.trim().is_empty())
            .unwrap_or("Headset")
            .to_string(),
        battery,
        sidetone: caps.contains(&"CAP_SIDETONE"),
        inactive_time: caps.contains(&"CAP_INACTIVE_TIME"),
        // HeadsetControl reads property 0xa6 and drops it. The worker fills this
        // from its own GET when the name is an HS80 MAX.
        mic_muted: None,
        usb: usb_id("id_vendor").zip(usb_id("id_product")),
        live: None,
        buds: None,
        one_of_many: false,
        bluetooth: false,
    }
}

impl Headset {
    pub fn is_g535(&self) -> bool {
        self.usb == Some((0x046d, 0x0ac4))
    }

    /// Tells two headsets apart: by USB id, or by name when there is none.
    pub fn id(&self) -> String {
        self.usb.map_or_else(|| self.name.clone(), |(v, p)| format!("{v:04x}:{p:04x}"))
    }

    /// For a bug report, which is public.
    pub fn public_name(&self) -> &str {
        if self.bluetooth { "Bluetooth" } else { &self.name }
    }

    /// The `-d` headsetcontrol needs, which refuses a setting when it sees several headsets.
    /// Only then, since 3.0 doesn't know `-d`.
    pub fn selector(&self) -> Option<String> {
        self.usb.filter(|_| self.one_of_many).map(|(v, p)| format!("0x{v:04x}:0x{p:04x}"))
    }
}

pub fn headset() -> Result<Option<Headset>> {
    // exits 1 with an empty device list when nothing is plugged in, so skip `run`'s status check
    let out = device_output(command("headsetcontrol"), &["-b", "-o", "json"])?;
    parse_headset_output(out.status.success(), &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
}

fn parse_headset_output(success: bool, stdout: &str, stderr: &str) -> Result<Option<Headset>> {
    let headset = parse_headset(stdout)?;
    if !success && headset.is_some() {
        bail!("headsetcontrol: {}", stderr.trim());
    }
    Ok(headset)
}

/// `flag` is "-s" (sidetone 0-128) or "-i" (auto-off minutes 0-90). `device` is the
/// headset's `selector`.
pub fn headset_set(device: Option<&str>, flag: &str, value: u32) -> Result<()> {
    let value = value.to_string();
    let mut args = vec![flag, &value];
    if let Some(d) = device {
        args.extend(["-d", d]);
    }
    let out = device_output(command("headsetcontrol"), &args)?;
    parse_set_output(out.status.success(), &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
}

/// headsetcontrol exits 0 even when the headset rejected the setting (4.0 to 4.4; only "no
/// device" is exit 1), and it prints every reason on stdout. The one sign of success is its
/// "Successfully set …" line. Not `-o json`: before 4.4 that also reads every other property
/// back, which takes seconds on some headsets.
fn parse_set_output(success: bool, stdout: &str, stderr: &str) -> Result<()> {
    let lines = |s: &str| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>();
    let out = lines(stdout);
    if success && out.iter().any(|l| l.starts_with("Success")) {
        return Ok(());
    }
    // the reason is the last thing it prints: on stdout for a rejected setting, on stderr for
    // an exit status of its own (then stdout only if stderr is silent, "no device" for one)
    let (first, second) = if success { (out, lines(stderr)) } else { (lines(stderr), out) };
    match first.last().or(second.last()) {
        Some(why) => bail!("{why}"),
        None => bail!("headsetcontrol gave no reason"),
    }
}

const HS80_VID: u16 = 0x1b1c;
const HS80_PID: u16 = 0x0a97;
/// How long to wait for one answer. A stalled receiver must not sit on the headset poll.
const HS80_READ_MS: u64 = 500;

/// HeadsetControl 4.0 names this receiver "CORSAIR HS80 MAX …". The older HS80
/// (0x0a6b and similar) is a different protocol, so the name has to say MAX.
pub fn is_hs80_max(name: &str) -> bool {
    name.to_ascii_lowercase().contains("hs80 max")
}

/// Charge flag from a Bragi property 0x10 reply, report id included.
///
/// Captured on an HS80 MAX receiver (1b1c:0a97) in chrisingram22/hs80-battery-widget
/// RESULTS.md (2026-10-16): `01 01 02 00 01 00` while USB-C charging, `01 01 02 00 02 00`
/// on battery. The reply echoes the GET (`02`) and a zero status, not the property id,
/// so only those two values count. A battery-level reply (`01 01 02 00 c2 01` = 45.0%)
/// must not read as charging.
pub fn parse_hs80_charging(buf: &[u8]) -> Option<bool> {
    if buf.len() < 6 || buf[0..4] != [0x01, 0x01, 0x02, 0x00] || buf[5] != 0x00 {
        return None;
    }
    match buf[4] {
        0x01 => Some(true),
        0x02 => Some(false),
        _ => None,
    }
}

/// Fold a charge-flag read into the level HeadsetControl already reported.
/// `None` leaves the level alone (the read failed). Off stays off: a dongle with
/// the headset asleep is not "charging".
pub fn apply_hs80_charge(battery: Battery, charging: Option<bool>) -> Battery {
    let Some(charging) = charging else {
        return battery;
    };
    match battery {
        Battery::Level(n) | Battery::Charging(Some(n)) => {
            if charging { Battery::Charging(Some(n)) } else { Battery::Level(n) }
        }
        Battery::Charging(None) | Battery::Unknown => {
            if charging { Battery::Charging(None) } else { Battery::Unknown }
        }
        Battery::Off => Battery::Off,
        Battery::Absent => Battery::Absent,
    }
}

/// Boom mute from a Bragi property 0xa6 reply, report id included.
///
/// Same layout as the other GETs: `[0]=0x01`, `[1]` route, `[2]=0x02` command
/// echo, `[3]=0x00` status, `[4..5]` uint16 LE. The property id is not echoed,
/// so this only applies to the buffer read right after the 0xa6 GET. Byte 4
/// `1` is boom up (muted) and `0` is unmuted, with the high byte zero. Any
/// other value (a charge flag, a battery percent, a short read) is unknown.
pub fn parse_hs80_mic_muted(buf: &[u8]) -> Option<bool> {
    if buf.len() < 6 || buf[0] != 0x01 || buf[2] != 0x02 || buf[3] != 0x00 || buf[5] != 0x00 {
        return None;
    }
    match buf[4] {
        0x00 => Some(false),
        0x01 => Some(true),
        _ => None,
    }
}

/// Charge flag and boom mute from one open of the HS80 MAX vendor collection.
/// `None` means it isn't plugged in or can't be opened. Each field is `None`
/// when that property's reply is not the shape its parser accepts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hs80Flags {
    pub charging: Option<bool>,
    pub mic_muted: Option<bool>,
}

/// Open the vendor collection once (usage page 0xFF42, usage 0x0001) and GET
/// property 0x10, then property 0xa6, on that same handle.
///
/// Never send the software-mode switch (`02 08 01 03 00 02`), which takes
/// the headset over and pops the audio.
pub fn read_hs80_flags() -> Option<Hs80Flags> {
    let api = hidapi::HidApi::new().ok()?;
    let info = hs80_control_device(&api)?;
    let dev = info.open_device(&api).ok()?;
    Some(hs80_flags(&dev))
}

/// The two operations the Bragi reads need, so tests can run them against a fake receiver.
trait BragiPort {
    fn send(&self, req: &[u8]) -> Option<()>;
    /// One input report, or an empty one when `ms` passed without any. None = read error.
    fn recv(&self, ms: i32) -> Option<Vec<u8>>;
}

impl BragiPort for hidapi::HidDevice {
    fn send(&self, req: &[u8]) -> Option<()> {
        self.write(req).ok().map(|_| ())
    }

    fn recv(&self, ms: i32) -> Option<Vec<u8>> {
        let mut buf = [0u8; 64];
        let n = self.read_timeout(&mut buf, ms).ok()?;
        Some(buf[..n].to_vec())
    }
}

/// Drop reports that were queued before we asked for anything.
fn hs80_drain(dev: &impl BragiPort) -> Option<()> {
    for _ in 0..8 {
        if dev.recv(0)?.is_empty() {
            return Some(());
        }
    }
    None // still backlogged: a queued report could pass the next parser
}

fn hs80_flags(dev: &impl BragiPort) -> Hs80Flags {
    // A reply after a retry may be the first answer arriving late. The
    // other answer can arrive AFTER draining, and charging looks like mute.
    let charge = hs80_get(dev, 0x10, parse_hs80_charging);
    let mic_muted = match charge {
        Some((_, 1)) => hs80_get(dev, 0xa6, parse_hs80_mic_muted).map(|(flag, _)| flag),
        _ => None,
    };
    Hs80Flags { charging: charge.map(|(flag, _)| flag), mic_muted }
}

// Windows passes byte 0 straight to WriteFile as the report ID. See docs/corsair-plan.md.
fn hs80_windows_request(property: u8) -> [u8; 64] {
    let mut req = [0; 64];
    req[..4].copy_from_slice(&[0x02, 0x09, 0x02, property]);
    req
}

// Linux USB HID strips the leading zero. Preserve the existing macOS write too.
#[cfg(any(not(windows), test))]
fn hs80_linux_request(property: u8) -> [u8; 65] {
    let mut req = [0; 65];
    req[1..].copy_from_slice(&hs80_windows_request(property));
    req
}

/// Return the flag and number of GETs sent before its reply arrived.
///
/// A report that `parse` rejects (the first one is sometimes the paired headset id) is
/// skipped and the read goes on, and the GET is sent a second time only when no answer came
/// in time. Asking again right after a stray report left a second answer in the queue, and
/// replies don't name their property: "charging" (01 00) then read as "mic muted".
fn hs80_get(dev: &impl BragiPort, property: u8, parse: fn(&[u8]) -> Option<bool>) -> Option<(bool, u8)> {
    #[cfg(windows)]
    let req = hs80_windows_request(property);
    #[cfg(not(windows))]
    let req = hs80_linux_request(property);
    hs80_drain(dev)?;
    for attempt in 1..=2 {
        dev.send(&req)?;
        let deadline = Instant::now() + Duration::from_millis(HS80_READ_MS);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let report = dev.recv(left.as_millis() as i32)?;
            if let Some(flag) = parse(&report) {
                return Some((flag, attempt));
            }
            if report.is_empty() || left.is_zero() {
                break;
            }
        }
    }
    None
}

/// Vendor collection that answers Bragi GETs. Usage page wins. Interface 4 is
/// only a fallback when hidapi couldn't read any usage (HeadsetControl's Linux
/// choice). A parsed usage that isn't FF42/0001 is a different collection
/// (consumer, telephony) and must not be written.
fn hs80_control_device(api: &hidapi::HidApi) -> Option<&hidapi::DeviceInfo> {
    let mut fallback = None;
    let mut saw_usage = false;
    for info in api.device_list() {
        if info.vendor_id() != HS80_VID || info.product_id() != HS80_PID {
            continue;
        }
        if info.usage_page() == 0xff42 && info.usage() == 0x0001 {
            return Some(info);
        }
        if info.usage_page() != 0 {
            saw_usage = true;
        } else if info.interface_number() == 4 {
            fallback = Some(info);
        }
    }
    if saw_usage { None } else { fallback }
}

// -------------------------------------------------------------- batteries

#[derive(Clone, Debug, PartialEq)]
pub struct PowerDevice {
    pub name: String,
    /// "57%", or a coarse level like "low" for devices that only report one
    pub level: String,
    pub charging: bool,
    /// the device's serial number or Bluetooth address, "" when it has none
    pub serial: String,
}

/// Battery-powered devices UPower knows about (UPS, wireless mice, controllers…) from `upower --dump`.
pub fn parse_upower(text: &str) -> Vec<PowerDevice> {
    // blocks are separated by an empty line; normalize \r\n so the split still finds them
    text.replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|block| {
            let field = |k: &str| block.lines().find_map(|l| l.trim().strip_prefix(k)).map(str::trim);
            let path = field("Device:")?;
            if path.ends_with("DisplayDevice") {
                return None; // the summary of all batteries, not a device
            }
            // "57%" or, in some locales, "57,5%"
            let percent: u8 = field("percentage:")?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
            // With a coarse battery-level, UPower's percentage is only a guess, so the word
            // is shown instead. `upower --dump` prints `battery-level:` from the BatteryLevel
            // enum ("low", "critical", "normal", "high", "full", …) and older versions from
            // WarningLevel ("discharging", "action", …) — the exact set differs by version,
            // so accept any plain alphabetic word. "none"/"unknown" mean "no coarse level",
            // and anything with digits or punctuation (e.g. "x%" from a truncated dump) is
            // garbage: the numeric percent stands.
            let level = match field("battery-level:") {
                // (the is_empty check matters: "".chars().all(..) is vacuously true)
                Some(l) if !l.is_empty() && !matches!(l, "none" | "unknown") && l.chars().all(|c| c.is_ascii_alphabetic()) => l.to_string(),
                _ => format!("{percent}%"),
            };
            // no model: the object name (e.g. "mouse_hidpp_battery_0") at least tells two
            // apart. A path with no usable final component ("Device:/", "Device:") has no
            // name at all: not a device.
            let name = field("model:")
                .filter(|m| !m.is_empty())
                .or_else(|| path.rsplit('/').find(|s| !s.is_empty()))?;
            Some(PowerDevice {
                name: name.to_string(),
                level,
                charging: field("state:") == Some("charging"),
                serial: field("serial:").unwrap_or_default().to_string(),
            })
        })
        .collect()
}

pub fn batteries() -> Vec<PowerDevice> {
    run("upower", &["--dump"]).map(|t| parse_upower(&t)).unwrap_or_default()
}

// -------------------------------------------------------------------- mic

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub value: u32,
    pub max: u32,
    pub on: bool,
}

/// First channel of `amixer sget <control>` -> (playback, capture).
pub fn parse_amixer(text: &str) -> (Option<Level>, Option<Level>) {
    let mut max = (None, None);
    let (mut play, mut cap) = (None, None);
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Limits:") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            for w in words.windows(4) {
                let m = w[3].parse().ok();
                match w[0] {
                    "Playback" => max.0 = m,
                    "Capture" => max.1 = m,
                    _ => {}
                }
            }
        } else if (line.starts_with("Front Left:") || line.starts_with("Mono:")) && play.is_none() && cap.is_none() {
            let words: Vec<&str> = line.split_whitespace().collect();
            for (i, w) in words.iter().enumerate() {
                let Some(value) = words.get(i + 1).and_then(|v| v.parse::<u32>().ok()) else { continue };
                // the [on]/[off] switch is the first bracket after the value that says
                // on/off, within this channel's own tokens: never the next channel's switch
                let next = words[i + 2..].iter().position(|s| *s == "Playback" || *s == "Capture");
                let on = words[i + 2..next.map_or(words.len(), |p| i + 2 + p)]
                    .iter()
                    .find(|s| **s == "[on]" || **s == "[off]")
                    != Some(&"[off]");
                match *w {
                    "Playback" => play = Some(Level { value, max: max.0.unwrap_or(value), on }),
                    "Capture" => cap = Some(Level { value, max: max.1.unwrap_or(value), on }),
                    _ => {}
                }
            }
        }
    }
    (play, cap)
}

/// The card name out of /proc/asound/cards text (e.g. "Yeti" out of
/// `  2 [Yeti           ]: USB-Audio - Blue Microphones Yeti`), for `amixer -c`.
/// A line whose brackets are missing or empty ("[" with no "]" after it) is no
/// card id: None, never the rest of the line.
fn parse_cards(text: &str, name: &str) -> Option<String> {
    text.lines()
        .find(|l| l.contains(name))
        .and_then(|l| l.split_once('['))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(id, _)| id.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// ALSA card id whose description contains `name`, e.g. "Blue Microphones".
pub fn find_card(name: &str) -> Option<String> {
    parse_cards(&std::fs::read_to_string("/proc/asound/cards").ok()?, name)
}

pub fn mixer_get(card: &str, control: &str) -> (Option<Level>, Option<Level>) {
    run("amixer", &["-c", card, "sget", control]).map(|t| parse_amixer(&t)).unwrap_or((None, None))
}

/// `value` is a number, or "cap"/"nocap" for the capture switch.
pub fn mixer_set(card: &str, control: &str, direction: &str, value: &str) -> Result<()> {
    run("amixer", &["-c", card, "--", "sset", control, direction, value])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_stalled_helper_times_out_even_after_printing_success() {
        let mut c = command("/bin/sh");
        c.args(["-c", "echo 'Successfully set sidetone!'; exec /bin/sleep 2"]);
        let error = output_with_timeout(c, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_missing_helper_keeps_not_found_error_kind() {
        let err = device_output(command("rig-hub-no-such-helper-binary-12345"), &[]).unwrap_err();
        assert_eq!(err.downcast_ref::<std::io::Error>().map(|e| e.kind()), Some(std::io::ErrorKind::NotFound));
    }

    // real output from a Blue Yeti (046d:0ab7)
    const MIC: &str = "Simple mixer control 'Mic',0
  Capabilities: pvolume cvolume pswitch pswitch-joined cswitch cswitch-joined
  Playback channels: Front Left - Front Right
  Capture channels: Front Left - Front Right
  Limits: Playback 0 - 20 Capture 0 - 22
  Front Left: Playback 11 [55%] [-1.33dB] [on] Capture 21 [95%] [19.50dB] [off]
  Front Right: Playback 11 [55%] [-1.33dB] [on] Capture 21 [95%] [19.50dB] [off]";
    const SPEAKER: &str = "Simple mixer control 'Speaker',0
  Limits: Playback 0 - 54
  Mono:
  Front Left: Playback 22 [41%] [-23.74dB] [on]";

    #[test]
    fn amixer() {
        assert_eq!(
            parse_amixer(MIC),
            (Some(Level { value: 11, max: 20, on: true }), Some(Level { value: 21, max: 22, on: false }))
        );
        assert_eq!(parse_amixer(SPEAKER), (Some(Level { value: 22, max: 54, on: true }), None));
        assert_eq!(parse_amixer(""), (None, None));
    }

    #[test]
    fn a_rejected_headset_setting_is_an_error_even_though_headsetcontrol_exits_0() {
        // the real 4.x text output: the exit status is 0 whatever happened to the setting
        let found = "Found 1 supported device(s):\n CORSAIR HS80 MAX [0x1b1c:0x0a97]\n";
        assert!(parse_set_output(true, &format!("{found}\nSuccessfully set sidetone!\n"), "").is_ok());
        let e = parse_set_output(true, &format!("{found}\nFailed to write to device\n"), "").unwrap_err();
        assert_eq!(e.to_string(), "Failed to write to device");
        let e = parse_set_output(true, &format!("{found}\nMultiple devices, specify with -d\n"), "").unwrap_err();
        assert!(e.to_string().contains("Multiple devices"), "{e}");
    }

    #[test]
    fn a_failed_headset_setting_never_gives_an_empty_message() {
        // nothing plugged in: exit 1, and the reason is on stdout, not stderr
        let e = parse_set_output(false, "No supported device found\n", "").unwrap_err();
        assert_eq!(e.to_string(), "No supported device found");
        assert_eq!(parse_set_output(false, "", "boom\n").unwrap_err().to_string(), "boom");
        assert!(!parse_set_output(false, "", "").unwrap_err().to_string().is_empty());
        assert!(!parse_set_output(true, "", "").unwrap_err().to_string().is_empty());
    }

    #[test]
    fn a_headset_without_a_battery_is_not_off() {
        // headsetcontrol leaves the battery object out when the headset has no CAP_BATTERY_STATUS
        let wired = r#"{"devices":[{"device":"Wired","product":"Wired","capabilities":["CAP_SIDETONE"]}]}"#;
        assert_eq!(parse_headset(wired).unwrap().unwrap().battery, Battery::Absent);
        // it can report one but did not this time (the device could not be opened): still off
        let failed = r#"{"devices":[{"device":"X","capabilities":["CAP_SIDETONE","CAP_BATTERY_STATUS"]}]}"#;
        assert_eq!(parse_headset(failed).unwrap().unwrap().battery, Battery::Off);
    }

    #[test]
    fn an_empty_product_name_falls_back_to_the_device_name() {
        // headsetcontrol writes "" when the receiver has no USB product string
        let h = parse_headset(r#"{"devices":[{"device":"SteelSeries Arctis 7","product":""}]}"#).unwrap().unwrap();
        assert_eq!(h.name, "SteelSeries Arctis 7");
    }

    #[test]
    fn hs80_get_reports_match_both_platforms() {
        for property in [0x10, 0xa6] {
            let mut windows = [0; 64];
            windows[..4].copy_from_slice(&[0x02, 0x09, 0x02, property]);
            let mut linux = [0; 65];
            linux[..5].copy_from_slice(&[0x00, 0x02, 0x09, 0x02, property]);
            assert_eq!(hs80_linux_request(property), linux);
            assert_eq!(hs80_windows_request(property), windows);
        }
    }

    #[test]
    fn of_several_headsets_the_one_that_is_on_is_picked_and_named() {
        let dev = |vid: &str, pid: &str, status: &str| {
            format!(r#"{{"product":"{pid}","id_vendor":"{vid}","id_product":"{pid}","battery":{{"status":"{status}","level":50}}}}"#)
        };
        let pick = |all: &[String]| parse_headset(&format!(r#"{{"devices":[{}]}}"#, all.join(","))).unwrap().unwrap();
        let g535 = |status| dev("0x046d", "0x0ac4", status);
        let other = |status| dev("0x1b1c", "0x2a02", status);
        let (on, off) = ("BATTERY_AVAILABLE", "BATTERY_UNAVAILABLE");

        // whatever the order, a headset that is off never hides one that is on
        for all in [[g535(off), other(on)], [other(on), g535(off)], [g535(on), other(on)], [g535(off), other(off)]] {
            let h = pick(&all);
            assert_eq!(h.usb, Some((0x1b1c, 0x2a02)));
            assert_eq!(h.selector().as_deref(), Some("0x1b1c:0x2a02"));
        }
        assert!(pick(&[g535(on), other(off)]).is_g535());
        // alone it needs no -d, which older versions don't know
        assert_eq!(pick(&[other(on)]).selector(), None);
    }

    /// A receiver that answers every GET, with `extra` reports arriving ahead of the first answer.
    struct FakeReceiver {
        queue: std::cell::RefCell<std::collections::VecDeque<Vec<u8>>>,
        extra: std::cell::RefCell<Vec<Vec<u8>>>,
        charge: u8,
        muted: u8,
    }

    impl BragiPort for FakeReceiver {
        fn send(&self, req: &[u8]) -> Option<()> {
            let mut q = self.queue.borrow_mut();
            q.extend(self.extra.borrow_mut().drain(..));
            let property = req[if cfg!(windows) { 3 } else { 4 }];
            let v = match property {
                0x10 => self.charge,
                0xa6 => self.muted,
                _ => panic!("unexpected HS80 property {property:#x}"),
            };
            q.push_back(vec![0x01, 0x01, 0x02, 0x00, v, 0x00]);
            Some(())
        }

        fn recv(&self, _: i32) -> Option<Vec<u8>> {
            Some(self.queue.borrow_mut().pop_front().unwrap_or_default())
        }
    }

    #[test]
    fn a_late_charge_reply_cannot_report_a_live_mic_as_muted() {
        // The first GET times out. Its answer arrives during the retry,
        // then the retry's answer arrives after the next drain.
        struct LateCharge(std::cell::Cell<u8>);
        impl BragiPort for LateCharge {
            fn send(&self, _: &[u8]) -> Option<()> {
                self.0.set(self.0.get() + 1);
                Some(())
            }
            fn recv(&self, ms: i32) -> Option<Vec<u8>> {
                if ms == 0 || self.0.get() < 2 {
                    return Some(vec![]);
                }
                Some(vec![1, 1, 2, 0, 1, 0])
            }
        }
        let dev = LateCharge(std::cell::Cell::new(0));
        assert_eq!(hs80_flags(&dev), Hs80Flags { charging: Some(true), mic_muted: None });
        assert_eq!(dev.0.get(), 2);
    }

    #[test]
    fn a_backlogged_receiver_cannot_supply_stale_flags() {
        let dev = FakeReceiver {
            queue: std::collections::VecDeque::from(vec![vec![1, 1, 2, 0, 1, 0]; 9]).into(),
            extra: Default::default(),
            charge: 2,
            muted: 0,
        };
        assert_eq!(hs80_flags(&dev), Hs80Flags { charging: None, mic_muted: None });
    }

    #[test]
    fn a_stray_report_while_charging_does_not_read_as_a_muted_mic() {
        // the stray report made us ask for the charge flag twice; its second answer (01 00)
        // was then taken as the answer to the mute question
        let dev = FakeReceiver {
            queue: Default::default(),
            extra: vec![vec![0x01, 0x01, 0x01, 0x00, 0x36, 0x00]].into(),
            charge: 1,
            muted: 0,
        };
        assert_eq!(hs80_flags(&dev), Hs80Flags { charging: Some(true), mic_muted: Some(false) });
    }

    #[test]
    fn headset_json() {
        // trimmed real output from an HS80 MAX
        let real = r#"{"devices":[{"status":"success","device":"Corsair Wireless V2 Headset Device",
            "product":"CORSAIR HS80 MAX WIRELESS Gaming Receiver",
            "capabilities":["CAP_SIDETONE","CAP_BATTERY_STATUS","CAP_INACTIVE_TIME"],
            "battery":{"status":"BATTERY_AVAILABLE","level":48}}]}"#;
        let h = parse_headset(real).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Level(48));
        assert!(h.sidetone && h.inactive_time);
        assert_eq!(h.name, "CORSAIR HS80 MAX WIRELESS Gaming Receiver");

        let charging = r#"{"devices":[{"battery":{"status":"BATTERY_CHARGING","level":-1}}]}"#;
        assert_eq!(parse_headset(charging).unwrap().unwrap().battery, Battery::Charging(None));
        let off = r#"{"devices":[{"battery":{"status":"BATTERY_UNAVAILABLE"}}]}"#;
        assert_eq!(parse_headset(off).unwrap().unwrap().battery, Battery::Off);
        assert_eq!(parse_headset(r#"{"devices":[]}"#).unwrap(), None);
        // an out-of-range level must not be truncated into a plausible one, and it
        // must not become 0% either: that is a real empty battery and warns
        let absurd = r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":300}}]}"#;
        assert_eq!(parse_headset(absurd).unwrap().unwrap().battery, Battery::Unknown);
        let negative = r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":-7}}]}"#;
        assert_eq!(parse_headset(negative).unwrap().unwrap().battery, Battery::Unknown);
        // 0% is a real reading and stays one
        let empty = r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":0}}]}"#;
        assert_eq!(parse_headset(empty).unwrap().unwrap().battery, Battery::Level(0));
        // available but no level yet (headsetcontrol's -1 / omitted percent)
        let unknown = r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":-1}}]}"#;
        assert_eq!(parse_headset(unknown).unwrap().unwrap().battery, Battery::Unknown);
    }

    #[test]
    fn hs80_charge_reply_uses_the_captured_bytes() {
        // USB-C charging capture, 2026-10-16: property 0x10 flipped to 1 within a second of plug-in
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0x01, 0x00]), Some(true));
        // same session, a minute earlier, on battery at 43%
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0x02, 0x00]), Some(false));
        // battery property 0x0f at 45.0% (raw 450 = 0x01c2). Same prefix, not a charge flag.
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0xc2, 0x01, 0x00, 0x00]), None);
        // headset heartbeat value 0x0a96, the packet HeadsetControl retries past
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0x96, 0x0a]), None);
        // NAK, short, and a trailing non-zero where the capture has 0x00
        assert_eq!(parse_hs80_charging(&[0x01, 0xf0]), None);
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0x01]), None);
        assert_eq!(parse_hs80_charging(&[0x01, 0x01, 0x02, 0x00, 0x01, 0x01]), None);
        // a 64-byte report: only the first six bytes decide
        let mut full = [0u8; 64];
        full[..6].copy_from_slice(&[0x01, 0x01, 0x02, 0x00, 0x01, 0x00]);
        assert_eq!(parse_hs80_charging(&full), Some(true));

        assert!(is_hs80_max("CORSAIR HS80 MAX WIRELESS Gaming Receiver"));
        assert!(!is_hs80_max("Corsair HS80 RGB Wireless"));
        assert!(!is_hs80_max("Corsair Wireless V2 Headset Device"));
    }

    #[test]
    fn hs80_charge_flag_folds_into_the_headsetcontrol_level() {
        // the percent stays; only the label changes
        assert_eq!(apply_hs80_charge(Battery::Level(45), Some(true)), Battery::Charging(Some(45)));
        assert_eq!(apply_hs80_charge(Battery::Level(45), Some(false)), Battery::Level(45));
        // a failed read must not wipe a good percent
        assert_eq!(apply_hs80_charge(Battery::Level(45), None), Battery::Level(45));
        // unplugging the cable clears a charge flag a previous poll stored
        assert_eq!(apply_hs80_charge(Battery::Charging(Some(45)), Some(false)), Battery::Level(45));
        // no usable level, but the flag itself is charging
        assert_eq!(apply_hs80_charge(Battery::Unknown, Some(true)), Battery::Charging(None));
        // asleep / out of range stays that way even if a stale flag says charging
        assert_eq!(apply_hs80_charge(Battery::Off, Some(true)), Battery::Off);
        assert_eq!(apply_hs80_charge(Battery::Off, Some(false)), Battery::Off);
    }

    #[test]
    fn hs80_mic_mute_reply_accepts_only_zero_or_one() {
        // boom up
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0x01, 0x00]), Some(true));
        // boom down
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0x00, 0x00]), Some(false));
        // the route byte is not the property id; a different route still counts
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x09, 0x02, 0x00, 0x01, 0x00]), Some(true));
        // charge-on-battery (2), a battery percent, a bad status, a non-zero high byte
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0x02, 0x00]), None);
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0xc2, 0x01]), None);
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x01, 0x01, 0x00]), None);
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0x01, 0x01]), None);
        // short, and empty
        assert_eq!(parse_hs80_mic_muted(&[0x01, 0x01, 0x02, 0x00, 0x01]), None);
        assert_eq!(parse_hs80_mic_muted(&[]), None);
        // a 64-byte report: only the first six bytes decide
        let mut full = [0u8; 64];
        full[..6].copy_from_slice(&[0x01, 0x01, 0x02, 0x00, 0x00, 0x00]);
        assert_eq!(parse_hs80_mic_muted(&full), Some(false));
        // HeadsetControl's JSON has no mute field, so a fresh parse stays unknown
        let json = r#"{"devices":[{"product":"CORSAIR HS80 MAX","battery":{"status":"BATTERY_AVAILABLE","level":48}}]}"#;
        assert_eq!(parse_headset(json).unwrap().unwrap().mic_muted, None);
    }

    #[test]
    fn headset_command_status() {
        assert_eq!(parse_headset_output(false, r#"{"devices":[]}"#, "no device").unwrap(), None);
        assert!(parse_headset_output(false, "", "device query failed").is_err());
        assert!(parse_headset_output(false, r#"{"devices":[{}]}"#, "device query failed").is_err());
    }

    #[test]
    fn a_case_without_earbuds_keeps_what_it_said_last() {
        let bud = |percent, charging| Some(BudLevel { percent, charging });
        let in_case = Buds { left: bud(15, true), right: bud(10, true), case: bud(90, true), case_before: false };
        assert_eq!(in_case.after(None), in_case);
        let out = Buds { left: bud(50, false), ..Default::default() };
        let shown = out.after(Some(in_case));
        assert_eq!((shown.case, shown.case_before), (bud(90, false), true));
        assert_eq!(shown.after(None), shown);
        assert_eq!(out.after(Some(shown)), shown);
        assert_eq!(out.after(None), out);
        assert_eq!(in_case.after(Some(shown)), in_case);
        assert_eq!(in_case.text(), "Left 15% ⚡ · Right 10% ⚡ · Case 90% ⚡");
        assert_eq!(out.text(), "Left 50% · Right – · Case –");
        assert_eq!(shown.text(), "Left 50% · Right – · Case before 90%");
    }

    #[test]
    fn upower() {
        let dump = "Device: /org/freedesktop/UPower/devices/ups_hiddev1
  model:                Back-UPS ES 650G2
  ups
    state:               fully-charged
    percentage:          100%

Device: /org/freedesktop/UPower/devices/mouse_hidpp_battery_0
  model:                G305
  mouse
    state:               charging
    percentage:          57,5%

Device: /org/freedesktop/UPower/devices/gaming_input_0
  gaming-input
    state:               discharging
    percentage:          55%
    battery-level:       low

Device: /org/freedesktop/UPower/devices/line_power_AC
  line-power
    online:              yes

Device: /org/freedesktop/UPower/devices/DisplayDevice
  ups
    percentage:          100%
";
        assert_eq!(
            parse_upower(dump),
            [
                PowerDevice { name: "Back-UPS ES 650G2".into(), level: "100%".into(), charging: false, serial: String::new() },
                PowerDevice { name: "G305".into(), level: "57%".into(), charging: true, serial: String::new() },
                PowerDevice { name: "gaming_input_0".into(), level: "low".into(), charging: false, serial: String::new() },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_command_is_an_error() {
        assert!(run("sh", &["-c", "exit 1"]).is_err());
    }

    #[test]
    fn amixer_switch_belongs_to_its_own_channel() {
        // playback has no switch of its own here, so capture's [off] behind it
        // must not mute the playback
        let mixed = "Simple mixer control 'Mic',0\n  Limits: Capture 0 - 30\n  Front Left: Playback 11 [55%] Capture 21 [off]";
        assert_eq!(
            parse_amixer(mixed),
            (Some(Level { value: 11, max: 11, on: true }), Some(Level { value: 21, max: 30, on: false }))
        );
    }

    #[test]
    fn amixer_handles_one_direction_and_the_switch() {
        // capture-only control (no Playback in Limits)
        let cap = "Simple mixer control 'Mic',0\n  Limits: Capture 0 - 30\n  Front Left: Capture 15 [50%] [on]";
        assert_eq!(parse_amixer(cap), (None, Some(Level { value: 15, max: 30, on: true })));
        // mono control with the switch off
        let off = "Simple mixer control 'Speaker',0\n  Limits: Playback 0 - 10\n  Mono: Playback 5 [50%] [off]";
        assert_eq!(parse_amixer(off).0, Some(Level { value: 5, max: 10, on: false }));
        // control without a switch: counts as on
        let bare = "Simple mixer control 'Speaker',0\n  Mono: Playback 3";
        assert_eq!(parse_amixer(bare).0, Some(Level { value: 3, max: 3, on: true }));
        // zero value
        let zero = "Simple mixer control 'Mic',0\n  Limits: Playback 0 - 20\n  Mono: Playback 0 [0%] [on]";
        assert_eq!(parse_amixer(zero).0, Some(Level { value: 0, max: 20, on: true }));
    }

    #[test]
    fn upower_edge_cases() {
        assert_eq!(parse_upower(""), Vec::<PowerDevice>::new()); // upower missing or empty
        let zero = "Device: /org/freedesktop/UPower/devices/bat\n  percentage:          0%\n  state:               discharging\n";
        assert_eq!(parse_upower(zero)[0].level, "0%");
        // a coarse battery-level that only guesses: keep the word, not the percent
        let unknown = "Device: /d/b\n  percentage:          3%\n  battery-level:       unknown\n  state:               discharging\n";
        assert_eq!(parse_upower(unknown)[0].level, "3%");
        // no model line: the object path's last part stands in
        let no_model = "Device: /org/freedesktop/UPower/devices/mouse_hidpp_battery_2\n  percentage:          55%\n  state:               discharging\n";
        assert_eq!(parse_upower(no_model)[0].name, "mouse_hidpp_battery_2");
    }

    #[test]
    fn upower_crlf_keeps_every_block() {
        // a dump with \r\n line endings must not collapse into one block
        let crlf = "Device: /org/freedesktop/UPower/devices/ups_a\r\n  percentage:          40%\r\n  state:               discharging\r\n\r\nDevice: /org/freedesktop/UPower/devices/mouse_b\r\n  percentage:          60%\r\n  state:               charging\r\n";
        assert_eq!(
            parse_upower(crlf),
            [
                PowerDevice { name: "ups_a".into(), level: "40%".into(), charging: false, serial: String::new() },
                PowerDevice { name: "mouse_b".into(), level: "60%".into(), charging: true, serial: String::new() },
            ]
        );
    }

    #[test]
    fn headset_json_without_battery_or_devices() {
        // a headset whose reply has no battery object at all
        let h = parse_headset(r#"{"devices":[{"product":"X"}]}"#).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Absent);
        assert_eq!(parse_headset("{}").unwrap(), None); // no devices key
        assert!(parse_headset("not json").is_err()); // unparseable output
    }

    #[test]
    fn headset_json_odd_fields() {
        // a battery object of the wrong type: no crash, the battery reads as off
        let h = parse_headset(r#"{"devices":[{"battery":"x","product":"Y"}]}"#).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Off);
        assert_eq!(h.name, "Y");
        // a level of the wrong type is unknown, never 0% (that would warn "battery low")
        let h = parse_headset(r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":"48"}}]}"#).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Unknown);
        // charging keeps a real level; with several devices the first one wins
        let h = parse_headset(
            r#"{"devices":[{"battery":{"status":"BATTERY_CHARGING","level":55}},{"battery":{"status":"BATTERY_AVAILABLE","level":10}}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(h.battery, Battery::Charging(Some(55)));
        // devices of the wrong shape: no headset rather than a guess
        assert_eq!(parse_headset(r#"{"devices":{}}"#).unwrap(), None);
        assert_eq!(parse_headset("[]").unwrap(), None);
        // a null entry yields the defaults, never a panic
        let h = parse_headset(r#"{"devices":[null]}"#).unwrap().unwrap();
        assert_eq!(h.name, "Headset");
        assert_eq!(h.battery, Battery::Absent);
        // a level over 100 fits a byte and is shown as the device reported it
        let h = parse_headset(r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":101}}]}"#).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Level(101));
    }

    #[test]
    fn amixer_survives_crlf_and_both_channels_on_one_line() {
        // \r\n line endings parse the same as \n
        let (play, cap) = parse_amixer(&MIC.replace('\n', "\r\n"));
        assert_eq!(play, Some(Level { value: 11, max: 20, on: true }));
        assert_eq!(cap, Some(Level { value: 21, max: 22, on: false }));
        // both directions on one Mono line, capture listed first
        let both = "Simple mixer control 'Mic',0\n  Limits: Capture 0 - 30 Playback 0 - 20\n  Mono: Capture 3 [30%] [off] Playback 5 [50%] [on]";
        assert_eq!(
            parse_amixer(both),
            (Some(Level { value: 5, max: 20, on: true }), Some(Level { value: 3, max: 30, on: false }))
        );
    }

    #[test]
    fn upower_tight_and_missing_percentage() {
        // percentage without the space after the colon
        let tight = "Device: /org/freedesktop/UPower/devices/bat\n  percentage:55%\n  state:               discharging\n";
        assert_eq!(parse_upower(tight)[0].level, "55%");
        // a block without any percentage is not a battery
        let none = "Device: /org/freedesktop/UPower/devices/line_power_AC\n  online:              yes\n";
        assert_eq!(parse_upower(none), Vec::<PowerDevice>::new());
    }

    #[test]
    fn headset_json_junk_input() {
        // empty and tiny inputs: an error the worker shows as "missing", never a crash
        assert!(parse_headset("").is_err(), "empty output is an error, not a device");
        assert!(parse_headset("x").is_err(), "one byte that isn't JSON is an error, not a device");
        // what invalid UTF-8 becomes after run()'s from_utf8_lossy: still just unparseable
        assert!(parse_headset("\u{fffd}\u{fffd}").is_err());
        // the longest real reply plus trailing junk: unparseable, so no headset is guessed
        let real = r#"{"devices":[{"product":"A","battery":{"status":"BATTERY_AVAILABLE","level":48}}]}"#;
        assert!(parse_headset(&format!("{real}\ntrailing junk")).is_err());
        // a level far out of range (65535) doesn't fit a byte: unknown, never 0%
        let h = parse_headset(r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":65535}}]}"#).unwrap().unwrap();
        assert_eq!(h.battery, Battery::Unknown);
        // a devices array of the wrong type: no device
        assert_eq!(parse_headset(r#"{"devices":3}"#).unwrap(), None);
    }

    #[test]
    fn upower_junk_blocks_are_skipped() {
        // a percentage out of u8 range (300%) can't be a level: the device is skipped
        let absurd = "Device: /org/freedesktop/UPower/devices/bat\n  percentage:          300%\n  state:               discharging\n";
        assert_eq!(parse_upower(absurd), Vec::<PowerDevice>::new());
        // a negative percentage isn't a percentage either
        let negative = "Device: /org/freedesktop/UPower/devices/bat\n  percentage:          -5%\n  state:               discharging\n";
        assert_eq!(parse_upower(negative), Vec::<PowerDevice>::new());
        // a state nobody knows just isn't "charging"
        let odd = "Device: /org/freedesktop/UPower/devices/bat\n  percentage:          55%\n  state:               charging-discharging\n";
        let d = &parse_upower(odd)[0];
        assert!(!d.charging);
        assert_eq!(d.level, "55%");
        // blank lines only: no devices
        assert_eq!(parse_upower("\n\n"), Vec::<PowerDevice>::new());
    }

    #[test]
    fn upower_rejects_a_path_without_a_usable_name() {
        // "Device:/" has no final path component: no name, so not a device
        assert_eq!(parse_upower("Device:/\n  percentage: 0\n"), Vec::<PowerDevice>::new());
        assert_eq!(parse_upower("Device:\n  percentage: 0\n"), Vec::<PowerDevice>::new());
        assert_eq!(parse_upower("Device: /\n  percentage: 0\n"), Vec::<PowerDevice>::new());
        // a valid path keeps its last component as the name
        let d = parse_upower("Device: /x\n  percentage: 0\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].name, "x");
    }

    #[test]
    fn upower_ignores_a_garbage_coarse_level_and_keeps_the_percent() {
        // battery-level "x%" is not a level UPower reports: the numeric percent stands
        let d = parse_upower("Device: /x\n  percentage: 0\n  battery-level: x%\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].level, "0%");
        let d = parse_upower("Device: /x\n  percentage: 55%\n  battery-level: 5%\n");
        assert_eq!(d[0].level, "55%");
        // the real coarse levels still win over the guessed percent: words from both the
        // BatteryLevel enum (low/critical/normal/high/full) and the older WarningLevel
        // (discharging/action) are kept, whatever the upower version prints
        for word in ["low", "critical", "action", "discharging", "normal", "high", "full"] {
            let d = parse_upower(&format!("Device: /x\n  percentage: 3%\n  battery-level: {word}\n"));
            assert_eq!(d[0].level, word, "battery-level {word:?} must be kept");
        }
        // "none"/"unknown" mean no coarse level: the percent stands
        for word in ["none", "unknown"] {
            let d = parse_upower(&format!("Device: /x\n  percentage: 90%\n  battery-level: {word}\n"));
            assert_eq!(d[0].level, "90%");
        }
        // an empty battery-level value is no level either (not an empty string)
        let d = parse_upower("Device: /x\n  percentage: 55%\n  battery-level:\n");
        assert_eq!(d[0].level, "55%");
        let d = parse_upower("Device: /x\n  percentage: 55%\n  battery-level:   \n");
        assert_eq!(d[0].level, "55%");
    }

    #[test]
    fn amixer_survives_junk_and_extra_spaces() {
        // extra spaces everywhere still parse
        let spaced = "Simple mixer control 'Mic',0\n  Limits:   Playback   0  -  20   Capture  0 - 22\n  Front Left:   Playback    11   [55%]   [on]    Capture    21   [95%]   [off]";
        assert_eq!(
            parse_amixer(spaced),
            (Some(Level { value: 11, max: 20, on: true }), Some(Level { value: 21, max: 22, on: false }))
        );
        // a value that isn't a number: no reading, not a crash
        assert_eq!(parse_amixer("Front Left: Playback abc [55%] [on]"), (None, None));
        // a huge value doesn't fit a u32: no reading
        assert_eq!(parse_amixer("Front Left: Playback 99999999999999999999 [55%] [on]"), (None, None));
        // junk in the Limits line: the value stands in as its own max
        let limits = "  Limits: Playback 0 - abc\n  Mono: Playback 5 [50%] [on]";
        assert_eq!(parse_amixer(limits).0, Some(Level { value: 5, max: 5, on: true }));
        // a channel line with nothing after the colon
        assert_eq!(parse_amixer("Front Left:"), (None, None));
        // the longest real reply plus junk lines after it
        let (play, cap) = parse_amixer(&format!("{MIC}\n  some future line with 0x1F bytes\nFront Left: Playback 99 [x%]"));
        assert_eq!(play, Some(Level { value: 11, max: 20, on: true }));
        assert_eq!(cap, Some(Level { value: 21, max: 22, on: false }));
    }

    #[test]
    fn card_lookup_parses_proc_asound_cards() {
        let cards = "  0 [PCH            ]: HDA-Intel - HDA Intel PCH\n                      HDA Intel PCH at 0xffffff\n  2 [Yeti           ]: USB-Audio - Blue Microphones Yeti\n                      USB Audio at usb-0000:00:14.0-2\n";
        assert_eq!(parse_cards(cards, "Yeti"), Some("Yeti".into()));
        // a name that first appears on a card's second line (no [ ] there) is no card id
        assert_eq!(parse_cards(cards, "usb-0000"), None);
        assert_eq!(parse_cards(cards, "Gone"), None);
        assert_eq!(parse_cards("", "Yeti"), None);
        // a line whose brackets hold nothing, or never close, is no card id
        assert_eq!(parse_cards("[", ""), None);
        assert_eq!(parse_cards("[!", ""), None, "no closing bracket: the rest of the line is not an id");
        assert_eq!(parse_cards("  2 []: USB-Audio - Yeti\n", "Yeti"), None);
        assert_eq!(parse_cards("  2 [   ]: USB-Audio - Yeti\n", "Yeti"), None);
        assert_eq!(parse_cards("  2 [Yet", "Yet"), None);
        // ...while a real id next to the name still parses, padding trimmed
        assert_eq!(parse_cards("  2 [Yeti]: USB-Audio - Blue Microphones Yeti\n", "Yeti"), Some("Yeti".into()));
        assert_eq!(parse_cards("  2 [ Yeti  ]: USB-Audio - Blue Microphones Yeti\n", "Yeti"), Some("Yeti".into()));
        assert_eq!(parse_cards("  2 [ a ]: x\n", ""), Some("a".into()));
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::Value as Json;

    /// Arbitrary JSON of any shape, nested a few levels (bounded so shrinking stays sane).
    fn json_tree() -> impl Strategy<Value = Json> {
        let leaf = prop_oneof![
            Just(Json::Null),
            any::<bool>().prop_map(Json::Bool),
            any::<i64>().prop_map(Json::from),
            any::<f64>().prop_map(Json::from), // non-finite becomes Null, like serde_json does
            "[A-Za-z0-9 _-]{0,12}".prop_map(Json::String),
        ];
        leaf.prop_recursive(4, 64, 8, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..5).prop_map(Json::Array),
                proptest::collection::hash_map("[a-z]{1,8}", inner, 0..5).prop_map(|m| Json::Object(m.into_iter().collect())),
            ]
        })
    }

    /// Lines of amixer/upower-ish tokens (no whitespace within a line).
    fn tool_lines() -> impl Strategy<Value = String> {
        proptest::collection::vec("[A-Za-z0-9:%\\[\\]._/-]{0,16}", 0..40).prop_map(|l| l.join("\n"))
    }

    /// amixer-shaped lines with real whitespace between the fields, so `Limits:` windows
    /// and channel values are actually exercised: tokens like "Limits:", "Playback 0 - 20",
    /// "Mono: Playback 5 [55%] [on]", with varied values, switches and missing tokens.
    fn amixer_lines() -> impl Strategy<Value = String> {
        let token = prop_oneof![
            Just("Limits:".to_string()),
            Just("Playback".to_string()),
            Just("Capture".to_string()),
            Just("Front".to_string()),
            Just("Left:".to_string()),
            Just("Right:".to_string()),
            Just("Mono:".to_string()),
            Just("Simple".to_string()),
            Just("mixer".to_string()),
            Just("control".to_string()),
            Just("-".to_string()),
            Just("[on]".to_string()),
            Just("[off]".to_string()),
            any::<u32>().prop_map(|n| n.to_string()),
            "[0-9]{0,3}%".prop_map(|p| format!("[{p}]")),
            "[-0-9.a-zA-Z]{0,8}dB".prop_map(|d| format!("[{d}]")),
            "[A-Za-z0-9',.:_]{0,10}".prop_map(|s| s),
        ];
        proptest::collection::vec(proptest::collection::vec(token, 1..14).prop_map(|t| t.join(" ")), 0..10)
            .prop_map(|lines| lines.join("\n"))
    }

    /// Every device parse_upower returns has a usable name, and its level is either a
    /// real u8 percent or a plain alphabetic coarse-level word (never "none"/"unknown"
    /// and never garbage with digits or punctuation).
    fn check_upower(devs: &[PowerDevice]) -> Result<(), proptest::test_runner::TestCaseError> {
        for d in devs {
            prop_assert!(!d.name.is_empty(), "empty device name in {:?}", d);
            match d.level.strip_suffix('%') {
                Some(p) => prop_assert!(p.parse::<u8>().is_ok(), "level {:?} is not a percent", d.level),
                None => prop_assert!(
                    !d.level.is_empty()
                        && d.level.chars().all(|c| c.is_ascii_alphabetic())
                        && !matches!(d.level.as_str(), "none" | "unknown"),
                    "level {:?} is not a coarse level word UPower could report",
                    d.level
                ),
            }
        }
        Ok(())
    }

    /// upower-dump-shaped blocks: field lines, blocks separated by a blank line.
    fn upower_blocks() -> impl Strategy<Value = String> {
        let line = prop_oneof![
            Just("Device: /org/freedesktop/UPower/devices/bat0".to_string()),
            Just("Device: /org/freedesktop/UPower/devices/DisplayDevice".to_string()),
            Just("Device:/".to_string()),
            Just("Device:".to_string()),
            Just("Device: /".to_string()),
            Just("Device: /x".to_string()),
            "percentage:[ ]?[0-9]{0,3}[%,]?".prop_map(|s| s),
            "battery-level: [a-z%]{0,8}".prop_map(|s| s),
            Just("state: charging".to_string()),
            Just("state: discharging".to_string()),
            "model: [A-Za-z0-9 ]{0,12}".prop_map(|s| s),
            Just("online: yes".to_string()),
            "[A-Za-z: ]{0,20}".prop_map(|s| s),
        ];
        proptest::collection::vec(proptest::collection::vec(line, 0..7).prop_map(|ls| ls.join("\n")), 0..5)
            .prop_map(|blocks| blocks.join("\n\n"))
    }

    proptest! {
        #[test]
        fn parse_headset_never_panics_on_any_text(s in any::<String>()) {
            let _ = parse_headset(&s);
        }

        #[test]
        fn parse_headset_never_panics_on_any_json(v in json_tree()) {
            let _ = parse_headset(&serde_json::to_string(&v).unwrap());
        }

        #[test]
        fn parse_headset_output_never_panics(success in any::<bool>(), out in any::<String>(), err in any::<String>()) {
            let _ = parse_headset_output(success, &out, &err);
        }

        #[test]
        fn parse_hs80_charging_never_panics(buf in proptest::collection::vec(any::<u8>(), 0..80)) {
            let parsed = parse_hs80_charging(&buf);
            let flagged = buf.len() >= 6
                && buf[0..4] == [0x01, 0x01, 0x02, 0x00]
                && buf[5] == 0x00
                && matches!(buf[4], 0x01 | 0x02);
            prop_assert_eq!(parsed.is_some(), flagged);
        }

        #[test]
        fn parse_hs80_mic_muted_never_panics(buf in proptest::collection::vec(any::<u8>(), 0..80)) {
            let parsed = parse_hs80_mic_muted(&buf);
            let flagged = buf.len() >= 6
                && buf[0] == 0x01
                && buf[2] == 0x02
                && buf[3] == 0x00
                && buf[5] == 0x00
                && matches!(buf[4], 0x00 | 0x01);
            prop_assert_eq!(parsed.is_some(), flagged);
            if flagged {
                prop_assert_eq!(parsed, Some(buf[4] == 0x01));
            }
        }

        #[test]
        fn headset_battery_maps_the_status_string_not_a_guess(
            status in prop_oneof![
                Just("BATTERY_AVAILABLE".to_string()),
                Just("BATTERY_CHARGING".to_string()),
                Just("BATTERY_UNAVAILABLE".to_string()),
                "[A-Z_]{3,20}",
            ],
            level in any::<i64>(),
        ) {
            let j = format!(r#"{{"devices":[{{"battery":{{"status":"{status}","level":{level}}}}}]}}"#);
            let h = parse_headset(&j).unwrap().unwrap();
            let expect = match status.as_str() {
                "BATTERY_AVAILABLE" => u8::try_from(level).ok().map(Battery::Level).unwrap_or(Battery::Unknown),
                "BATTERY_CHARGING" => Battery::Charging(u8::try_from(level).ok()),
                _ => Battery::Off,
            };
            prop_assert_eq!(h.battery, expect, "status {:?} level {}", status, level);
        }

        #[test]
        fn parse_upower_never_panics(text in any::<String>()) {
            let _ = parse_upower(&text);
        }

        #[test]
        fn parse_upower_never_panics_on_tool_shaped_text(text in tool_lines()) {
            check_upower(&parse_upower(&text))?;
        }

        #[test]
        fn parse_upower_never_panics_on_dump_shaped_blocks(text in upower_blocks()) {
            check_upower(&parse_upower(&text))?;
        }

        #[test]
        fn parse_amixer_never_panics(text in any::<String>()) {
            let _ = parse_amixer(&text);
        }

        #[test]
        fn parse_amixer_never_panics_on_tool_shaped_text(text in tool_lines()) {
            let _ = parse_amixer(&text);
        }

        #[test]
        fn parse_amixer_never_panics_on_structured_lines(text in amixer_lines()) {
            let _ = parse_amixer(&text);
        }

        #[test]
        fn parse_amixer_reads_a_generated_control_block(
            pmax in any::<u32>(),
            cmax in any::<u32>(),
            pv in any::<u32>(),
            cv in any::<u32>(),
            psw in any::<bool>(),
            csw in any::<bool>(),
            with_play in any::<bool>(),
            with_cap in any::<bool>(),
        ) {
            let mut limits = String::new();
            if with_play {
                limits += &format!("Playback 0 - {pmax} ");
            }
            if with_cap {
                limits += &format!("Capture 0 - {cmax}");
            }
            let sw = |on: bool| if on { "[on]" } else { "[off]" };
            let mut chan = String::new();
            if with_play {
                chan += &format!("Playback {pv} [50%] {} ", sw(psw));
            }
            if with_cap {
                chan += &format!("Capture {cv} [50%] {}", sw(csw));
            }
            let text = format!("Simple mixer control 'Mic',0\n  Limits:{limits}\n  Mono: {chan}");
            let (play, cap) = parse_amixer(&text);
            // a generated Limits line always carries the max when the direction exists
            let expect_play = with_play.then_some(Level { value: pv, max: pmax, on: psw });
            let expect_cap = with_cap.then_some(Level { value: cv, max: cmax, on: csw });
            prop_assert_eq!(play, expect_play);
            prop_assert_eq!(cap, expect_cap);
        }

        #[test]
        fn parse_set_output_never_panics_and_only_a_success_line_accepts(
            success in any::<bool>(),
            out in any::<String>(),
            err in any::<String>(),
        ) {
            let r = parse_set_output(success, &out, &err);
            let has_success_line = out
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .any(|l| l.starts_with("Success"));
            if success && has_success_line {
                prop_assert!(r.is_ok(), "a Success line with exit 0 must accept");
            } else {
                // a refusal must carry its reason, never an empty message
                prop_assert!(r.is_err());
                prop_assert!(!r.unwrap_err().to_string().is_empty());
            }
        }

        #[test]
        fn parse_cards_never_panics_and_returns_the_trimmed_bracket_id(text in any::<String>(), name in any::<String>()) {
            // the card id is the trimmed text between the first [ and the next ] on the
            // first line containing the name ("  2 [Yeti   ]: ..." -> "Yeti"); a missing
            // or empty bracket pair is None, never the rest of the line
            let expect = text
                .lines()
                .find(|l| l.contains(&name))
                .and_then(|l| l.split_once('['))
                .and_then(|(_, rest)| rest.split_once(']'))
                .map(|(id, _)| id.trim().to_string())
                .filter(|s| !s.is_empty());
            prop_assert_eq!(parse_cards(&text, &name), expect);
        }
    }
}
