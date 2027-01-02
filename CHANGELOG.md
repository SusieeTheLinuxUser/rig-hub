# Changelog

All notable changes to Rig Hub are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/).

Rig Hub is licensed GPL-3.0-or-later, see [LICENSE](LICENSE).

## [Unreleased]

### Added

- Lights page (Linux): every light OpenRGB knows, with our own effects, previews and saved looks. All
  lights the same, or each device and fan channel its own. Needs OpenRGB installed, but Rig Hub runs it
  hidden, so its window stays closed. Your colors stay when you quit Rig Hub.
- KDE: a new DPI shows big on the screen for a moment, also over games.
- Logitech G535 (Linux): Rig Hub talks to it directly, so HeadsetControl isn't needed. It shows
  the sidetone and auto-off the headset really has, offers only the timer steps it knows, and uses
  a separate battery curve while charging. Not tested on a real one yet.
- Keychron V6 Max (Linux, over the cable): click a key on the picture to change it, for the Mac and
  Windows side and their Fn layers, and the knob too. Also lights, a color per key, zones, macros with
  recording, snap click, debounce, sleep times and a key test. It is saved in the keyboard when you
  press Save, with a warning before you lose a key like Esc or Enter.
- Keychron: Rig Hub tells you when a newer keyboard firmware is out. It never installs it: a guide with
  warnings shows how to do it on Keychron's site, at your own risk. The page also says clearly that
  changes need the USB cable.
- Mouse page: click a button in the picture to change what it does, right there. The pictures are
  built in now, so Piper isn't needed.
- Mouse page: nothing is sent to the mouse until you press Save, and "Throw away" drops your
  changes. Rig Hub warns before a save that could leave you unable to click, and puts the old
  buttons back after 15 seconds unless you say that everything still works.
- Mouse: changing the DPI of a stage works again. ratbagd refused it.
- Logitech G502 and G604: with libratbag 0.18 Rig Hub showed and edited the profile after the one the
  mouse really uses, so changes did nothing and the DPI shown was wrong.
- Headset page (Linux): volume, mute, microphone level, and a 10-band equalizer with five presets,
  your own presets, bass and treble sliders, and a preset per game. It needs PipeWire with
  WirePlumber 0.5 or newer, and stops when Rig Hub does.
- Bluetooth headsets (Linux) get the Headset page too: battery, volume, equalizer and the codec.
- Xiaomi and Redmi earbuds (Linux): the battery of the left earbud, the right one and the case, on the
  Headset page, in the tray and in the KDE widget. The low-battery warning says which one is low.
- "Start with the computer" in Settings (Linux), and `--tray` to start without a window.
- A second battery warning at 5%.
- "Check for updates" in Settings. Rig Hub also looks once a day now, not only when it starts.
- Settings has a switch for every line of the tray menu and the KDE widget. By default they now show
  only batteries and what is charging, no longer temperatures, fan speeds and DPI.
- Keyboard page (Linux): which keyboards are connected, how, and their battery where Linux
  reports one. On KDE Plasma 6 (Wayland) it can also give Caps Lock, left Alt and Windows,
  and the Menu key another job. One button puts every key back to normal. The change is a
  setting of KDE itself: Rig Hub never sits between you and your keyboard, so nothing can
  break when it crashes or is closed.
- The HS80 MAX headset card shows "Mic muted" when the boom is up. The mute
  flag is read in the same poll as charging (property 0xa6, right after the
  charge read, one open of the receiver). A reply that is not 0 or 1 leaves
  the indicator off. Unmuted stays quiet too: the label is only for mute.
- The HS80 MAX headset card shows charging while the USB-C cable is in. HeadsetControl
  reports the percent and always says "on battery" for this receiver; the charge flag
  is a separate read of the receiver's battery-status report. A failed read leaves the
  percent as HeadsetControl reported it.

### Changed

- New look: an Overview start page with one card per device (cooler temps as ring gauges,
  mouse DPI, headset battery, mic live/muted), each with an "Open" link to its page. The
  cooler page shows liquid, CPU, pump and fan as ring gauges. Rounder corners, softer hover
  states and a slightly deeper Midnight theme; all six themes stay. `--page overview` is the
  new default; `--page cooler` opens the cooler page.

### Fixed

- Recording a mouse button key on an ISO keyboard now stores the 102nd key (left of Z)
  instead of the other backslash, or nothing. A physical key Rig Hub has no code for is no
  longer replaced by the logical key.
- HID++ replies must match the requested function, so a late profile reply cannot be
  taken as the DPI stage (and the other way round).
- A GIF with no frames is refused instead of uploading an empty LCD image. A short
  Kraken HID reply is ignored instead of reading leftover or zero bytes as brightness
  or an empty memory slot.
- A failed LCD info read shows brightness as "–" instead of 100%. A mouse command no
  longer clears the LCD upload spinner.
- Overview cards show the real missing reason (HeadsetControl error, ratbagd, …)
  instead of a generic "Needs HeadsetControl". The KDE widget shows charging with ⚡.
- Clicking another page after typing a slider value keeps that value. Mic and Overview
  show “Muting…” or “Unmuting…” until the mixer confirms the change. A second click
  reverses the request. Settings save while the window sits in the tray on Windows and macOS.
- Two failed mute clicks in a row put the mic back to the last state amixer
  confirmed, so it no longer shows Muted while it is still live. A typed DPI stays
  on the profile and stage where it was typed. An arrow-key slider edit is sent
  when you leave the page, and dropped if that slider is gone (mouse or profile
  changed). A slow frame on the same page keeps the edit.
- Headset reconnect still re-sends confirmed sidetone and auto-off. A failed LCD
  info read retries while the cooler stays plugged in.
- The Windows installer (`irm … | iex`) no longer leaves `$ErrorActionPreference` and
  its variables in the caller's session.
- The "No headset found" help shows the right command for your distro. The old apt line never
  worked: Debian and Ubuntu don't package HeadsetControl. With HeadsetControl installed it no
  longer tells you to install it.
- Typing a number past every label into a slider's box (a long paste, or one so big it
  parses to infinity) no longer selects the slider's minimum and sends it to the device
  (lowest DPI, or brightness 0 = a black LCD). The typed number is clamped into the
  label range first, so it picks the nearest extreme label.
- Rerunning `install.ps1` while Rig Hub is running no longer fails mid-install: a running
  `rig-hub.exe` cannot be overwritten (sharing violation), so the new build is extracted
  to a fresh staging folder in the install dir first and the old exe is renamed aside
  under a unique name only when the replacement is in hand (and restored if swapping
  fails). If the old version is still running afterwards, the installer says to quit it
  from the tray; leftover `rig-hub.exe.old-*` copies are cleaned up on each run.
- Closing the window on a Linux desktop with no tray (stock GNOME without the AppIndicator
  extension) quits the app now. Before, it hid into a tray icon nothing showed: the app kept
  running and holding the devices, with no way to reopen or quit it except a relaunch.
- The private folder (XDG_RUNTIME_DIR) is only used when it is owner-only now; a group- or
  world-writable runtime dir falls back to `~/.cache/rig-hub`. That folder holds the KWin
  raise script, which KWin executes, so another local user must not be able to replace it.
  The fallback itself is checked too: the cache dir and the `rig-hub` folder must be real
  directories owned by the user (never symlinks), and a non-sticky group/other-writable
  cache dir is refused, so nobody else can swap the folder in between. The KDE widget looks
  in the same place, following a symlinked runtime dir like the app does.
- The cooler page's rotation slider no longer keeps showing a mid-drag angle after the
  rotation controls were disabled while dragging (an upload started, or the stored image was
  cleared): the pending drag angle is dropped under the slider's own scope id, and the
  slider shows the angle the LCD actually has again.
- A sidetone or auto-off the headset rejected is no longer reported as "Sidetone set".
  HeadsetControl exits 0 either way; the app now reads what it printed, so the toast shows
  the reason, the slider goes back and the retry after a reconnect works. With no headset
  plugged in the error toast is no longer empty.
- Typing a number into a slider's box now means what the label says. "800" in a DPI stage was
  taken as position 800 in the list and set the highest DPI; "50" for the mic gain meant step
  50. A typed value or rotation is sent once, on Enter, not at every digit.
- Starting with the receiver plugged in and the headset off no longer fails every re-send of
  sidetone and auto-off; they are sent when the headset is switched on.
- A headset without a battery is no longer shown as "off".
- An HS80 MAX that is charging no longer shows "Mic muted" after a stray report.
- A headset whose receiver has no USB product name shows its model instead of a blank name.
- The cooler LCD and its preview open images whose file extension is wrong (a PNG or WebP
  saved as .jpg, a GIF saved as .png), and transparent images are put on black instead of
  showing the color hidden under the transparency.
- A cooler that was unplugged and plugged back in (or reset on resume) within 2 seconds is
  reopened by itself; the first upload afterwards used to fail.
- Temperatures and fan speeds keep updating while a long GIF is converted and uploaded.
- An error message is no longer wiped right away by the next command's success.
- Recording a key for a mouse button uses the key's position, so it types the right letter on
  QWERTZ and AZERTY keyboards.
- A slider whose device vanished in the middle of a drag no longer keeps showing the old
  position after the device is back.
- Opening the Headset page no longer sends anything to the headset. An out-of-range
  sidetone or auto-off in settings.json used to be clamped to the maximum and sent; it now
  loads as "never set", and sliders only send a value the user changed.
- Mouse edits now say "Sent to the mouse" instead of "Saved": ratbagd writes the mouse's
  memory in the background and can't confirm it, so the page reloads again ~3 s later to
  show what ratbagd actually kept.
- The profile's only left click can no longer be changed or disabled from the button
  editor; set another button to "Left click" first.
- A mouse whose HID++ reads keep failing is no longer reopened about twice a second; the
  retry backs off up to 30 s.
- When every LCD memory slot is full and an upload fails, the app no longer claims the old
  image is still shown (it may have been deleted to make room).
- Holding an arrow key on a focused slider now sends one value after you let go, not one
  per key repeat.

- The DPI stage "Use now" button now reads the click from the button's own response — the
  enclosing scope only senses hover, so the click never registered before. Clicking the
  already-shown profile in the picker now re-sends the activation too, so after a HID++
  hardware profile switch the shown profile can be clicked to make ratbagd agree with it.
- The headset worker's poll deadline is now preserved across command wakeups: a queued
  command is handled without counting as a poll, so re-send retries only ever run on
  scheduled polls (5 s cadence) and a burst of commands can't exhaust the retry budget
  before the headset is ready.
- The mouse worker no longer deadlocks when a command arrives while the mouse is marked
  missing: the commit device path is extracted (and the State lock released) before the
  "not connected" toast re-locks State.
- A refused second launch now pokes the running instance's socket before exiting, so a
  window hidden in the tray is shown again instead of staying hidden.
- A lock file that cannot be opened at all (e.g. a read-only runtime dir) is no longer
  mistaken for a running instance: startup continues without the flock, best effort,
  instead of exiting without showing a window.
- An LCD upload that switches the display to the liquid screen but then fails (e.g. a
  bucket deletion refuses) now reports the display invalidation immediately — the UI
  forgets the old image and the error says the screen was switched but the wipe may be
  incomplete — instead of claiming the old image is still shown.
- Kraken 2023 (0x300E) units now refuse LCD uploads up front unless the firmware is
  read back as 1.x: firmware 2.x needs a different transfer path (GIFs are unsupported
  there entirely, per liquidctl issue #631) and an unknown/truncated firmware read is
  refused too, instead of failing mid-transfer over the legacy bucket protocol.

## [0.1.0-alpha.7]

### Changed

- The package version is now `0.1.0-alpha.7`, so the `v0.1.0-alpha.7` tag passes the
  release version guard (`v0.1.0-alpha.6` was already released).

### Fixed

- A crafted GIF whose header declares a huge logical screen (e.g. 65535×65535 in a few
  dozen bytes) could make the GIF decoder allocate ~17 GB and abort the whole app. The
  LCD GIF path now decodes with limits (512 MiB allocation cap, 4096 px per side) and
  rejects such files with a clean error instead. The resize to the LCD also crops to the
  screen's aspect ratio before scaling, so an extreme-aspect frame inside the cap (e.g.
  4096×1) can no longer allocate a multi-GB intermediate and abort the app.
- After a hardware profile switch on the mouse, the DPI readouts (pop-up, "now" pill,
  tray row, mouse page, profile highlight) no longer use the previous profile: they
  follow the profile the mouse itself reports over HID++. Limitation: a switch between
  the initial ratbagd load and the first HID++ sample is stored unresolved, so the
  readouts keep ratbagd's active profile until the next profile change.
- Sidetone and auto power-off are now re-sent to the headset on a detected reconnect
  (startup counts, and so does a poll that catches the headset missing or listed-but-off;
  a power cycle that starts and ends entirely between two polls that both see a live
  headset is not detected), but only when the user actually set them; a re-send that fails
  is retried on later polls (bounded), and cancelled by a newer successful write, so a fresh install
  no longer risks pushing default values onto the headset. A rejected change reverts to
  the last value the headset confirmed, but only while it is still the newest slider edit
  for that setting (each save carries a per-field sequence number), so a queued value that
  repeats an older one can't revert a newer edit. The reconnect re-send uses the confirmed
  values, not a still-pending edit — the queued command for that edit re-sends it itself —
  and the confirmed values are kept in app state seeded once at startup, so a
  crashed-and-restarted headset worker keeps them instead of mistaking a pending edit for a
  confirmed one. Migration note: settings files written by 0.1.0-alpha.6 always contain
  plain `sidetone`/`idle_minutes` values (its defaults 0 and 10 min included, saved
  whenever anything changed), and those load as "set" — so after upgrading, the app
  re-sends the saved values at startup and on every detected reconnect (the values stay
  "set"): 0 / 10 min when those were what alpha.6 saved, or your own values (e.g. sidetone
  64, auto-off 30 min) when you had set them, even if you never touched those sliders.
- The cooler is detected as unplugged within ~2 s (USB bus check on the idle loop) instead
  of staying "connected" until a command fails.
- A failed LCD upload after the device's memory was wiped now clears the stored image and
  says the LCD reset to the liquid temperature screen, instead of claiming the old image is
  still showing.
- Commands sent while a device is gone (cooler brightness/liquid, mouse, mic) now raise a
  "not connected" toast instead of vanishing silently.
- The image picker no longer stays armed when the cooler is gone: it drops the request with
  a toast instead of opening the file dialog on its own much later.
- GIF uploads cap the frame count (600) in addition to the size limit, so a long GIF fails
  up front instead of keeping the cooler worker busy for minutes with no cancel.
- Kraken 2023 / 2023 Elite (USB 0x300C / 0x300E) are now in the LCD model table (same
  protocol as the 2024 models, per liquidctl's match table).
- hwmon readings map pump/fan by their `fanN_label`, so the older nzxt-kraken2 driver
  (hwmon `kraken2`, swapped labels, no pwm) reads correctly; unreadable or non-finite
  readings show "–" instead of a fake 0.0 °C / 0 rpm / 0%.
- The LCD preview image and the mouse artwork are decoded before the shared State lock is
  taken, so a large image no longer blocks every device worker mid-frame.
- The bug-report URL is built only when the button is clicked (it reads /proc and
  URL-encodes a long body), the usage line names `--screenshot` and `--version`, the
  single-instance guard uses an flock (exact even on a simultaneous double launch), the
  status-file temp is created with O_EXCL semantics (a planted symlink is not followed),
  `fc-match` is spawned with CREATE_NO_WINDOW on Windows, and the .desktop `Exec` line is
  quoted so a `$HOME` with spaces works.
