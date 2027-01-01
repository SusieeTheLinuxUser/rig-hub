#!/bin/sh
# Rig Hub installer for Linux and macOS:
#   curl -fsSL https://raw.githubusercontent.com/SusieeTheLinuxUser/rig-hub/main/install.sh | sh
set -eu

# true when one of the directories already has a liquidctl udev rule.
# A missing directory or an unmatched glob is "no", not an error
# (`set -e` stays quiet inside `if`).
liquidctl_rules() {
  for dir in "$@"; do
    for f in "$dir"/*liquidctl*.rules; do
      [ -e "$f" ] && return 0
    done
  done
  return 1
}

REPO="SusieeTheLinuxUser/rig-hub"
BIN="$HOME/.local/bin"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)   target=x86_64-linux ;;
  Linux-aarch64)  target=aarch64-linux ;;
  Darwin-arm64)   target=aarch64-macos ;;
  Darwin-x86_64)  target=x86_64-macos ;;
  *) echo "Sorry, no Rig Hub build for $(uname -s) $(uname -m) yet." >&2; exit 1 ;;
esac

url="https://github.com/$REPO/releases/latest/download/rig-hub-$target.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading Rig Hub ($target)…"
curl -fsSL "$url" | tar -xz -C "$tmp"
mkdir -p "$BIN"
install -m 755 "$tmp/rig-hub" "$BIN/rig-hub"

if [ "$(uname -s)" = Linux ]; then
  icons="$HOME/.local/share/icons/hicolor/scalable/apps"
  apps="$HOME/.local/share/applications"
  mkdir -p "$icons" "$apps"
  install -m 644 "$tmp/rig-hub.svg" "$icons/rig-hub.svg"
  cat > "$apps/rig-hub.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Rig Hub
Comment=Mouse, keyboard, cooler LCD, headset and mic in one app
Exec="$BIN/rig-hub"
Icon=rig-hub
Categories=Settings;HardwareSettings;
Keywords=mouse;keyboard;dpi;cooler;lcd;nzxt;logitech;corsair;headset;
StartupWMClass=rig-hub
DESKTOP

  # NZXT coolers need a udev rule so normal users can talk to them.
  # `ls` of both globs at once fails when a rule exists in only one directory
  # (the other pattern is left literal and doesn't exist), so check each dir.
  rule=/etc/udev/rules.d/71-rig-hub.rules
  if ! liquidctl_rules /etc/udev/rules.d /usr/lib/udev/rules.d && [ ! -e "$rule" ]; then
    printf 'Allow Rig Hub to control NZXT coolers without root? Installs %s (needs sudo) [y/N] ' "$rule"
    read -r answer < /dev/tty || answer=n
    if [ "$answer" = y ] || [ "$answer" = Y ]; then
      echo 'SUBSYSTEMS=="usb", ATTRS{idVendor}=="1e71", TAG+="uaccess"' | sudo tee "$rule" >/dev/null
      sudo udevadm control --reload-rules && sudo udevadm trigger
    fi
  fi

  # The Logitech G535 works without HeadsetControl, whose package brings the same rule.
  rule=/etc/udev/rules.d/71-rig-hub-g535.rules
  if grep -qs 0ac4 /sys/bus/usb/devices/*/idProduct && ! grep -qs 0ac4 /etc/udev/rules.d/*.rules /usr/lib/udev/rules.d/*.rules; then
    printf 'Allow Rig Hub to control your Logitech G535 without root? Installs %s (needs sudo) [y/N] ' "$rule"
    read -r answer < /dev/tty || answer=n
    if [ "$answer" = y ] || [ "$answer" = Y ]; then
      echo 'KERNEL=="hidraw*", ATTRS{idVendor}=="046d", ATTRS{idProduct}=="0ac4", TAG+="uaccess"' | sudo tee "$rule" >/dev/null
      sudo udevadm control --reload-rules && sudo udevadm trigger
    fi
  fi

  # Keychron V6 Max: changing keys and lights. Only its settings channel, not the ones it types on.
  rule=/etc/udev/rules.d/71-rig-hub-keychron.rules
  if grep -qs 3434:00000960 /sys/class/hidraw/*/device/uevent && [ ! -e "$rule" ]; then
    printf 'Allow Rig Hub to change your Keychron V6 Max without root? Programs you run can then also see which keys are pressed on it. Installs %s (needs sudo) [y/N] ' "$rule"
    read -r answer < /dev/tty || answer=n
    if [ "$answer" = y ] || [ "$answer" = Y ]; then
      echo 'KERNEL=="hidraw*", DEVPATH=="*:1.1/0003:3434:0960.*", TAG+="uaccess"' | sudo tee "$rule" >/dev/null
      sudo udevadm control --reload-rules && sudo udevadm trigger
    fi
  fi
fi

echo
echo "Installed to $BIN/rig-hub"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "Add $BIN to your PATH to run it from a terminal." ;; esac
if [ "$(uname -s)" = Linux ]; then
  echo
  echo "Optional, for full support:"
  command -v ratbagctl >/dev/null 2>&1 || echo "  mouse:   install libratbag/ratbagd and run: sudo systemctl enable --now ratbagd"
  command -v headsetcontrol >/dev/null 2>&1 || echo "  headset: install headsetcontrol"
fi
