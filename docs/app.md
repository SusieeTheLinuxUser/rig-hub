# The app: UI, settings, tray, widget

Code: `src/main.rs`, `src/theme.rs`, `plasmoid/`, and `State` / `Settings` in `src/workers.rs`.

## Pages and widgets

- The left nav (`nav`, `nav_item`) picks a `Page`. Status dots come from `dot(&Dev, p)`.
- The Overview only shows things; every setting stays on the device pages. It has one `device_card` per device, in 1 or 2 columns. To add a device: one more `device_card` call there, plus a page.
- Shared widgets: `card`, `gauge` (`frac` `None` = unknown), `big_number`, `pill`, `toggle`, `live_slider`, `battery_text` / `battery_color`, `temp_color` / `temp_frac`.
- Signs and emoji in texts must be in egui's own fonts, or they show as an empty box. The test `no_empty_boxes` checks all of `src/`.
- Colors come only from the `Palette` in `theme.rs`. `theme::apply` sets corners, spacing and hover fills for all six themes.

## Sliders

- `live_slider` uses `SliderClamping::Edits`, so a current value outside the range never counts as a change.
- Arrow keys are debounced: one value goes out 0.4 s after the last step, once the keys are up. Leaving the page applies that pending value on the last frame of the old page. Mouse DPI edits still wait for Save. A slow frame on the same page keeps the edit. If that slider skipped a frame (mouse or profile changed), the edit is dropped.
- The number box goes through `typed_value`, which picks the value whose label is closest to the typed number. The slider's own number is often an index or a raw step. Device sliders `push_id` the device and control (including the ratbag path for DPI), because egui's number box keeps its text on the Slider widget id.
- `live_slider` and `rotation_slider` use `update_while_editing(false)`, so a typed number counts once.

## Toasts and `busy`

- Every toast goes through `set_toast`. An error that wasn't shown yet, or was shown less than `ERROR_READ` (3 s) ago, is never replaced; the new text is added to it and it gets its full time again.
- A toast counts as `shown` only after a visible paint (`ui.is_visible()`, not egui's sizing pass), and its time starts then. It expires only once shown and while nothing is `busy` (`toast_expired`). So a message made while the window is in the tray isn't lost.
- `busy` is one shared field. Each worker clears only its own marker.

## Settings file

- `<config dir>/rig-hub/settings.json`, written by `write_atomic` (temp file, fsync, rename). `settings_target` follows a symlink first, so a dotfiles link keeps its target instead of being replaced.
- Save after releasing the `State` lock. `save_settings_if_changed` saves when settings differ from the last saved copy: at the end of each UI frame, in the tray loop (`wait_in_tray`, which draws no frames), and on Quit from the tray. If the file changed on disk meanwhile, it merges.
- If the file isn't valid, or a field in it is broken, a copy is kept as `settings.json.bad` (the first one only, best effort). A file that can't be read at all gives defaults and no copy.
- `clean_tmp` deletes another process's temp file only when it is over a minute old, because a second instance may be saving. It sweeps two names: `settings.tmp.<pid>`, and `settings.json.tmp.<pid>` from writing the `.bad` copy.

## Window and tray

- **Wayland can't hide a window** (winit), so on Linux closing destroys it while `App`, the workers and the tray live on. `main()` runs `eframe::run_native` again to reopen it. Raising it goes through a KWin script over D-Bus.
- Closing hides to the tray only while a tray host (`org.kde.StatusNotifierWatcher`) is on the session bus (`tray_host_running`, checked at close). `tray.is_some()` is not enough: tray-icon builds the icon even with no host, and on stock GNOME the window would be gone for good.
- `MenuEvent::set_event_handler` needs an `Arc` closure; `TrayIconEvent::set_event_handler` takes a plain one.

## Autostart

- The switch in Settings is the file `~/.config/autostart/rig-hub.desktop` itself, nothing in settings.json, so it can't disagree with the desktop's own autostart page. It runs the current binary with `--tray`.
- `--tray` waits up to 30 s for a tray host (at login the panel may come later), builds `App` with an empty egui context and goes straight to `wait_in_tray`. Without a tray host the window opens: there would be no way back in. If Rig Hub already runs, `--tray` exits without opening its window.

## One instance

- Unix only: an flock on `rig-hub.lock` next to the socket `rig-hub.sock`, in the private folder (see below), or the system temp folder if there is none. The lock picks one winner even when two start at once.
- A second launch (except with `--screenshot`, which skips all this and starts its own workers) connects to the socket, so the first shows its window (also from the tray), and exits. That includes the path where the lock is taken.
- A lock file that can't be opened at all (e.g. a read-only folder) is not a running instance: the app starts without the lock.
- `--page` only counts on a fresh start; a second launch shows the running window as it is.

## Private files and the KDE widget

- The widget's status file (`rig-hub-status.json`) and the KWin raise script go only in `$XDG_RUNTIME_DIR` (if nobody else can access it) or an owner-only `~/.cache/rig-hub`, never in shared `/tmp`. KWin runs that script, so nobody else may be able to write it.
- `status_rows` is every reading, `shown_rows` what the tray menu, its tooltip and the widget show: batteries, unless the user's `tray_rows` setting says otherwise.
- The widget looks for the status file in the same places. Change both sides together (`private_dir_in` and `main.qml`).
- The widget is built into the binary with `include_str!` and copied to `plasma/plasmoids/com.susiee.righub` in the data folder (`$XDG_DATA_HOME`, normally `~/.local/share`) at startup when its files changed (KDE only). Plasma shows the new one after re-adding the widget or restarting Plasma.

## Update notice

- At startup, once a day, and on "Check for updates" in Settings, a thread runs `curl -sSI --max-time 10 <repo>/releases/latest` and reads the tag from the `location:` header. Not the GitHub API: that allows only 60 requests an hour.
- A newer tag shows a "⬆ Rig Hub X is out" button that opens the release page. Nothing is downloaded. A failed check shows only on the Settings page, and never as "newest version".
- It understands `X.Y.Z` plus an optional `-alpha`, `-beta` or `-rc`, each with an optional `.N` (a missing number counts as 0). Anything else counts as "no update".

## Check by hand

On KDE Plasma 6 Wayland: tray, closing to it and reopening, the widget, raising the window.
