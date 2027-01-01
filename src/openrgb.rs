//! A client for OpenRGB's SDK server: the list of lights, and colors for them. OpenRGB is only the
//! driver here; the effects are our own (`lights.rs`). Protocol: OpenRGB's Documentation/OpenRGBSDK.md.

use anyhow::{Context as _, Result, bail};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub const PORT: u16 = 6742;
/// The newest protocol we speak; the server may speak less. 3 (OpenRGB 0.7) is the oldest.
const VERSION: u32 = 6;
const OLDEST: u32 = 3;
/// OpenRGB's own limit for one packet.
const MAX_PACKET: usize = 8 * 1024 * 1024;

const COUNT: u32 = 0;
const DATA: u32 = 1;
const ACK: u32 = 10;
const PROTOCOL: u32 = 40;
const NAME: u32 = 50;
const LIST_UPDATED: u32 = 100;
const DETECTION_COMPLETE: u32 = 103;
const RESCAN: u32 = 140;
pub const RESIZE_ZONE: u32 = 1000;
const UPDATE_LEDS: u32 = 1050;
const UPDATE_MODE: u32 = 1101;

const HAS_PER_LED_COLOR: u32 = 1 << 5;
const AUTOMATIC_SAVE: u32 = 1 << 9;
const COLORS_PER_LED: u32 = 1;
const ONE_COLOR: u32 = 1;

pub type Rgb = [u8; 3];

/// One device with lights, as the server describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Controller {
    /// what the server wants to see in every packet about it
    pub id: u32,
    pub kind: i32,
    pub name: String,
    pub serial: String,
    pub location: String,
    pub zones: Vec<Zone>,
    pub leds: usize,
    /// the mode that takes one color per light
    pub direct: Option<Direct>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub name: String,
    /// how many colors it takes
    pub leds: usize,
    /// how many lights are connected: more than `leds` on a strip that only shows one color
    pub connected: usize,
    /// how many lights the user may say are connected here; the same number twice = fixed
    pub min: usize,
    pub max: usize,
    /// for a grid like a keyboard: where each light is, 0 to 1 from left to right
    pub x: Option<Vec<f32>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Direct {
    index: u32,
    /// the mode as the server sent it, with "one color per light" chosen
    data: Vec<u8>,
    /// the device writes each change to its own memory, which wears out: no animations
    pub saves: bool,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).context("OpenRGB's answer is cut off")?;
        self.0 = b;
        Ok(a)
    }
    fn u16(&mut self) -> Result<usize> {
        Ok(usize::from(u16::from_le_bytes(self.take(2)?.try_into()?)))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn text(&mut self) -> Result<String> {
        let n = self.u16()?;
        let b = self.take(n)?;
        // real names are short, and a page full of endless ones would hang
        Ok(String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).trim().chars().take(200).collect())
    }
}

/// (name, flags, the same bytes with "one color per light" chosen)
fn mode(r: &mut Reader, version: u32) -> Result<(String, u32, Vec<u8>)> {
    let start = r.0;
    let name = r.text()?;
    if version < 6 {
        r.u32()?; // value
    }
    let flags = r.u32()?;
    // speed min/max, brightness min/max, colors min/max, speed, brightness, direction
    r.take(9 * 4)?;
    let color_mode = start.len() - r.0.len();
    r.u32()?;
    let colors = r.u16()?;
    r.take(colors * 4)?;
    let mut data = start[..start.len() - r.0.len()].to_vec();
    data[color_mode..color_mode + 4].copy_from_slice(&COLORS_PER_LED.to_le_bytes());
    Ok((name, flags, data))
}

/// Where each light of a grid is, from left to right. None when the grid makes no sense.
fn grid(b: &[u8], leds: usize) -> Option<Vec<f32>> {
    let mut words = b.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w) as usize);
    let (h, w) = (words.next()?, words.next()?);
    let cells: Vec<usize> = words.collect();
    // more lights than places is nonsense too, and would only reserve memory
    if w < 2 || h.checked_mul(w)? != cells.len() || leds > cells.len() {
        return None;
    }
    let mut x = vec![0.0; leds];
    for (i, led) in cells.iter().enumerate() {
        if let Some(x) = x.get_mut(*led) {
            *x = (i % w) as f32 / (w - 1) as f32;
        }
    }
    Some(x)
}

fn zone(r: &mut Reader, version: u32) -> Result<Zone> {
    let name = r.text()?;
    r.u32()?; // type
    let (min, max, connected) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
    let mut leds = connected;
    // the count of every light travels as 16 bits elsewhere
    if leds > usize::from(u16::MAX) {
        bail!("OpenRGB names a part with {leds} lights.");
    }
    let n = r.u16()?;
    let x = grid(r.take(n)?, leds);
    if version >= 4 {
        for _ in 0..r.u16()? {
            r.text()?;
            r.take(3 * 4)?;
            if version >= 6 {
                let n = r.u16()?;
                r.take(n + 4)?;
            }
        }
    }
    // a strip that only takes one color: OpenRGB names its real length, but has one light for it
    if version >= 5 && r.u32()? & ONE_COLOR != 0 {
        leds = leds.min(1);
    }
    if version >= 6 {
        r.u32()?; // active mode
        for _ in 0..r.u16()? {
            mode(r, version)?;
        }
        r.text()?; // the name the user gave it
    }
    Ok(Zone { name, leds, connected, min, max, x })
}

fn controller(id: u32, data: &[u8], version: u32) -> Result<Controller> {
    let r = &mut Reader(data);
    r.u32()?; // size
    let kind = r.u32()? as i32;
    let name = r.text()?;
    let _vendor = r.text()?;
    let _description = r.text()?;
    let _version = r.text()?;
    let serial = r.text()?;
    let location = r.text()?;
    let modes = r.u16()?;
    r.u32()?; // active mode
    let mut all = Vec::new();
    for _ in 0..modes {
        all.push(mode(r, version)?);
    }
    // "Direct" is meant for this; "Custom" and a few "Static" ones also take a color per light
    let per_led = |m: &(String, u32, Vec<u8>)| m.1 & HAS_PER_LED_COLOR != 0;
    let index = all.iter().position(|m| per_led(m) && m.0 == "Direct")
        .or_else(|| all.iter().position(|m| per_led(m) && m.1 & AUTOMATIC_SAVE == 0))
        .or_else(|| all.iter().position(per_led));
    let direct = index.map(|i| {
        let (_, flags, data) = all.swap_remove(i);
        Direct { index: i as u32, data, saves: flags & AUTOMATIC_SAVE != 0 }
    });
    let mut zones = Vec::new();
    for _ in 0..r.u16()? {
        zones.push(zone(r, version)?);
    }
    for _ in 0..r.u16()? {
        r.text()?;
        if version < 6 {
            r.u32()?; // value
        }
    }
    let leds = r.u16()?;
    if zones.iter().map(|z| z.leds).sum::<usize>() > leds {
        bail!("OpenRGB's numbers for {name} don't add up.");
    }
    Ok(Controller { id, kind, name, serial, location, zones, leds, direct })
}

fn packet(device: u32, id: u32, data: &[u8]) -> Vec<u8> {
    let mut p = b"ORGB".to_vec();
    for v in [device, id, data.len() as u32] {
        p.extend(v.to_le_bytes());
    }
    p.extend(data);
    p
}

/// `data` with its total size in front, as the bigger packets want it.
fn sized(data: &[u8]) -> Vec<u8> {
    let mut d = (data.len() as u32 + 4).to_le_bytes().to_vec();
    d.extend(data);
    d
}

fn led_data(colors: &[Rgb]) -> Vec<u8> {
    let mut d = (colors.len() as u16).to_le_bytes().to_vec();
    for [r, g, b] in colors {
        d.extend([*r, *g, *b, 0]);
    }
    sized(&d)
}

struct Packet {
    device: u32,
    id: u32,
    data: Vec<u8>,
}

/// The first whole packet in `buf`, taken out of it.
fn next_packet(buf: &mut Vec<u8>) -> Result<Option<Packet>> {
    let Some((head, rest)) = buf.split_at_checked(16) else { return Ok(None) };
    if &head[..4] != b"ORGB" {
        bail!("What answers on port {PORT} isn't OpenRGB.");
    }
    let word = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let (device, id, size) = (word(4), word(8), word(12) as usize);
    if size > MAX_PACKET {
        bail!("OpenRGB sent a packet of {size} bytes.");
    }
    if rest.len() < size {
        return Ok(None);
    }
    let data = rest[..size].to_vec();
    buf.drain(..16 + size);
    Ok(Some(Packet { device, id, data }))
}

/// Something the server said by itself.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// the lights changed: ask for the list again
    List,
    /// the search for lights is over
    Found,
    /// it refused what we sent: the device and the kind of packet
    Refused(u32, u32),
}

pub struct Client {
    sock: TcpStream,
    buf: Vec<u8>,
    version: u32,
    /// said while we waited for an answer
    missed: Option<Event>,
}

impl Client {
    /// None = nothing listens there.
    pub fn connect(port: u16) -> Result<Option<Self>> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let Ok(sock) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else { return Ok(None) };
        sock.set_nodelay(true)?;
        sock.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut c = Self { sock, buf: Vec::new(), version: 0, missed: None };
        c.send(0, PROTOCOL, &VERSION.to_le_bytes())?;
        // the first versions of OpenRGB don't answer this at all
        let answer = c.wait(PROTOCOL, 0).context("OpenRGB doesn't answer")?;
        c.version = Reader(&answer).u32()?.min(VERSION);
        if c.version < OLDEST {
            bail!("This OpenRGB is too old. Version 1.0 or newer works best.");
        }
        // said before we knew the version; the list is read now anyway
        c.missed = None;
        c.send(0, NAME, b"Rig Hub\0")?;
        Ok(Some(c))
    }

    fn send(&mut self, device: u32, id: u32, data: &[u8]) -> Result<()> {
        self.sock.write_all(&packet(device, id, data)).context("Lost the connection to OpenRGB")
    }

    /// One packet, or None when none came within `wait`.
    fn recv(&mut self, wait: Duration) -> Result<Option<Packet>> {
        let end = Instant::now() + wait;
        loop {
            if let Some(p) = next_packet(&mut self.buf)? {
                return Ok(Some(p));
            }
            // a timeout of 0 would mean "forever"
            let left = end.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
            self.sock.set_read_timeout(Some(left))?;
            let mut chunk = [0; 16 * 1024];
            match self.sock.read(&mut chunk) {
                Ok(0) => bail!("OpenRGB closed the connection."),
                Ok(n) => self.buf.extend(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e).context("Lost the connection to OpenRGB"),
            }
            if Instant::now() >= end {
                return next_packet(&mut self.buf);
            }
        }
    }

    /// Before protocol 6 nothing says that a search is over, so any new list may be from one.
    fn list_updated(&self) -> Event {
        if self.version < 6 { Event::Found } else { Event::List }
    }

    /// The answer to a question. `event` tells what the server said in between about the list.
    fn wait(&mut self, id: u32, device: u32) -> Result<Vec<u8>> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            match self.recv(Duration::from_millis(500))? {
                Some(p) if p.id == id && p.device == device => return Ok(p.data),
                // no such device any more: the list just changed
                Some(p) if p.id == ACK && p.device == device && refused(&p.data) == Some(id) => break,
                Some(p) if p.id == DETECTION_COMPLETE => self.missed = Some(Event::Found),
                Some(p) if p.id == LIST_UPDATED => {
                    let e = self.list_updated();
                    if self.missed != Some(Event::Found) {
                        self.missed = Some(e);
                    }
                }
                _ => {}
            }
        }
        bail!("OpenRGB didn't answer.")
    }

    pub fn list(&mut self) -> Result<Vec<Controller>> {
        self.send(0, COUNT, &[])?;
        let data = self.wait(COUNT, 0)?;
        let r = &mut Reader(&data);
        let n = r.u32()?.min(1000);
        let ids: Vec<u32> = if self.version >= 6 { (0..n).map(|_| r.u32()).collect::<Result<_>>()? } else { (0..n).collect() };
        let (mut all, mut odd) = (Vec::new(), None);
        // whatever answers on the port could go on forever
        let (end, mut total) = (Instant::now() + Duration::from_secs(10), 0);
        for id in ids {
            self.send(id, DATA, &self.version.to_le_bytes())?;
            let data = self.wait(DATA, id)?;
            total += data.len();
            if total > MAX_PACKET || Instant::now() >= end {
                bail!("OpenRGB's list of lights is too long or too slow.");
            }
            match controller(id, &data, self.version) {
                Ok(c) => all.push(c),
                // one device we can't read must not take the others with it
                Err(e) => {
                    eprintln!("lights: skipped device {id}: {e:#}");
                    odd = Some(e);
                }
            }
        }
        match odd {
            Some(e) if all.is_empty() => Err(e),
            _ => Ok(all),
        }
    }

    /// What happened within `wait`; returns early when something did.
    pub fn event(&mut self, wait: Duration) -> Result<Option<Event>> {
        if let Some(e) = self.missed.take() {
            return Ok(Some(e));
        }
        let end = Instant::now() + wait;
        loop {
            let Some(p) = self.recv(end.saturating_duration_since(Instant::now()))? else { return Ok(None) };
            match p.id {
                LIST_UPDATED => return Ok(Some(self.list_updated())),
                DETECTION_COMPLETE => return Ok(Some(Event::Found)),
                ACK if let Some(what) = refused(&p.data) => return Ok(Some(Event::Refused(p.device, what))),
                // a steady stream of these must not hold us here
                _ if Instant::now() >= end => return Ok(None),
                _ => {}
            }
        }
    }

    pub fn rescan(&mut self) -> Result<()> {
        self.send(0, RESCAN, &[])
    }

    /// Switch a device to the mode that takes our colors.
    pub fn take_over(&mut self, id: u32, d: &Direct) -> Result<()> {
        let mut data = d.index.to_le_bytes().to_vec();
        data.extend(&d.data);
        self.send(id, UPDATE_MODE, &sized(&data))
    }

    pub fn colors(&mut self, id: u32, colors: &[Rgb]) -> Result<()> {
        self.send(id, UPDATE_LEDS, &led_data(colors))
    }

    pub fn resize(&mut self, id: u32, zone: u32, leds: u32) -> Result<()> {
        let mut data = zone.to_le_bytes().to_vec();
        data.extend(leds.to_le_bytes());
        self.send(id, RESIZE_ZONE, &data)
    }
}

/// The packet a server refused, from its acknowledgement.
fn refused(ack: &[u8]) -> Option<u32> {
    let r = &mut Reader(ack);
    let id = r.u32().ok()?;
    (r.u32().ok()? != 0).then_some(id)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn text(s: &str) -> Vec<u8> {
        let mut d = (s.len() as u16 + 1).to_le_bytes().to_vec();
        d.extend(s.as_bytes());
        d.push(0);
        d
    }

    fn a_mode(name: &str, flags: u32, version: u32) -> Vec<u8> {
        let mut d = text(name);
        if version < 6 {
            d.extend(77u32.to_le_bytes());
        }
        d.extend(flags.to_le_bytes());
        for v in 1..=9u32 {
            d.extend(v.to_le_bytes());
        }
        d.extend(2u32.to_le_bytes());
        d.extend(1u16.to_le_bytes());
        d.extend([1, 2, 3, 0]);
        d
    }

    /// A device with a strip of three lights and a grid of 2x2 with one hole.
    pub fn a_controller(version: u32) -> Vec<u8> {
        let mut d = 4u32.to_le_bytes().to_vec();
        for s in ["Fans", "Maker", "", "1.0", "S1", "HID: /dev/hidraw3"] {
            d.extend(text(s));
        }
        d.extend(2u16.to_le_bytes());
        d.extend(0u32.to_le_bytes());
        d.extend(a_mode("Static", 1 << 6, version));
        d.extend(a_mode("Direct", HAS_PER_LED_COLOR, version));
        d.extend(2u16.to_le_bytes());
        for (name, leds, matrix) in [("Strip", 3u32, vec![]), ("Grid", 3, vec![2u32, 2, 0, 1, u32::MAX, 2])] {
            d.extend(text(name));
            for v in [1, 0, 40, leds] {
                d.extend(v.to_le_bytes());
            }
            d.extend((matrix.len() as u16 * 4).to_le_bytes());
            matrix.iter().for_each(|v| d.extend(v.to_le_bytes()));
            if version >= 4 {
                d.extend(1u16.to_le_bytes());
                d.extend(text("Part"));
                d.extend([0; 12]);
                if version >= 6 {
                    d.extend([0; 6]);
                }
            }
            if version >= 5 {
                d.extend([0; 4]);
            }
            if version >= 6 {
                d.extend([0; 4]);
                d.extend(1u16.to_le_bytes());
                d.extend(a_mode("Zone mode", 0, version));
                d.extend(text(""));
            }
        }
        d.extend(6u16.to_le_bytes());
        for i in 0..6 {
            d.extend(text(&format!("LED {i}")));
            if version < 6 {
                d.extend([0; 4]);
            }
        }
        d.extend(6u16.to_le_bytes());
        d.extend([0; 24]);
        sized(&d)
    }

    #[test]
    fn a_device_is_read_in_every_protocol() {
        for v in OLDEST..=VERSION {
            let c = controller(9, &a_controller(v), v).unwrap();
            assert_eq!((c.id, c.kind, c.name.as_str(), c.serial.as_str(), c.leds), (9, 4, "Fans", "S1", 6), "{v}");
            assert_eq!(c.zones[0], Zone { name: "Strip".into(), leds: 3, connected: 3, min: 0, max: 40, x: None });
            assert_eq!(c.zones[1].x, Some(vec![0.0, 1.0, 1.0]));
            let d = c.direct.unwrap();
            assert_eq!((d.index, d.saves), (1, false));
            // everything goes back as it came, but with one color per light
            let mut want = a_mode("Direct", HAS_PER_LED_COLOR, v);
            let at = want.len() - 10;
            want[at] = 1;
            assert_eq!(d.data, want);
        }
    }

    /// An MSI header for a strip that shows one color: 30 lights by name, one in the list.
    #[test]
    fn a_strip_with_one_color_counts_as_one_light() {
        let strip = |leds: u32| {
            let mut d = text("JRAINBOW1");
            for v in [0, 0, 30, leds] {
                d.extend(v.to_le_bytes());
            }
            d.extend([0; 4]); // no grid, no segments
            d.extend(ONE_COLOR.to_le_bytes());
            zone(&mut Reader(&d), 5).unwrap()
        };
        // none connected yet: the user has to be able to say how many
        assert_eq!([0, 1, 30].map(|n| (strip(n).leds, strip(n).connected, strip(n).max)), [(0, 0, 30), (1, 1, 30), (1, 30, 30)]);
    }

    #[test]
    fn a_grid_reserves_no_memory_for_lights_it_has_no_place_for() {
        let b: Vec<u8> = [1u32, 2, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(grid(&b, 2), Some(vec![0.0, 1.0]));
        assert_eq!(grid(&b, 65_535), None);
    }

    #[test]
    fn packets_are_cut_out_of_the_stream() {
        let mut buf = packet(3, UPDATE_LEDS, &led_data(&[[1, 2, 3]]));
        assert_eq!(buf, [b"ORGB".as_slice(), &[3, 0, 0, 0, 0x1A, 4, 0, 0, 10, 0, 0, 0], &[10, 0, 0, 0, 1, 0, 1, 2, 3, 0]].concat());
        let rest = buf.split_off(20);
        assert!(next_packet(&mut buf).unwrap().is_none());
        buf.extend(rest);
        buf.extend(b"ORGB");
        let p = next_packet(&mut buf).unwrap().unwrap();
        assert_eq!((p.device, p.id, p.data.len()), (3, UPDATE_LEDS, 10));
        assert_eq!(buf, b"ORGB");
        assert!(next_packet(&mut b"HTTP/1.1 400 Bad Request".to_vec()).is_err());
    }

    #[test]
    fn a_server_says_what_it_refused_and_when_to_send_all_again() {
        for (version, want) in [(5u32, Event::Found), (6, Event::List)] {
            let server = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = server.local_addr().unwrap().port();
            let t = std::thread::spawn(move || {
                let (mut s, _) = server.accept().unwrap();
                s.write_all(&packet(0, PROTOCOL, &version.to_le_bytes())).unwrap();
                s.write_all(&packet(0, LIST_UPDATED, &[])).unwrap();
                for id in [RESIZE_ZONE, UPDATE_LEDS] {
                    s.write_all(&packet(3, ACK, &[id.to_le_bytes(), 1u32.to_le_bytes()].concat())).unwrap();
                }
                // stay until the client is gone
                _ = s.read_to_end(&mut Vec::new());
            });
            let mut c = Client::connect(port).unwrap().unwrap();
            let mut next = || c.event(Duration::from_secs(5)).unwrap();
            assert_eq!(next(), Some(want));
            assert_eq!(next(), Some(Event::Refused(3, RESIZE_ZONE)));
            assert_eq!(next(), Some(Event::Refused(3, UPDATE_LEDS)));
            drop(c);
            t.join().unwrap();
        }
    }

    /// Needs a running server. Only asks, sends no colors.
    #[test]
    #[ignore]
    fn the_real_list() {
        let mut c = Client::connect(PORT).unwrap().expect("no server");
        println!("protocol {}", c.version);
        for d in c.list().unwrap() {
            let zones: Vec<_> = d.zones.iter().map(|z| (&z.name, z.leds, z.min, z.max, z.x.is_some())).collect();
            println!("{} kind {} {:?} serial {:?} at {:?} leds {} direct {:?}\n    {zones:?}", d.id, d.kind, d.name, d.serial, d.location, d.leds, d.direct.map(|m| (m.index, m.saves)));
        }
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn no_answer_breaks_the_reader(data: Vec<u8>, v in OLDEST..=VERSION) {
                let _ = controller(0, &data, v);
                let _ = next_packet(&mut data.clone());
                let _ = refused(&data);
            }

            #[test]
            fn a_damaged_device_never_panics(at in 0usize..400, byte: u8, cut in 0usize..400, v in OLDEST..=VERSION) {
                let mut d = a_controller(v);
                if let Some(b) = d.get_mut(at) {
                    *b = byte;
                }
                if let Ok(c) = controller(0, &d, v) {
                    prop_assert!(c.zones.iter().map(|z| z.leds).sum::<usize>() <= c.leds);
                }
                d.truncate(cut);
                let _ = controller(0, &d, v);
            }
        }
    }
}
