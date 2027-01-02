<p align="center"><img src="assets/rig-hub.svg" width="96" alt=""></p>
<h1 align="center">Rig Hub</h1>
<p align="center"><b>One app for your mouse, keyboard, cooler LCD, headset and mic, on Linux.</b><br>
No more G Hub + iCUE + NZXT CAM. Native, written in Rust, ~15 MB.</p>

<p align="center"><img src="assets/screenshots/mouse.png" width="720" alt="Mouse page with button diagram"></p>

> **Alpha.** It works on the dev's own rig. Expect rough edges and please [report bugs](https://github.com/SusieeTheLinuxUser/rig-hub/issues/new?labels=bug) (there's a button in the app that fills in your system info).

## Install

**Linux / macOS**
```sh
curl -fsSL https://raw.githubusercontent.com/SusieeTheLinuxUser/rig-hub/main/install.sh | sh
```

**Windows** (PowerShell)
```powershell
irm https://raw.githubusercontent.com/SusieeTheLinuxUser/rig-hub/main/install.ps1 | iex
```

**From source**: `cargo install --git https://github.com/SusieeTheLinuxUser/rig-hub`

## What it does

| | |
|---|---|
| 🖱 **Mouse** | Picture of *your* mouse: click a button to change what it does (other clicks, DPI/profile actions, any key). Edit DPI stages, switch profiles. Nothing changes until you press Save, and a change that could leave you unable to click undoes itself after 15 seconds. Pop-up when you change DPI with the mouse's own buttons. |
| ⌨ **Keyboard** | Which keyboards are connected, how (USB, receiver, Bluetooth), and their battery where Linux reports one. Give Caps Lock, left Alt/Windows or the Menu key another job, e.g. Caps Lock → Escape, and undo it all with one click. Keychron V6 Max: click a key on the picture to change it, plus lights, macros, snap click and a key test, like on their website. |
| ❄ **Cooler** | Liquid, CPU, pump and fan readouts. Put any image or GIF on the LCD, rotate it to any angle (handy for upside-down mounts), set brightness. |
| 💡 **Lights** | Memory, fans, strips, cooler ring, mouse and more in one place: one color, gradient, rainbow, comet, fire, processor heat and others. The same for everything, or each device and each fan channel its own. Save looks under a name. Linux, needs OpenRGB installed; you never have to open it. |
| 🎧 **Headset** | Battery level, sidetone, auto power-off. Warnings at 15% and 5%. On Linux also volume, mic level, Bluetooth codec, and a 10-band equalizer with presets, your own ones, and one per game. |
| 🎤 **Mic** | Mute (in sync with the hardware button), gain, monitoring, headphone volume. |
| 📌 **Tray** | Batteries and what is charging (headset, plus anything UPower sees: UPS, wireless mice, controllers) in the tray menu. Add temps, pump/fan speeds and current DPI in Settings. Closing the window keeps it there. |
| 🧩 **KDE widget** | The same at a glance in your Plasma panel: add "Rig Hub" from Add Widgets (Plasma 6). Rig Hub installs it on KDE and keeps it updated along with the app. Needs Rig Hub running. |
| 🎨 **Themes** | Midnight, Daylight, Catppuccin Mocha, Nord, Dracula, Gruvbox. |

## Supported hardware

Rig Hub stands on the shoulders of existing open-source drivers, so it supports what they support:

- **Mice**: anything [libratbag](https://github.com/libratbag/libratbag) supports (most Logitech G, Steelseries, Roccat, …). Live DPI pop-ups: Logitech HID++ mice. Needs `ratbagd` running. The mouse pictures come from [Piper](https://github.com/libratbag/piper); a mouse without one gets a list.
- **Keyboards**: any, for the status. Changing keys needs KDE Plasma 6 on Wayland with KDE Frameworks 6.11 or newer: Rig Hub switches on key options KDE already has, so there is no root, driver or background service, and your keys keep working without Rig Hub. Many games read the keys directly and ignore changes.
- **Keychron**: the V6 Max (ANSI, with knob), over the cable, on Linux. **It has to be plugged in with its USB cable to change anything**; what you save is kept in the keyboard and also works over Bluetooth and the receiver. Rig Hub tells you when a newer firmware is out (it asks Keychron's site once a day) and shows the steps, but the update itself happens on [Keychron's site](https://launcher.keychron.com), at your own risk.
- **Lights**: what [OpenRGB](https://openrgb.org) 0.8 or newer supports; 1.0 or newer works best. Rig Hub runs it hidden in the background. Keychron lights are on the Keyboard page.
- **Coolers**: NZXT Kraken Z, Kraken Elite 2024, Kraken Plus 2024. Kraken 2023 and 2023 Elite are included but untested; on a Kraken 2023, screen uploads are refused if its firmware is 2.x or can't be read. LCD protocol ported from [liquidctl](https://github.com/liquidctl/liquidctl).
- **Headsets**: anything [HeadsetControl](https://github.com/Sapd/HeadsetControl) supports (Corsair, Logitech, SteelSeries, HyperX, …). On Linux the Logitech G535 works without it, and Bluetooth headsets get battery, volume, codec and the equalizer. Xiaomi and Redmi earbuds show the left earbud, the right one and the case separately (tried on the Xiaomi OpenWear Stereo Pro).
- **Mics**: Blue Yeti (USB mixer controls via ALSA).

Tested on: Logitech G502 HERO, NZXT Kraken Elite 2024, Corsair HS80 MAX, Blue Yeti, Keychron V6 Max.

### Platform status

| | Linux | Windows | macOS |
|---|---|---|---|
| Cooler LCD | ✅ | 🧪 untested (may need WinUSB driver) | 🧪 untested |
| Cooler temps | ✅ | – | – |
| Mouse | ✅ | – | – |
| Keyboard | ✅ (changing keys: KDE) | – | – |
| Lights | ✅ (needs OpenRGB) | – | – |
| Headset | ✅ | 🧪 with HeadsetControl | 🧪 with HeadsetControl |
| Mic | ✅ | – | – |

## Building

```sh
# Debian/Ubuntu: sudo apt install libudev-dev pkg-config
cargo build --release
```

## License

GPL-3.0-or-later, see [LICENSE](LICENSE) (the Kraken LCD code is derived from liquidctl). The mouse pictures are from Piper, see [assets/mice](assets/mice/README.md).
