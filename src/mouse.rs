//! Gaming mouse: profiles, DPI stages and buttons via ratbagd (libratbag's
//! D-Bus daemon), plus live DPI-stage tracking for Logitech HID++ mice.

use anyhow::{Context, Result, bail, ensure};
use hidapi::{HidApi, HidDevice};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use zbus::{OwnedObjectPath, OwnedVariant as OwnedValue, Variant as Value};
use zbus::{Connection, Proxy, proxy::CacheProperties};

const BUS: &str = "org.freedesktop.ratbag1";

// ratbag action types
pub const NONE: u32 = 0;
pub const BUTTON: u32 = 1;
pub const SPECIAL: u32 = 2;
pub const KEY: u32 = 3;
pub const MACRO: u32 = 4;

/// ratbag "special" actions: value = (1 << 30) + n
pub const SPECIALS: &[&str] = &[
    "Unknown", "Double click", "Wheel left", "Wheel right", "Wheel up", "Wheel down",
    "Ratchet mode switch", "DPI cycle up", "DPI cycle down", "DPI up", "DPI down",
    "DPI shift (sniper)", "Default DPI", "Profile cycle up", "Profile cycle down",
    "Profile up", "Profile down", "Second mode", "Battery level",
];
const SPECIAL_BASE: u32 = 1 << 30;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Button(u32),
    Special(u32),
    Key(u32),
    Macro,
}

impl Action {
    pub fn label(&self) -> String {
        match self {
            Action::None => "Disabled".into(),
            Action::Button(1) => "Left click".into(),
            Action::Button(2) => "Right click".into(),
            Action::Button(3) => "Middle click".into(),
            Action::Button(4) => "Back".into(),
            Action::Button(5) => "Forward".into(),
            Action::Button(n) => format!("Mouse button {n}"),
            Action::Special(v) => SPECIALS
                .get(v.wrapping_sub(SPECIAL_BASE) as usize)
                .copied()
                .unwrap_or("Special")
                .into(),
            Action::Key(code) => format!("Key: {}", crate::keys::name(*code)),
            Action::Macro => "Macro".into(),
        }
    }

    fn to_dbus(&self) -> (u32, Value<'static>) {
        match *self {
            Action::None => (NONE, Value::U32(0)),
            Action::Button(n) => (BUTTON, Value::U32(n)),
            Action::Special(v) => (SPECIAL, Value::U32(v)),
            Action::Key(k) => (KEY, Value::U32(k)),
            Action::Macro => unreachable!("macros are read-only here"),
        }
    }

    /// Every action a button with these action types can be set to.
    pub fn choices(types: &[u32], max_button: u32) -> Vec<Action> {
        let mut v = Vec::new();
        if types.contains(&BUTTON) {
            v.extend((1..=max_button.max(11)).map(Action::Button));
        }
        if types.contains(&SPECIAL) {
            v.extend((1..SPECIALS.len() as u32).map(|n| Action::Special(SPECIAL_BASE + n)));
        }
        if types.contains(&NONE) {
            v.push(Action::None);
        }
        v
    }
}

/// Changes not on the mouse yet, by (profile index, button or stage index). Not by D-Bus path:
/// those change when the mouse is unplugged and plugged back in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edits {
    pub buttons: BTreeMap<(u32, u32), Action>,
    pub dpi: BTreeMap<(u32, u32), u32>,
}

impl Edits {
    pub fn len(&self) -> usize {
        self.buttons.len() + self.dpi.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the button will do once this is saved.
    pub fn action<'a>(&'a self, profile: u32, b: &'a Button) -> &'a Action {
        self.buttons.get(&(profile, b.index)).unwrap_or(&b.action)
    }

    /// Forget edits that are what the mouse does anyway, and those for parts it doesn't have.
    pub fn prune(&mut self, m: &Mouse) {
        self.buttons.retain(|&(p, b), a| m.button(p, b).is_some_and(|x| x.action != *a));
        self.dpi.retain(|&(p, r), dpi| m.stage(p, r).is_some_and(|x| x.dpi != *dpi));
    }

    /// Swap DPI values that ratbagd wouldn't take for the closest it does, and name those.
    pub fn settle_dpi(&mut self, m: &Mouse) -> Vec<(u32, u32)> {
        let mut moved = Vec::new();
        for (&(p, r), dpi) in &mut self.dpi {
            let near = m.stage(p, r).map_or(*dpi, |s| nearest_dpi(&s.allowed, *dpi));
            if near != *dpi {
                moved.push((*dpi, near));
                *dpi = near;
            }
        }
        moved
    }

    /// Put them into our copy of the mouse, after it took them.
    pub fn apply(&self, m: &mut Mouse) {
        for p in &mut m.profiles {
            for b in &mut p.buttons {
                if let Some(a) = self.buttons.get(&(p.index, b.index)) {
                    b.action = a.clone();
                }
            }
            for r in &mut p.resolutions {
                if let Some(dpi) = self.dpi.get(&(p.index, r.index)) {
                    r.dpi = *dpi;
                }
            }
        }
    }

    fn clicks(&self, profile: u32, buttons: &[Button], n: u32) -> (usize, usize) {
        let click = Action::Button(n);
        let before = buttons.iter().filter(|b| b.action == click).count();
        (before, buttons.iter().filter(|b| *self.action(profile, b) == click).count())
    }

    /// True when saving would take away the profile's last left click. That is hard to undo
    /// without a second pointing device, so it is refused, not just warned about.
    pub fn no_left_click(&self, profile: u32, buttons: &[Button]) -> bool {
        matches!(self.clicks(profile, buttons, 1), (1.., 0))
    }

    /// What someone should read before saving this, in plain words.
    pub fn warnings(&self, m: &Mouse) -> Vec<String> {
        let mut out = Vec::new();
        for p in &m.profiles {
            let on = if m.profiles.len() > 1 { format!(" on profile {}", p.index + 1) } else { String::new() };
            if let Some(main) = p.buttons.iter().find(|b| b.index == 0)
                && main.action == Action::Button(1)
                && *self.action(p.index, main) != Action::Button(1)
            {
                out.push(format!("The main left button will stop being left click{on}. It becomes: {}.", self.action(p.index, main).label()));
            }
            if matches!(self.clicks(p.index, &p.buttons, 2), (1.., 0)) {
                out.push(format!("No button will be right click any more{on}."));
            }
        }
        out
    }
}

/// What the edited `buttons` of one profile do now, so a save can be taken back. `buttons` must
/// be read from ratbagd just before writing: Piper may have changed them meanwhile.
pub fn before_save(profile: u32, buttons: &[Button], edits: &Edits) -> Result<Vec<((u32, u32), Action)>> {
    ensure!(!edits.no_left_click(profile, buttons), "That would leave profile {} without a left click. Nothing was changed.", profile + 1);
    let mut out = Vec::new();
    for (&key, _) in edits.buttons.iter().filter(|(k, _)| k.0 == profile) {
        let b = buttons.iter().find(|b| b.index == key.1).context("That mouse button is no longer available.")?;
        ensure!(b.action != Action::Macro, "Button {} has a macro now. Nothing was changed.", key.1 + 1);
        out.push((key, b.action.clone()));
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub path: OwnedObjectPath,
    pub index: u32,
    pub dpi: u32,
    pub pair: bool, // device stores (x, y) instead of a single value
    pub allowed: Vec<u32>,
    pub active: bool,
    pub default: bool,
}

#[derive(Clone, Debug)]
pub struct Button {
    pub path: OwnedObjectPath,
    pub index: u32,
    pub action: Action,
    pub types: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub path: OwnedObjectPath,
    pub index: u32,
    pub active: bool,
    pub resolutions: Vec<Resolution>,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Debug)]
pub struct Mouse {
    pub path: OwnedObjectPath,
    pub name: String,
    pub model: String,
    pub profiles: Vec<Profile>,
}

impl Mouse {
    /// (profile, stage) the mouse is on, when ratbagd believes in another one. Its next commit
    /// would put the mouse back on that one.
    pub fn stage_to_tell(&self, hid: Option<u32>, stage: Option<u8>) -> Option<(&OwnedObjectPath, &OwnedObjectPath)> {
        let (p, stage) = (self.profile_for(hid)?, stage?);
        let r = p.resolutions.iter().find(|r| r.index == u32::from(stage))?;
        (!p.active || !r.active).then_some((&p.path, &r.path))
    }

    /// The number the mouse itself uses for a stage of the profile in use. None: a stage of another profile.
    pub fn stage_index(&self, hid: Option<u32>, stage: &OwnedObjectPath) -> Option<u8> {
        self.profile_for(hid)?.resolutions.iter().find(|r| r.path == *stage)?.index.try_into().ok()
    }

    pub fn active(&self) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.active)
    }

    pub fn button(&self, profile: u32, button: u32) -> Option<&Button> {
        self.profiles.iter().find(|p| p.index == profile)?.buttons.iter().find(|b| b.index == button)
    }

    pub fn stage(&self, profile: u32, stage: u32) -> Option<&Resolution> {
        self.profiles.iter().find(|p| p.index == profile)?.resolutions.iter().find(|r| r.index == stage)
    }

    /// The profile the UI should show: the one a HID++ profile reading resolved to
    /// (`resolve_profile_change`), or ratbagd's active one when there is no such reading
    /// (no HID++ mouse, or HID++ reads stopped). An index with no matching profile also
    /// falls back to active, never to a silent wrong pick.
    pub fn profile_for(&self, hid: Option<u32>) -> Option<&Profile> {
        match hid {
            Some(i) => self.profiles.iter().find(|p| p.index == i).or_else(|| self.active()),
            None => self.active(),
        }
    }
}

/// Mice that count their profiles from 1 over HID++. libratbag 0.18 and older don't know that and
/// call the profile after the real one active; newer ones have this list as Quirk=INDEX_OFFSET.
pub fn counts_from_one(model: &str) -> bool {
    const IDS: [&str; 11] = ["c08b", "407f", "c08d", "c332", "c099", "4099", "c095", "c098", "409f", "4085", "b024"];
    let mut parts = model.split(':').skip(1);
    parts.next() == Some("046d") && parts.next().is_some_and(|pid| IDS.contains(&pid))
}

/// ratbagd says a profile is in use that is switched off. That can't be: it is the off-by-one of
/// `counts_from_one`, and the mouse runs the one before. Editing the wrong one does nothing.
fn drop_wrong_active(profiles: &mut Vec<Profile>) {
    let Some(wrong) = profiles.iter().find(|p| p.active).map(|p| p.index) else { return };
    if let Some(real) = profiles.iter_mut().find(|p| p.index + 1 == wrong) {
        real.active = true;
        profiles.retain(|p| p.index != wrong);
    }
}

/// Map a HID++ onboard-profile reading to a ratbag profile index. ratbagd doesn't notice a
/// hardware profile switch (its `IsActive` stays on the old profile), and HID++ may number
/// profiles 0- or 1-based, so the raw number can't just be matched against `Profile::index`.
/// The *difference* between two HID++ readings is the same in either numbering, though: when
/// the profile changes from `old_hid` to `new_hid`, the new index is `anchor` plus that delta,
/// if a profile with the resulting index exists. `anchor` is the previously resolved index
/// when there is one (ratbagd's active stays stale across hardware switches, so re-anchoring
/// on it would apply every delta to the same old profile); only with no resolved anchor yet
/// does it fall back to ratbagd's active index. With no delta possible, match the raw number
/// (0-based HID++), then off-by-one (1-based), then the anchor.
pub fn resolve_profile_change(
    profiles: &[Profile],
    anchor: Option<u32>,
    old_hid: u16,
    new_hid: u16,
) -> Option<u32> {
    if let Some(a) = anchor {
        let cand = i64::from(a) + i64::from(new_hid) - i64::from(old_hid);
        if cand >= 0 && profiles.iter().any(|p| i64::from(p.index) == cand) {
            return Some(cand as u32);
        }
    }
    profiles
        .iter()
        .find(|p| p.index == u32::from(new_hid))
        .map(|p| p.index)
        .or_else(|| {
            new_hid
                .checked_sub(1)
                .and_then(|h| profiles.iter().find(|p| p.index == u32::from(h)).map(|p| p.index))
        })
        .or(anchor)
}

impl Profile {
    /// The resolution a live DPI stage points at, or the active one without a stage.
    pub fn dpi_at(&self, stage: Option<u8>) -> Option<&Resolution> {
        match stage {
            Some(i) => self.resolutions.iter().find(|r| r.index == i as u32),
            None => self.resolutions.iter().find(|r| r.active),
        }
    }
}

async fn proxy<'a>(c: &Connection, path: &'a OwnedObjectPath, iface: &'a str) -> Result<Proxy<'a>> {
    Ok(zbus::proxy::Builder::new(c)
        .destination(BUS)
        .path(path.as_ref())
        .interface(format!("{BUS}.{iface}"))
        .cache_properties(CacheProperties::No)
        .build()
        .await?)
}

async fn get<T>(p: &Proxy<'_>, name: &str) -> Result<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    let v: OwnedValue = p.get_property(name).await?;
    Ok(T::try_from(v).map_err(Into::into)?)
}

fn dpi_of(v: &Value<'_>) -> Option<(u32, bool)> {
    match v {
        Value::U32(d) => Some((*d, false)),
        Value::Structure(s) => match s.fields() {
            [Value::U32(x), _] => Some((*x, true)),
            _ => None,
        },
        Value::Variant(inner) => dpi_of(inner),
        _ => None,
    }
}

fn action_of(kind: u32, v: &Value<'_>) -> Action {
    let n = match v {
        Value::U32(n) => *n,
        Value::Variant(inner) => return action_of(kind, inner),
        _ => 0,
    };
    match kind {
        BUTTON => Action::Button(n),
        SPECIAL => Action::Special(n),
        KEY => Action::Key(n),
        MACRO => Action::Macro,
        _ => Action::None,
    }
}

/// Run a zbus future with a hard wall-clock limit so a wedged D-Bus daemon or
/// unresponsive service (`ratbagd`) cannot hang the worker forever.
pub(crate) fn zbus_timeout<T>(
    limit: Duration,
    fut: impl std::future::Future<Output = Result<T>>,
    what: &str,
) -> Result<T> {
    zbus::block_on(futures_lite::future::or(
        fut,
        async {
            async_io::Timer::after(limit).await;
            bail!("{what} timed out after {} ms", limit.as_millis())
        },
    ))
}

/// Talks to ratbagd. All calls block; run them on a worker thread.
pub struct Ratbag {
    conn: Connection,
    timeout: Duration,
}

impl Ratbag {
    pub fn connect() -> Result<Self> {
        Self::connect_with(zbus::connection::Builder::system(), Duration::from_secs(5))
    }

    fn connect_with(builder: zbus::connection::Builder<'_>, timeout: Duration) -> Result<Self> {
        let conn = zbus_timeout(
            timeout,
            async { Ok(builder.method_timeout(timeout).build().await?) },
            "ratbagd D-Bus connect",
        )?;
        Ok(Self { conn, timeout })
    }

    pub fn load(&self) -> Result<Mouse> {
        // load_async walks profiles/resolutions/buttons sequentially, so give it 2x the
        // per-call limit overall while still bounding a wedged or very slow ratbagd.
        zbus_timeout(self.timeout.saturating_mul(2), self.load_async(), "ratbagd load")
    }

    async fn load_async(&self) -> Result<Mouse> {
        let c = &self.conn;
        let root: OwnedObjectPath = "/org/freedesktop/ratbag1".try_into()?;
        let devices: Vec<OwnedObjectPath> = get(&proxy(c, &root, "Manager").await?, "Devices").await?;
        let path = devices.into_iter().next().context("ratbagd sees no mouse")?;
        let dev = proxy(c, &path, "Device").await?;
        let mut mouse = Mouse {
            name: get(&dev, "Name").await?,
            model: get(&dev, "Model").await?,
            profiles: Vec::new(),
            path: path.clone(),
        };
        let profiles: Vec<OwnedObjectPath> = get(&dev, "Profiles").await?;
        let mut active_is_off = false;
        for pp in profiles {
            let p = proxy(c, &pp, "Profile").await?;
            let active: bool = get(&p, "IsActive").await?;
            let off = get::<bool>(&p, "Disabled").await.unwrap_or(false);
            // an active profile that is off: see `drop_wrong_active`
            if off && !active {
                continue;
            }
            active_is_off |= off;
            let mut profile = Profile {
                index: get(&p, "Index").await?,
                active,
                resolutions: Vec::new(),
                buttons: Vec::new(),
                path: pp.clone(),
            };
            let res: Vec<OwnedObjectPath> = get(&p, "Resolutions").await?;
            for rp in res {
                let r = proxy(c, &rp, "Resolution").await?;
                if get::<bool>(&r, "IsDisabled").await.unwrap_or(false) {
                    continue;
                }
                let v: OwnedValue = r.get_property("Resolution").await?;
                let (dpi, pair) = dpi_of(&v).unwrap_or((0, false));
                profile.resolutions.push(Resolution {
                    index: get(&r, "Index").await?,
                    dpi,
                    pair,
                    allowed: get(&r, "Resolutions").await?,
                    active: get(&r, "IsActive").await?,
                    default: get(&r, "IsDefault").await?,
                    path: rp.clone(),
                });
            }
            let buttons: Vec<OwnedObjectPath> = get(&p, "Buttons").await?;
            for bp in buttons {
                let b = proxy(c, &bp, "Button").await?;
                let (kind, value): (u32, OwnedValue) = b.get_property("Mapping").await?;
                profile.buttons.push(Button {
                    index: get(&b, "Index").await?,
                    action: action_of(kind, &value),
                    types: get(&b, "ActionTypes").await?,
                    path: bp.clone(),
                });
            }
            mouse.profiles.push(profile);
        }
        if active_is_off {
            drop_wrong_active(&mut mouse.profiles);
        }
        Ok(mouse)
    }

    /// Make `stage` the DPI now. ratbagd only does that for the profile it believes is in use,
    /// and it can be wrong about that, so tell it first.
    pub fn use_stage(&self, profile: &OwnedObjectPath, stage: &OwnedObjectPath) -> Result<()> {
        let known: bool = zbus_timeout(
            self.timeout,
            async { get(&proxy(&self.conn, profile, "Profile").await?, "IsActive").await },
            "ratbagd IsActive",
        )?;
        if !known {
            self.set_active(profile, "Profile")?;
        }
        self.set_active(stage, "Resolution")
    }

    pub fn set_action(&self, button: &OwnedObjectPath, action: &Action) -> Result<()> {
        zbus_timeout(
            self.timeout,
            async {
                let p = proxy(&self.conn, button, "Button").await?;
                p.set_property("Mapping", action.to_dbus()).await?;
                Ok(())
            },
            "ratbagd set_action",
        )
    }

    pub fn set_dpi(&self, res: &Resolution, dpi: u32) -> Result<()> {
        zbus_timeout(
            self.timeout,
            async {
                let p = proxy(&self.conn, &res.path, "Resolution").await?;
                let v = if res.pair {
                    Value::from((dpi, dpi))
                } else {
                    Value::U32(dpi)
                };
                // the property's own type is "v", so the number goes in a variant inside the usual one;
                // without it ratbagd answers "expected 'v', got 'u'"
                p.set_property("Resolution", Value::Variant(Box::new(v))).await?;
                Ok(())
            },
            "ratbagd set_dpi",
        )
    }

    /// `iface` is "Profile" or "Resolution"; both have SetActive().
    pub fn set_active(&self, path: &OwnedObjectPath, iface: &str) -> Result<()> {
        zbus_timeout(
            self.timeout,
            async {
                proxy(&self.conn, path, iface).await?.call::<_, _, u32>("SetActive", &()).await?;
                Ok(())
            },
            "ratbagd set_active",
        )
    }

    /// Live button mappings for one profile. The cached State can lag Piper, so the
    /// last-left-click check has to run on these, not on the last UI snapshot.
    pub fn profile_buttons(&self, profile: &OwnedObjectPath) -> Result<Vec<Button>> {
        zbus_timeout(self.timeout.saturating_mul(2), self.profile_buttons_async(profile), "ratbagd buttons")
    }

    async fn profile_buttons_async(&self, profile: &OwnedObjectPath) -> Result<Vec<Button>> {
        let p = proxy(&self.conn, profile, "Profile").await?;
        let buttons: Vec<OwnedObjectPath> = get(&p, "Buttons").await?;
        let mut out = Vec::new();
        for bp in buttons {
            let b = proxy(&self.conn, &bp, "Button").await?;
            let (kind, value): (u32, OwnedValue) = b.get_property("Mapping").await?;
            out.push(Button {
                index: get(&b, "Index").await?,
                action: action_of(kind, &value),
                types: Vec::new(),
                path: bp,
            });
        }
        Ok(out)
    }

    /// Path and ratbag model of the mouse ratbagd currently sees. Used to refuse a queued
    /// command after a different mouse reused the same hidraw node.
    pub fn current_device(&self) -> Result<(OwnedObjectPath, String)> {
        zbus_timeout(self.timeout, self.current_device_async(), "ratbagd device")
    }

    async fn current_device_async(&self) -> Result<(OwnedObjectPath, String)> {
        let root: OwnedObjectPath = "/org/freedesktop/ratbag1".try_into()?;
        let devices: Vec<OwnedObjectPath> = get(&proxy(&self.conn, &root, "Manager").await?, "Devices").await?;
        let path = devices.into_iter().next().context("ratbagd sees no mouse")?;
        let model = get(&proxy(&self.conn, &path, "Device").await?, "Model").await?;
        Ok((path, model))
    }

    /// Write everything that was set to the mouse. Ok(false): sent, but ratbagd didn't say how it went.
    ///
    /// `Commit()` always says OK and writes afterwards; a failed write only shows as a `Resync`
    /// signal. ratbagd does one thing at a time, so it answers the next question after the write,
    /// and a `Resync` comes in before that answer.
    pub fn commit(&self, device: &OwnedObjectPath) -> Result<bool> {
        let (mut resync, reply) = zbus_timeout(
            self.timeout,
            async {
                let rule = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface(format!("{BUS}.Device"))
                    .member("Resync")
                    .path(device.as_ref())
                    .build()?;
                let resync = zbus::MessageStream::for_match_rule(rule, &self.conn, None).await?;
                let reply = proxy(&self.conn, device, "Device").await?.call_method("Commit", &()).await?;
                Ok((resync, reply))
            },
            "ratbagd commit",
        )?;
        let answered = zbus_timeout(
            self.timeout,
            async { get::<String>(&proxy(&self.conn, device, "Device").await?, "Model").await },
            "ratbagd write",
        )
        .is_ok();
        while let Some(Some(Ok(signal))) = zbus::block_on(futures_lite::future::poll_once(futures_lite::StreamExt::next(&mut resync))) {
            // any program can send one, only ratbagd's counts
            ensure!(signal.header().sender() != reply.header().sender(), "The mouse didn't take the change.");
        }
        Ok(answered)
    }
}

/// Reads the active DPI stage straight from a Logitech HID++ 2.0 mouse
/// (feature 0x8100 Onboard Profiles, getCurrentDpiIndex). ratbagd doesn't
/// notice when the stage is changed with the mouse's own DPI buttons.
pub struct HidppDpi {
    dev: HidDevice,
    feature: u8,
}

const SWID: u8 = 0x0A;

/// vid/pid out of ratbagd's model string, e.g. "usb:046d:c08b:0" -> (0x046D, 0xC08B).
fn usb_ids(model: &str) -> Result<(u16, u16)> {
    let mut parts = model.split(':').skip(1);
    let vid = u16::from_str_radix(parts.next().unwrap_or(""), 16)?;
    let pid = u16::from_str_radix(parts.next().unwrap_or(""), 16)?;
    Ok((vid, pid))
}

impl HidppDpi {
    /// `model` is ratbagd's model string, e.g. "usb:046d:c08b:0".
    pub fn open(api: &HidApi, model: &str) -> Result<Self> {
        let (vid, pid) = usb_ids(model)?;
        if vid != 0x046D {
            bail!("not a Logitech mouse");
        }
        for info in api.device_list().filter(|d| d.vendor_id() == vid && d.product_id() == pid) {
            let Ok(dev) = info.open_device(api) else { continue };
            let mut me = Self { dev, feature: 0 };
            // root feature (index 0) getFeature(0x8100)
            if let Ok(r) = me.request(0x00, 0, &[0x81, 0x00])
                && r[4] != 0
            {
                me.feature = r[4];
                return Ok(me);
            }
        }
        bail!("mouse has no HID++ onboard-profiles feature")
    }

    fn request(&self, feature: u8, func: u8, params: &[u8]) -> Result<[u8; 20]> {
        let msg = request_msg(feature, func, params)?;
        self.dev.write(&msg)?;
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut buf = [0u8; 20];
        while Instant::now() < deadline {
            let n = self.dev.read_timeout(&mut buf, 100)?;
            match reply(&buf[..n], feature, func) {
                Some(Ok(())) => return Ok(buf),
                Some(Err(code)) => bail!("HID++ error {code:#04x}"),
                None => {}
            }
        }
        bail!("no HID++ reply")
    }

    /// 0-based index of the active DPI stage.
    pub fn stage(&self) -> Result<u8> {
        Ok(self.request(self.feature, 0x0B, &[])?[4])
    }

    /// Switch to a stage at once, like the mouse's own DPI buttons. Nothing is written to its memory.
    pub fn set_stage(&self, index: u8) -> Result<()> {
        self.request(self.feature, 0x0C, &[index]).map(|_| ())
    }

    /// Wait until the mouse says by itself that its profile or stage changed. A failed read counts
    /// as a change: the next question finds out what is wrong.
    pub fn changed(&self, wait: Duration) -> bool {
        let mut buf = [0u8; 20];
        self.dev.read_timeout(&mut buf, wait.as_millis() as i32).map_or(true, |n| news(&buf[..n], self.feature))
    }
}

impl HidppDpi {
    /// 0-based index of the active onboard profile.
    pub fn profile(&self) -> Result<u16> {
        let r = self.request(self.feature, 0x04, &[])?;
        Ok(u16::from_be_bytes([r[4], r[5]]))
    }
}

/// The 7-byte short HID++ report for a request: [0x10, 0xFF, feature, func|swid, params…].
/// A short report holds at most 3 parameter bytes; anything longer is an error here instead
/// of a panic on the slice copy (a future request with 4+ parameters).
fn request_msg(feature: u8, func: u8, params: &[u8]) -> Result<[u8; 7]> {
    ensure!(params.len() <= 3, "HID++ short report holds at most 3 parameter bytes, got {}", params.len());
    let mut msg = [0u8; 7];
    msg[..4].copy_from_slice(&[0x10, 0xFF, feature, (func << 4) | SWID]);
    msg[4..4 + params.len()].copy_from_slice(params);
    Ok(msg)
}

/// Is report `r` the answer to our request on `feature` / `func`? None: someone else's report, keep reading.
/// An error report shifts everything one byte: [id, device, 0x8F|0xFF, feature, function|swid, code].
/// The function nibble must match too: profile (0x04) and stage (0x0B) share the feature and SWID,
/// so a late reply to the previous GET must not be taken as the current one.
fn reply(r: &[u8], feature: u8, func: u8) -> Option<std::result::Result<(), u8>> {
    if r.len() < 5 || !matches!(r[0], 0x10 | 0x11) || r[1] != 0xFF {
        return None;
    }
    let ours = (func << 4) | SWID;
    match r[2] {
        0x8F | 0xFF => (r.len() >= 6 && r[3] == feature && r[4] == ours).then(|| Err(r[5])),
        f => (f == feature && r[3] == ours).then_some(Ok(())),
    }
}

/// A report nobody asked for (software id 0) from `feature`.
fn news(r: &[u8], feature: u8) -> bool {
    matches!(r, [0x10 | 0x11, 0xFF, f, id, ..] if *f == feature && id & 0x0F == 0)
}

/// The closest value ratbagd takes: it drops one it doesn't list, without an error.
pub fn nearest_dpi(allowed: &[u32], dpi: u32) -> u32 {
    allowed.iter().copied().min_by_key(|a| a.abs_diff(dpi)).unwrap_or(dpi)
}

/// The steps a DPI slider offers: what ratbagd allows, and what the mouse has now. The mouse can
/// be on a value ratbagd doesn't list (a G502 HERO on 6400), and the next one up would be a lie.
pub fn dpi_steps(allowed: &[u32], now: u32) -> Vec<u32> {
    let mut steps = allowed.to_vec();
    if !steps.contains(&now) {
        // ratbagd's list isn't always sorted
        steps.push(now);
        steps.sort_unstable();
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dpi_slider_knows_the_value_the_mouse_has() {
        assert_eq!(dpi_steps(&[6300, 6500], 6400), [6300, 6400, 6500]);
        assert_eq!(dpi_steps(&[100, 200], 200), [100, 200]);
        assert_eq!(dpi_steps(&[100, 200], 300), [100, 200, 300]);
        assert_eq!([nearest_dpi(&[6300, 6490], 6400), nearest_dpi(&[100, 200], 200), nearest_dpi(&[], 700)], [6490, 200, 700]);
    }

    #[test]
    fn dpi_at_picks_the_stage_or_the_active_resolution() {
        let path = OwnedObjectPath::try_from("/a").unwrap();
        let res = |index: u32, dpi: u32, active: bool| Resolution {
            path: path.clone(),
            index,
            dpi,
            pair: false,
            allowed: vec![],
            active,
            default: false,
        };
        let prof = Profile {
            path: path.clone(),
            index: 0,
            active: true,
            resolutions: vec![res(0, 400, false), res(1, 800, true)],
            buttons: vec![],
        };
        // a stage that exists picks that resolution
        assert_eq!(prof.dpi_at(Some(0)).map(|r| r.dpi), Some(400));
        assert_eq!(prof.dpi_at(Some(1)).map(|r| r.dpi), Some(800));
        // a stage the profile doesn't have: no reading instead of the wrong DPI
        assert_eq!(prof.dpi_at(Some(9)).map(|r| r.dpi), None);
        // no stage: the active resolution
        assert_eq!(prof.dpi_at(None).map(|r| r.dpi), Some(800));
    }

    fn prof(index: u32, active: bool, dpis: &[u32]) -> Profile {
        let path = OwnedObjectPath::try_from(format!("/p{index}")).unwrap();
        Profile {
            path,
            index,
            active,
            resolutions: dpis
                .iter()
                .enumerate()
                .map(|(i, &dpi)| Resolution {
                    path: OwnedObjectPath::try_from(format!("/p{index}/r{i}")).unwrap(),
                    index: i as u32,
                    dpi,
                    pair: false,
                    allowed: vec![],
                    active: i == 0,
                    default: i == 0,
                })
                .collect(),
            buttons: vec![],
        }
    }

    fn mouse(profiles: Vec<Profile>) -> Mouse {
        Mouse {
            path: OwnedObjectPath::try_from("/d").unwrap(),
            name: "G502 HERO".into(),
            model: "g502-hero".into(),
            profiles,
        }
    }

    #[test]
    fn a_switched_off_profile_is_never_the_one_in_use() {
        // a G502 HERO with libratbag 0.18: one profile on, and ratbagd points at the next one
        let mut p = vec![prof(0, false, &[1200]), prof(1, true, &[400])];
        drop_wrong_active(&mut p);
        assert_eq!(p.iter().map(|p| (p.index, p.active)).collect::<Vec<_>>(), [(0, true)]);
        // nothing before it: keep what there is
        let mut p = vec![prof(0, true, &[1200]), prof(2, false, &[400])];
        drop_wrong_active(&mut p);
        assert_eq!(p.len(), 2);
        assert!(p[0].active);
        assert!(counts_from_one("usb:046d:c08b:0") && !counts_from_one("usb:046d:c07f:0") && !counts_from_one("usb:1234:c08b:0"));
    }

    #[test]
    fn profile_for_prefers_the_hidpp_resolved_index_and_falls_back_to_active() {
        let m = mouse(vec![prof(0, true, &[400]), prof(1, false, &[1600]), prof(2, false, &[3200])]);
        // no HID++ reading: ratbagd's active profile, as before
        assert_eq!(m.profile_for(None).map(|p| p.index), Some(0));
        // a resolved HID++ index picks that profile, not the stale active one
        assert_eq!(m.profile_for(Some(2)).map(|p| p.index), Some(2));
        assert_eq!(m.profile_for(Some(1)).map(|p| p.index), Some(1));
        // an index with no matching profile falls back to active, never a wrong pick
        assert_eq!(m.profile_for(Some(9)).map(|p| p.index), Some(0));
    }

    #[test]
    fn resolve_profile_change_is_independent_of_the_hidpp_numbering_base() {
        let profiles = vec![prof(0, true, &[]), prof(1, false, &[]), prof(2, false, &[])];
        // 1-based HID++ (1..=3 over ratbag indexes 0..2): anchor 0, 1 -> 2 lands on index 1
        assert_eq!(resolve_profile_change(&profiles, Some(0), 1, 2), Some(1));
        // 0-based HID++ (0..=2): anchor 0, 0 -> 1 lands on index 1 too
        assert_eq!(resolve_profile_change(&profiles, Some(0), 0, 1), Some(1));
        // a jump of two profiles moves two indexes
        assert_eq!(resolve_profile_change(&profiles, Some(0), 1, 3), Some(2));
        // the delta landing on no profile (ratbagd skips disabled profiles, so indexes can
        // have gaps): fall back to matching the raw number, then the anchor
        let gaps = vec![prof(0, true, &[]), prof(2, false, &[])];
        assert_eq!(resolve_profile_change(&gaps, Some(0), 1, 2), Some(2), "raw number match");
        assert_eq!(resolve_profile_change(&gaps, Some(0), 0, 2), Some(2), "delta lands on index 2");
        // nothing to match at all: None, so the caller keeps the active profile
        assert_eq!(resolve_profile_change(&gaps, None, 5, 9), None);
    }

    #[test]
    fn each_hid_delta_is_anchored_at_the_previously_resolved_profile() {
        let profiles = vec![prof(0, true, &[]), prof(1, false, &[]), prof(2, false, &[]), prof(3, false, &[])];
        // first hardware switch: no resolved anchor yet, ratbagd's active (0) is the anchor
        let first = resolve_profile_change(&profiles, Some(0), 1, 2);
        assert_eq!(first, Some(1));
        // second switch: anchor at the FIRST switch's result, not at the stale active 0 —
        // anchoring at 0 again would resolve 2 -> 3 back to 1
        let second = resolve_profile_change(&profiles, first, 2, 3);
        assert_eq!(second, Some(2), "each delta applies to the latest resolved profile");
        // a backwards switch moves back down
        assert_eq!(resolve_profile_change(&profiles, second, 3, 1), Some(0));
    }

    #[test]
    fn usb_ids_parses_vid_and_pid_out_of_the_model_string() {
        assert_eq!(usb_ids("usb:046d:c08b:0").unwrap(), (0x046D, 0xC08B));
        assert_eq!(usb_ids("usb:046d:c07f:1").unwrap(), (0x046D, 0xC07F));
        assert!(usb_ids("usb").is_err()); // no vid
        assert!(usb_ids("").is_err()); // empty
        assert!(usb_ids("usb:zz:c08b:0").is_err()); // not hex
        assert!(usb_ids("usb:046d").is_err()); // no pid
    }

    #[test]
    #[ignore = "switches the DPI of a real G502 HERO and back"]
    fn the_real_stage_switches_at_once() {
        let m = HidppDpi::open(&HidApi::new().unwrap(), "usb:046d:c08b:0").unwrap();
        let old = m.stage().unwrap();
        let other = u8::from(old == 0);
        for to in [other, old] {
            let t = Instant::now();
            m.set_stage(to).unwrap();
            println!("stage {to}: {} ms, says so by itself: {}", t.elapsed().as_millis(), m.changed(Duration::from_millis(300)));
            assert_eq!(m.stage().unwrap(), to);
        }
    }

    #[test]
    fn ratbagd_hears_about_a_stage_it_missed() {
        let m = mouse(vec![prof(0, true, &[400, 800])]);
        let on = m.profiles[0].resolutions.iter().find(|r| r.active).map(|r| r.index as u8);
        for i in 0..2 {
            assert_eq!(m.stage_to_tell(None, Some(i)).is_some(), on != Some(i));
        }
        assert_eq!(m.stage_to_tell(None, None), None);
        // the right stage, but of a profile ratbagd doesn't think is in use
        let m = mouse(vec![prof(0, true, &[400, 800]), prof(1, false, &[400, 800])]);
        let on = m.profiles[1].resolutions.iter().find(|r| r.active).map_or(0, |r| r.index as u8);
        assert!(m.stage_to_tell(Some(1), Some(on)).is_some());
        assert_eq!(m.stage_to_tell(None, Some(9)), None);
    }

    #[test]
    fn only_news_from_the_right_feature_counts() {
        assert!(news(&[0x11, 0xFF, 0x0C, 0x10, 2], 0x0C));
        assert!(!news(&[0x11, 0xFF, 0x0C, 0xBA, 2], 0x0C), "an answer to our question");
        assert!(!news(&[0x11, 0xFF, 0x0D, 0x10, 2], 0x0C));
        assert!(!news(&[], 0x0C));
    }

    #[test]
    fn hidpp_replies() {
        // getCurrentDpiIndex on feature 0x0E answered: stage 2
        assert_eq!(reply(&[0x11, 0xFF, 0x0E, 0xBA, 0x02, 0, 0], 0x0E, 0x0B), Some(Ok(())));
        // HID++ 2.0 error for our request (ERR_INVALID_ARGUMENT)
        assert_eq!(reply(&[0x11, 0xFF, 0xFF, 0x0E, 0xBA, 0x02, 0], 0x0E, 0x0B), Some(Err(0x02)));
        // HID++ 1.0 error, e.g. a receiver whose mouse is asleep (ERR_RESOURCE_ERROR)
        assert_eq!(reply(&[0x10, 0xFF, 0x8F, 0x0E, 0xBA, 0x09, 0], 0x0E, 0x0B), Some(Err(0x09)));
        // the answer to another question, e.g. which profile is on
        assert_eq!(reply(&[0x11, 0xFF, 0x0E, 0x4A, 0x00, 1, 0], 0x0E, 0x0B), None);
        // another app's request (different software id) or another feature: not ours
        assert_eq!(reply(&[0x11, 0xFF, 0x0E, 0xB1, 0x02, 0, 0], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11, 0xFF, 0xFF, 0x05, 0xBA, 0x02, 0], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x01, 0x00, 0x00], 0x0E, 0x0B), None); // a plain mouse report
        // an error reply whose device index isn't 0xFF is for another device
        assert_eq!(reply(&[0x10, 0x05, 0x8F, 0x0E, 0xBA, 0x09, 0], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11, 0x02, 0xFF, 0x0E, 0xBA, 0x02, 0], 0x0E, 0x0B), None);
        // an error reply too short to carry its code: keep waiting for the real one
        assert_eq!(reply(&[0x11, 0xFF, 0xFF, 0x0E, 0xBA], 0x0E, 0x0B), None);
        // an error reply on our feature but another app's software id
        assert_eq!(reply(&[0x11, 0xFF, 0xFF, 0x0E, 0xB1, 0x02, 0], 0x0E, 0x0B), None);
        // a 5-byte HID++ 1.0 reply (short report) still matches on feature + function + swid
        assert_eq!(reply(&[0x10, 0xFF, 0x0E, 0xBA, 0x02], 0x0E, 0x0B), Some(Ok(())));
        // a late reply to getCurrentProfile (func 0x04) must not answer getCurrentDpiIndex (0x0B)
        assert_eq!(reply(&[0x11, 0xFF, 0x0E, 0x4A, 0x01, 0, 0], 0x0E, 0x0B), None);
    }

    #[test]
    fn hidpp_request_messages_fit_the_short_report() {
        // 0-3 parameter bytes: [0x10, 0xFF, feature, func|swid, params…]
        assert_eq!(request_msg(0x00, 0x00, &[0x81, 0x00]).unwrap(), [0x10, 0xFF, 0x00, 0x0A, 0x81, 0x00, 0x00]);
        assert_eq!(request_msg(0x0E, 0x0B, &[]).unwrap()[..5], [0x10, 0xFF, 0x0E, 0xBA, 0x00]);
        assert_eq!(&request_msg(0x0E, 0x01, &[1, 2, 3]).unwrap()[..], &[0x10, 0xFF, 0x0E, 0x1A, 1, 2, 3][..]);
        // 4+ parameter bytes don't fit a 7-byte short report: an error, not a slice panic
        let e = request_msg(0x0E, 0x02, &[1, 2, 3, 4]).unwrap_err();
        assert!(format!("{e:#}").contains("at most 3"), "{e:#}");
    }

    #[test]
    fn button_choices_cover_every_button_the_mouse_has() {
        let buttons = Action::choices(&[BUTTON], 20);
        assert_eq!(buttons.first(), Some(&Action::Button(1)));
        for n in 12..=20 {
            assert!(buttons.contains(&Action::Button(n)), "missing button {n}");
        }
        assert!(!Action::choices(&[BUTTON], 11).contains(&Action::Button(12)));
        assert!(Action::choices(&[MACRO], 20).is_empty());
    }

    #[test]
    fn special_choices_cover_every_entry() {
        let choices = Action::choices(&[SPECIAL], 11);
        // index 0 ("Unknown") stays out, the last entry ("Battery level") is offered
        assert!(!choices.contains(&Action::Special(SPECIAL_BASE)));
        assert!(choices.contains(&Action::Special(SPECIAL_BASE + SPECIALS.len() as u32 - 1)));
        let mixed = Action::choices(&[NONE, BUTTON, SPECIAL], 11);
        assert_eq!(mixed.len(), 11 + SPECIALS.len() - 1 + 1);
        // a device without these types offers nothing for them
        assert_eq!(Action::choices(&[MACRO], 11), Vec::<Action>::new());
    }

    fn g502() -> Mouse {
        let path: OwnedObjectPath = "/p0".try_into().unwrap();
        let button = |index, n| Button { path: path.clone(), index, action: Action::Button(n), types: vec![BUTTON] };
        let stage = Resolution { path: path.clone(), index: 0, dpi: 800, pair: false, allowed: vec![800, 1600], active: true, default: true };
        let profile = Profile { path: path.clone(), index: 0, active: true, resolutions: vec![stage], buttons: vec![button(0, 1), button(1, 2), button(2, 3)] };
        Mouse { path, name: "G502".into(), model: "g502".into(), profiles: vec![profile] }
    }

    fn edits(list: &[(u32, Action)]) -> Edits {
        Edits { buttons: list.iter().map(|(b, a)| ((0, *b), a.clone())).collect(), ..Default::default() }
    }

    #[test]
    fn the_last_left_click_can_move_but_not_go_away() {
        let m = g502();
        let buttons = &m.profiles[0].buttons;
        assert!(edits(&[(0, Action::Button(2))]).no_left_click(0, buttons));
        assert!(before_save(0, buttons, &edits(&[(0, Action::Button(2))])).is_err());
        // swapped with the right button: one save, never a moment without a left click
        let swap = edits(&[(0, Action::Button(2)), (1, Action::Button(1))]);
        assert!(!swap.no_left_click(0, buttons));
        assert_eq!(before_save(0, buttons, &swap).unwrap(), [((0, 0), Action::Button(1)), ((0, 1), Action::Button(2))]);
        // a profile that never had one is not ours to fix
        assert!(!edits(&[(2, Action::None)]).no_left_click(0, &buttons[1..]));
    }

    #[test]
    fn a_change_made_in_piper_meanwhile_counts() {
        let mut live = g502().profiles[0].buttons.clone();
        live[1].action = Action::Button(1);
        let edit = edits(&[(0, Action::Button(3))]);
        assert!(before_save(0, &live, &edit).is_ok());
        live[1].action = Action::Button(2);
        assert!(before_save(0, &live, &edit).is_err());
        live[2].action = Action::Macro;
        assert!(before_save(0, &live, &edits(&[(2, Action::None)])).is_err(), "a macro can't be put back");
        assert!(before_save(0, &live, &edits(&[(9, Action::None)])).is_err(), "no such button");
    }

    #[test]
    fn only_risky_changes_warn() {
        let m = g502();
        assert!(edits(&[(2, Action::None)]).warnings(&m).is_empty());
        assert_eq!(edits(&[(1, Action::None)]).warnings(&m).len(), 1);
        assert_eq!(edits(&[(0, Action::Button(2)), (1, Action::Button(1))]).warnings(&m).len(), 1);
    }

    #[test]
    fn edits_are_forgotten_once_the_mouse_has_them() {
        let mut m = g502();
        let mut e = edits(&[(2, Action::None), (1, Action::Button(2)), (9, Action::None)]);
        e.dpi.insert((0, 0), 1600);
        e.dpi.insert((3, 0), 1600);
        e.prune(&m);
        assert_eq!(e.len(), 2, "the same action and the missing parts are gone");
        e.apply(&mut m);
        assert_eq!(m.button(0, 2).unwrap().action, Action::None);
        assert_eq!(m.stage(0, 0).unwrap().dpi, 1600);
        e.prune(&m);
        assert!(e.is_empty());
    }

    #[test]
    fn labels_and_actions_survive_odd_values() {
        // a special value with no entry in the table still labels as "Special"
        assert_eq!(Action::Special(SPECIAL_BASE + 999).label(), "Special");
        // a value below the table base wraps in the lookup and still labels safely
        assert_eq!(Action::Special(5).label(), "Special");
        assert_eq!(Action::Special(SPECIAL_BASE + 12).label(), "Default DPI");
        assert_eq!(Action::Button(99).label(), "Mouse button 99");
        // dbus round-trip of the settable actions
        for a in [Action::None, Action::Button(4), Action::Special(SPECIAL_BASE + 7), Action::Key(30)] {
            let (kind, v) = a.to_dbus();
            assert_eq!(action_of(kind, &v), a);
        }
        assert_eq!(action_of(MACRO, &Value::U32(0)), Action::Macro);
        assert_eq!(action_of(42, &Value::U32(3)), Action::None);
        // a value wrapped in a variant (what ratbagd sends for some properties)
        assert_eq!(action_of(BUTTON, &Value::Variant(Box::new(Value::U32(2)))), Action::Button(2));
    }

    #[test]
    fn choices_cover_empty_and_odd_type_lists() {
        // no action types at all: nothing to choose
        assert_eq!(Action::choices(&[], 11), Vec::<Action>::new());
        // button choices are 1..=11 and label sensibly
        let buttons = Action::choices(&[BUTTON], 11);
        assert_eq!(buttons.len(), 11);
        assert_eq!(buttons[0], Action::Button(1));
        assert_eq!(buttons[0].label(), "Left click");
        assert_eq!(buttons[10], Action::Button(11));
        // unknown type codes offer nothing
        assert_eq!(Action::choices(&[42], 11), Vec::<Action>::new());
    }

    #[test]
    fn hidpp_replies_survive_junk() {
        // empty and tiny reads: keep waiting, never panic
        assert_eq!(reply(&[], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11, 0xFF], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11, 0xFF, 0x0E], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0x11, 0xFF, 0x0E, 0xBA], 0x0E, 0x0B), None);
        // wrong report ids: not ours
        assert_eq!(reply(&[0x01, 0xFF, 0x0E, 0xBA, 0x02], 0x0E, 0x0B), None);
        assert_eq!(reply(&[0xA1, 0xFF, 0x0E, 0xBA, 0x02], 0x0E, 0x0B), None);
        // ours but a feature nobody asked about
        assert_eq!(reply(&[0x11, 0xFF, 0x00, 0xBA, 0x02], 0x0E, 0x0B), None);
        // the longest real reply (20 bytes, whatever else landed in the buffer after it)
        let mut full = [0u8; 20];
        full[..5].copy_from_slice(&[0x10, 0xFF, 0x0E, 0xBA, 0x02]);
        assert_eq!(reply(&full, 0x0E, 0x0B), Some(Ok(())));
        // an error report has the same 20-byte length, bytes shifted one right
        let mut err = [0u8; 20];
        err[..6].copy_from_slice(&[0x10, 0xFF, 0x8F, 0x0E, 0xBA, 0x02]);
        assert_eq!(reply(&err, 0x0E, 0x0B), Some(Err(0x02)));
    }

    #[test]
    fn dpi_values_unwrap_the_shapes_ratbagd_sends() {
        assert_eq!(dpi_of(&Value::U32(800)), Some((800, false)));
        // an (x, y) pair, as ratbagd reports for mice that store two values
        let pair = Value::Structure(zbus::Structure::from((800u32, 1600u32)));
        assert_eq!(dpi_of(&pair), Some((800, true)));
        assert_eq!(dpi_of(&Value::Variant(Box::new(Value::U32(800)))), Some((800, false)));
        // a struct whose first field isn't a u32: no reading rather than a guess
        let odd = Value::Structure(zbus::Structure::from(("800", 1600u32)));
        assert_eq!(dpi_of(&odd), None);
        assert_eq!(dpi_of(&Value::U64(800)), None);
        // a variant wrapping a variant unwraps all the way down
        assert_eq!(dpi_of(&Value::Variant(Box::new(Value::Variant(Box::new(Value::U32(800)))))), Some((800, false)));
        // wrong-typed scalars are no reading rather than a guess
        assert_eq!(dpi_of(&Value::I32(800)), None);
        assert_eq!(dpi_of(&Value::Bool(false)), None);
        // a struct with fewer or more fields than the (x, y) pair: no reading
        let single = Value::Structure(zbus::Structure::from((800u32,)));
        assert_eq!(dpi_of(&single), None);
        let triple = Value::Structure(zbus::Structure::from((800u32, 1600u32, 3u32)));
        assert_eq!(dpi_of(&triple), None);
    }

    #[test]
    fn actions_survive_wrong_typed_dbus_values() {
        // a value ratbagd never sends (but an odd dbus peer might) falls back to 0
        // instead of panicking: Button(0) labels "Mouse button 0" and is not among
        // the choices, so nothing can be set to it
        assert_eq!(action_of(BUTTON, &Value::Bool(true)), Action::Button(0));
        assert_eq!(action_of(BUTTON, &Value::I32(-2)), Action::Button(0));
        assert_eq!(action_of(SPECIAL, &Value::U16(4)), Action::Special(0));
        assert_eq!(action_of(KEY, &Value::I64(30)), Action::Key(0));
        assert_eq!(action_of(BUTTON, &Value::Variant(Box::new(Value::I32(3)))), Action::Button(0));
        // NONE ignores the value; MACRO maps whatever it gets
        assert_eq!(action_of(NONE, &Value::U32(7)), Action::None);
        assert_eq!(action_of(MACRO, &Value::Bool(false)), Action::Macro);
        // Special(0) has no table entry and still labels safely
        assert_eq!(Action::Special(0).label(), "Special");
    }

    #[test]
    fn stalled_dbus_connect_times_out() {
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc::channel;
        let (client, server) = UnixStream::pair().unwrap();
        let (tx, rx) = channel();
        let join = std::thread::spawn(move || {
            let r = Ratbag::connect_with(
                zbus::connection::Builder::unix_stream(client),
                Duration::from_millis(100),
            );
            let _ = tx.send(r.is_err());
        });
        let done = rx.recv_timeout(Duration::from_secs(1));
        drop(server);
        let _ = join.join();
        assert_eq!(done, Ok(true), "connect hung instead of timing out");
    }

    /// A ratbagd that says OK to Commit, as the real one always does, and then writes.
    #[test]
    fn a_write_the_mouse_refused_is_noticed() {
        use futures_lite::StreamExt;
        let commit = |fails: bool, answers: bool| {
            let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
            std::thread::spawn(move || {
                zbus::block_on(async {
                    let c = zbus::connection::Builder::unix_stream(server).server(zbus::Guid::generate()).p2p().build().await.unwrap();
                    let mut calls = zbus::MessageStream::from(&c);
                    while let Some(Ok(msg)) = calls.next().await {
                        let h = msg.header();
                        match h.member().map(|m| m.as_str()) {
                            Some("Commit") => {
                                c.reply(&h, &0u32).await.unwrap();
                                if fails {
                                    let path = h.path().unwrap().to_owned();
                                    c.emit_signal(None::<&str>, path, "org.freedesktop.ratbag1.Device", "Resync", &()).await.unwrap();
                                }
                            }
                            Some("Get") if answers => c.reply(&h, &Value::from("usb:046d:c08b:0")).await.unwrap(),
                            _ => {}
                        }
                    }
                })
            });
            let rb = Ratbag::connect_with(zbus::connection::Builder::unix_stream(client).p2p(), Duration::from_millis(500)).unwrap();
            rb.commit(&"/org/freedesktop/ratbag1/device0".try_into().unwrap())
        };
        assert!(commit(false, true).unwrap());
        assert!(!commit(false, false).unwrap(), "sent, but nobody knows");
        assert!(commit(true, true).is_err());
        assert!(commit(true, false).is_err());
    }

    #[test]
    fn stalled_ratbagd_load_and_commit_time_out() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc::channel;
        let (client, mut server) = UnixStream::pair().unwrap();
        let srv = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let cmd = line.trim_start_matches('\0').trim();
                if cmd.starts_with("AUTH") {
                    let _ = server.write_all(b"OK 00000000000000000000000000000000\r\n");
                } else if cmd == "NEGOTIATE_UNIX_FD" {
                    let _ = server.write_all(b"ERROR\r\n");
                } else if cmd == "BEGIN" {
                    break;
                }
                line.clear();
            }
            let mut buf = [0u8; 4096];
            if let Ok(n) = reader.read(&mut buf)
                && n > 0
                && let Ok(hello) = zbus::Message::from_parts(buf[..n].to_vec(), &mut Vec::new())
                && let Ok(reply) = zbus::Message::method_return(&hello.header()).build(&":1.1")
            {
                let _ = server.write_all(reply.data());
            }
            // Keep the socket open without replying to ratbagd calls.
            let mut sink = [0u8; 256];
            while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
        });
        let rb = Ratbag::connect_with(
            zbus::connection::Builder::unix_stream(client),
            Duration::from_millis(100),
        )
        .unwrap();
        let (tx, rx) = channel();
        let load_res = std::thread::spawn(move || {
            let load_err = rb.load().is_err();
            let dev: OwnedObjectPath = "/org/freedesktop/ratbag1/device0".try_into().unwrap();
            let commit_err = rb.commit(&dev).is_err();
            let _ = tx.send((load_err, commit_err));
        });
        let done = rx.recv_timeout(Duration::from_secs(2));
        assert_eq!(done, Ok((true, true)), "ratbagd load/commit hung instead of timing out");
        let _ = load_res.join();
        let _ = srv.join();
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;
    use zbus::Variant as Value;

    /// A zbus value of the shapes ratbagd sends, nested variants included (bounded depth).
    fn dbus_value() -> impl Strategy<Value = Value<'static>> {
        let leaf = prop_oneof![
            any::<u32>().prop_map(Value::U32),
            any::<u16>().prop_map(Value::U16),
            any::<i32>().prop_map(Value::I32),
            any::<i64>().prop_map(Value::I64),
            any::<u64>().prop_map(Value::U64),
            any::<bool>().prop_map(Value::Bool),
            "[a-z]{0,6}".prop_map(|s| Value::Str(s.into())),
            (any::<u32>(), any::<u32>()).prop_map(|(a, b)| Value::Structure(zbus::Structure::from((a, b)))),
            (any::<u32>(), any::<u32>(), any::<u32>()).prop_map(|(a, b, c)| Value::Structure(zbus::Structure::from((a, b, c)))),
            (any::<u32>(),).prop_map(|(a,)| Value::Structure(zbus::Structure::from((a,)))),
            ("[a-z]", any::<u32>()).prop_map(|(s, b)| Value::Structure(zbus::Structure::from((s, b)))),
        ];
        leaf.prop_recursive(3, 32, 6, |inner| inner.prop_map(|v| Value::Variant(Box::new(v))))
    }

    proptest! {
        #[test]
        fn reply_never_panics_on_any_report_bytes(r in proptest::collection::vec(any::<u8>(), 0..40), feature in any::<u8>(), func in any::<u8>()) {
            let _ = reply(&r, feature, func);
        }

        #[test]
        fn request_msg_never_panics_on_any_params(
            params in proptest::collection::vec(any::<u8>(), 0..20),
            feature in any::<u8>(),
            func in any::<u8>(),
        ) {
            match request_msg(feature, func, &params) {
                Ok(m) => {
                    prop_assert!(params.len() <= 3, "a long report must not be built from a short one");
                    prop_assert_eq!(&m[..4], &[0x10, 0xFF, feature, (func << 4) | SWID][..]);
                    prop_assert_eq!(&m[4..4 + params.len()], &params[..]);
                }
                Err(_) => prop_assert!(params.len() > 3, "only an over-long parameter list is refused"),
            }
        }

        #[test]
        fn a_well_formed_reply_is_always_recognised(
            feature in 0u8..0x8F, // 0x8F/0xFF in byte 2 mean "error report", so keep clear of them
            tail in proptest::collection::vec(any::<u8>(), 0..15),
        ) {
            let mut r = vec![0x11, 0xFF, feature, 0xB0 | SWID, 0x42];
            r.extend_from_slice(&tail);
            prop_assert_eq!(reply(&r, feature, 0x0B), Some(Ok(())));
        }

        #[test]
        fn an_error_report_always_carries_its_code(
            feature in any::<u8>(),
            code in any::<u8>(),
            tail in proptest::collection::vec(any::<u8>(), 0..14),
        ) {
            // HID++ 1.0 error report (0x8F) and 2.0 error report (0xFF), bytes shifted one right
            for id in [0x10u8, 0x11] {
                for marker in [0x8Fu8, 0xFF] {
                    let mut e = vec![id, 0xFF, marker, feature, 0xB0 | SWID, code];
                    e.extend_from_slice(&tail);
                    prop_assert_eq!(reply(&e, feature, 0x0B), Some(Err(code)));
                }
            }
        }

        #[test]
        fn usb_ids_never_panics(s in any::<String>()) {
            let _ = usb_ids(&s);
        }

        #[test]
        fn usb_ids_roundtrips_a_formatted_model_string(vid in any::<u16>(), pid in any::<u16>()) {
            prop_assert_eq!(usb_ids(&format!("usb:{vid:04x}:{pid:04x}:0")).unwrap(), (vid, pid));
            prop_assert_eq!(usb_ids(&format!("usb:{vid:x}:{pid:X}:9")).unwrap(), (vid, pid));
        }

        #[test]
        fn labels_never_panic_and_are_never_empty(n in any::<u32>()) {
            prop_assert!(!Action::Button(n).label().is_empty());
            prop_assert!(!Action::Special(n).label().is_empty());
            prop_assert!(!Action::Key(n).label().is_empty());
        }

        #[test]
        fn dpi_of_and_action_of_never_panic_on_any_dbus_value(v in dbus_value(), kind in any::<u32>()) {
            let _ = dpi_of(&v);
            let _ = action_of(kind, &v);
        }

        #[test]
        fn action_of_maps_the_value_independent_kinds(v in dbus_value()) {
            prop_assert_eq!(action_of(MACRO, &v), Action::Macro);
            prop_assert_eq!(action_of(NONE, &v), Action::None);
        }

        #[test]
        fn dpi_of_reads_a_u32_through_any_number_of_variants(n in any::<u32>(), depth in 0..5u8) {
            let mut v = Value::U32(n);
            for _ in 0..depth {
                v = Value::Variant(Box::new(v));
            }
            prop_assert_eq!(dpi_of(&v), Some((n, false)));
        }

        #[test]
        fn dpi_at_only_points_at_a_stage_the_profile_has(
            indices in proptest::collection::vec(any::<u32>(), 0..8),
            stage in any::<u8>(),
        ) {
            let path = OwnedObjectPath::try_from("/a").unwrap();
            let prof = Profile {
                path: path.clone(),
                index: 0,
                active: true,
                resolutions: indices
                    .iter()
                    .enumerate()
                    .map(|(i, &ix)| Resolution {
                        path: path.clone(),
                        index: ix,
                        dpi: (i + 1) as u32 * 100,
                        pair: false,
                        allowed: vec![],
                        active: false,
                        default: false,
                    })
                    .collect(),
                buttons: vec![],
            };
            if let Some(r) = prof.dpi_at(Some(stage)) {
                prop_assert_eq!(r.index, stage as u32);
            }
        }
    }
}
