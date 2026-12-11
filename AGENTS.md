# AGENTS.md

Handoff notes for coding agents and fresh sessions. Keep this current after meaningful work.

## Branches (since 2026-11-28)

- `dev` is the default branch. Branch from `origin/dev` and open PRs into `dev` (`gh pr create --base dev`).
- `main` is prod: `v*` tags on it trigger the release build. A release is a PR from `dev` into `main`, merged with a merge commit.
- Both branches are protected by the ruleset "Protect dev and prod": no deletion, no force push, changes only through a PR, and CI `test (ubuntu-22.04)`, `test (windows-latest)`, `test (macos-15)` must pass.
- Nothing else lives on GitHub: delete a feature branch once its PR is merged (`gh pr merge --delete-branch`). Never pass `--delete-branch` on a release PR (`dev` into prod): its head branch is `dev`.

## What it is

Rig Hub: one native Rust/egui app for a mouse (via ratbagd), NZXT Kraken cooler (temps + LCD), headset (via HeadsetControl) and Blue Yeti mic (via ALSA `amixer`). Tray icon, KDE Plasma 6 widget, six themes. Linux first; Windows/macOS only get the cooler LCD and headset (see the platform table in `README.md`). Alpha. License GPL-3.0-or-later (Kraken LCD code is ported from liquidctl).

Scope: keyboards are in scope for remapping and status; RGB lighting stays out (OpenRGB does that).

## Layout

| Path | What |
|---|---|
| `CHANGELOG.md` | Keep-a-Changelog release notes (new in 0.1.0-alpha.7) |
| `src/main.rs` | UI, tray (Overview start page plus one page per device; see "UI structure"), single-instance socket, update-version parsing, KDE widget install, KWin window raise, status file for the widget |
| `src/workers.rs` | Shared `State`, `Settings` (load/save), one background thread per device (cooler, mouse, headset, mic) plus a one-shot update check. The UI only reads `State` and sends commands |
| `src/mouse.rs` | ratbagd over D-Bus (zbus) + live DPI stage from Logitech HID++ (hidapi). Linux only |
| `src/kraken.rs` | Kraken status (hwmon, Linux) and LCD protocol over USB (nusb/hidapi), ported from liquidctl `kraken3` |
| `src/audio.rs` | `headsetcontrol`, `amixer`, `upower --dump` parsing |
| `src/diagram.rs` | Clickable mouse picture, using Piper's artwork from the user's own install |
| `src/keys.rs` | evdev key codes ↔ names ↔ egui keys |
| `src/theme.rs` | Color themes |
| `plasmoid/` | KDE widget (`metadata.json`, `contents/ui/main.qml`). Embedded in the binary with `include_str!` |
| `assets/` | `rig-hub.svg` (app icon, embedded and shipped in release tarballs), `screenshots/` for the README |
| `install.sh` | Linux/macOS installer: downloads from `releases/latest`, puts the binary in `~/.local/bin`; on Linux also the icon, a `.desktop` file, and (asks first, with sudo) a udev rule for NZXT USB access |
| `install.ps1` | Windows installer, same idea (`releases/latest`, x86_64 zip) |
| `.coderabbit.yaml` | Turns off CodeRabbit's clippy (its sandbox has no libudev, so hidapi won't build) |

## Build, test, lint

```sh
# Debian/Ubuntu deps: sudo apt install libudev-dev pkg-config
nice -n 19 env CARGO_BUILD_JOBS=4 cargo build
nice -n 19 env CARGO_BUILD_JOBS=4 cargo test
nice -n 19 env CARGO_BUILD_JOBS=4 cargo clippy --all-targets -- -D warnings
```

Windows (PowerShell has no `nice` or `env`): run the same three as plain `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings`.

Tests are unit tests for command output parsing, version handling, single-instance behavior, key codes, Kraken math, settings persistence and recovery, and device-setting rollback. The parsers of outside data (HID++ reports, Kraken bucket packets/hwmon, headsetcontrol/amixer/upower output, settings.json, the update-tag header, the Piper ini/SVG) also have `proptest` property tests in `mod prop_tests` in each file — the rule is never panic, and odd input reads as "unknown", not a wrong value. `proptest` is a dev-dependency with `default-features = false, features = ["std"]` (no fork/tempfile); failing seeds are saved in `proptest-regressions/` and checked in so CI replays them. Run all three commands before a PR. CI fails on any clippy warning, but clippy runs only on the Linux (ubuntu) job, so only Linux clippy warnings fail CI — see the CI section below.

## CI and releases

- `.github/workflows/ci.yml`: on push to `main` and every PR. Build + test on `ubuntu-22.04`, `windows-latest`, `macos-15`; clippy on Linux only. (`macos-14` is rejected by GitHub now.)
- **Dependabot** (`.github/dependabot.yml`): cargo and github-actions run weekly; minor+patch updates are grouped into one PR per ecosystem, majors still get individual PRs.
- `.github/workflows/release.yml`: on a `v*` tag. Builds 5 archives: `rig-hub-{x86_64,aarch64}-linux.tar.gz`, `rig-hub-{aarch64,x86_64}-macos.tar.gz` (Intel is cross-built on Apple Silicon), `rig-hub-x86_64-windows.zip`.
- **Version guard:** the first release step fails unless the tag minus `v` equals `version` in `Cargo.toml`. So: bump `Cargo.toml` (and `Cargo.lock`) in a PR, merge, then tag, e.g. `v0.1.0-alpha.5`.
- Releases are published with `make_latest: true` and **not** marked pre-release, because the installers and the update check use `releases/latest`, which skips pre-releases.

## Update notice

At startup a worker thread runs `curl -sSI --max-time 10 <repo>/releases/latest` and reads the tag from the `location:` redirect header (no GitHub API: it allows only 60 requests/hour). If that tag is newer than `CARGO_PKG_VERSION`, a "⬆ Rig Hub X is out" button shows and opens the release page. Nothing is downloaded. Silent on any failure. Version compare understands `X.Y.Z` plus `-alpha.N` / `-beta.N` / `-rc.N`, anything else counts as "no update". That's why the tag must match `Cargo.toml`: a stale version makes the app say its own release "is out".

## UI structure

- Left nav (`nav`, `nav_item`) picks a `Page`: Overview (start page), Cooler, Mouse, Headset, Microphone, Settings. Status dots come from `dot(&Dev, p)`.
- Overview (`App::overview`) is read-only: one `device_card(ui, p, title, status, |ui| …)` per device, laid out in `fit_columns` columns (2 when wide, 1 when narrow). `device_card` returns true when its "Open" link is clicked. To add a device, add one more `device_card` call there and a page. Every setting stays on the device pages.
- Shared widgets in `main.rs`: `card` (titled section), `gauge` (270° ring, `frac` 0..=1 or None = unknown), `big_number`, `pill`, `toggle`, `live_slider`, `battery_text`/`battery_color`, `temp_color`/`temp_frac`. Colors come only from the `Palette` (`theme.rs`); `theme::apply` sets corner radius, spacing and hover/selected fills for all six themes.
- The cooler page shows four gauges (liquid, CPU, pump %, fans %) four across, or 2×2 when narrow.

## Gotchas (learned the hard way)

- **headsetcontrol exits 1** with an empty device list when no headset is reachable (e.g. dongle in, headset off). That's normal, not an error: `audio::headset()` skips the exit-status check and parses stdout. Setting commands (`-s`, `-i`) do check it.
- **Headset settings revert on failure:** the slider saves at once (headsetcontrol takes ~170 ms), and `set_or_revert` puts the last value the headset *confirmed* back if it rejects the new one (confirmed values are tracked per field in `State.conf_sidetone`/`conf_idle`, seeded from Settings once at startup so a crashed-and-restarted worker keeps them), but only while that command is still the newest stored edit for the field — every save bumps a per-field counter in `State` (`sidetone_seq`/`idle_seq`) and the command carries it, so a repeated value can't make an older failure revert a newer edit. `Settings.sidetone`/`idle_minutes` are `Option<u32>`: `None` = the user never set it (sliders show 0 / 10 min). When the headset reconnects — detected at startup or by a poll that catches it Missing or listed-but-off (a power cycle entirely between two polls is not detected) — the worker re-sends only the values the headset last confirmed (`reapply` reads `State.conf_*`, not `Settings`), so a fresh install never pushes defaults onto the headset and a still-queued edit is re-sent by its own command, not by reapply. The poll deadline (`HEADSET_POLL`, 5 s) is fixed and preserved across command wakeups: `recv_tick` handles a queued command without counting it as a poll, so reapply/re-send retries only run on scheduled polls and a burst of commands can't exhaust the bounded retry budget early. Files written by alpha.6 always hold plain values (defaults included), so after upgrading they load as "set" and are re-sent once — documented in CHANGELOG.md.
- **HID++ profile switch:** ratbagd's `IsActive` doesn't follow the mouse's profile button. The mouse worker resolves each HID++ profile change to a ratbag profile index (`mouse::resolve_profile_change`, via the delta between two HID++ readings, so it works whether HID++ numbers 0- or 1-based) into `State::hid_profile`, anchored at the previously resolved index (never ratbagd's stale `IsActive`); the (HID++ sample, resolved profile) pair is kept across transient HID++ read failures and invalidated only when the mouse's device path changes or a successful UI profile activation re-baselines (the post-activation baseline is paired via the learned numbering base or the activated index, never IsActive). Limitation: a hardware switch between the initial ratbagd load and the first HID++ sample stores that sample unresolved, so readouts keep ratbagd's active profile until the next change. All DPI readouts pick the profile by it (`Mouse::profile_for`) and fall back to `IsActive` when it's None. In the picker, clicking a profile number always (re)sends the activation — including the pill already shown after a hardware switch, so ratbagd can be reconciled to it — and a DPI stage's "Use now" click is read from the button's own response (`use_now_button` returns the inner response; the enclosing scope only senses hover).
- **Mouse retry:** if `ratbagd` can't load the mouse (not running, unplugged, plugged in later), the worker tries again every 5 s. With a mouse but no HID++ it rechecks every 30 s, since HID++ read failures are otherwise the only unplug signal. No system D-Bus: retry every 10 s. A command that arrives while the mouse is marked missing is dropped with a "not connected" toast (`not_connected`); the device path is extracted via `mouse_cmd_device` first, so the State guard is released before the toast re-locks it — holding the guard across that call would deadlock the worker and block the UI and all other workers.
- **Settings** live in `<config dir>/rig-hub/settings.json` and are saved atomically (`write_atomic`: write `.tmp`, fsync, rename). The path is canonicalized first so a symlinked `settings.json` (dotfiles) keeps its target instead of being replaced. Save after releasing the `State` lock. Saving happens when settings drift from the last saved copy (`save_settings_if_changed`): at the end of each UI frame, in the tray loop (`wait_in_tray`, which runs no frames), and once more on Quit from the tray.
- **Kraken sensors:** the nzxt-kraken3 driver names hwmon differently per model. `kraken::status()` tries name prefixes `kraken` (2023/2024 models, e.g. `kraken2023`, `kraken2024elite`; the prefix also matches the older `nzxt-kraken2` driver's `kraken2`), then `z53` (Kraken Z), then `x53` (X series). Fan channels are mapped by `fanN_label` ("Pump…"/"Fan…"), so kraken2's swapped order reads right and its missing pwm shows as unknown duty; every unreadable/non-finite hwmon value is `None` and renders "–", never 0.0.
- **Kraken without permission:** hidraw nodes are root-only without a udev rule, but listing devices still works. `Kraken::open` returns `Ok(None)` for "not plugged in" and `Err` for "there but can't open", and the cooler page shows that real error plus the udev hint.
- **Kraken temps are separate from the LCD:** liquid/pump/fan come from hwmon (world-readable) and live in `State::liquid`, not in `Cooler`. So they show in the tray, widget and cooler page even when the LCD can't be opened, or the model has no LCD (Kraken X53 is only found through hwmon).
- **HID++ replies:** an error report shifts the bytes by one (`[id, dev, 0x8F|0xFF, feature, function|swid, code]`), so match it on byte 3 = feature and byte 4 = our software id (`mouse::reply`). When HID++ reads stop, the worker clears `dpi_stage` so the UI falls back to ratbagd's active stage instead of showing a stale one.
- **resvg 0.50+ bbox:** usvg's bbox methods (`abs_bounding_box`, `abs_layer_bounding_box`) return `Option` (empty nodes have none). `src/diagram.rs` skips such boxes (label/hit-rect) instead of unwrapping — don't reintroduce `unwrap`. Since 0.51, `usvg::Tree::from_data` takes a third `&usvg::Resolvers` argument (image hrefs and fonts moved out of `Options`); we pass `Resolvers::default()` (no fonts, same as the old empty fontdb).
- **Kraken LCD buckets:** reuse a slot only when the upload fits; a bad overlap check once wiped other stored screens. GIFs are decoded one frame at a time with decoder limits (512 MiB alloc, 4096 px sides, 600-frame cap), and `prepared` crops to the LCD aspect ratio before resizing so extreme-aspect frames can't allocate a huge intermediate, and an LCD memory wipe is reported back (`Upload.wiped`, set as soon as the liquid-mode switch succeeds — even if a later bucket deletion fails — so the UI forgets the old image instead of claiming it is still shown; the error distinguishes a completed wipe from a partial one). The cooler worker checks the USB bus on every idle tick, so an unplugged cooler drops out of "connected" within ~2 s. Kraken 2023 (0x300E) refuses LCD uploads up front unless the firmware reads back as 1.x (`upload_gate`; firmware read via [0x10, 0x01] at open, reply [0x11, 0x01] with the version at 0x11..0x14, and a reply shorter than 0x14 bytes counts as unknown, never as version 0): the legacy bucket transfer fails on firmware 2.x and GIFs are unsupported there (liquidctl issue #631); the 2023 Elite (0x300C) and 2024 models are never gated.
- **LCD pending flag:** `State::lcd_pending` (not the shared `busy` label, which the mouse worker also sets) gates rotation and image picking. The UI sets it when it queues `CoolerCmd::Show`; the cooler worker clears it in the same update that stores the new image/angle, or when it drops the command. `lcd_running` marks the upload the worker has taken, so a worker crash clears `lcd_pending` only for that one, not for an upload still queued. The picker re-checks `pick_action` under the lock before opening the dialog, because its click is consumed one frame after the `uploading` gate was read; while an upload is pending it keeps the request and opens the dialog on a later frame, and with the cooler gone it drops the request with a "not connected" toast instead of staying armed and opening the dialog much later on its own. A dropped LCD command of any kind raises a toast. Around the dialog (open and close, cancel or select) an error toast's timer is refreshed so a failed upload can't expire unseen; a `Show` the worker drops because the cooler is gone, or a failed send, raises an error toast. `toasts()` renders the toast below the busy spinner and marks it `shown` only on a visible paint (`ui.is_visible()`, not the Area sizing pass), restarting `at` on that first display so a toast created while hidden to tray gets a full readable lifetime; it expires only once shown and idle (`toast_expired`); all toast sites go through `set_toast`, which folds a new message into any undisplayed error (refreshing its timer) instead of replacing it, so a worker result that arrives before the next frame — or while the picker dialog is still open — can neither hide a prior failure nor be lost itself. Each worker clears only its own `busy` marker.
- **Settings temp sweep:** `clean_tmp` deletes another pid's `settings.tmp.<pid>` only when it's over a minute old, since a second instance may be mid-save. It also sweeps the full-name pattern (`settings.json.tmp.<pid>`), because the one-time `.bad` copy is written through `write_atomic` and its temp replaces the `.bad` extension.
- **State lock:** every `State` lock goes through `workers::lock_state`, which recovers from mutex poisoning (`unwrap_or_else(|e| e.into_inner())`). A panic while holding the guard must not panic every other worker and the UI on their next lock; `go`'s restart relies on it.
- **Private files** (widget status file `rig-hub-status.json`, KWin raise script) go only in `$XDG_RUNTIME_DIR` or an owner-only `~/.cache/rig-hub`, never shared `/tmp`. The widget reads the same path.
- **Wayland close-to-tray:** winit can't hide a window, so on Linux closing destroys the window while `App`, workers and tray live on; `main()` reruns `eframe::run_native` to reopen. Raising the window goes through a KWin script over D-Bus.
- **Tray menu event handler:** with `tray-icon` 0.27 (muda 0.22), `MenuEvent::set_event_handler` needs an `Arc` closure; `TrayIconEvent::set_event_handler` still accepts a plain closure.
- **Single instance (Unix only):** an flock on `rig-hub.lock` next to the socket `rig-hub.sock` (runtime dir, or the system temp dir when there's none, e.g. macOS) picks exactly one winner even on a simultaneous double launch; a second launch pokes the first over the socket to show itself and exits — including the lock-contention path, which connects to the socket before returning, so a window hidden in the tray comes back too. A lock file that cannot be opened at all (e.g. a read-only runtime dir) is NOT a running instance: startup then continues without the flock, best effort. Not guaranteed: Windows has no guard, `--screenshot` runs skip it, and a failed bind still starts the app. So don't assume exclusive access to settings or devices.
- **CLI flags:** `--page overview|cooler|mouse|headset|mic|settings` (default `overview`), `--screenshot <file>` (saves the window to an image after ~4 s and exits; no tray, no lock), `--version`. `--page` only applies to a fresh start: a second launch just shows the running window on its current page.
- **Windows:** the app has no console, so every child process (`headsetcontrol`, `curl`, …) needs `CREATE_NO_WINDOW` or a black window flashes.
- **KDE widget** is reinstalled into `~/.local/share/plasma/plasmoids/com.susiee.righub` whenever its embedded files change (KDE sessions only). Plasma picks it up after re-adding the widget or restarting Plasma.

## Only verifiable on real hardware

Unit tests and CI can't cover these; test by hand and say so in the PR:

- Mouse remapping, DPI stages, profiles, DPI pop-up, unplug/replug recovery (dev rig: Logitech G502 HERO). On the G502, check that a hardware profile switch moves `State::hid_profile` by the same number of profiles as the HID++ reading (the delta in `mouse::resolve_profile_change` is base-independent; the raw-number fallback assumes HID++ matches ratbag's `Index`).
- Kraken temps/RPM and LCD upload, rotation, brightness (dev rig: Kraken Elite 2024, hwmon `kraken2024elite`). Kraken Z and Windows/macOS LCD are untested. The 2023 models (0x300C/0x300E) were added to the LCD model table from liquidctl's match table — liquidctl marks the 2023 Elite "(broken)", so its LCD needs a hand test too. The old nzxt-kraken2 driver (X42-X72) has swapped fan labels and no pwm; the label-based mapping is unit-tested but not hardware-tested.
- Headset battery, charging (HS80 MAX: plug and unplug the USB-C cable and check the card says "charging" then "on battery"; the percent still comes from headsetcontrol), sidetone, auto-off, low-battery warning, and the sidetone/auto-off re-apply on reconnect (dev rig: Corsair HS80 MAX, receiver 1b1c:0a97). The charge read is one GET of Bragi property 0x10 on usage page 0xFF42 usage 0x0001, retried once if that reply is not a charge flag; it does not send the software-mode switch. Needs HeadsetControl >= 4.0.0 or the receiver is "not found" and the charge read never runs.
- Mic mute sync, gain, monitoring (Blue Yeti).
- Tray, KDE widget, and window raise on KDE Plasma 6 Wayland.
