# Cooler (NZXT Kraken)

Code: `src/kraken.rs` (hwmon readings, LCD protocol), the `cooler` and `sensors` workers in `src/workers.rs`. The LCD protocol is ported from liquidctl's `kraken3`, so compare with that when in doubt.

## Temperatures and fans

- They come from hwmon, which every user can read, and live in `State::liquid`, not in `Cooler`. So the tray, widget and cooler page show them even when the LCD can't be opened, or the model has none (a Kraken X53 is only found through hwmon).
- They have their own `sensors` thread, because the cooler worker is blocked while a GIF uploads.
- The kernel driver uses a different hwmon name per model. `kraken::status()` tries the prefixes `kraken` (2023/2024 models such as `kraken2023`, `kraken2024elite`; it also matches the older `nzxt-kraken2` driver's `kraken2`), then `z53` (Kraken Z), then `x53` (X series).
- Fan channels go by `fanN_label` ("Pump…" / "Fan…"), not by number: `kraken2` has them swapped, and it has no pwm file, so its duty is unknown.
- An unreadable or non-finite value is `None` and shows as "–", never as 0.0.

## Opening the cooler

- Without a udev rule the hidraw node is root-only, but listing devices still works. `Kraken::open` returns `Ok(None)` for "not plugged in" and `Err` for "there but can't open". The cooler page shows that real error plus the udev hint.
- The worker checks the USB bus on every idle tick, so an unplugged cooler drops out of "connected" within about 2 s. `present_in` compares the hidraw path too, so a cooler that came back as a new node between two ticks is reopened.

## Uploading to the LCD

- **Kraken 2023 (0x300E) firmware gate** (`upload_gate`): uploads are refused before anything is sent when the firmware is 2.x or can't be read. The old bucket transfer fails on 2.x, and GIFs aren't supported there (liquidctl issue #631). Any other known major (1.x, a future 3.x) is allowed, like liquidctl's `_is_2023_fw_version2`. The 2023 Elite (0x300C) and the 2024 models are never gated.
- The firmware is read at open: request `[0x10, 0x01]`, reply `[0x11, 0x01]` with the version at 0x11..0x14. A reply shorter than 0x14 bytes is "unknown", never version 0.
- **Buckets** are the LCD's 16 image slots. Try empty slots in order, then occupied ones only if no empty slot works. A definite refusal skips to the next candidate. A lost reply stops the upload, as does a refusal during the second delete of the chosen occupied slot. If every slot refuses, no transfer starts. `memory_offset` checks the chosen slot for overlap and tries gaps before wiping memory.
- **`Upload.wiped`** tells the UI to forget the old image instead of claiming it is still shown. It is set when an occupied slot was or may have been deleted, and as soon as the switch to the liquid screen succeeds, even if deleting a bucket fails after that. The error says whether the wipe was complete or partial.
- **GIF limits:** frames are decoded one at a time, with 512 MiB of memory, 4096 px per side and 600 frames at most.
- `prepared` crops to the LCD's shape (`center_square`) before it resizes. The other way round, a very wide frame makes a picture of several GB in memory. The preview does the same, and it runs on the UI thread.
- `prepared` also puts the image on black, because the LCD ignores transparency.
- Open images by content (`open_image`, `is_gif`), never by file extension, in the preview too.

## `lcd_pending` and the image picker

- `State::lcd_pending` locks rotation and image picking. Don't use `busy` for that: the mouse worker sets it too.
- The UI sets it when it queues `CoolerCmd::Show`. The worker clears it in the same update that stores the new image and angle, or when it drops the command.
- `lcd_running` marks the upload the worker has taken. After a worker crash only that one clears `lcd_pending`, not an upload still in the queue.
- The picker's click is used one frame after the `uploading` check was read, so `pick_action` checks again under the lock before the dialog opens. While an upload is pending the request waits for a later frame. With the cooler gone it is dropped with a "not connected" toast; otherwise the dialog would pop up much later on its own.
- The file dialog blocks drawing, so an error toast's timer is refreshed around it (`keep_error_toast`), on cancel too. A failed upload can't expire unseen.
- Any LCD command that is dropped or fails to send raises an error toast.

## Check by hand

Dev rig: Kraken Elite 2024 (hwmon `kraken2024elite`).

- Temperatures and RPM, LCD upload, rotation, brightness.
- Never tried on hardware: Kraken Z, the LCD on Windows and macOS, the 2023 models (added from liquidctl's table, which marks the 2023 Elite "(broken)"), and the old `nzxt-kraken2` driver (X42 to X72; its label mapping only has unit tests).
