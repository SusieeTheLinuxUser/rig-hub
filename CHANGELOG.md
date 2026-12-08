# Changelog

All notable changes to Rig Hub are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/).

Rig Hub is licensed GPL-3.0-or-later, see [LICENSE](LICENSE).

## [Unreleased]

## [0.1.0-alpha.7] - not yet tagged

### Changed

- The package version is now `0.1.0-alpha.7`, so the `v0.1.0-alpha.7` tag passes the
  release version guard (`v0.1.0-alpha.6` was already released).

### Fixed

- A crafted GIF whose header declares a huge logical screen (e.g. 65535×65535 in a few
  dozen bytes) could make the GIF decoder allocate ~17 GB and abort the whole app. The
  LCD GIF path now decodes with limits (512 MiB allocation cap, 4096 px per side) and
  rejects such files with a clean error instead.
- After a hardware profile switch on the mouse, the DPI readouts (pop-up, "now" pill,
  tray row, mouse page, profile highlight) no longer use the previous profile: they
  follow the profile the mouse itself reports over HID++.
- Sidetone and auto power-off are now re-sent to the headset when it reconnects (or at
  startup), but only when the user actually set them, so a fresh install no longer risks
  pushing default values onto the headset.
