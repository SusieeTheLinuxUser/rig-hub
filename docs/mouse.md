# Mouse

Code: `src/mouse.rs` (ratbagd over D-Bus, HID++), `src/mouse_ui.rs` (the page), `src/diagram.rs` (the clickable picture), `src/keys.rs`, the `mouse` worker in `src/workers.rs`. Linux only.

HID++ is Logitech's own USB protocol. Rig Hub reads the live DPI stage and profile with it, because ratbagd doesn't notice when the mouse's own buttons change them.

## Profile switched on the mouse itself

- ratbagd's `IsActive` stays on the old profile after a press of the mouse's profile button. So the worker turns each HID++ profile change into a ratbag profile index (`mouse::resolve_profile_change`) and stores it in `State::hid_profile`.
- Some mice count profiles from 1 (`mouse::counts_from_one`). libratbag 0.18 doesn't know and calls the profile **after** the real one active, often one that is off: edits to it change nothing. `drop_wrong_active` and the first HID++ reading correct that. Newer libratbag versions have it fixed (`Quirk=INDEX_OFFSET`).
- For other mice it uses the difference between two HID++ readings, so it doesn't matter whether HID++ counts from 0 or 1. The start point is the index resolved last time, never the stale `IsActive`.
- The pair (HID++ sample, resolved profile) survives failed HID++ reads and failed ratbagd reloads. It is dropped only when the mouse's device path or model changes (which also reopens HID++ and clears the live stage), or after a successful profile activation in the UI. The first reading after an activation is paired through the learned numbering base or the activated index, never `IsActive`.
- Known gap: a switch between the first ratbagd load and the first HID++ reading isn't seen. The readouts keep ratbagd's profile until the next change.
- All DPI readouts pick the profile with `Mouse::profile_for`, which falls back to `IsActive` when `hid_profile` is `None`.
- Clicking a profile number always sends the activation, also for the one already shown. That is how ratbagd is brought back in line after a switch on the mouse.
- No HID++ for 3 s after a commit (`recheck_at`): ratbagd answers before it writes the flash, and a read in between can make the write fail without a word.
- "Use now" on a stage of the profile in use goes straight to the mouse over HID++ (`switch_stage`), like its own DPI buttons. ratbagd would write the flash first, and the page would stand still for those 3 s. ratbagd does it for mice without HID++.
- A commit puts the mouse on the stage ratbagd knows. So `save_mouse` tells it the real one first (`Mouse::stage_to_tell`), or saving would change the DPI.
- The worker waits on the mouse's own "something changed" reports, and asks every 300 ms for mice that send none. A new DPI shows through Plasma's on-screen message (`Osd`), elsewhere as a notification.
- "Use now": read the click from the button's own response (`use_now_button`). The scope around it only senses hover.

## HID++ replies

- An error report is shifted by one byte: `[id, dev, 0x8F|0xFF, feature, function|swid, code]`. Match it on byte 3 = feature and byte 4 = function and our software id (`mouse::reply`).
- When HID++ reads stop, the worker clears `dpi_stage`, so the UI falls back to ratbagd's active stage instead of an old one.

## Retry times

| Situation | Try again |
|---|---|
| No system D-Bus | every 10 s |
| ratbagd can't load the mouse (not running, unplugged) | every 5 s |
| Mouse there, but no HID++ | every 30 s (failing HID++ reads are otherwise the only sign of an unplug) |
| HID++ opens but its reads keep failing (e.g. Solaar switched onboard profiles off) | 2, 4, 8, 16, then 30 s (`hidpp_backoff`), instead of twice a second |

## Writing to the mouse

- ratbagd's `Commit()` always succeeds and writes the flash later. A failure only shows up as a `Resync` signal. `Ratbag::commit` listens for it, and asks for `Model` right after: ratbagd does one thing at a time, so that answer comes after the write. No answer counts as "sent" for a save and as "failed" for an undo. That is why the toast says "Sent to the mouse", not "Saved". A second reload about 3 s later (`recheck_at`) picks up what ratbagd really kept.
- The page collects `mouse::Edits`; nothing reaches the mouse before Save. They are keyed by profile and button index, never by D-Bus path, because the path changes on a replug.
- One Save is one `MouseCmd::Save` and one commit, so left and right click can be swapped. `save_mouse` reads the buttons from ratbagd right before writing and refuses a profile without a left click, whatever Piper did meanwhile. A save that turns out risky only with those buttons is refused too, because nobody was asked.
- A risky save (the main left button or the last right click goes away, `Edits::warnings`) starts `State::mouse_trial`: the **worker** puts the old buttons back after 15 s unless `Keep` arrives. It must stay in the worker: in the tray no UI frame runs. It waits for an unplugged mouse, retries a failed undo until it works or someone keeps the change, and quitting takes it back first (`App::end_trial`).
- A command for a missing mouse is dropped with a "not connected" toast. Get the device path through `mouse_cmd_device` first: holding the `State` guard across `not_connected` deadlocks the worker, the UI and every other worker.

## The picture

- It uses Piper's artwork, built into the binary from `assets/mice/` (source, license and how to update: the README there). A button without a `buttonN-leader` in the SVG, and every button of a mouse without a picture, gets a row under it.
- A label sits next to its button unless it would cover another one; then `spread` moves it. Check a small window (820 px) too.
- usvg's box methods (`abs_bounding_box`, `abs_layer_bounding_box`) return `None` for empty nodes. `src/diagram.rs` skips those; don't bring `unwrap` back.
- `usvg::Tree::from_data` takes `&Resolvers`. We pass the default one (no fonts).

## Check by hand

Dev rig: Logitech G502 HERO.

- `cargo test -- --ignored on_a_real_mouse --nocapture --test-threads=1` changes the last button and a DPI stage and puts them back. Quit Rig Hub first: its HID++ reads during the flash write made ratbagd fail with a USB timeout (2027-01-01).
- A risky save: wait out the 15 s, and keep it once.
- Remapping, DPI stages, profiles, the DPI pop-up, recovery after unplug and replug.
- A profile switch on the mouse moves `State::hid_profile` by the same number of profiles as the HID++ reading. The raw-number fallback assumes HID++ matches ratbag's `Index`.
