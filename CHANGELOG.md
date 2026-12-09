# Changelog

All notable changes to Rig Hub are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/).

Rig Hub is licensed GPL-3.0-or-later, see [LICENSE](LICENSE).

## [Unreleased]

### Fixed

- The DPI stage "Use now" button now reads the click from the button's own response — the
  enclosing scope only senses hover, so the click never registered before. Clicking the
  already-shown profile in the picker now re-sends the activation too, so after a HID++
  hardware profile switch the shown profile can be clicked to make ratbagd agree with it.
- The headset worker's poll deadline is now preserved across command wakeups: a queued
  command is handled without counting as a poll, so re-send retries only ever run on
  scheduled polls (5 s cadence) and a burst of commands can't exhaust the retry budget
  before the headset is ready.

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
