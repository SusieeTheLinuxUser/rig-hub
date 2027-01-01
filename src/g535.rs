//! Logitech G535 LIGHTSPEED (046d:0ac4), spoken to directly over HID++ 2.0.
//!
//! HeadsetControl knows this headset too, but it can't read sidetone or the shutdown timer
//! back, and it uses the discharge curve while charging (far too high). See docs/headset.md.

use crate::audio::{Battery, Headset, Live};
use anyhow::{Result, anyhow, bail};
use std::time::{Duration, Instant};

pub const VID: u16 = 0x046d;
pub const PID: u16 = 0x0ac4;
/// The timer steps the headset has (G HUB and HeadsetControl agree on these; 0 = never).
pub const TIMER_STEPS: [u8; 7] = [0, 1, 2, 5, 10, 15, 30];
/// Logitech's rated battery life at 50% volume.
const RATED_HOURS: f32 = 33.0;

const SWID: u8 = 0x0B; // the mouse code uses 0x0A
const SIDETONE: u16 = 0x8300;
const ADC: u16 = 0x1F20;
const WAIT: Duration = Duration::from_millis(500);

/// The two operations the calls need, so tests can run them against a fake receiver.
trait Port {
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

#[derive(Debug, PartialEq)]
enum Answer {
    /// the parameters, from byte 4 on
    Data([u8; 3]),
    /// a HID++ error code
    Error(u8),
}

/// The answer to one call, or None for a report that belongs to something else
/// (a volume key, another program's call).
fn answer(r: &[u8], feature: u8, func: u8) -> Option<Answer> {
    let call = (func << 4) | SWID;
    match *r {
        [0x11, 0xFF, 0xFF | 0x8F, f, c, code, ..] if f == feature && c == call => Some(Answer::Error(code)),
        [0x11, 0xFF, f, c, a, b, d, ..] if f == feature && c == call => Some(Answer::Data([a, b, d])),
        _ => None,
    }
}

/// None = no answer in time: the headset is off or out of range.
fn call(dev: &impl Port, feature: u8, func: u8, params: &[u8]) -> Result<Option<Answer>> {
    let mut req = [0u8; 20];
    req[..4].copy_from_slice(&[0x11, 0xFF, feature, (func << 4) | SWID]);
    req[4..4 + params.len()].copy_from_slice(params);
    dev.send(&req)?;
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = dev.recv(left.as_millis() as i32)?;
        if let Some(a) = answer(&r, feature, func) {
            return Ok(Some(a));
        }
        if left.is_zero() {
            return Ok(None);
        }
    }
}

/// Where the headset keeps a feature. None = it is off. The headset says 0 for one it lacks.
fn index(dev: &impl Port, feature: u16) -> Result<Option<u8>> {
    Ok(match call(dev, 0, 0, &feature.to_be_bytes())? {
        Some(Answer::Data([i, ..])) => Some(i),
        _ => None,
    })
}

fn read_from(dev: &impl Port) -> Result<(Battery, Live)> {
    let off = (Battery::Off, Live::default());
    let Some(adc) = index(dev, ADC)? else { return Ok(off) };
    let mut live = Live::default();
    let battery = if adc == 0 {
        Battery::Unknown
    } else {
        match call(dev, adc, 0, &[])? {
            Some(Answer::Data([hi, lo, flags])) => battery(u16::from_be_bytes([hi, lo]), flags),
            _ => return Ok(off),
        }
    };
    if battery == Battery::Off {
        return Ok(off);
    }
    if adc != 0
        && let Some(Answer::Data([minutes, ..])) = call(dev, adc, 1, &[])?
    {
        live.idle = Some(minutes);
    }
    if let Some(i) = index(dev, SIDETONE)?.filter(|i| *i != 0)
        && let Some(Answer::Data([level, ..])) = call(dev, i, 0, &[])?
    {
        live.sidetone = (level <= 100).then_some(level);
    }
    Ok((battery, live))
}

/// flags: bit 0 = the headset is there, bit 1 = the cable is in.
fn battery(mv: u16, flags: u8) -> Battery {
    if flags & 1 == 0 {
        return Battery::Off;
    }
    // a single Li-ion cell; anything else is not a battery voltage
    let level = (2500..=4500).contains(&mv);
    if flags & 2 != 0 {
        Battery::Charging(level.then(|| percent(mv, CHARGING)))
    } else if level {
        Battery::Level(percent(mv, DISCHARGING))
    } else {
        Battery::Unknown
    }
}

/// (mV, percent), rising. Points on the voltage curves measured for this headset. They differ
/// a lot: 4.08 V is 92% on battery but only 30% on the cable.
const DISCHARGING: &[(u16, f32)] = &[
    (3353, 0.0), (3508, 1.6), (3600, 3.1), (3660, 4.7), (3679, 6.3), (3685, 8.9), (3692, 12.1),
    (3710, 14.7), (3726, 18.0), (3740, 21.6), (3755, 26.0), (3770, 31.4), (3785, 38.4),
    (3800, 44.6), (3817, 50.0), (3834, 54.4), (3850, 57.5), (3865, 59.6), (3881, 61.6),
    (3898, 64.1), (3915, 66.9), (3932, 70.0), (3950, 73.3), (3961, 76.8), (3978, 80.0),
    (3995, 82.0), (4020, 84.0), (4046, 86.0), (4062, 89.0), (4082, 92.0), (4113, 96.0), (4155, 100.0),
];
const CHARGING: &[(u16, f32)] = &[
    (3344, 0.0), (3847, 2.3), (3966, 5.8), (4006, 11.8), (4041, 17.9), (4068, 25.2), (4099, 36.2),
    (4127, 46.1), (4154, 53.5), (4180, 59.7), (4204, 64.7), (4206, 70.0), (4208, 78.0), (4210, 84.0),
    (4212, 89.0), (4213, 92.0), (4214, 95.0), (4215, 97.5), (4216, 100.0),
];

fn percent(mv: u16, curve: &[(u16, f32)]) -> u8 {
    let i = curve.partition_point(|(v, _)| *v <= mv);
    if i == 0 {
        return 0;
    }
    let (v0, p0) = curve[i - 1];
    let p = match curve.get(i) {
        Some(&(v1, p1)) => p0 + (p1 - p0) * f32::from(mv - v0) / f32::from(v1 - v0),
        None => p0,
    };
    p.round() as u8
}

/// Hours left at the rated use. How loud you play changes it, so the UI says "about".
pub fn hours_left(percent: u8) -> u32 {
    (RATED_HOURS * f32::from(percent) / 100.0).round() as u32
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Knob {
    /// 0-100
    Sidetone,
    /// minutes, one of TIMER_STEPS
    Timer,
}

/// The headset repeats the value it took. Trust that: a read right after still gives the old one.
fn set_on(dev: &impl Port, knob: Knob, value: u8) -> Result<()> {
    let (feature, func) = match knob {
        Knob::Sidetone if value > 100 => bail!("sidetone goes from 0 to 100"),
        Knob::Timer if !TIMER_STEPS.contains(&value) => bail!("the headset has no {value} minute timer"),
        Knob::Sidetone => (SIDETONE, 1),
        Knob::Timer => (ADC, 2),
    };
    let off = || anyhow!("The headset is off or out of range; nothing was changed.");
    let i = index(dev, feature)?.ok_or_else(off)?;
    if i == 0 {
        bail!("this headset doesn't have that setting");
    }
    match call(dev, i, func, &[value])?.ok_or_else(off)? {
        Answer::Data([v, ..]) if v == value => Ok(()),
        Answer::Data([v, ..]) => bail!("the headset answered {v} instead of {value}"),
        Answer::Error(code) => bail!("the headset refused it (error {code})"),
    }
}

/// None = no G535 receiver plugged in.
fn open() -> Option<Result<hidapi::HidDevice>> {
    let api = match hidapi::HidApi::new() {
        Ok(api) => api,
        Err(e) => return Some(Err(e.into())),
    };
    let info = api.device_list().find(|d| d.vendor_id() == VID && d.product_id() == PID && d.interface_number() == 3)?;
    Some(info.open_device(&api).map_err(|e| {
        anyhow!("The G535 receiver is plugged in, but Rig Hub may not open it ({e}). Installing HeadsetControl or running Rig Hub's installer again adds the permission; then plug the receiver in again.")
    }))
}

pub fn read() -> Result<Option<Headset>> {
    let Some(dev) = open() else { return Ok(None) };
    let (battery, live) = read_from(&dev?)?;
    Ok(Some(Headset {
        name: "Logitech G535".into(),
        battery,
        usb: Some((VID, PID)),
        live: Some(live),
        ..Default::default()
    }))
}

pub fn set(knob: Knob, value: u8) -> Result<()> {
    set_on(&open().ok_or_else(|| anyhow!("The G535 receiver is not plugged in."))??, knob, value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    /// Answers like a real G535: features at 4 and 5, a value repeated after a write.
    struct Fake {
        on: bool,
        mv: u16,
        flags: u8,
        sidetone: Cell<u8>,
        timer: Cell<u8>,
        queue: RefCell<VecDeque<Vec<u8>>>,
    }

    impl Fake {
        fn new(mv: u16, flags: u8) -> Self {
            Self { on: true, mv, flags, sidetone: Cell::new(40), timer: Cell::new(10), queue: Default::default() }
        }
    }

    impl Port for Fake {
        fn send(&self, req: &[u8]) -> Result<()> {
            assert_eq!(req.len(), 20);
            let mut q = self.queue.borrow_mut();
            // a volume key and another program's answer come first
            q.push_back(vec![0x08, 0x01, 0x00]);
            q.push_back(vec![0x11, 0xFF, req[2], 0x0D, 99, 99, 99, 0]);
            if !self.on {
                return Ok(());
            }
            let data = match (req[2], req[3] >> 4) {
                (0, 0) => match u16::from_be_bytes([req[4], req[5]]) {
                    SIDETONE => [4, 0, 0],
                    ADC => [5, 0, 3],
                    _ => [0; 3],
                },
                (4, 0) => [self.sidetone.get(), 0, 0],
                (4, 1) => {
                    self.sidetone.set(req[4]);
                    [req[4], 0, 0]
                }
                (5, 0) => [(self.mv >> 8) as u8, self.mv as u8, self.flags],
                (5, 1) => [self.timer.get(), 0, 0],
                (5, 2) if req[4] == 30 => {
                    q.push_back(vec![0x11, 0xFF, 0xFF, 5, req[3], 2, 0]);
                    return Ok(());
                }
                (5, 2) => {
                    self.timer.set(req[4]);
                    [req[4], 0, 0]
                }
                other => panic!("unexpected call {other:?}"),
            };
            q.push_back([&[0x11, 0xFF, req[2], req[3]][..], &data, &[0; 13]].concat());
            Ok(())
        }

        fn recv(&self, ms: i32) -> Result<Vec<u8>> {
            Ok(self.queue.borrow_mut().pop_front().unwrap_or_else(|| {
                std::thread::sleep(Duration::from_millis(ms as u64));
                vec![]
            }))
        }
    }

    #[test]
    fn reads_everything_and_skips_other_reports() {
        let live = Live { sidetone: Some(40), idle: Some(10) };
        assert_eq!(read_from(&Fake::new(3817, 1)).unwrap(), (Battery::Level(50), live));
        assert_eq!(read_from(&Fake::new(4082, 3)).unwrap(), (Battery::Charging(Some(30)), live));
    }

    #[test]
    fn a_silent_receiver_means_off_and_writes_say_so() {
        let dev = Fake { on: false, ..Fake::new(3817, 1) };
        assert_eq!(read_from(&dev).unwrap(), (Battery::Off, Live::default()));
        assert!(set_on(&dev, Knob::Sidetone, 10).unwrap_err().to_string().contains("off or out of range"));
    }

    #[test]
    fn writes_count_only_when_the_headset_repeats_the_value() {
        let dev = Fake::new(3817, 1);
        set_on(&dev, Knob::Sidetone, 100).unwrap();
        set_on(&dev, Knob::Timer, 0).unwrap();
        assert_eq!((dev.sidetone.get(), dev.timer.get()), (100, 0));
        assert!(set_on(&dev, Knob::Timer, 30).unwrap_err().to_string().contains("refused"));
        // values the headset doesn't have are never sent
        assert!(set_on(&dev, Knob::Sidetone, 101).is_err());
        assert!(set_on(&dev, Knob::Timer, 7).is_err());
        assert_eq!((dev.sidetone.get(), dev.timer.get()), (100, 0));
    }

    #[test]
    fn battery_edges() {
        assert_eq!(battery(4200, 0), Battery::Off);
        assert_eq!(battery(4300, 1), Battery::Level(100));
        assert_eq!(battery(3300, 1), Battery::Level(0));
        // not a voltage a cell can have: unknown, never a fake 0%
        assert_eq!(battery(0, 1), Battery::Unknown);
        assert_eq!(battery(0, 3), Battery::Charging(None));
        assert_eq!(hours_left(50), 17);
    }

    proptest::proptest! {
        #[test]
        fn any_report_is_safe(r in proptest::collection::vec(proptest::num::u8::ANY, 0..24), mv: u16, flags: u8) {
            let _ = answer(&r, 5, 0);
            match battery(mv, flags) {
                Battery::Level(p) | Battery::Charging(Some(p)) => proptest::prop_assert!(p <= 100),
                _ => {}
            }
        }

        #[test]
        fn more_volts_never_means_fewer_percent(a in 2500u16..4500, b in 2500u16..4500) {
            let (lo, hi) = (a.min(b), a.max(b));
            for curve in [CHARGING, DISCHARGING] {
                proptest::prop_assert!(percent(lo, curve) <= percent(hi, curve));
            }
        }
    }
}
