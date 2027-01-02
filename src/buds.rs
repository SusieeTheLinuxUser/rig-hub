//! The battery of the left earbud, the right one and the case, for Xiaomi and Redmi earbuds.
//! Bluetooth itself has one number for the pair; these have a channel of their own for more.
//! How it works is known from Gadgetbridge's support for Redmi Buds. Rig Hub only asks there,
//! it never changes a setting.

use crate::audio::{BudLevel, Buds};
use crate::mouse::zbus_timeout;
use anyhow::{Context as _, Result, bail};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

const UUID: &str = "0000fd2d-0000-1000-8000-00805f9b34fb";

// ------------------------------------------------------------- messages

const HEAD: [u8; 3] = [0xFE, 0xDC, 0xBA];
const TAIL: u8 = 0xEF;
/// this bit in the kind of a message: it is a question, not an answer
const ASKS: u8 = 0x40;
const ASK: u8 = 0xC4;
const ANSWER: u8 = 0x04;

const INFO: u8 = 0x02;
const STATUS: u8 = 0x0E;
const CHALLENGE: u8 = 0x50;
const CONFIRM: u8 = 0x51;
const SETTINGS: u8 = 0xF4;

#[derive(Debug, PartialEq)]
struct Message {
    kind: u8,
    what: u8,
    number: u8,
    data: Vec<u8>,
}

fn encode(kind: u8, what: u8, number: u8, data: &[u8]) -> Vec<u8> {
    let mut body = if kind & ASKS == 0 { vec![0, number] } else { vec![number] };
    body.extend(data);
    let mut m = HEAD.to_vec();
    m.extend([kind, what]);
    m.extend((body.len() as u16).to_be_bytes());
    m.extend(body);
    m.push(TAIL);
    m
}

/// The first whole message in `buf`, taken out of it. What isn't one is thrown away.
fn next_message(buf: &mut Vec<u8>) -> Option<Message> {
    loop {
        // keep the last two bytes: the rest of a head may still come
        let at = buf.windows(3).position(|w| w == HEAD).unwrap_or(buf.len().saturating_sub(2));
        buf.drain(..at);
        if buf.len() < 7 || !buf.starts_with(&HEAD) {
            return None;
        }
        let (kind, what, size) = (buf[3], buf[4], usize::from(u16::from_be_bytes([buf[5], buf[6]])));
        let skip = if kind & ASKS == 0 { 2 } else { 1 };
        if (skip..=1024).contains(&size) {
            let tail = *buf.get(7 + size)?;
            if tail == TAIL {
                let body: Vec<u8> = buf.drain(..8 + size).skip(7).take(size).collect();
                return Some(Message { kind, what, number: body[skip - 1], data: body[skip..].to_vec() });
            }
        }
        buf.drain(..1);
    }
}

/// The batteries in a list of (size, what, data) entries.
fn batteries(data: &[u8], what: u8) -> Option<Buds> {
    let mut rest = data;
    while let Some((&size, after)) = rest.split_first() {
        let entry = after.get(..usize::from(size))?;
        if let [w, left, right, case, ..] = *entry
            && w == what
        {
            return Some(Buds { left: level(left), right: level(right), case: level(case), ..Default::default() });
        }
        rest = &after[usize::from(size)..];
    }
    None
}

fn level(b: u8) -> Option<BudLevel> {
    let percent = b & 0x7F;
    (percent <= 100).then_some(BudLevel { percent, charging: b & 0x80 != 0 })
}

// ------------------------------------------------------------- handshake

/// What the earbuds expect back for their 16 random bytes. It is the cipher of old Bluetooth
/// pairing (SAFER+ with 8 rounds, its input added again in the third) with a fixed text.
fn answer(challenge: [u8; 16]) -> [u8; 16] {
    const TEXT: [u8; 16] = [0x11, 0x22, 0x33, 0x33, 0x22, 0x11, 0x11, 0x22, 0x33, 0x33, 0x22, 0x11, 0x11, 0x22, 0x33, 0x33];
    const SHUFFLE: [usize; 16] = [8, 11, 12, 15, 2, 1, 6, 5, 10, 9, 14, 13, 0, 7, 4, 3];
    // 45^n mod 257, where 256 counts as 0
    let power = |n: u32| (0..n).fold(1u32, |x, _| x * 45 % 257);
    let mut exp = [0u8; 256];
    let mut log = [0u8; 256];
    for n in 0..256 {
        exp[n] = power(n as u32) as u8;
        log[usize::from(exp[n])] = n as u8;
    }

    let mut key = challenge;
    key[15] ^= 6;
    let mut register = [0u8; 17];
    register[..16].copy_from_slice(&key);
    register[16] = key.iter().fold(0, |x, b| x ^ b);
    let mut keys = [key; 17];
    for (k, out) in keys.iter_mut().enumerate().skip(1) {
        register.iter_mut().for_each(|b| *b = b.rotate_left(3));
        for (i, b) in out.iter_mut().enumerate() {
            let bias = power(power((17 * (k + 1) + i + 1) as u32)) as u8;
            *b = register[(k + i) % 17].wrapping_add(bias);
        }
    }

    // bytes 0, 3, 4, 7, … are mixed one way, the others the other way
    let first = |i: usize| matches!(i % 4, 0 | 3);
    let mix = |x: &mut [u8; 16], k: &[u8; 16], flip: bool| {
        for i in 0..16 {
            x[i] = if first(i) != flip { x[i] ^ k[i] } else { x[i].wrapping_add(k[i]) };
        }
    };
    let mut x = TEXT;
    for round in 0..8 {
        if round == 2 {
            mix(&mut x, &TEXT, false);
        }
        mix(&mut x, &keys[2 * round], false);
        for (i, b) in x.iter_mut().enumerate() {
            *b = if first(i) { exp[usize::from(*b)] } else { log[usize::from(*b)] };
        }
        mix(&mut x, &keys[2 * round + 1], true);
        for layer in 0..4 {
            for pair in x.as_chunks_mut::<2>().0 {
                let sum = pair[0].wrapping_add(pair[1]);
                (pair[0], pair[1]) = (sum.wrapping_add(pair[0]), sum);
            }
            if layer < 3 {
                x = SHUFFLE.map(|i| x[i]);
            }
        }
    }
    mix(&mut x, &keys[16], false);
    x
}

// ------------------------------------------------------------- connection

/// Where BlueZ hands over the connection we asked for.
struct Inbox(Sender<std::os::fd::OwnedFd>);

#[zbus::interface(name = "org.bluez.Profile1")]
impl Inbox {
    fn new_connection(&self, _device: OwnedObjectPath, fd: zbus::OwnedFd, _more: HashMap<String, OwnedVariant>) {
        let _ = self.0.send(fd.into());
    }

    fn request_disconnection(&self, _device: OwnedObjectPath) {}

    fn release(&self) {}
}

/// Paired and connected earbuds with this channel: (D-Bus path, Bluetooth address).
async fn find(bus: &zbus::Connection) -> Result<Option<(OwnedObjectPath, String)>> {
    type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;
    // a question to a stopped Bluetooth service would start it
    let dbus = "org.freedesktop.DBus";
    let running = bus.call_method(Some(dbus), "/org/freedesktop/DBus", Some(dbus), "NameHasOwner", &"org.bluez").await?;
    if !running.body().deserialize::<bool>()? {
        return Ok(None);
    }
    let all: Objects = bus
        .call_method(Some("org.bluez"), "/", Some("org.freedesktop.DBus.ObjectManager"), "GetManagedObjects", &())
        .await?
        .body()
        .deserialize()?;
    Ok(all.into_iter().find_map(|(path, mut parts)| {
        let mut d = parts.remove("org.bluez.Device1")?;
        let connected = bool::try_from(d.remove("Connected")?).ok()?;
        // connecting to a device that isn't paired could pair it without asking the user
        let paired = bool::try_from(d.remove("Paired")?).ok()?;
        let services = Vec::<String>::try_from(d.remove("UUIDs")?).ok()?;
        let address = String::try_from(d.remove("Address")?).ok()?;
        (connected && paired && services.iter().any(|s| s == UUID)).then_some((path, address))
    }))
}

/// Stay connected to the earbuds and pass on every change, until they are gone. Ok(false) = there
/// are none with this channel.
pub fn follow(mut tell: impl FnMut(&str, Buds)) -> Result<bool> {
    const PROFILE: &str = "/io/github/rig_hub/buds";
    let (tx, rx) = channel();
    let limit = Duration::from_secs(20);
    let found = zbus_timeout(
        limit,
        async {
            let bus = zbus::connection::Builder::system().method_timeout(limit).serve_at(PROFILE, Inbox(tx)).build().await?;
            let Some((path, address)) = find(&bus).await? else { return Ok(None) };
            let options = HashMap::from([("Role", Variant::from("client")), ("AutoConnect", Variant::from(false))]);
            let profile = zbus::ObjectPath::try_from(PROFILE)?;
            bus.call_method(Some("org.bluez"), "/org/bluez", Some("org.bluez.ProfileManager1"), "RegisterProfile", &(profile, UUID, options)).await?;
            bus.call_method(Some("org.bluez"), &path, Some("org.bluez.Device1"), "ConnectProfile", &UUID).await?;
            Ok(Some((bus, address)))
        },
        "Bluetooth",
    )?;
    // BlueZ closes the channel when `_bus` goes
    let Some((_bus, address)) = found else { return Ok(false) };
    let sock = UnixStream::from(rx.recv_timeout(Duration::from_secs(5)).context("no connection to the earbuds")?);
    sock.set_nonblocking(false)?;
    talk(sock, |b| tell(&address, b))?;
    Ok(true)
}

/// Log in, ask for the batteries, then listen. They report changes by themselves; asking again
/// now and then also notices a connection that died quietly.
fn talk(mut sock: UnixStream, mut tell: impl FnMut(Buds)) -> Result<()> {
    const AGAIN: Duration = Duration::from_secs(60);
    sock.set_read_timeout(Some(Duration::from_secs(5)))?;
    sock.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut number = 0u8;
    let mut ask = |sock: &mut UnixStream, what, data: &[u8]| {
        number = number.wrapping_add(1);
        sock.write_all(&encode(ASK, what, number, data))
    };
    let mut random = [1u8; 17];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random[1..])?;
    ask(&mut sock, CHALLENGE, &random)?;

    let (mut buf, mut chunk) = (Vec::new(), [0u8; 1024]);
    let (mut heard, mut asked, mut ready) = (Instant::now(), Instant::now(), false);
    loop {
        match sock.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                buf.extend(&chunk[..n]);
                heard = Instant::now();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e.into()),
        }
        while let Some(m) = next_message(&mut buf) {
            let asks = m.kind & ASKS != 0;
            let reply = |data: &[u8]| encode(ANSWER, m.what, m.number, data);
            match m.what {
                CHALLENGE if asks => {
                    let Some(c) = m.data.get(1..17).and_then(|c| c.try_into().ok()) else { bail!("odd handshake") };
                    sock.write_all(&reply(&[&[1], answer(c).as_slice()].concat()))?;
                }
                CHALLENGE => ask(&mut sock, CONFIRM, &[1, 0])?,
                CONFIRM if asks => {
                    sock.write_all(&reply(&[1]))?;
                    ask(&mut sock, INFO, &[0xFF; 4])?;
                    (asked, ready) = (Instant::now(), true);
                }
                INFO if !asks => batteries(&m.data, 7).into_iter().for_each(&mut tell),
                STATUS if asks => {
                    batteries(&m.data, 0).into_iter().for_each(&mut tell);
                    sock.write_all(&reply(&[]))?;
                }
                SETTINGS if asks => sock.write_all(&reply(&[]))?,
                _ => {}
            }
        }
        if ready && asked.elapsed() > AGAIN {
            ask(&mut sock, INFO, &[0xFF; 4])?;
            asked = Instant::now();
        }
        if heard.elapsed() > if ready { 3 * AGAIN } else { Duration::from_secs(15) } {
            bail!("the earbuds don't answer");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bud(percent: u8, charging: bool) -> Option<BudLevel> {
        Some(BudLevel { percent, charging })
    }

    /// What a Xiaomi OpenWear Stereo Pro said with both earbuds in its case.
    const INFO_DATA: [u8; 42] = [
        5, 1, 0x31, 5, 0x31, 5, 5, 3, 0x27, 0x17, 0x50, 0xD7, 2, 4, 1, 2, 5, 0, 3, 6, 0x31, 5, 4, 7, 0x8F, 0x8A, 0xE4, 2, 8, 2, 2, 9, 0, 2, 0x0C, 0, 2, 0x0D, 1, 2, 0x0E, 3,
    ];

    #[test]
    fn the_batteries_are_read_from_a_real_answer() {
        let want = Buds { left: bud(15, true), right: bud(10, true), case: bud(100, true), ..Default::default() };
        assert_eq!(batteries(&INFO_DATA, 7), Some(want));
        // a change they report by themselves; FF = nothing to say
        let want = Buds { left: bud(80, false), ..Default::default() };
        assert_eq!(batteries(&[2, 4, 0, 4, 0, 80, 0xFF, 0xFF], 0), Some(want));
        assert_eq!(batteries(&INFO_DATA, 0), None);
        assert_eq!(batteries(&[4, 7, 50], 7), None, "cut off");
    }

    /// The same as Gadgetbridge gets, and real earbuds take the answers.
    #[test]
    fn the_handshake_answer_is_right() {
        let want = [0x87, 0x13, 0x91, 0x3c, 0x41, 0x43, 0x4e, 0x09, 0x1c, 0xad, 0x79, 0x4a, 0x1b, 0x5d, 0x95, 0xc4];
        assert_eq!(answer(std::array::from_fn(|i| i as u8)), want);
    }

    #[test]
    fn messages_are_cut_out_of_the_stream() {
        let mut buf = vec![1, 0xFE, 0xDC];
        assert_eq!(next_message(&mut buf), None);
        let mut buf = [&[9, 0xFE][..], &encode(ASK, INFO, 5, &[1, 2]), &encode(ANSWER, STATUS, 6, &[]), &HEAD].concat();
        assert_eq!(next_message(&mut buf), Some(Message { kind: ASK, what: INFO, number: 5, data: vec![1, 2] }));
        assert_eq!(next_message(&mut buf), Some(Message { kind: ANSWER, what: STATUS, number: 6, data: vec![] }));
        assert_eq!((next_message(&mut buf), buf.as_slice()), (None, HEAD.as_slice()));
    }

    /// Plays the earbuds: shakes hands, answers once, reports a change, hangs up.
    #[test]
    fn a_whole_talk() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let earbuds = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut next = |sock: &mut UnixStream| loop {
                if let Some(m) = next_message(&mut buf) {
                    return m;
                }
                let mut chunk = [0; 64];
                let n = sock.read(&mut chunk).unwrap();
                assert!(n > 0, "hung up early");
                buf.extend(&chunk[..n]);
            };
            let m = next(&mut theirs);
            assert_eq!((m.kind, m.what, m.data.len()), (ASK, CHALLENGE, 17));
            theirs.write_all(&encode(ANSWER, CHALLENGE, m.number, &[1; 17])).unwrap();
            assert_eq!(next(&mut theirs).what, CONFIRM);
            let random: Vec<u8> = (0..16).collect();
            theirs.write_all(&encode(0xC7, CHALLENGE, 2, &[&[1], random.as_slice()].concat())).unwrap();
            let m = next(&mut theirs);
            assert_eq!((m.kind, m.number, &m.data[1..3]), (ANSWER, 2, [0x87, 0x13].as_slice()));
            theirs.write_all(&encode(0xC7, CONFIRM, 3, &[2, 0])).unwrap();
            assert_eq!(next(&mut theirs).data, [1]);
            let m = next(&mut theirs);
            assert_eq!((m.kind, m.what), (ASK, INFO));
            theirs.write_all(&encode(ANSWER, INFO, m.number, &INFO_DATA)).unwrap();
            theirs.write_all(&encode(0xC7, STATUS, 9, &[4, 0, 14, 0xFF, 0xFF])).unwrap();
            let m = next(&mut theirs);
            assert_eq!((m.kind, m.what, m.number), (ANSWER, STATUS, 9));
        });
        let mut got = Vec::new();
        talk(ours, |b| got.push(b)).unwrap();
        earbuds.join().unwrap();
        assert_eq!(got.iter().map(|b| (b.left, b.right)).collect::<Vec<_>>(), [(bud(15, true), bud(10, true)), (bud(14, false), None)]);
    }

    /// Needs connected earbuds. Only asks.
    #[test]
    #[ignore]
    fn the_real_earbuds() {
        let (tx, rx) = channel();
        std::thread::spawn(move || println!("ended: {:?}", follow(|_, b| _ = tx.send(b))));
        println!("{}", rx.recv_timeout(Duration::from_secs(25)).expect("no answer").text());
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn odd_bytes_never_break_the_reader(data: Vec<u8>, what: u8) {
                if let Some(b) = batteries(&data, what) {
                    prop_assert!([b.left, b.right, b.case].into_iter().flatten().all(|l| l.percent <= 100));
                }
                let mut buf = data;
                while next_message(&mut buf).is_some() {}
                prop_assert!(buf.len() < 1100);
            }

            #[test]
            fn a_message_survives_noise_around_it(noise in proptest::collection::vec(0u8..0xFE, 0..20), data in proptest::collection::vec(any::<u8>(), 0..40), number: u8) {
                let mut buf = [noise, encode(ASK, STATUS, number, &data)].concat();
                prop_assert_eq!(next_message(&mut buf), Some(Message { kind: ASK, what: STATUS, number, data }));
            }
        }
    }
}
