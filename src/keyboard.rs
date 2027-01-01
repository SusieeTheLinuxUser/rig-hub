//! Keyboards (Linux): which ones are plugged in, and a few keys that can get another job.
//!
//! Status is read from `/proc/bus/input/devices`, which needs no permissions. A remap is one of
//! the XKB options every Linux desktop ships, switched on in KDE's own `kxkbrc`; KWin applies it.
//! Rig Hub grabs nothing and no key press goes through it, so a crash can't leave a dead keyboard.

use crate::audio::{PowerDevice, command, device_output};
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;
use std::process::Command;

// ------------------------------------------------------------------ status

#[derive(Clone, Debug, PartialEq)]
pub struct Keyboard {
    pub name: String,
    /// how it's connected, in words
    pub link: &'static str,
    /// false = seen since Rig Hub started, but gone now
    pub connected: bool,
    /// serial number or Bluetooth address ("" when it has none); UPower reports the same one
    uniq: String,
}

impl Keyboard {
    /// Listed as a keyboard while it is plugged in, also when its keyboard is on the cable.
    pub fn is_keychron_receiver(&self) -> bool {
        self.name == "Keychron Link"
    }

    pub fn battery<'a>(&self, all: &'a [PowerDevice]) -> Option<&'a PowerDevice> {
        // Bluetooth addresses are lower case in the kernel and upper case in UPower
        all.iter().find(|b| self.connected && !self.uniq.is_empty() && b.serial.eq_ignore_ascii_case(&self.uniq))
    }

    /// For a bug report, which is public: many Bluetooth keyboards are named after their owner.
    pub fn public_name(&self) -> String {
        if self.link == "Bluetooth" { self.link.into() } else { format!("{} ({})", self.name, self.link) }
    }
}

/// One block of `/proc/bus/input/devices`: one input node. A device can have several.
struct Node<'a> {
    bus: u32,
    name: &'a str,
    phys: &'a str,
    path: &'a str,
    uniq: &'a str,
    /// has Esc, the numbers and Q to D: what udev calls a keyboard, too
    full: bool,
    /// has mouse, joystick or gamepad buttons
    pointer: bool,
    leds: bool,
}

impl<'a> Node<'a> {
    fn parse(block: &'a str) -> Option<Self> {
        let line = |start: &str| block.lines().find_map(|l| l.trim().strip_prefix(start));
        // 64 key codes per word, the last word holds the lowest ones
        let keys = |word| line("B: KEY=").and_then(|k| u64::from_str_radix(k.split_whitespace().rev().nth(word)?, 16).ok()).unwrap_or(0);
        Some(Self {
            bus: u32::from_str_radix(line("I: Bus=")?.split_whitespace().next()?, 16).ok()?,
            name: line("N: Name=")?.trim_matches('"').trim(),
            phys: line("P: Phys=").unwrap_or_default(),
            path: line("S: Sysfs=").unwrap_or_default(),
            uniq: line("U: Uniq=").unwrap_or_default().trim(),
            full: keys(0) & 0xFFFF_FFFE == 0xFFFF_FFFE,
            pointer: keys(4) & 0x7FFF_FFFF_00FF_0000 != 0,
            leds: line("B: LED=").is_some(),
        })
    }

    /// Which device the node belongs to, and its place in it. USB devices have a node per
    /// interface ("usb-…-1.2/input0", "…/input1"), and a receiver adds ":2" for the second
    /// thing paired to it. Bluetooth nodes all carry the adapter's address there, so those go by
    /// the device's own.
    fn device(&self) -> (String, u32) {
        if self.bus == 5 || self.phys.is_empty() {
            return (if self.uniq.is_empty() { self.path } else { self.uniq }.to_string(), 0);
        }
        let (port, rest) = self.phys.split_once("/input").unwrap_or((self.phys, ""));
        let (interface, paired) = rest.split_once(':').unwrap_or((rest, ""));
        (format!("{port}:{paired}"), interface.parse().unwrap_or(0))
    }

    /// one of the things paired to a Logitech receiver (a Bluetooth address has colons, too)
    fn paired(&self) -> bool {
        self.bus == 3 && self.phys.rsplit('/').next().is_some_and(|l| l.contains(':'))
    }

    fn link(&self) -> &'static str {
        let name = self.name.to_lowercase();
        match self.bus {
            3 if self.paired() || ["receiver", "transceiver", "dongle", "2.4g", "keychron link"].iter().any(|w| name.contains(w)) => "Wireless receiver",
            3 => "USB",
            5 => "Bluetooth",
            0x11 => "Built-in or PS/2",
            _ => "Built-in",
        }
    }
}

/// The node that makes a device a keyboard, None if it isn't one. Mice, joysticks, touchpads and
/// software (remappers, screen recorders) have a full "keyboard" too, and nothing in the list says
/// what a device is. These rules were tried on about 1100 lists that people posted online.
fn keyboard_node<'a, 'b>(device: &[&'a Node<'b>]) -> Option<&'a Node<'b>> {
    let first = device.iter().position(|n| n.full)?;
    let n = device[first];
    let name = n.name.to_lowercase();
    let product = name.strip_suffix(" keyboard").unwrap_or(&name); // the kernel adds that, to mice too
    let named = |words: &[&str]| words.iter().any(|w| product.contains(w));
    let pointer = |nodes: &[&Node]| nodes.iter().any(|m| m.pointer);
    let keyboard = if named(&["keyboard"]) && n.leds {
        true
    } else if named(&["mouse", "mice", "yubikey"]) {
        false
    } else if n.pointer && n.paired() {
        // mice and keyboards with a touchpad look the same there: K400, ERGO K860, MX Keys, Craft
        named(&[" k", "craft"])
    } else {
        // A mouse lists its buttons first. Over Bluetooth its keys can come first, but without a
        // Caps Lock light.
        !pointer(&device[..first]) && (n.leds || !pointer(device))
    };
    (keyboard && !n.path.starts_with("/devices/virtual/input/")).then_some(n)
}

/// The real keyboards in the text of `/proc/bus/input/devices`.
fn parse(text: &str) -> Vec<Keyboard> {
    let nodes: Vec<Node> = text.split("\n\n").filter_map(Node::parse).collect();
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for n in &nodes {
        let (id, _) = n.device();
        if seen.contains(&id) {
            continue;
        }
        let mut device: Vec<&Node> = nodes.iter().filter(|m| m.device().0 == id).collect();
        device.sort_by_key(|m| m.device().1);
        if let Some(k) = keyboard_node(&device) {
            out.push(Keyboard { name: tidy(k.name), link: k.link(), connected: true, uniq: k.uniq.into() });
        }
        seen.push(id);
    }
    out
}

/// "Corsair CORSAIR K70" -> "CORSAIR K70": many devices repeat the maker in the product name.
fn tidy(name: &str) -> String {
    match name.split_once(' ') {
        Some((maker, rest)) if rest.split(' ').next().is_some_and(|w| w.eq_ignore_ascii_case(maker)) => rest.into(),
        _ => name.into(),
    }
}

/// The keyboards plugged in now, then the ones from `before` that are gone.
pub fn list(before: &[Keyboard]) -> Result<Vec<Keyboard>> {
    let text = std::fs::read("/proc/bus/input/devices").context("can't read the list of input devices")?;
    Ok(with_gone(parse(&String::from_utf8_lossy(&text)), before))
}

fn with_gone(mut now: Vec<Keyboard>, before: &[Keyboard]) -> Vec<Keyboard> {
    // each one plugged in stands for one from before: there can be two of the same model
    let mut here: Vec<String> = now.iter().map(|k| k.name.clone()).collect();
    for b in before {
        match here.iter().position(|name| *name == b.name) {
            Some(i) => _ = here.swap_remove(i),
            None => now.push(Keyboard { connected: false, ..b.clone() }),
        }
    }
    now
}

// ------------------------------------------------------------------ remaps

/// A key (or pair) that can get another job.
pub struct Key {
    pub name: &'static str,
    /// (XKB option, what the key does then). Letters, digits, Enter, Space, Shift and right Alt
    /// (ą, ñ, €…) are never part of one, so every choice leaves a keyboard that types.
    pub choices: &'static [(&'static str, &'static str)],
    /// Bits of the names of all XKB options that touch this key, the choices included. Two options
    /// on one key can break it, so a new choice needs a look at what else is on that key.
    changed_by: &'static [&'static str],
}

/// Only options that xkeyboard-config 2.41 already had, the oldest one next to Plasma 6: KWin
/// silently ignores a name it doesn't know.
pub static KEYS: [Key; 3] = [
    Key {
        name: "Caps Lock",
        choices: &[
            ("caps:escape", "Escape"),
            ("caps:escape_shifted_capslock", "Escape (with Shift: Caps Lock)"),
            ("ctrl:nocaps", "Ctrl"),
            ("caps:backspace", "Backspace (may not repeat)"),
            ("caps:super", "Windows key (Meta)"),
            ("compose:caps", "Compose (é, ñ, €…)"),
            ("caps:none", "Nothing"),
            ("caps:swapescape", "Swapped with Escape"),
        ],
        changed_by: &[
            "caps:", "compose:caps", "ctrl:nocaps", "ctrl:swapcaps", "ctrl:hyper_caps", "ctrl:grouptoggle_caps",
            "grp:caps_", "grp:alt_caps_", "grp:shift_caps_", "lv3:caps_", "lv5:caps_",
            "grp_led:caps", // not the key, but the light that `caps_lock_on` reads
        ],
    },
    Key {
        name: "Left Alt and left Windows key",
        choices: &[("altwin:swap_lalt_lwin", "Swapped")],
        changed_by: &[
            "lalt", "lwin", "altwin:alt_", "altwin:ctrl_alt", "altwin:ctrl_win", "altwin:hyper_", "altwin:left_", "altwin:meta_",
            "altwin:swap_alt_", "ctrl:lctrl_meta", "grp:alt_altgr_", "grp:alt_shift_", "grp:alts_", "grp:ctrl_alt_", "grp:lswitch",
            "grp:win_menu_", "grp:win_switch", "lv3:alt_", "lv3:win_",
        ],
    },
    Key {
        name: "Menu key",
        choices: &[
            ("ctrl:menu_rctrl", "Right Ctrl"),
            ("altwin:menu_win", "Windows key (Meta)"),
            ("compose:menu", "Compose (é, ñ, €…)"),
        ],
        changed_by: &[
            "altwin:menu_win", "altwin:alt_super_win", "compose:menu", "ctrl:menu_", "grp:menu_", "win_menu_", "rctrl_menu", "lv3:menu_",
            "lv5:menu_",
        ],
    },
];

impl Key {
    fn changed_by(&self, option: &str) -> bool {
        self.changed_by.iter().any(|bit| option.contains(bit))
    }

    fn offers(&self, option: &str) -> bool {
        self.choices.iter().any(|c| c.0 == option)
    }

    /// The option that changes this key now; None = normal. One from outside Rig Hub comes first.
    pub fn current<'a>(&self, options: &'a [String]) -> Option<&'a str> {
        self.outside(options).or_else(|| options.iter().map(String::as_str).find(|o| self.offers(o)))
    }

    /// An option that changes this key but isn't one of ours: the user set it up elsewhere. Rig Hub
    /// leaves such a key alone, because it couldn't put that option back.
    pub fn outside<'a>(&self, options: &'a [String]) -> Option<&'a str> {
        options.iter().map(String::as_str).find(|o| self.changed_by(o) && !self.offers(o))
    }

    pub fn label(&self, option: Option<&str>) -> String {
        let Some(o) = option else { return "Normal".into() };
        self.choices.iter().find(|c| c.0 == o).map_or_else(|| format!("Set outside Rig Hub ({o})"), |c| c.1.into())
    }

    /// Give the key another job (an option from `choices`), or its normal one (None).
    pub fn set(&self, dir: &Path, to: Option<&str>) -> Result<()> {
        let now = options(dir)?;
        if let Some(o) = self.outside(&now) {
            bail!("{} is set outside Rig Hub ({o}), so it was left alone.", self.name);
        }
        write(dir, &replaced(&now, |o| self.offers(o), to))
    }
}

/// Is this one of the options Rig Hub can switch on?
pub fn ours(option: &str) -> bool {
    KEYS.iter().any(|k| k.offers(option))
}

/// Every key back to normal, except the ones set outside Rig Hub.
pub fn reset(dir: &Path) -> Result<()> {
    write(dir, &replaced(&options(dir)?, ours, None))
}

/// `options` without the ones to `drop`, plus `add`. All others stay, in their order.
fn replaced(options: &[String], drop: impl Fn(&str) -> bool, add: Option<&str>) -> Vec<String> {
    options.iter().filter(|o| !drop(o)).cloned().chain(add.map(String::from)).collect()
}

/// KWin keeps Caps Lock on when the keys change. Taking the key away right then would leave the
/// user in capitals with no key to switch it off.
pub fn caps_lock_on() -> bool {
    let leds = std::fs::read_dir("/sys/class/leds").into_iter().flatten().flatten();
    leds.filter(|l| l.file_name().to_string_lossy().ends_with("::capslock"))
        .any(|l| std::fs::read_to_string(l.path().join("brightness")).is_ok_and(|b| b.trim() != "0"))
}

/// Can remaps work here? KWin reads `kxkbrc` itself on Wayland; other desktops have their own ways.
pub fn can_remap() -> bool {
    let is = |var: &str, want: &str| std::env::var(var).is_ok_and(|v| v.split(':').any(|v| v == want));
    is("XDG_CURRENT_DESKTOP", "KDE") && is("KDE_SESSION_VERSION", "6") && is("XDG_SESSION_TYPE", "wayland")
}

/// One of KDE's own config tools on a key of the keyboard settings in `dir` (`~/.config`). They
/// know every rule of the format, keep all other settings, and replace the file in one step.
fn kde(tool: &str, dir: &Path, key: &str) -> Command {
    let mut c = command(tool);
    c.env("XDG_CONFIG_HOME", dir).args(["--file", "kxkbrc", "--group", "Layout", "--key", key]);
    // tests must not talk to the desktop they run on
    #[cfg(test)]
    c.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent").env("XDG_CONFIG_DIRS", dir.join("system"));
    c
}

fn run(c: Command, args: &[&str]) -> Result<String> {
    let tool = c.get_program().to_string_lossy().into_owned();
    let out = device_output(c, args)?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        // the writer says nothing at all about a read-only file (e.g. on NixOS)
        bail!("{tool}: {}", if why.trim().is_empty() { "~/.config/kxkbrc is read-only" } else { why.trim() });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The XKB options KWin uses, as KDE's settings in `dir` have them. Without `ResetOldOptions` KDE
/// ignores its own list and takes the environment's.
pub fn options(dir: &Path) -> Result<Vec<String>> {
    // for a yes/no value the tool answers with its exit code
    let own = device_output(kde("kreadconfig6", dir, "ResetOldOptions"), &["--type", "bool"])?.status;
    let list = if own.success() {
        run(kde("kreadconfig6", dir, "Options"), &[])?
    } else {
        std::env::var("XKB_DEFAULT_OPTIONS").unwrap_or_default()
    };
    Ok(list.split(',').map(str::trim).filter(|o| !o.is_empty()).map(String::from).collect())
}

fn write(dir: &Path, options: &[String]) -> Result<()> {
    back_up(dir)?;
    let mut list = kde("kwriteconfig6", dir, "Options");
    if options.is_empty() {
        list.arg("--delete");
    }
    run(list, &["--notify", "--", &options.join(",")])?;
    run(kde("kwriteconfig6", dir, "ResetOldOptions"), &["--notify", "true"])?;
    // the tool can say "done" without writing anything, e.g. in a read-only folder
    ensure!(self::options(dir)? == options, "KDE didn't keep the change. Is ~/.config/kxkbrc read-only?");
    Ok(())
}

/// Make a written change work now. `--notify` does that since Plasma 6.5; before that KWin waits
/// for this signal, the one KDE's own settings page sends.
pub fn tell_kwin() -> Result<()> {
    tell_kwin_with(zbus::connection::Builder::session(), std::time::Duration::from_secs(2))
}

fn tell_kwin_with(builder: zbus::connection::Builder<'_>, timeout: std::time::Duration) -> Result<()> {
    crate::mouse::zbus_timeout(
        timeout,
        async {
            let bus = builder.method_timeout(timeout).build().await?;
            bus.emit_signal(None::<&str>, "/Layouts", "org.kde.keyboard", "reloadConfig", &()).await?;
            Ok(())
        },
        "KDE D-Bus notify",
    )
    .ok()
    .context("Saved, but KDE didn't get the message. It starts to work at your next login.")
}

/// KDE's tool drops comments people wrote into the file, so keep it as it was before Rig Hub's
/// first change (an empty copy = there was none).
fn back_up(dir: &Path) -> Result<()> {
    let copy = dir.join("rig-hub/kxkbrc.before-rig-hub");
    if copy.exists() {
        return Ok(());
    }
    let old = match std::fs::read(dir.join("kxkbrc")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        read => read.context("can't read ~/.config/kxkbrc")?,
    };
    let _ = std::fs::create_dir_all(dir.join("rig-hub"));
    ensure!(crate::write_atomic(&copy, old, true), "Couldn't back up ~/.config/kxkbrc, so nothing was changed.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One block as the kernel prints it.
    pub(super) fn node(bus: &str, name: &str, phys: &str, path: &str, uniq: &str, keys: &str) -> String {
        format!("I: Bus={bus} Vendor=1234 Product=5678 Version=0111\nN: Name=\"{name}\"\nP: Phys={phys}\nS: Sysfs={path}\nU: Uniq={uniq}\nH: Handlers=sysrq kbd leds event4 \nB: PROP=0\nB: EV=120013\nB: KEY={keys}\nB: MSC=10\n")
    }

    // Key bits of real devices. Keyboards have lights; a mouse's extra "keyboard" often doesn't.
    const FULL: &str = "e080ffdf01cfffff fffffffffffffffe\nB: LED=7";
    const NO_LIGHTS: &str = "e080ffdf01cfffff fffffffffffffffe";
    const MOUSE: &str = "ffff0000 0 0 0 0";
    const BOTH: &str = "ffff0000 0 0 e080ffdf01cfffff fffffffffffffffe\nB: LED=1f";
    const JOYSTICK: &str = "fff00000000 0 0 0 0";
    const HOTKEYS: &str = "ff000000000 1000000000000 0";

    fn found(nodes: &[String]) -> Vec<(String, &'static str)> {
        parse(&nodes.join("\n")).into_iter().map(|k| (k.name, k.link)).collect()
    }

    fn list_of(options: &[&str]) -> Vec<String> {
        options.iter().map(|o| o.to_string()).collect()
    }

    #[test]
    fn a_gaming_mouse_a_joystick_and_software_are_not_keyboards() {
        let usb = "/devices/pci0000:00/usb7";
        let nodes = [
            node("0019", "Power Button", "PNP0C0C/button/input0", "/devices/platform/x/input/input0", "", "10000000000000 0"),
            node("0003", "Logitech G502 HERO Gaming Mouse", "usb-0000:77:00.4-2/input0", usb, "A1", MOUSE),
            node("0003", "Logitech G502 HERO Gaming Mouse Keyboard", "usb-0000:77:00.4-2/input1", usb, "A1", NO_LIGHTS),
            node("0003", "PXN-2113 Pro", "usb-0000:77:00.4-1.3/input0", usb, "", JOYSTICK),
            node("0003", "PXN-2113 Pro Keyboard", "usb-0000:77:00.4-1.3/input1", usb, "", FULL),
            node("0003", "Corsair CORSAIR K70 CORE RGB", "usb-0000:78:00.0-1.2/input0", usb, "B2", FULL),
            node("0003", "Corsair CORSAIR K70 CORE RGB Mouse", "usb-0000:78:00.0-1.2/input3", usb, "B2", MOUSE),
            node("0003", "screen recorder virtual keyboard", "", "/devices/virtual/input/input31", "", FULL),
        ];
        assert_eq!(found(&nodes), [("CORSAIR K70 CORE RGB".to_string(), "USB")]);
    }

    /// Devices from lists people posted online, each with the nodes in the kernel's order.
    #[test]
    fn tells_keyboards_from_mice_that_look_like_one() {
        let is_keyboard = |bus: &str, nodes: &[(&str, &str)]| {
            let block = |(i, (name, keys)): (usize, &(&str, &str))| {
                let phys = if bus == "0003" { format!("usb-0000:00:14.0-3/input{i}") } else { "a0:b1:c2:d3:e4:f5".into() };
                node(bus, name, &phys, "/devices/x", "", keys)
            };
            !found(&nodes.iter().enumerate().map(block).collect::<Vec<_>>()).is_empty()
        };
        let (usb, bluetooth, i2c) = ("0003", "0005", "0018");
        assert!(is_keyboard(usb, &[("Asus Keyboard", HOTKEYS), ("Asus Keyboard", FULL), ("Asus Keyboard Touchpad", MOUSE)]));
        assert!(is_keyboard(usb, &[("Apple Internal Keyboard / Trackpad", MOUSE), ("Apple Internal Keyboard / Trackpad", FULL)]));
        assert!(is_keyboard(bluetooth, &[("Flow84@Lofree", BOTH)]));
        assert!(is_keyboard(bluetooth, &[("Keychron K5 Max Keyboard", FULL), ("Keychron K5 Max Mouse", MOUSE)]));
        assert!(is_keyboard(bluetooth, &[("Some Keyboard", NO_LIGHTS)]));

        assert!(!is_keyboard(usb, &[("2.4G Mouse", FULL), ("2.4G Mouse", MOUSE)]));
        assert!(!is_keyboard(usb, &[("Yubico YubiKey OTP+FIDO+CCID", FULL)]));
        assert!(!is_keyboard(bluetooth, &[("MX Master Keyboard", NO_LIGHTS), ("MX Master Mouse", MOUSE)]));
        assert!(!is_keyboard(i2c, &[("ASUE1409:00 Mouse", MOUSE), ("ASUE1409:00 Touchpad", MOUSE), ("ASUE1409:00 Keyboard", FULL)]));
    }

    #[test]
    fn says_how_each_keyboard_is_connected() {
        let hid = "/devices/virtual/misc/uhid/0005:05AC:024F.0004/input/input25";
        let nodes = [
            node("0011", "AT Translated Set 2 keyboard", "isa0060/serio0/input0", "/devices/platform/i8042/serio0/input/input2", "", FULL),
            // four devices paired to one receiver: a mouse must not hide a keyboard
            node("0003", "Logitech M325", "usb-0000:00:14.0-1/input2:1", "/devices/a", "400a-1", MOUSE),
            node("0003", "Logitech K270", "usb-0000:00:14.0-1/input2:2", "/devices/b", "4003-2", FULL),
            node("0003", "Logitech MX Master 3", "usb-0000:00:14.0-1/input2:3", "/devices/c", "4082-3", BOTH),
            node("0003", "Logitech MX Keys", "usb-0000:00:14.0-1/input2:4", "/devices/d", "408a-4", BOTH),
            node("0003", "Telink Wireless Receiver", "usb-0000:00:14.0-3/input0", "/devices/e", "", FULL),
            node("0003", "Keychron Keychron Link", "usb-0000:00:14.0-4/input0", "/devices/f", "", FULL),
            // both carry the adapter's address in Phys, only Uniq tells them apart
            node("0005", "MX Master 3", "a0:b1:c2:d3:e4:f5", hid, "11:22:33:44:55:66", MOUSE),
            node("0005", "Keychron K2", "a0:b1:c2:d3:e4:f5", hid, "aa:bb:cc:dd:ee:ff", FULL),
        ];
        assert_eq!(
            found(&nodes),
            [
                ("AT Translated Set 2 keyboard".to_string(), "Built-in or PS/2"),
                ("Logitech K270".to_string(), "Wireless receiver"),
                ("Logitech MX Keys".to_string(), "Wireless receiver"),
                ("Telink Wireless Receiver".to_string(), "Wireless receiver"),
                ("Keychron Link".to_string(), "Wireless receiver"),
                ("Keychron K2".to_string(), "Bluetooth"),
            ]
        );
    }

    #[test]
    fn only_the_keychron_receiver_is_no_keyboard() {
        let receiver = |name: &str| Keyboard { name: name.into(), link: "Wireless receiver", connected: true, uniq: String::new() }.is_keychron_receiver();
        assert!(receiver("Keychron Link"));
        assert!(!receiver("Logitech K270") && !receiver("Keychron K2"));
    }

    #[test]
    fn an_unplugged_keyboard_stays_listed_until_it_is_back() {
        let kb = |name: &str, connected| Keyboard { name: name.into(), link: "USB", connected, uniq: String::new() };
        let both = with_gone(vec![kb("A", true), kb("B", true)], &[]);
        let one = with_gone(vec![kb("B", true)], &both);
        assert_eq!(one, [kb("B", true), kb("A", false)]);
        assert_eq!(with_gone(vec![kb("B", true)], &one), one); // still gone on the next look
        assert_eq!(with_gone(vec![kb("A", true), kb("B", true)], &one), both);

        // two of the same model: one is gone, not both and not none
        let two = [kb("A", true), kb("A", true)];
        let one = with_gone(vec![kb("A", true)], &two);
        assert_eq!(one, [kb("A", true), kb("A", false)]);
        assert_eq!(with_gone(vec![kb("A", true)], &one), one);
        assert_eq!(with_gone(two.to_vec(), &one), two);
    }

    #[test]
    fn a_bug_report_leaves_out_a_bluetooth_name() {
        let kb = |name: &str, link| Keyboard { name: name.into(), link, connected: true, uniq: "11:22:33:44:55:66".into() }.public_name();
        assert_eq!(kb("Jane Doe’s Keyboard", "Bluetooth"), "Bluetooth");
        assert_eq!(kb("CORSAIR K70", "USB"), "CORSAIR K70 (USB)");
    }

    #[test]
    fn a_battery_belongs_to_the_keyboard_with_the_same_address() {
        let battery = |serial: &str| PowerDevice { name: "b".into(), level: "57%".into(), charging: false, serial: serial.into() };
        let all = [battery(""), battery("AA:BB:CC:DD:EE:FF")];
        let mut k = Keyboard { name: "K2".into(), link: "Bluetooth", connected: true, uniq: "aa:bb:cc:dd:ee:ff".into() };
        assert_eq!(k.battery(&all), Some(&all[1]));
        k.connected = false; // UPower may still list the old reading
        assert_eq!(k.battery(&all), None);
        // no serial number on either side is no match
        assert_eq!(Keyboard { connected: true, uniq: String::new(), ..k }.battery(&all), None);
    }

    #[test]
    fn a_new_job_replaces_the_old_one_and_undo_brings_the_list_back() {
        let caps = &KEYS[0];
        let user = list_of(&["grp:alt_shift_toggle", "terminate:ctrl_alt_bksp", "shift:both_capslock"]);
        let set = |o: &[String], to| replaced(o, |x| caps.offers(x), to);
        let escape = set(&user, Some("caps:escape"));
        assert_eq!(caps.current(&escape), Some("caps:escape"));
        let ctrl = set(&escape, Some("ctrl:nocaps"));
        assert_eq!(caps.current(&ctrl), Some("ctrl:nocaps"));
        assert_eq!(ctrl.len(), user.len() + 1); // replaced, not piled up
        assert_eq!(set(&ctrl, None), user);
    }

    #[test]
    fn an_option_from_outside_is_shown_and_never_removed() {
        let caps = &KEYS[0];
        // with both on, the layout switch wins in xkeyboard-config, so that's what the row shows
        let both = list_of(&["caps:escape", "grp:caps_toggle"]);
        assert_eq!(caps.label(caps.current(&both)), "Set outside Rig Hub (grp:caps_toggle)");
        assert_eq!(replaced(&both, ours, None), ["grp:caps_toggle"]); // reset
        assert_eq!(caps.outside(&list_of(&["caps:escape", "grp:menu_toggle"])), None); // another key's
        assert_eq!(caps.label(None), "Normal");
    }

    #[test]
    fn an_option_on_the_same_key_locks_it() {
        let locked = |o: &str| KEYS.iter().filter(|k| k.outside(&list_of(&[o])).is_some()).map(|k| k.name).collect::<Vec<_>>();
        let (caps, alt_win, menu) = (KEYS[0].name, KEYS[1].name, KEYS[2].name);
        assert_eq!(locked("ctrl:swapcaps"), [caps]);
        assert_eq!(locked("grp_led:caps"), [caps]); // the Caps Lock light shows the layout then
        assert_eq!(locked("grp:alt_shift_toggle"), [alt_win]); // Alt+Shift would stop switching layouts
        assert_eq!(locked("altwin:alt_super_win"), [alt_win, menu]);
        for harmless in ["terminate:ctrl_alt_bksp", "grp:win_space_toggle", "grp:alt_space_toggle", "shift:both_capslock", "compose:ralt", "lv3:ralt_switch"] {
            assert!(locked(harmless).is_empty(), "{harmless}");
        }
    }

    #[test]
    fn every_choice_belongs_to_exactly_one_key() {
        for (i, key) in KEYS.iter().enumerate() {
            for (option, _) in key.choices {
                let owners: Vec<_> = (0..KEYS.len()).filter(|&k| KEYS[k].changed_by(option)).collect();
                assert_eq!(owners, [i], "{option}");
            }
        }
    }

    /// Runs KDE's real tools on a temp folder, so it needs them installed (CI has no KDE).
    #[test]
    fn writes_and_undoes_with_kdes_own_tools() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-keyboard-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap(); // fails if there is one: it could hold links to other files
        if options(&dir).is_err() || std::env::var_os("XKB_DEFAULT_OPTIONS").is_some() {
            eprintln!("skipped: kreadconfig6 is not installed, or XKB_DEFAULT_OPTIONS is set");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let rc = dir.join("kxkbrc");
        let user = "[Layout]\nLayoutList=pl,us\nOptions=grp:alt_shift_toggle,compose:menu\nResetOldOptions=true\nVariantList=dvorak,\n\n[Other]\nmine=1\n";
        std::fs::write(&rc, format!("# my notes\n{user}")).unwrap();
        assert_eq!(options(&dir).unwrap(), ["grp:alt_shift_toggle", "compose:menu"]);

        KEYS[0].set(&dir, Some("caps:escape")).unwrap();
        assert_eq!(options(&dir).unwrap(), ["grp:alt_shift_toggle", "compose:menu", "caps:escape"]);
        KEYS[0].set(&dir, None).unwrap();
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), user);
        // the tool dropped the comment, but the file from before the first change is safe
        let copy = dir.join("rig-hub/kxkbrc.before-rig-hub");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), format!("# my notes\n{user}"));
        reset(&dir).unwrap();
        assert_eq!(options(&dir).unwrap(), ["grp:alt_shift_toggle"]);

        // a list KDE isn't using must not come alive with the first remap
        std::fs::write(&rc, "[Layout]\nOptions=caps:none\n").unwrap();
        assert_eq!(options(&dir).unwrap(), Vec::<String>::new());
        KEYS[1].set(&dir, Some("altwin:swap_lalt_lwin")).unwrap();
        assert_eq!(options(&dir).unwrap(), ["altwin:swap_lalt_lwin"]);

        // a key the user set up elsewhere stays exactly as it is
        let theirs = "[Layout]\nOptions=grp:caps_toggle\nResetOldOptions=true\n";
        std::fs::write(&rc, theirs).unwrap();
        assert!(KEYS[0].set(&dir, Some("caps:escape")).is_err() && KEYS[0].set(&dir, None).is_err());
        reset(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), theirs);

        let mut locked = rc.metadata().unwrap().permissions();
        locked.set_readonly(true);
        std::fs::set_permissions(&rc, locked).unwrap();
        let error = KEYS[2].set(&dir, Some("compose:menu")).unwrap_err().to_string();
        assert!(error.contains("read-only"), "{error}");
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), theirs);

        // no file at all, then back to normal: nothing left but the harmless switch
        std::fs::remove_file(&rc).unwrap();
        KEYS[2].set(&dir, Some("compose:menu")).unwrap();
        reset(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "[Layout]\nResetOldOptions=true\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tell_kwin_times_out_when_session_bus_stalls() {
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc::channel;
        let (client, server) = UnixStream::pair().unwrap();
        let (tx, rx) = channel();
        let join = std::thread::spawn(move || {
            let r = tell_kwin_with(
                zbus::connection::Builder::unix_stream(client),
                std::time::Duration::from_millis(100),
            );
            let _ = tx.send(r.is_err());
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(1));
        drop(server);
        let _ = join.join();
        assert_eq!(done, Ok(true), "tell_kwin hung instead of timing out");
    }
}

#[cfg(test)]
mod prop_tests {
    use super::{tests::node, *};
    use proptest::prelude::*;

    /// a real option: one of ours, or one from outside
    const REAL: &str = "caps:none|caps:escape|ctrl:menu_rctrl|altwin:swap_lalt_lwin|grp:caps_toggle|compose:ralt";

    proptest! {
        #[test]
        fn parse_never_panics(text in any::<String>()) {
            let _ = parse(&text);
        }

        #[test]
        fn parse_never_panics_on_blocks(blocks in proptest::collection::vec(("[0-9a-f]{0,5}", "[ -~]{0,12}", "(usb-1)?(/input)?[0-9:]{0,4}", "[ -~]{0,8}", "[0-9a-f ]{0,40}"), 0..6)) {
            let nodes: Vec<_> = blocks.iter().map(|(bus, name, phys, uniq, keys)| node(bus, name, phys, "/devices/x", uniq, keys)).collect();
            prop_assert!(parse(&nodes.join("\n")).len() <= nodes.len());
        }

        /// Whatever else the user has switched on survives a remap and its undo, in order.
        #[test]
        fn other_options_always_survive(user in proptest::collection::vec(prop_oneof!["[a-z]{1,6}:[a-z_]{1,8}", REAL], 0..6), key in 0..KEYS.len(), choice in 0..3usize) {
            let key = &KEYS[key];
            let to = key.choices[choice % key.choices.len()].0;
            let on = replaced(&user, |o| key.offers(o), Some(to));
            prop_assert_eq!(key.current(&on), key.outside(&user).or(Some(to)));
            let others: Vec<String> = user.into_iter().filter(|o| !key.offers(o)).collect();
            prop_assert_eq!(replaced(&on, |o| key.offers(o), None), others);
        }
    }
}
