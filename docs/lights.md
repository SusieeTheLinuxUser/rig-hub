# Lights

Code: `src/openrgb.rs` (the SDK client), `src/lights.rs` (effects, settings, the `lights` worker), `src/lights_ui.rs` (the page). Linux only.

OpenRGB is only the driver: it knows about 1900 devices, and some are risky to write to (memory over SMBus). Everything the user sees is ours, effects included. The plan is own drivers for common devices later, memory last.

## The hidden OpenRGB

- The worker first connects to `127.0.0.1:6742`. If nothing answers it starts `openrgb --server --server-host 127.0.0.1 --noautoconnect` (before 1.0 it would listen to the whole network without the address), which opens no window and finds the devices in about 6 s.
- It stays when Rig Hub quits, and the next start uses it again. Without it the G502 and the Kraken ring go back to their own rainbow; memory and NZXT fans keep the last color. A `systemd-run --scope` keeps it out of Rig Hub's own unit, which systemd ends as a whole.
- Only "off" stops it (`lights::stop`), with SIGTERM and 5 s, because some devices only go back to normal when OpenRGB says goodbye to them. `is_ours` knows it by `RIG_HUB_LIGHTS=1` in its environment. Any other OpenRGB is never stopped, except by the button on the page.
- Another OpenRGB without a server (its normal window) has the devices already: `Engine::OpenElsewhere`. Never run two that both detect devices.
- Protocol 3 to 6, little endian, described in OpenRGB's `Documentation/OpenRGBSDK.md`. From 6 on, devices have IDs; before that it is the place in the list. Every reply can have other packets in front of it.

## Effects

- `color()` is a pure function of look, time and place. The worker and the preview on the page call it with the same clock (`now()`), so they match and nothing has to be passed between them.
- The worker sends at most 30 pictures a second, memory 12 and the mouse 16, and only when a color changed. OpenRGB keeps just the newest one per device, so a slow device can't lag behind.
- A device whose color mode has the "saves automatically" flag would wear out its memory: no effect that changes by itself (`About::for_still`), and a new color goes out only after half a second without a change. It never blinks either.
- The list is asked for again after every change. A device that came back unchanged keeps its colors without a new write; after a new search everything is sent again.
- After sleep the devices forgot their colors. The wall clock running ahead of ours is how the worker notices.
- While a picture goes to the cooler's LCD its ring waits, and while the mouse is being saved its lights wait: the same USB connection. After that they get their colors again.

## Left out on purpose

- **Keychron**: its lights are on the Keyboard page. Live colors switch the keyboard to another light mode, and that page would read and save it as the user's choice.
- **Corsair K70 CORE**: live colors can stop its own lights and volume wheel until it is plugged in again.

## Settings

`Light::key` is name + serial number, or name + number in the list for devices without one (memory). `own` holds what differs from "All lights", for a device or for `part_key`. Nothing is written to disk while a mouse button is down, or dragging a color would write 60 files a second.

## Check by hand

Each device shows a rainbow; "Which one is it?" blinks the right one; quitting Rig Hub keeps the colors, "off" ends the `openrgb` process Rig Hub started (never your own); sleep and wake; a GIF upload to the cooler with a moving effect on its ring; DPI still shown while the mouse is animated. `cargo test the_real_lights -- --ignored` with a running server shows a rainbow for 6 s and counts refused packets. It ignores your settings, "Leave it alone" too, and leaves everything turquoise: restart Rig Hub afterwards.
