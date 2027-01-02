# Headset and mic

Code: `src/g535.rs`, `src/sound.rs`, `src/buds.rs`, `src/audio.rs` (`headsetcontrol`, `amixer`, `upower --dump`, the HS80 MAX reads), the `headset` and `mic` workers in `src/workers.rs`. [corsair-plan.md](corsair-plan.md) has the protocol research and sources for the HS80 MAX.

## headsetcontrol's odd answers

- **Exit 1 with an empty device list** means no headset is reachable (e.g. the headset is off). That's normal: `audio::headset()` skips the exit check and parses stdout.
- **Exit 0 for a rejected setting** (checked in the 4.0.0 and 4.4.0 source), with the reason on stdout. "No supported device found" is on stdout too. So `parse_set_output` counts a setting as taken only when stdout has the "Successfully set …" line.
- Don't switch setting commands to `-o json`: before 4.4 that also reads every other property back, which takes seconds on some headsets.
- With two supported headsets plugged in it refuses settings ("Multiple devices, specify with -d").

## Battery states

- `Off`: the receiver answers but the headset doesn't (`BATTERY_UNAVAILABLE`). `Absent`: no battery object and no `CAP_BATTERY_STATUS` (wired).
- `usable()` is false only for `Off`: nothing is re-sent and no retry is used up until it is switched on. `Absent` is usable.

## Which headset is shown

- `find_headset` asks the G535 first, then headsetcontrol. A G535 that is off gives way to another headset that is on. With several headsets listed, headsetcontrol refuses a setting without `-d VID:PID`; `selector` adds it only then, because 3.0 doesn't know `-d`.
- If none of them is on, a connected Bluetooth headset (PipeWire form factor headset or headphone, never a speaker) takes its place on the page, with UPower's battery. Settings are never re-sent to it.

## Xiaomi and Redmi earbuds: left, right and case (Linux)

- `src/buds.rs`. Bluetooth has one number for the pair. These earbuds have their own RFCOMM channel (service `fd2d`) that gives all three, as Gadgetbridge's Redmi Buds support showed. BlueZ opens it for us (`ProfileManager1`, `ConnectProfile`) and hands over the socket.
- Login first: both sides send 16 random bytes and encrypt the other's with a fixed text (`answer`). Then one question (0x02) gives everything; entry 7 is left, right, case. Bit 7 = charging, 0xFF = nothing to say. They report changes themselves (0x0E, entry 0), and every such message needs an answer.
- **Only ask.** 0x08 and 0xF2 change settings on the earbuds; Rig Hub never sends them.
- The pair's number (panel, warnings) is the lowest earbud that isn't charging. The case is only known while an earbud is in it, so its last value stays, marked as old.
- Without the channel (another brand, or another program has it) the page shows UPower's number, and the reason is in the log only.
- `cargo test -- --ignored the_real_earbuds` asks real ones.

## Logitech G535 (046d:0ac4, Linux)

- HID++ 2.0 long reports on USB interface 3. The feature numbers are looked up through ROOT each time: 0x8300 sidetone (fn 0 read, 1 write, 0-100), 0x1F20 battery and timer (fn 0 gives mV and flags, 1 reads the timer, 2 writes it).
- No answer, or an error answer, to the battery call means the headset is off.
- The headset **keeps its settings itself**, so the page shows what it says (`Headset.live`) and nothing is stored or re-sent. Trust the echo of a write: for about 200 ms a read still gives the old value.
- With only HeadsetControl available, manual G535 edits stay in memory and never enter the reconnect queue.
- It has timer steps 0, 1, 2, 5, 10, 15, 30 only.
- Battery percent comes from two voltage curves. Charging needs its own: 4.08 V is 92% on battery and 30% on the cable. Near full the charging curve is almost flat, so the percent there is rough.
- It has no equalizer, button or mic-mute feature. G HUB's equalizer for it runs on the PC too. Firmware updates need G HUB.
- Opening it needs a udev rule. HeadsetControl's package has one; `install.sh` offers one when the receiver is plugged in.

## Volume, codec, equalizer (Linux)

- One `pactl -f json list` every 2 s gives everything. Changes go through `pactl` and the next read shows them. Queued controls check the specific output, microphone or Bluetooth card that the user edited.
- The equalizer is a PipeWire filter-chain in its own `pipewire -c` process. `filter.smart` with a target makes WirePlumber (0.5+) put it in front of that one sink, so the default device never changes. It ends with Rig Hub: a shell holds it and waits for its input to close, which works after a kill too.
- Gains change live with `pw-cli set-param`. The `pre` node turns everything down by the strongest boost, or loud parts clip.
- To measure it, record from `rig_hub_eq_out`. A recording of the sink's monitor is routed to the filter's input.
- A program's preset counts only while it plays; the first match in alphabetical order wins.
- `cargo test -- --ignored live_equalizer` tests it on a throwaway sink.

## Sidetone and auto-off

headsetcontrol can't read these back, so Rig Hub remembers what the headset last accepted ("confirmed").

- **Never push a value the user didn't set.** `Settings.sidetone` and `idle_minutes` are `Option<u32>`; `None` = never set (the sliders show 0 and 10 min). A saved value outside the UI range (sidetone over 128, auto-off over 90) loads as `None`. Never clamp it: a clamped 500 would send the loudest sidetone.
- **Confirmed values** are in `State.conf_sidetone` / `conf_idle`. They are filled from Settings once at startup, so a restarted worker keeps them.
- **A rejected change is undone** (`set_or_revert`): the slider moves at once (headsetcontrol takes about 170 ms), and the last confirmed value comes back if the headset says no. That happens only while the command is still the newest edit of that field. Every save bumps a counter (`sidetone_seq` / `idle_seq`) and the command carries it, so an old failure can't undo a newer edit, even one with the same value.
- Only confirmed values reach disk. A timeout rolls back the slider until a retry succeeds. A newer edit cancels the old retry.
- Settings follow the USB vendor and product ID, falling back to the model name. The first eligible HeadsetControl model inherits older unbound settings. Switching models parks confirmed values in `other_headsets` and cancels retries. A queued slider change checks the live model again before writing. Two receivers reporting the same ID cannot be told apart.
- **Re-send on reconnect** (`reapply_with`): when the headset shows up at startup, or a poll had caught it missing or off, the worker sends the confirmed values again. It reads `State.conf_*`, not `Settings`: a fresh install then pushes no defaults, and an edit still in the queue is sent by its own command. A power cycle that fits between two polls isn't noticed.
- **The poll time is fixed** (`HEADSET_POLL`, 5 s). `recv_tick` handles a queued command without counting it as a poll, so a burst of commands can't use up the few retries early.
- Settings files from alpha.6 always hold plain values, defaults included. After an upgrade they load as "set" and are sent once (see `CHANGELOG.md`).

## HS80 MAX: charging and boom mute

- HeadsetControl gives the percent only. Charging is one GET of Bragi property 0x10, mute a GET of 0xa6, on the same open. (Bragi is Corsair's USB protocol.) HeadsetControl must be 4.0.0 or newer; older ones don't find the receiver, so these reads never run.
- **Replies don't name the property**, so never leave a second answer in the queue: "charging" then reads as "mic muted". `hs80_get` drains the queue, sends once, skips reports that don't parse for 500 ms, and only then sends one more time. If the queue cannot be drained, the read stops. A failed or retried charge GET skips mute for that poll because a late second charge reply can look like a muted mic.
- Mute accepts only byte 4 = 0 or 1 with a high byte of 0. Anything else stays hidden.
- It opens usage page 0xFF42, usage 0x0001. If hidapi reports no usage page at all, it falls back to USB interface 4 without checking the usage, so those reads aren't verified as the right collection. Never write to a collection with another usage.
- The reads must not send the software-mode switch (`02 08 01 03 00 02`): it takes the headset over and pops the audio.

## Check by hand

Dev rig: Corsair HS80 MAX (receiver 1b1c:0a97), Blue Yeti.

- HS80 MAX: plug and unplug the USB-C cable; the card says "charging", then "on battery". Flip the boom; the card says "Mic muted" only while it is up. The percent still comes from headsetcontrol.
- Sidetone, auto-off, both again after a reconnect, the low-battery warning.
- Mic (Blue Yeti): mute in sync with its button, gain, monitoring. A refused mute goes back to the last capture switch amixer confirmed, including after two failed clicks in a row.
- G535 (never done yet): battery against G HUB or a full charge, the cable in and out, headset off and on, sidetone by ear and after a restart of Rig Hub, every timer step, volume and mic, the equalizer, a headset switched off while a slider is moved.
- Xiaomi or Redmi earbuds: all three batteries, one earbud into the case and out again, both into the closed case and back.
- Bluetooth headset: battery, codec change, equalizer on and off with music playing, disconnect while the equalizer is on.
