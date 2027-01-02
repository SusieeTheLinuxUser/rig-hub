# AGENTS.md

Rig Hub is one native Rust/egui app for a mouse (via ratbagd), keyboards, an NZXT Kraken cooler (temperatures + LCD), a headset (via HeadsetControl) and a Blue Yeti mic, with a tray icon and a KDE Plasma 6 widget. Linux first; Windows and macOS only get the cooler LCD and the headset. Alpha.

Keep this file short: only what the next agent would get wrong without it. Delete what's outdated. No progress logs; git and PRs have those.

- License: GPL-3.0-or-later. It must stay GPL: the Kraken LCD code is ported from liquidctl.
- Scope: any keyboard gets status and a few safe remaps. Keychron boards we have a layout for also get keys, lights and macros, as on their website. All other lights go through a hidden OpenRGB, with our own page and effects.

## Working on X? Read this first

| Working on | Read |
|---|---|
| Kraken temperatures, LCD uploads, the image picker | [docs/cooler.md](docs/cooler.md) |
| Mouse, ratbagd, HID++, DPI and profiles, the mouse picture | [docs/mouse.md](docs/mouse.md) |
| Keyboard list, key remaps | [docs/keyboard.md](docs/keyboard.md) |
| Keychron keyboards: keys, lights, macros | [docs/keychron.md](docs/keychron.md) |
| Lights, effects, OpenRGB | [docs/lights.md](docs/lights.md) |
| Headset, battery, sidetone, HS80 MAX, mic | [docs/headset.md](docs/headset.md) |
| UI, sliders, toasts, settings file, tray, single instance, KDE widget, update notice | [docs/app.md](docs/app.md) |
| New Corsair features (protocol research, sources) | [docs/corsair-plan.md](docs/corsair-plan.md) |

## Build, test, lint

```sh
# Debian/Ubuntu deps: sudo apt install libudev-dev pkg-config
nice -n 19 env CARGO_BUILD_JOBS=4 cargo build
nice -n 19 env CARGO_BUILD_JOBS=4 cargo test
nice -n 19 env CARGO_BUILD_JOBS=4 cargo clippy --all-targets -- -D warnings
```

- Run all three before a PR. On Windows leave out the `nice … env …` part.
- CI (`ci.yml`) builds and tests every PR on `ubuntu-22.04`, `windows-latest` and `macos-15`. Clippy runs only on Linux, and any warning fails it.
- Parsers of outside data (USB replies, command output, `/proc`, settings.json, …) also have `proptest` tests, which try random input, in `mod prop_tests`. The rule: never panic, and odd input reads as "unknown", not as a wrong value. Commit the failing seeds it saves in `proptest-regressions/`; CI replays them.
- CodeRabbit's clippy is off on purpose (`.coderabbit.yaml`): its sandbox can't build hidapi.

Flags: `--page overview|cooler|mouse|keyboard|lights|headset|mic|settings`, `--tray` (Linux: start without a window), `--version`, and `--screenshot <file>` (saves the window after about 4 s and exits; no tray, no lock).

**Starting the app touches the real devices, with `--screenshot` too.** All workers start, saved sidetone and auto-off are sent to the headset if it is on, and on KDE the widget files are updated.

## Branches

- `dev` is the default branch. Branch from `origin/dev` and open PRs into `dev` (`gh pr create --base dev`).
- `main` is prod. A release is a PR from `dev` into `main`, merged with a merge commit.
- The ruleset "Protect dev and prod" covers both: no deletion, no force push, PRs only, and the three CI `test (…)` jobs must pass.
- Reviews: OpenBot (`openbotgit[bot]`, its "## Change review" comment) must say OK TO MERGE for the latest commit ("on hold" is not a review); comment `@openbotgit` after each later push. Wait for CodeRabbit too while it has reviews left. When it is out (limit reached, rate limited, crashed, or it skipped the PR), OpenBot's review is enough: don't wait for CodeRabbit to come back.
- Delete a feature branch once its PR is merged (`gh pr merge --delete-branch`). Never pass `--delete-branch` on a release PR: its head branch is `dev`.

## Releases

1. Bump the version in `Cargo.toml` and `Cargo.lock`, and add notes to `CHANGELOG.md`, in a PR.
2. Release PR from `dev` into `main`.
3. Tag `main`, e.g. `v0.1.0-alpha.5`. `release.yml` then builds the 5 archives (Linux and macOS for x86_64 and aarch64, Windows x86_64).

- The tag without `v` must equal the version in `Cargo.toml`, or the build stops. With an old version the app would say its own release "is out".
- Releases are published as "latest" and **not** marked pre-release. The installers and the update notice use `releases/latest`, which skips pre-releases.
- The update notice only understands `X.Y.Z` plus an optional `-alpha`, `-beta` or `-rc`, each with an optional `.N`.

## Code map

| Path | What |
|---|---|
| `src/main.rs` | UI, tray, single instance, update-version parsing, widget install, window raise, status file |
| `src/workers.rs` | Shared `State`, `Settings`, one background thread per device, a `sensors` thread, the update check |
| `src/mouse.rs`, `src/mouse_ui.rs`, `src/diagram.rs`, `src/keys.rs` | ratbagd + HID++, the Mouse page, the clickable mouse picture, key codes ↔ names (codes are positions, so `captured` takes the physical key) |
| `src/kraken.rs` | Kraken sensors (hwmon) and LCD protocol (USB) |
| `src/audio.rs` | `headsetcontrol`, `amixer`, `upower`, HS80 MAX reads |
| `src/g535.rs` | Logitech G535 over HID++ (Linux) |
| `src/buds.rs` | Xiaomi and Redmi earbuds: left, right and case battery over their own Bluetooth channel (Linux) |
| `src/sound.rs` | Headset volume, mic, Bluetooth codec, equalizer (Linux, `pactl` + a PipeWire filter) |
| `src/autostart.rs` | The autostart entry (Linux) |
| `src/keyboard.rs` | Keyboard list, remaps through KDE's settings |
| `src/via.rs`, `src/keycodes.rs`, `src/keychron.rs` | Keychron: the VIA protocol, key codes ↔ names, the card on the Keyboard page |
| `src/openrgb.rs`, `src/lights.rs`, `src/lights_ui.rs` | OpenRGB's SDK client, effects + worker, the Lights page (Linux) |
| `src/theme.rs` | Color themes; all colors come from its `Palette` |
| `plasmoid/` | KDE widget, built into the binary |
| `assets/` | App icon (built in, and shipped in the Linux and macOS archives), README screenshots, mouse pictures from Piper |
| `install.sh`, `install.ps1` | Installers. `install.sh` also offers the udev rule for NZXT coolers (asks first, uses sudo) |

## Don't break a device

- **Kraken LCD:** keep `upload_gate` (it refuses the Kraken 2023 with firmware 2.x or unknown). Reuse a memory slot only when the upload fits; a wrong overlap check once wiped other stored screens.
- **HS80 MAX:** Windows GETs start with report ID `02` (64 bytes). Keep the leading `00` on Linux (65 bytes). Rig Hub's own reads never send the software-mode switch (`02 08 01 03 00 02`), never write to a HID collection with another usage, and never leave a second answer in the queue. Replies don't say which property they answer.
- **Headset:** send only values the user set or the headset confirmed. Never push defaults, and never clamp an out-of-range saved value: it loads as "never set".
- **G535:** it keeps its own settings. Never send it the saved `sidetone` / `idle_minutes`; those belong to headsets that can't be asked.
- **Mouse:** never write a profile without a left click. Edits wait for Save; a risky save goes back by itself after 15 s (worker, not UI). ratbagd's `Commit()` says OK before the flash is written, so the toast says "Sent to the mouse", not "Saved".
- **Keychron:** never send 0x0A, 0x0B, 0xAA or 0xAB, and never write a key code that `keycodes::dangerous` names: they wipe the keyboard or start its firmware update mode. No edits without the backup of the first read.
- **Lights:** never send colors to a Keychron or a K70 CORE through OpenRGB, never animate a device that saves each color, and never run a second OpenRGB that detects devices.
- **Keyboard (any other):** remaps only switch on KDE's own key options. Never grab an input device, write own XKB files or add a root daemon: a hang there means a keyboard that doesn't type. Letters, digits, Enter, Space, Shift and right Alt are never part of a remap. Leave options that are not in `KEYS` alone; Reset removes every one that is, whoever set it.

## Gotchas that apply everywhere

- **State lock:** the UI only reads `State` and sends commands to the workers. Take the lock with `workers::lock_state`, which survives a panic in another thread. Never hold it during device I/O or slow disk work, or while calling `toast` / `not_connected`: they lock it again, and the whole app hangs.
- **Unknown is never 0.** An unreadable value is `None` and shows as "–" or "unknown". A fake 0 looks real and sets off warnings.
- **No silent failures:** a command that is dropped or refused raises a toast, always through `set_toast` so it can't hide an earlier error.
- **`busy` is shared by the workers:** clear only your own marker. For LCD uploads check `lcd_pending`.
- **A second instance is possible.** Windows has no guard, `--screenshot` skips it, and on Unix it is best effort. Don't assume exclusive access to settings or devices.
- **Files:** write through `write_atomic`. Private files go only in `private_dir()`, never in shared `/tmp`.
- **Windows:** start programs with `audio::command` (it sets `CREATE_NO_WINDOW`), or a black window flashes.
- **Tray:** on Wayland closing destroys the window while the app lives on, and no frames run in the tray. Work that must go on there can't sit in the UI code.

## Only verifiable on real hardware

Unit tests and CI can't cover these. They need a hand test; say in the PR what was and wasn't tried. The steps are under "Check by hand" in each doc.

| Part | Dev rig |
|---|---|
| Mouse: remaps, DPI, profiles, unplug and replug | Logitech G502 HERO |
| Cooler: readings, LCD upload, rotation, brightness | Kraken Elite 2024 (Kraken Z, the 2023 models and LCD on Windows/macOS are untested) |
| Headset: battery, charging, boom mute, sidetone, auto-off, reconnect | Corsair HS80 MAX |
| Headset G535: everything in docs/headset.md | Logitech G535 (ordered, never tested yet) |
| Bluetooth headset: battery (left, right, case), codec, equalizer | Xiaomi OpenWear Stereo Pro |
| Mic: mute sync, gain, monitoring | Blue Yeti |
| Keyboard: list, live remap, lock screen, new login, reset | Corsair K70 CORE RGB |
| Keychron: everything in docs/keychron.md | Keychron V6 Max ANSI with knob |
| Lights | Dominator Titanium DDR5, 3x NZXT RGB Controller, Kraken Elite 2024 ring, G502 HERO |
| Tray, widget, window raise | KDE Plasma 6 Wayland |
