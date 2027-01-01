# Corsair devices in Rig Hub

Research notes for leaving iCUE, plus the one change this branch ships.
No vendor installer was downloaded or run. Nothing here was checked by
opening the devices; the byte samples are from the projects cited below.

The machine this is written for (from `lsusb`):

| Device | USB id | Today |
|---|---|---|
| Corsair K70 CORE RGB | `1b1c:1bfd` | status, and a few key remaps through KDE; nothing is sent to it |
| Corsair HS80 MAX receiver | `1b1c:0a97` | percent, sidetone, auto-off via HeadsetControl; charging and boom mute read here |
| Logitech G502 SE HERO | `046d:c08b` | already in Rig Hub (ratbagd + HID++) |
| Blue Yeti | `046d:0ab7` | already in Rig Hub (`amixer`) |
| NZXT Kraken Elite V2 | `1e71:3012` | already in Rig Hub |
| 3× NZXT RGB Controller | `1e71:2021` | lights, through a hidden OpenRGB (docs/lights.md) |

## What the K70 CORE RGB speaks

It is a Corsair **Bragi** keyboard (OpenRGB calls the same protocol
"Corsair peripheral v2"). Wired, 64-byte HID reports, 123 LEDs in a 6×21
matrix. The kernel's generic HID driver does the typing. `hid-corsair` does
not claim this id.

Sources, all read-only:

- **ckb-next** (GPL-2.0). `src/daemon/usb.h` defines `P_K70_CORE_RGB_3` as
  `0x1bfd`. That line landed in commit `e78f03e47126d3e7cabc44d3d3689f86322ba234`
  (2025-04-07, "Add a third version of K70 Core RGB that has a different bus
  id"), which touches `usb.h`, `usb.c`, `keymap_patch.c` and `led_bragi.c`.
  Two other K70 CORE ids exist and are not this keyboard: `0x1bff`
  (`P_K70_CORE_RGB_2`, wiki lists commit `8b5231f5`, issue 1010) and `0x2b0a`
  (`P_K70_CORE_RGB`, wiki lists commit `234ade81`, issue 1109).
  `BRAGI_HAS_MEDIA_MACRO` includes every K70 CORE id: the media keys are
  applied with a macro workaround, not as ordinary HID buttons.
  Lighting writes go through `src/daemon/device_bragi.c` and
  `src/daemon/led_bragi.c` (open a lighting handle, then write-data /
  continue-write). The Bragi keymap is `keymap_bragi` in
  `src/daemon/keymap.c`. Key remap and macros in the daemon are software:
  `cmd_bind` / `_cmd_macro` in `src/daemon/input.c` change the daemon's
  in-memory binding and the daemon emits the new scan codes. `hwsave` /
  `hwload` in the daemon manual save and load the RGB profile; bindings are
  left alone. So ckb-next does not document an on-device keymap write for
  this board.
- **OpenRGB** (GPL-2.0-or-later). `Controllers/CorsairPeripheralV2Controller/CorsairPeripheralV2Devices.h`
  defines `CORSAIR_K70_CORE_RGB_PID` as `0x1BFD`.
  `CorsairPeripheralV2Devices.cpp` describes it as a 6×21 keyboard zone and
  lists the extra keys (Profile, Light, Lock, mute, play/pause, next) in
  `corsair_k70_layout`. The controller (`CorsairPeripheralV2Controller.cpp` /
  `.h`) only does lighting: software vs hardware render mode, then a block
  write to the lighting endpoint. Requested in
  <https://gitlab.com/CalcProgrammer1/OpenRGB/-/issues/4103>. Lighting stays
  OpenRGB's job.
- **Linux** `drivers/hid/hid-corsair.c` (torvalds `master`). The id table is
  the K90 (macros and backlight), Glaive RGB, Scimitar Pro RGB, and the
  Vengeance K70 / K70 Rapidfire shared id. No `1bfd`. `linux-hardware.org`
  shows `1b1c:1bfd` on the generic usbhid keyboard class back to 2.6.
  `drivers/hid/hid-corsair-void.c` is the Void headset family, not this keyboard.
- **liquidctl**. Its Corsair drivers are coolers, PSUs and fan controllers.
  Nothing in that tree matches `1b1c:1bfd` or `1b1c:0a97`.

Packet shape the two projects agree on (mice and keyboards; not re-checked
on this board): report wrapped as Bragi, command byte `0x01` set / `0x02`
get / `0x05` close handle / `0x06` write / `0x07` continue / `0x0d` open
handle. Properties include brightness, hardware-vs-software mode, and
(on wireless devices) battery. A keyboard layout property is documented as
`0x41` (ANSI / ISO / ABNT / JIS). None of that is a keymap.

**Not in open source, so not implemented here.** The bytes that store an
on-device key assignment or macro on the K70 CORE. ckb-next only remaps
while its daemon is running. Someone leaving iCUE who wants the extra keys
to stay remapped with no daemon has to capture those writes themselves.

## What the HS80 MAX speaks

The receiver `1b1c:0a97` is a Corsair Slipstream dongle. The headset behind
it is `1b1c:0a96`. Control is Bragi HID on the vendor collection
**usage page `0xFF42`, usage `0x0001`**. Report id `0x02` out, `0x01` in,
64 bytes including the report ID. A subdevice byte routes the packet: `0x08` the receiver,
`0x09` the headset.

This is not the older HS80 (`1b1c:0a6b` and similar), whose sidetone is an
ALSA mixer and whose battery notifications are a different interrupt
(`03 01 01 …`, HeadsetControl issue 178). It is also not receiver
`1b1c:2a0f`, which has no HID interface at all (HeadsetControl issue 321).
This machine's id is `0a97`, which does have the vendor collection.

Sources:

- **HeadsetControl** (GPL-3.0). Tag `4.0.0` (2026-07-23) lists "HS80 Max".
  The change is PR 537, merge commit
  `8b27b4ce787b08c986a0a24832d042814dd37486`, file
  `lib/devices/corsair_void_v2w.hpp`, class `CorsairVoidV2W`. Product ids:
  `0x2a08` (Void Wireless v2), `0x2a02` (Virtuoso Max), `0x0a97` (HS80 MAX).
  Capabilities it advertises: sidetone, battery, inactive time. It does
  **not** advertise an equalizer or a microphone-mute capability.
  Battery is property `0x0f` on endpoint `0x09`: reply bytes 4–5 are a
  little-endian uint16, 0–1000, tenths of a percent, divided by 10 for the
  JSON `level`. A first reply of the paired headset id (`0x0a96`, which
  prints as 271% if you forget to divide and bounds-check) is retried.
  `wakeDevice()` is a firmware read plus two heartbeats and does **not**
  switch software mode. `setSidetone` and `setInactiveTime` call
  `initializeDevice()`, which does set software mode (`property 0x03 = 2`)
  and the author reports an audible pop. The battery getter also sends
  property `0xa6` and treats byte 4 `== 1` as "mic up", but that bit is not
  a listed capability, so the JSON battery object Rig Hub already parses
  (`status` + `level`) has no mute field. The getter never sends property
  `0x10`, and the status it returns is always `BATTERY_AVAILABLE` (or
  unavailable). That is why the card used to say "on battery" while the
  cable was plugged in.
- **chrisingram22/hs80-battery-widget**, [Windows 11 capture](https://github.com/chrisingram22/hs80-battery-widget/blob/c804f98bc37869c24ee2189575072fb68d1d83b9/RESULTS.md#L34-L61)
  and [USB-C charging log](https://github.com/chrisingram22/hs80-battery-widget/blob/c804f98bc37869c24ee2189575072fb68d1d83b9/RESULTS.md#L152-L164), captured 2026-10-16
  on `1b1c:0a97` with iCUE running. Same collection. Battery
  `02 09 02 0f` → `01 01 02 00 c2 01` = 450 = 45.0%. Charge
  `02 09 02 10` → `01 01 02 00 02 00` on battery, and after USB-C plug-in
  `01 01 02 00 01 00` (1 = charging, seen within a second, level jumping
  43% → 72% while charging). Mic mute `02 09 02 a6`, byte 4 is 1 when the
  boom is up. Reply layout: `[0]` report id `0x01`, `[1]` route, `[2]`
  command echo `0x02`, `[3]` status `0x00`, `[4..5]` uint16 LE. The property
  id is not echoed, so a reply has to be matched to the request that was
  just sent. Do not send the software-mode set `02 08 01 03 00 02`.
- **ToastKiste21/corsair-hs80-max-re**, `docs/bragi_protocol.md`. Same
  transport (report ids, 64 bytes, subdevice `0x09` = child 1). Property
  table: `0x0f` battery, `0x10` battery status, `0xa6` mic mute. The table
  says `0x10` is "0–3" and does not define the values; the widget capture
  above is the one that maps 1 and 2.
- **Linux** `drivers/hid/hid-corsair-void.c`. Battery sysfs for Void
  receivers (`0x0a0c`, `0x0a2b`, and the other ids in that file). `0x0a97`
  is not one of them, so UPower will not show this headset, and Rig Hub's
  `upower --dump` path will not either.
- **liquidctl**. No HS80 driver. See above.

HeadsetControl issue 321 is closed by the 4.0.0 work for `0a97`. A distro
package older than 4.0.0 still prints an empty device list for this
receiver. Rig Hub then shows "No headset found" and does not attempt the
charge read.

### Why the GET buffers differ

Rig Hub uses [hidapi 2.6.7](../Cargo.lock#L1420) with [linux-native on Linux and the defaults elsewhere](../Cargo.toml#L26-L36).
Both GETs use `02 09 02` followed by `10` (charge) or `a6` (mute) and 60 zero bytes.

- **Windows** counts the [report ID in the report length](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/hidpi/ns-hidpi-_hidp_caps).
  The [default build](https://github.com/ruabmbua/hidapi-rs/blob/8729463f8a96b6d4671b7ef114b5ead65ccd7469/build.rs#L174-L190)
  uses the [C backend](https://github.com/libusb/hidapi/blob/ff67c77daddbd8e61ad3873ac16f8edc005f943f/windows/hid.c#L1081-L1106), which
  pads short writes at the end and passes longer ones to `WriteFile` unchanged.
  A leading zero would select ID zero. Send the captured 64 bytes directly.
- **Linux** keeps the extra `00` before those 64 bytes, as in [OpenLinkHub](https://github.com/jurkovic-nikola/OpenLinkHub/blob/4bf0a064de6a4540d3480e85c2b7d1e39951d601/src/devices/hs80maxW/hs80maxW.go#L1715-L1764).
  [hidapi](https://github.com/ruabmbua/hidapi-rs/blob/8729463f8a96b6d4671b7ef114b5ead65ccd7469/src/linux_native.rs#L496-L538)
  passes all 65 bytes to hidraw. The [USB HID driver](https://github.com/torvalds/linux/blob/v6.18/drivers/hid/usbhid/hid-core.c#L905-L968)
  removes the zero from the data sent over USB.
- **macOS** keeps the existing 65-byte write. [hidapi](https://github.com/libusb/hidapi/blob/ff67c77daddbd8e61ad3873ac16f8edc005f943f/mac/hid.c#L1111-L1129)
  passes ID zero separately and the remaining 64 bytes to IOKit. Untested on hardware.

Read up to 64 bytes on both Windows and Linux. [Windows hidapi](https://github.com/libusb/hidapi/blob/ff67c77daddbd8e61ad3873ac16f8edc005f943f/windows/hid.c#L1167-L1219)
only skips an initial zero, and [Linux hidraw](https://docs.kernel.org/hid/hidraw.html#read) keeps numbered reports intact.
Both leave reply ID `01` at byte 0.

On Windows, first check that `headsetcontrol -b -o json` lists the HS80 MAX
as the first device. Otherwise [the worker](../src/workers.rs#L1373-L1384)
never reaches these GETs. The [Windows capture](https://github.com/chrisingram22/hs80-battery-widget/blob/c804f98bc37869c24ee2189575072fb68d1d83b9/RESULTS.md#L119-L126)
found the control collection on interface 3, while [HeadsetControl](https://github.com/Sapd/HeadsetControl/blob/9e52de8b3864ab6f0f662a83d5fc4256bd2b2065/lib/devices/corsair_void_v2w.hpp#L54-L59)
specifies interface 4. Rig Hub selects it by usage.

## Features that matter when leaving iCUE and G HUB

| Feature | Linux today | How | Effort | Risk |
|---|---|---|---|---|
| HS80 battery percent | Yes, once HeadsetControl is ≥ 4.0.0 | HeadsetControl `-b -o json`, already parsed (`BATTERY_AVAILABLE` / level). The in-tree sample in `src/audio.rs` is an HS80 MAX reply. | Done before this branch | Low. Polling uses `wakeDevice`, not software mode. |
| HS80 charging | The percent did not say so | Property `0x10` on the vendor collection. This branch reads it after the HeadsetControl poll and flips the existing "charging" label. | Small. Shipped here. | Low. One GET, retried once if the reply is not a charge flag, so a poll can write twice and wait out two 500 ms reads. Only the two captured values are accepted. The open prefers usage page FF42 usage 0001. If hidapi reports no usage page on this receiver at all, it falls back to USB interface 4 without a usage check (HeadsetControl's Linux choice). A parsed usage that is not FF42/0001 is not written. Software-mode is not sent. |
| HS80 sidetone | Yes, HeadsetControl, already a slider | HID property write inside `setSidetone`. Confirmed in PR 537 on an HS80 MAX. | Done | Medium. The set path switches software mode and the author heard a pop. Reading sidetone back is not implemented upstream, which is why Rig Hub remembers the last value that stuck. |
| HS80 auto-off | Yes, already a slider | `setInactiveTime`, 0–90 minutes, property `0x0e` after opening `0x0d`. | Done | Same pop as sidetone, because it shares `initializeDevice`. |
| HS80 mic mute | Shown on the Overview headset card and the headset page when the boom is up | Property `0xa6` GET immediately after the charge GET, same open. Reply byte 4 `1` = muted, `0` = unmuted (uint16 LE, high byte 0). Anything else is unknown and the card stays quiet. HeadsetControl still reads 0xa6 and drops it, so this is our own GET. | Small. Shipped here. | Low. One extra GET on the poll that already opens the vendor collection, retried once if the reply is not 0 or 1. No software-mode write. |
| HS80 EQ | No | Wireless v2 class has no equalizer capability. iCUE's EQ is not in ckb-next, OpenRGB, HeadsetControl or the kernel driver. | Needs a capture of iCUE's EQ writes | High until those bytes exist. Do not guess a filter block. |
| K70 extra keys, as the keyboard sends them | Yes for anything that is a standard HID key | Generic usbhid. OpenRGB's layout names Profile, Light, Lock, mute, play, next. Whether each one already emits a consumer-page event is a hand check (`evtest`), not a protocol question. | None if they already emit | Low. |
| K70 macros, and remaps beyond the few Rig Hub does through KDE (PR #75), while a daemon runs | Yes, outside Rig Hub | ckb-next `bind` / `macro`, software, lost when the daemon stops. | Large to reimplement inside Rig Hub (evdev grab + uinput, or talk to ckb-next). Easy to swallow a key if the grabber dies. | High for a grabber. Low to keep telling people to run ckb-next. |
| K70 remap stored on the keyboard | Not documented | iCUE device-memory mode. No open-source write path found (ckb-next's `hwsave` is RGB). | Blocked on a capture | High. A bad write to the Bragi handle can overwrite the lighting map; ckb-next's own comments treat a bad lighting overlap as corrupting other slots. |
| K70 per-key lighting | Yes, outside Rig Hub | OpenRGB or ckb-next. | Out of scope | Stays out. OpenRGB already has the 1bfd matrix. |
| G502 (G HUB) DPI, profiles, buttons | Already in Rig Hub | ratbagd, plus HID++ for the live profile and DPI stage. | Done | Unchanged. G HUB lighting stays out. Onboard macros beyond what ratbagd exposes were not re-researched; the mouse path is the one that already ships. |

## What this branch implements

Charging on the HS80 MAX card. It is the smallest gap that the user can
see: the percent was already there, the word "charging" was not, and the
bytes are captured. Remaps stored on the keyboard are the feature people miss
most from iCUE, and open source does not have them, so they wait. (A few
remaps through KDE came later, in PR #75.)

The poll still runs HeadsetControl for the percent, sidetone capability and
auto-off capability. Only when the product name contains "HS80 MAX" does the
worker send one extra GET (property `10`), retried once if the reply is not a charge flag, and on `01 01 02 00 01 00`,
mark the existing battery value as charging. No software-mode write.

Hand check (not run here): with HeadsetControl ≥ 4.0.0, open the headset
page, plug the USB-C cable, confirm the card says charging and a percent,
unplug, confirm "on battery" and the same kind of percent. Sidetone and
auto-off should behave as before. If the cable is in and the card still
says on battery, that is not proof the read failed: a valid on-battery
reply (`01 01 02 00 02 00`) looks the same, because HeadsetControl already
says on battery. A failed read can be a vendor collection that is not
usage `FF42/0001`, the interface-4 fallback when no usage page is reported,
an open failure, a write failure, a read timeout, or a reply that is not a
charge flag. The percent from HeadsetControl stays either way.

The same open now also GETs property `0xa6` (mic mute) only after the first charge
GET succeeds without a retry. Byte 4 `1` shows "Mic muted" on the Overview card and the headset page;
`0` and any other reply show nothing. No software-mode write.

Hand check (not run here): with the headset on, flip the boom up and confirm
the card says "Mic muted", then flip it down and confirm the label goes away.
Charging, sidetone, and auto-off should behave as before.
