//! The headset as a sound device on Linux: volume, mic, Bluetooth codec and the equalizer.
//! USB and Bluetooth headsets alike, through PipeWire's own tools. See docs/headset.md.

use crate::audio;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

pub type Gains = [f32; 10];

pub const BANDS: [(u32, &str); 10] = [
    (32, "32"), (64, "64"), (125, "125"), (250, "250"), (500, "500"),
    (1000, "1K"), (2000, "2K"), (4000, "4K"), (8000, "8K"), (16000, "16K"),
];

/// G HUB's presets for the G535, same names and values, without its "Flat": that is the switch.
pub const PRESETS: [(&str, Gains); 5] = [
    ("FPS", [0.0, 0.0, -0.96, -1.44, 3.84, 4.56, 3.12, 3.12, 1.92, 0.48]),
    ("MOBA", [0.0, -1.92, -2.4, 0.0, 4.32, 1.92, 3.6, 7.68, 3.6, 0.0]),
    ("Bass Boost", [3.6, 2.64, 1.68, 0.96, 0.96, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Cinematic", [3.12, 2.64, 1.92, 1.2, 1.2, 1.92, 1.2, 0.0, 0.0, 0.0]),
    ("Communications", [0.0, -0.96, -0.96, 1.92, 3.6, 4.32, 3.6, 3.6, 1.68, 0.96]),
];

/// The names our filter has in PipeWire.
const EQ_IN: &str = "rig_hub_eq";
const EQ_OUT: &str = "rig_hub_eq_out";

#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    /// the PipeWire name, for `pactl`
    pub id: String,
    pub percent: u32,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: String,
    pub active: String,
    /// (id, label) of the Bluetooth codecs and modes that work right now
    pub profiles: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub usb: Option<(u16, u16)>,
    pub name: String,
    pub out: Level,
    pub mic: Option<Level>,
    /// Bluetooth only: its address and the codec choice
    pub address: Option<String>,
    pub card: Option<Card>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub sound: Option<Sound>,
    /// programs playing something right now
    pub playing: Vec<String>,
    /// an equalizer (ours or another Rig Hub's) is loaded
    pub eq_loaded: bool,
}

/// Everything from one `pactl` call. `usb` is the headset the headset worker found; without
/// one, the first connected Bluetooth headset is used. A USB headset with no sound device gets
/// no controls: another headset's would stand under its name.
pub fn snapshot(usb: Option<(u16, u16)>) -> Result<Snapshot> {
    let out = audio::device_output(audio::command("pactl"), &["-f", "json", "list"])?;
    if !out.status.success() {
        bail!("pactl: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    parse(&String::from_utf8_lossy(&out.stdout), usb)
}

fn parse(text: &str, usb: Option<(u16, u16)>) -> Result<Snapshot> {
    let v: Value = serde_json::from_str(text)?;
    let list = |k: &str| v[k].as_array().map(Vec::as_slice).unwrap_or_default();
    let (sinks, sources) = (list("sinks"), list("sources"));

    let sink = sinks.iter().find(|s| if usb.is_some() { usb_id(s) == usb } else { is_bt_headset(s) });
    let sound = sink.and_then(|s| {
        let address = bt_address(s);
        let mic = sources.iter().find(|m| {
            // the "monitor" of a sink is a source too, but it's what plays, not a mic
            let monitor = m["monitor_source"].as_str().is_some_and(|x| !x.is_empty())
                || m["name"].as_str().is_some_and(|name| name.ends_with(".monitor"))
                || m["properties"]["device.class"] == "monitor";
            !monitor && if address.is_some() { bt_address(m) == address } else { usb_id(m).is_some() && usb_id(m) == usb_id(s) }
        });
        let card = address.as_ref().and_then(|a| list("cards").iter().find(|c| bt_address(c).as_ref() == Some(a)));
        Some(Sound {
            usb,
            name: s["description"].as_str().unwrap_or("Headset").to_string(),
            out: level(s)?,
            mic: mic.and_then(level),
            address,
            card: card.and_then(parse_card),
        })
    });

    let mut playing: Vec<String> =
        list("sink_inputs").iter().filter(|i| i["corked"] == false).filter_map(app_name).collect();
    playing.sort();
    playing.dedup();
    let eq_loaded = sinks.iter().any(|s| s["name"] == EQ_IN);
    Ok(Snapshot { sound, playing, eq_loaded })
}

fn usb_id(v: &Value) -> Option<(u16, u16)> {
    let hex = |k: &str| u16::from_str_radix(v["properties"][k].as_str()?.strip_prefix("0x")?, 16).ok();
    Some((hex("device.vendor.id")?, hex("device.product.id")?))
}

fn bt_address(v: &Value) -> Option<String> {
    let a = v["properties"]["api.bluez5.address"].as_str()?;
    (!a.is_empty()).then(|| a.to_string())
}

/// Bluetooth speakers and cars are not headsets; PipeWire tells them apart by form factor.
fn is_bt_headset(v: &Value) -> bool {
    bt_address(v).is_some()
        && matches!(
            v["properties"]["device.form_factor"].as_str().or(v["properties"]["api.bluez5.icon"].as_str()),
            Some("headset" | "headphone" | "hands-free" | "audio-headset" | "audio-headphones")
        )
}

fn level(v: &Value) -> Option<Level> {
    let percent = v["volume"].as_object()?.values().find_map(|c| c["value_percent"].as_str()?.trim_end_matches('%').trim().parse().ok())?;
    Some(Level { id: v["name"].as_str()?.to_string(), percent, muted: v["mute"].as_bool()? })
}

fn parse_card(c: &Value) -> Option<Card> {
    let profiles = c["profiles"]
        .as_object()?
        .iter()
        .filter(|(id, p)| *id != "off" && p["available"] != false)
        .map(|(id, p)| (id.clone(), profile_label(id, p["description"].as_str().unwrap_or(id))))
        .collect();
    Some(Card { id: c["name"].as_str()?.to_string(), active: c["active_profile"].as_str()?.to_string(), profiles })
}

/// "High Fidelity Playback (A2DP Sink, codec LDAC)" -> "Music: LDAC"
fn profile_label(id: &str, description: &str) -> String {
    let codec = description.rsplit_once("codec ").map(|(_, c)| c.trim_end_matches(')'));
    match codec {
        Some(c) if id.starts_with("a2dp") => format!("Music: {c}"),
        Some(c) if id.starts_with("headset") => format!("Calls, with mic: {c}"),
        _ => description.to_string(),
    }
}

fn app_name(input: &Value) -> Option<String> {
    let p = &input["properties"];
    if p["node.name"] == EQ_OUT {
        return None;
    }
    ["application.name", "application.process.binary", "node.name"]
        .iter()
        .find_map(|k| p[*k].as_str().filter(|s| !s.trim().is_empty()))
        .map(str::to_string)
}

#[derive(Clone, Debug)]
pub enum Cmd {
    Volume(u32),
    Mute(bool),
    MicVolume(u32),
    MicMute(bool),
    Profile(String),
    /// the equalizer while a slider is being dragged; not saved yet
    Preview(Gains),
    /// the settings changed
    Refresh,
}

impl Cmd {
    /// An input can change while the output stays connected.
    pub fn target<'a>(&self, sound: &'a Sound) -> Option<&'a str> {
        match self {
            Self::MicVolume(_) | Self::MicMute(_) => Some(&sound.mic.as_ref()?.id),
            Self::Profile(_) => Some(&sound.card.as_ref()?.id),
            Self::Volume(_) | Self::Mute(_) => Some(&sound.out.id),
            Self::Preview(_) | Self::Refresh => None,
        }
    }
}

pub fn run(cmd: &Cmd, s: &Sound) -> Result<()> {
    let percent = |v: &u32| format!("{}%", v.min(&100));
    let flag = |on: &bool| if *on { "1" } else { "0" }.to_string();
    let mic = || s.mic.as_ref().map(|m| m.id.as_str()).context("this headset has no microphone right now");
    let (verb, id, value) = match cmd {
        Cmd::Volume(v) => ("set-sink-volume", s.out.id.as_str(), percent(v)),
        Cmd::Mute(on) => ("set-sink-mute", s.out.id.as_str(), flag(on)),
        Cmd::MicVolume(v) => ("set-source-volume", mic()?, percent(v)),
        Cmd::MicMute(on) => ("set-source-mute", mic()?, flag(on)),
        Cmd::Profile(p) => {
            let card = s.card.as_ref().context("no Bluetooth codec to choose")?;
            ("set-card-profile", card.id.as_str(), p.clone())
        }
        Cmd::Preview(_) | Cmd::Refresh => return Ok(()),
    };
    let out = audio::device_output(audio::command("pactl"), &[verb, id, &value])?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

// -------------------------------------------------------------- equalizer

/// Bass and treble, the two-slider version. They move the four lowest and highest bands.
pub fn with_bass(mut g: Gains, db: f32) -> Gains {
    for (i, part) in [1.0, 0.75, 0.5, 0.25].into_iter().enumerate() {
        g[i] = db * part;
    }
    g
}

pub fn with_treble(mut g: Gains, db: f32) -> Gains {
    for (i, part) in [1.0, 0.75, 0.5, 0.25].into_iter().enumerate() {
        g[9 - i] = db * part;
    }
    g
}

/// Turned down by the strongest boost, or loud music would clip (crackle).
fn preamp(g: &Gains) -> f32 {
    10f32.powf(-g.iter().copied().fold(0.0, f32::max) / 20.0)
}

/// The PipeWire config of our filter. `filter.smart` makes WirePlumber put it in front of
/// this one sink by itself: no default device changes, and nothing is left behind.
fn config(sink: &str, name: &str, g: &Gains) -> String {
    let mut nodes = vec![json!({ "type": "builtin", "name": "pre", "label": "linear", "control": { "Mult": preamp(g), "Add": 0.0 } })];
    let mut links = Vec::new();
    for (i, (freq, _)) in BANDS.iter().enumerate() {
        let (label, q) = match i {
            0 => ("bq_lowshelf", 0.707),
            9 => ("bq_highshelf", 0.707),
            _ => ("bq_peaking", 1.41),
        };
        nodes.push(json!({ "type": "builtin", "name": format!("band{i}"), "label": label, "control": { "Freq": *freq as f32, "Q": q, "Gain": g[i] } }));
        let from = if i == 0 { "pre:Out".to_string() } else { format!("band{}:Out", i - 1) };
        links.push(json!({ "output": from, "input": format!("band{i}:In") }));
    }
    let title = format!("{name} (Rig Hub equalizer)");
    // PipeWire's config format takes plain JSON
    json!({
        "context.spa-libs": { "audio.convert.*": "audioconvert/libspa-audioconvert", "support.*": "support/libspa-support" },
        "context.modules": [
            { "name": "libpipewire-module-rt", "flags": ["ifexists", "nofail"] },
            { "name": "libpipewire-module-protocol-native" },
            { "name": "libpipewire-module-client-node" },
            { "name": "libpipewire-module-adapter" },
            { "name": "libpipewire-module-filter-chain", "args": {
                "node.description": title,
                "media.name": title,
                "filter.graph": { "nodes": nodes, "links": links },
                "audio.channels": 2,
                "audio.position": ["FL", "FR"],
                "capture.props": {
                    "node.name": EQ_IN,
                    "media.class": "Audio/Sink",
                    "filter.smart": true,
                    "filter.smart.name": "rig-hub-eq",
                    "filter.smart.target": { "node.name": sink },
                },
                "playback.props": { "node.name": EQ_OUT, "node.passive": true, "stream.dont-remix": true },
            } },
        ],
    })
    .to_string()
}

fn params(g: &Gains) -> String {
    let mut p = vec![json!("pre:Mult"), json!(preamp(g))];
    for (i, db) in g.iter().enumerate() {
        p.extend([json!(format!("band{i}:Gain")), json!(db)]);
    }
    json!({ "params": p }).to_string()
}

/// None = it can run here, else why not.
pub fn eq_problem() -> Option<String> {
    let version = audio::device_output(audio::command("wireplumber"), &["--version"]).ok();
    match version.map(|o| wireplumber_ok(&String::from_utf8_lossy(&o.stdout))) {
        Some(true) => None,
        _ => Some("The equalizer needs PipeWire with WirePlumber 0.5 or newer.".into()),
    }
}

/// From "Linked with libwireplumber 0.5.21". Older ones ignore `filter.smart`.
fn wireplumber_ok(text: &str) -> bool {
    let Some(v) = text.lines().filter_map(|l| l.rsplit_once("libwireplumber ")).map(|(_, v)| v.trim()).next_back() else {
        return false;
    };
    let mut n = v.split('.').map(|x| x.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= (0, 5)
}

/// A running equalizer. It ends with Rig Hub, even when Rig Hub is killed: the shell waits
/// for its input to close, which the kernel does for us.
pub struct Eq {
    child: Child,
    config: PathBuf,
    sink: String,
    gains: Gains,
    started: Instant,
}

impl Eq {
    fn start(sink: &str, name: &str, gains: Gains) -> Result<Self> {
        let path = crate::private_dir().context("no private folder for the equalizer's config")?.join(format!("rig-hub-eq-{}.conf", std::process::id()));
        if !crate::write_atomic(&path, config(sink, name, &gains), false) {
            bail!("couldn't write {}", path.display());
        }
        let child = audio::command("sh")
            .args(["-c", r#"pipewire -c "$1" & p=$!; read -r _; kill "$p""#, "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { child, config: path, sink: sink.into(), gains, started: Instant::now() })
    }

    fn set(&mut self, gains: Gains) -> Result<()> {
        let out = audio::device_output(audio::command("pw-cli"), &["set-param", EQ_IN, "Props", &params(&gains)])?;
        if !out.status.success() {
            bail!("pw-cli: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        self.gains = gains;
        Ok(())
    }
}

impl Drop for Eq {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.config);
    }
}

/// How long the filter may take to show up before it counts as failed.
const EQ_START: Duration = Duration::from_secs(8);
const EQ_TRIES: u8 = 3;

/// Keeps the running equalizer equal to what is wanted.
#[derive(Default)]
pub struct Equalizer {
    eq: Option<Eq>,
    failed: u8,
    /// rounds in a row with a filter that isn't ours
    foreign: u8,
}

impl Equalizer {
    /// `want` = (sink, headset name, gains), None = off. `loaded`: the filter is in PipeWire.
    pub fn apply(&mut self, want: Option<(&str, &str, Gains)>, loaded: bool) -> Result<()> {
        let Some((sink, name, gains)) = want else {
            self.eq = None;
            self.failed = 0;
            return Ok(());
        };
        if let Some(eq) = &mut self.eq
            && eq.sink == sink
        {
            if loaded {
                self.failed = 0;
                // a filter that only just started has the gains it was started with
                return if eq.gains == gains { Ok(()) } else { eq.set(gains) };
            }
            if eq.started.elapsed() < EQ_START {
                return Ok(());
            }
            self.failed += 1;
        }
        let ours = self.eq.take().is_some();
        if self.failed >= EQ_TRIES {
            bail!("The equalizer doesn't start. Turn it off and on to try again.");
        }
        // without one of ours, a loaded filter belongs to another Rig Hub window; and our own
        // old one needs a moment to go away
        if loaded && !ours {
            self.foreign = self.foreign.saturating_add(1);
            if self.foreign > 2 {
                bail!("Another Rig Hub is running the equalizer. Change it there.");
            }
            return Ok(());
        }
        self.foreign = 0;
        self.eq = Some(Eq::start(sink, name, gains)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        // cut down from real `pactl -f json list` output (PipeWire 1.6)
        let vol = |p: &str| json!({ "front-left": { "value": 1, "value_percent": p, "db": "0 dB" } });
        json!({
            "sinks": [
                { "name": "yeti", "description": "Blue", "mute": false, "volume": vol("40%"),
                  "properties": { "device.vendor.id": "0x046d", "device.product.id": "0x0ab7" } },
                { "name": "g535", "description": "G535 Gaming Headset", "mute": true, "volume": vol("55%"),
                  "properties": { "device.vendor.id": "0x046d", "device.product.id": "0x0ac4" } },
                { "name": "speaker", "description": "Box", "mute": false, "volume": vol("10%"),
                  "properties": { "api.bluez5.address": "AA:AA", "device.form_factor": "speaker" } },
                { "name": "buds", "description": "Buds", "mute": false, "volume": vol("69%"),
                  "properties": { "device.vendor.id": "bluetooth:02b0", "device.product.id": "0x0000",
                                  "api.bluez5.address": "BB:BB", "device.form_factor": "headset" } },
            ],
            "sources": [
                { "name": "g535.monitor", "mute": false, "volume": vol("100%"), "monitor_source": "g535",
                  "properties": { "device.vendor.id": "0x046d", "device.product.id": "0x0ac4" } },
                { "name": "g535.mic", "mute": false, "volume": vol("80%"), "monitor_source": "",
                  "properties": { "device.vendor.id": "0x046d", "device.product.id": "0x0ac4" } },
                { "name": "buds.mic", "mute": false, "volume": vol("30%"), "monitor_source": "",
                  "properties": { "api.bluez5.address": "BB:BB" } },
            ],
            "cards": [{ "name": "card.buds", "active_profile": "a2dp-sink",
                "properties": { "api.bluez5.address": "BB:BB" },
                "profiles": {
                    "off": { "description": "Off", "available": true },
                    "a2dp-sink": { "description": "High Fidelity Playback (A2DP Sink, codec LDAC)", "available": true },
                    "a2dp-sink-aac": { "description": "High Fidelity Playback (A2DP Sink, codec AAC)", "available": false },
                    "headset-head-unit": { "description": "Headset Head Unit (HSP/HFP, codec MSBC)", "available": true },
                } }],
            "sink_inputs": [
                { "corked": false, "properties": { "application.name": "Vivaldi", "node.name": "x" } },
                { "corked": false, "properties": { "node.name": "java" } },
                { "corked": true, "properties": { "application.name": "Paused" } },
                { "corked": false, "properties": { "node.name": EQ_OUT } },
            ],
        })
        .to_string()
    }

    #[test]
    fn the_usb_headset_wins_and_gets_its_own_mic() {
        let s = parse(&sample(), Some((0x046d, 0x0ac4))).unwrap();
        let sound = s.sound.unwrap();
        assert_eq!(sound.out, Level { id: "g535".into(), percent: 55, muted: true });
        assert_eq!(sound.mic.unwrap().id, "g535.mic");
        assert_eq!((sound.address, sound.card), (None, None));
        assert_eq!(s.playing, ["Vivaldi", "java"]);
        assert!(!s.eq_loaded);
    }

    #[test]
    fn a_monitor_without_monitor_source_is_not_the_headset_mic() {
        let mut v: Value = serde_json::from_str(&sample()).unwrap();
        v["sources"][0]["monitor_source"] = Value::Null;
        v["sources"][0]["mute"] = json!(true);
        let s = parse(&v.to_string(), Some((0x046d, 0x0ac4))).unwrap().sound.unwrap();
        let mic = s.mic.unwrap();
        assert_eq!(mic.id, "g535.mic");
        assert!(!mic.muted);
    }

    #[test]
    fn queued_mic_edits_cannot_follow_a_new_source_on_the_same_output() {
        let s = parse(&sample(), Some((0x046d, 0x0ac4))).unwrap().sound.unwrap();
        let mut changed = s.clone();
        changed.mic.as_mut().unwrap().id = "replacement".into();
        for cmd in [Cmd::MicMute(true), Cmd::MicVolume(80)] {
            assert_ne!(cmd.target(&s), cmd.target(&changed));
        }
        assert_eq!(Cmd::Mute(true).target(&changed), Some("g535"));
    }

    #[test]
    fn without_one_a_bluetooth_headset_is_used_but_never_a_speaker() {
        let sound = parse(&sample(), None).unwrap().sound.unwrap();
        assert_eq!((sound.name.as_str(), sound.address.as_deref()), ("Buds", Some("BB:BB")));
        assert_eq!(sound.mic.unwrap().id, "buds.mic");
        let labels: Vec<_> = sound.card.unwrap().profiles.into_iter().map(|(_, l)| l).collect();
        assert_eq!(labels, ["Music: LDAC", "Calls, with mic: MSBC"]);
    }

    #[test]
    fn a_usb_headset_without_sound_never_borrows_the_bluetooth_one() {
        assert_eq!(parse(&sample(), Some((0x1b1c, 0x0a97))).unwrap().sound, None);
    }

    #[test]
    fn another_rig_hubs_equalizer_is_left_alone_and_reported() {
        let mut eq = Equalizer::default();
        let want = Some(("sink", "x", [0.0; 10]));
        // our own old filter may need a moment to go away
        assert!(eq.apply(want, true).is_ok() && eq.apply(want, true).is_ok());
        assert!(eq.apply(want, true).unwrap_err().to_string().contains("Another Rig Hub"));
        assert!(eq.eq.is_none());
    }

    #[test]
    fn nothing_to_control_is_not_an_error() {
        assert_eq!(parse("{}", None).unwrap(), Snapshot::default());
        assert!(parse("", None).is_err());
    }

    #[test]
    fn the_config_names_the_sink_safely_and_has_every_band() {
        let odd = r#"a"b\c { } ="#;
        let v: Value = serde_json::from_str(&config(odd, odd, &PRESETS[2].1)).unwrap();
        let args = &v["context.modules"][4]["args"];
        assert_eq!(args["capture.props"]["filter.smart.target"]["node.name"], odd);
        assert_eq!(args["filter.graph"]["nodes"].as_array().unwrap().len(), 11);
        assert_eq!(args["filter.graph"]["links"].as_array().unwrap().len(), 10);
    }

    #[test]
    fn boosts_are_paid_for_up_front_and_cuts_are_not() {
        assert_eq!(preamp(&[0.0; 10]), 1.0);
        assert_eq!(preamp(&[-12.0; 10]), 1.0);
        assert!((preamp(&with_bass([0.0; 10], 6.0)) - 0.501).abs() < 0.001);
    }

    #[test]
    fn bass_and_treble_leave_the_middle_alone() {
        let g = with_treble(with_bass([1.0; 10], 12.0), -12.0);
        assert_eq!(g, [12.0, 9.0, 6.0, 3.0, 1.0, 1.0, -3.0, -6.0, -9.0, -12.0]);
    }

    #[test]
    fn old_wireplumber_is_refused() {
        assert!(wireplumber_ok("wireplumber\nCompiled with libwireplumber 0.5.21\nLinked with libwireplumber 0.5.21\n"));
        assert!(!wireplumber_ok("Linked with libwireplumber 0.4.17"));
        assert!(!wireplumber_ok(""));
    }


    /// Needs a PipeWire session. It plays into a throwaway sink, never a real device:
    /// `cargo test -- --ignored live_equalizer`
    #[test]
    #[ignore]
    fn live_equalizer_attaches_changes_and_goes_away() {
        let pactl = |args: &[&str]| {
            let o = audio::device_output(audio::command("pactl"), args).unwrap();
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let wait = |loaded: bool| {
            (0..40).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                snapshot(None).unwrap().eq_loaded == loaded
            })
        };
        assert_eq!(eq_problem(), None);
        let default = pactl(&["get-default-sink"]);
        let module = pactl(&["load-module", "module-null-sink", "sink_name=rig_hub_test"]);
        let mut eq = Equalizer::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            eq.apply(Some(("rig_hub_test", r#"Te"st"#, [0.0; 10])), false).unwrap();
            assert!(wait(true), "the filter never showed up");
            eq.apply(Some(("rig_hub_test", "x", PRESETS[0].1)), true).unwrap();
            let dump = audio::device_output(audio::command("pw-cli"), &["enum-params", EQ_IN, "Props"]).unwrap();
            let dump = String::from_utf8_lossy(&dump.stdout).into_owned();
            let after = dump.split("band5:Gain").nth(1).unwrap_or_default();
            assert!(after.lines().nth(1).unwrap_or_default().contains("4"), "{dump}");
            let links = audio::device_output(audio::command("pw-link"), &["-l"]).unwrap();
            let links = String::from_utf8_lossy(&links.stdout).into_owned();
            let sink = links.split("rig_hub_test:playback_FL").nth(1).unwrap_or_default();
            assert!(sink.lines().nth(1).unwrap_or_default().contains(EQ_OUT), "{links}");
            assert_eq!(pactl(&["get-default-sink"]), default, "the default device must not change");
            eq.apply(None, true).unwrap();
            assert!(wait(false), "the filter stayed behind");
        }));
        drop(eq);
        pactl(&["unload-module", &module]);
        result.unwrap();
    }
    proptest::proptest! {
        #[test]
        fn odd_output_never_panics(text in ".{0,200}", name in ".{0,20}", pct in ".{0,6}") {
            let _ = parse(&text, None);
            let _ = wireplumber_ok(&text);
            let _ = profile_label(&name, &text);
            let v = json!({ "sinks": [{ "name": name, "mute": false, "volume": { "x": { "value_percent": pct } },
                "properties": { "api.bluez5.address": name, "device.form_factor": "headset", "device.vendor.id": pct } }],
                "sink_inputs": text, "cards": [{ "profiles": name }] });
            let _ = parse(&v.to_string(), Some((1, 2)));
        }
    }
}
